//! Opt-in, headless Windows voice launch for the Convergence addon.
//!
//! The caller must prepare voice auth first. Only the direct shipping game is
//! supported; the worker repeats the UT4AC shadow gate and sanitizes PATH.
//! Secrets travel over an anonymous stdin pipe, never worker argv;
//! the game exchange code is supplied through the plugin's environment hook.
//! The returned status file is an append-only stream of fixed, non-secret
//! states; readers must ignore incomplete trailing lines. Its caller owns
//! removal after a terminal state has been observed.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Child;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

// Each signed component has the network fetch limit. JSON escaping can expand
// each byte to six bytes, so leave sufficient bounded space for the envelope.
const MAX_SIGNED_COMPONENT: usize = ncp_net::DEFAULT_MAX_MANIFEST_BYTES as usize;
const MAX_REQUEST: usize = MAX_SIGNED_COMPONENT * 18 + 64 * 1024;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 2048;
const MAX_ARGS_BYTES: usize = 8192;
#[cfg(windows)]
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const RENEW_RETRY_SECONDS: u64 = 30;
const RENEW_MARGIN: u64 = 300;
const MIN_TICKET_LIFETIME: u64 = 60;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignedLaunchManifest {
    pub json: String,
    pub minisig: String,
    pub slh_dsa: String,
}

impl SignedLaunchManifest {
    fn bounded(&self) -> bool {
        [&self.json, &self.minisig, &self.slh_dsa]
            .iter()
            .all(|s| !s.is_empty() && s.len() <= MAX_SIGNED_COMPONENT)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VoiceLaunchRequest {
    pub state_path: PathBuf,
    pub executable: PathBuf,
    /// Original profile/connect arguments, without account authentication.
    pub args: Vec<String>,
    pub username: String,
    pub exchange_code: String,
    pub account_id: String,
    pub session_id: String,
    pub expires_at: u64,
    pub options: ncp_host::LaunchOptions,
    pub windowed: bool,
    pub dx12: bool,
    pub signed_manifest: SignedLaunchManifest,
    status_name: String,
}

impl VoiceLaunchRequest {
    /// Constructs a request from the result of `ut4_prepare_voice_launch`.
    /// The caller must retain no secret-bearing arguments in any process argv.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn new(
        state_path: PathBuf,
        executable: PathBuf,
        args: Vec<String>,
        username: String,
        exchange_code: String,
        account_id: String,
        session_id: String,
        expires_at: u64,
        options: ncp_host::LaunchOptions,
        windowed: bool,
        dx12: bool,
        signed_manifest: SignedLaunchManifest,
    ) -> Self {
        Self {
            state_path,
            executable,
            args,
            username,
            exchange_code,
            account_id,
            session_id,
            expires_at,
            options,
            windowed,
            dx12,
            signed_manifest,
            status_name: String::new(),
        }
    }

    fn status_path(&self) -> Option<PathBuf> {
        if self.status_name.is_empty()
            || self.status_name.len() > 80
            || !self
                .status_name
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
        Some(
            self.state_path
                .parent()?
                .join(format!("voice-worker-{}.status", self.status_name)),
        )
    }

    fn validate(&self) -> Result<(), ()> {
        let parents: Vec<_> = self.executable.ancestors().collect();
        let name_is = |i: usize, name: &str| {
            parents
                .get(i)
                .and_then(|p| p.file_name())
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        };
        if !self.state_path.is_absolute()
            || !self.executable.is_absolute()
            || !name_is(0, "UE4-Win64-Shipping.exe")
            || !name_is(1, "Win64")
            || !name_is(2, "Binaries")
            || !name_is(3, "Engine")
            || parents.get(4).is_none()
            || self.status_path().is_none()
            || !self.signed_manifest.bounded()
            || self.username.is_empty()
            || self.username.len() > 256
            || self.username.chars().any(char::is_control)
            || self.exchange_code.is_empty()
            || self.exchange_code.len() > 256
            || self.exchange_code.chars().any(char::is_control)
            || self.username.contains('"')
            || validate_args(&self.args, &self.exchange_code).is_err()
            || validate_args(std::slice::from_ref(&self.username), &self.exchange_code).is_err()
            || self.account_id.len() != 32
            || !self.account_id.bytes().all(|b| b.is_ascii_hexdigit())
            || uuid::Uuid::parse_str(&self.session_id).is_err()
        {
            return Err(());
        }
        // The generated switches also must never contain the exchange code.
        if game_args(self)
            .iter()
            .any(|arg| contains_secret(arg, &self.exchange_code))
        {
            return Err(());
        }
        Ok(())
    }
}

// A profile is a vector of individual arguments, not an already quoted shell
// command. Reject auth identifiers anywhere, including in URLs and embedded
// whitespace; the worker is solely responsible for generating auth switches.
fn contains_secret(value: &str, secret: &str) -> bool {
    !secret.is_empty()
        && value
            .to_ascii_lowercase()
            .contains(&secret.to_ascii_lowercase())
}

pub(crate) fn validate_args(args: &[String], secret: &str) -> Result<(), ()> {
    if args.len() > MAX_ARGS {
        return Err(());
    }
    let mut total = 0usize;
    for arg in args {
        total = total.checked_add(arg.len()).ok_or(())?;
        let lower = arg.to_ascii_lowercase();
        if arg.is_empty()
            || arg.len() > MAX_ARG_BYTES
            || total > MAX_ARGS_BYTES
            || arg.chars().any(char::is_control)
            || arg.contains('"')
            || lower.contains("auth_")
            || lower.contains("-auth")
            || lower.contains("/auth")
            || lower.contains("?auth")
            || lower.contains("&auth")
            || lower.contains("epicuserid")
            || lower.contains("epicusername")
            || lower.contains("epiclocale")
            || contains_secret(arg, secret)
        {
            return Err(());
        }
    }
    Ok(())
}

/// A successful acknowledgment confirms the worker spawned the direct child,
/// not that the game initialized or remained alive afterwards.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) struct StartedVoiceWorker {
    pub status_path: PathBuf,
    pub affinity_warning: bool,
}

/// An uncertain result means a launch may still happen or already have happened.
/// The caller must not retry blindly; inspect the retained status file. Removing
/// that file is the caller's responsibility after the worker reaches a terminal
/// state. No errors contain request data or OS-provided diagnostic strings.
#[cfg(windows)]
#[allow(dead_code)]
#[derive(Debug)]
pub(crate) enum StartError {
    BeforeSpawn(&'static str),
    Failed {
        status_path: PathBuf,
        reason: &'static str,
    },
    Uncertain {
        status_path: PathBuf,
        reason: &'static str,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum AckError {
    Failed(&'static str),
    Uncertain(&'static str),
}

fn await_launch_ack(
    worker: &mut Child,
    receiver: &std::sync::mpsc::Receiver<Result<u8, ()>>,
    timeout: Duration,
) -> Result<bool, AckError> {
    let deadline = Instant::now() + timeout;
    let mut exited = false;
    loop {
        match worker.try_wait() {
            Ok(Some(_)) => exited = true,
            Ok(None) => {}
            Err(_) => return Err(AckError::Uncertain("worker process status unavailable")),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(Ok(code)) => match code {
                b'R' | b'A' if exited => {
                    return Err(AckError::Uncertain(
                        "worker exited during startup; game may have started",
                    ))
                }
                b'R' | b'A' => {
                    // A worker can exit between the first poll and receiving its ack.
                    match worker.try_wait() {
                        Ok(None) => return Ok(code == b'A'),
                        Ok(Some(_)) => {
                            return Err(AckError::Uncertain(
                                "worker exited during startup; game may have started",
                            ))
                        }
                        Err(_) => {
                            return Err(AckError::Uncertain("worker process status unavailable"))
                        }
                    }
                }
                b'S' => return Err(AckError::Failed("account session ended")),
                b'C' => return Err(AckError::Failed("account session could not be checked")),
                b'B' => return Err(AckError::Failed("launch blocked by UT4AC shadow")),
                b'L' => return Err(AckError::Failed("voice game launch failed")),
                b'I' => {
                    return Err(AckError::Failed(
                        "current signed Convergence installation could not be verified",
                    ))
                }
                b'F' => return Err(AckError::Uncertain("worker failed; game may have started")),
                _ => return Err(AckError::Uncertain("invalid worker acknowledgment")),
            },
            Ok(Err(())) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(if exited {
                    AckError::Uncertain(
                        "worker exited before acknowledgment; game may have started",
                    )
                } else {
                    AckError::Uncertain("worker acknowledgment unavailable")
                });
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= deadline {
            return Err(if exited {
                AckError::Uncertain("worker exited before acknowledgment; game may have started")
            } else {
                AckError::Uncertain("worker startup timed out")
            });
        }
    }
}

/// Start the helper, transfer the request over a pipe, and wait boundedly for
/// an explicit launch acknowledgment. After acknowledgment the worker remains
/// independent of this process. A timeout is deliberately not treated as a
/// failure-to-launch: the worker might already own a running game.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn start(mut request: VoiceLaunchRequest) -> Result<StartedVoiceWorker, StartError> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);

    ensure_worker_unelevated()
        .map_err(|_| StartError::BeforeSpawn("voice worker requires an unelevated launcher"))?;
    if !request.state_path.is_absolute() {
        return Err(StartError::BeforeSpawn("invalid state path"));
    }
    let dir = request
        .state_path
        .parent()
        .ok_or(StartError::BeforeSpawn("invalid state path"))?;
    std::fs::create_dir_all(dir)
        .map_err(|_| StartError::BeforeSpawn("could not create worker status directory"))?;
    let (path, mut status) = loop {
        request.status_name = format!(
            "{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        );
        let path = request
            .status_path()
            .ok_or(StartError::BeforeSpawn("invalid status path"))?;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(StartError::BeforeSpawn("could not create worker status")),
        }
    };
    let prepared = (|| {
        request
            .validate()
            .map_err(|_| "invalid voice launch request")?;
        status
            .write_all(b"starting\n")
            .map_err(|_| "could not write worker status")?;
        let payload =
            serde_json::to_vec(&request).map_err(|_| "could not encode worker request")?;
        if payload.len() > MAX_REQUEST {
            return Err("worker request too large");
        }
        let executable = std::env::current_exe().map_err(|_| "could not locate launcher")?;
        let worker = Command::new(executable)
            .arg("--voice-launch-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .map_err(|_| "could not start voice worker")?;
        Ok((worker, payload))
    })();
    drop(status);
    let (mut worker, mut payload) = match prepared {
        Ok(value) => value,
        Err(error) => {
            let _ = std::fs::remove_file(&path);
            return Err(StartError::BeforeSpawn(error));
        }
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    let input = worker.stdin.take();
    let output = worker.stdout.take();
    // Pipe writes can block too. Keep them off the waiting thread so the entire
    // handoff, including a stalled worker that never reads stdin, is bounded.
    let io_thread = std::thread::Builder::new()
        .name("voice-worker-handoff".into())
        .spawn(move || {
            let result = (|| {
                let mut input = input.ok_or(())?;
                let mut output = output.ok_or(())?;
                input
                    .write_all(&(payload.len() as u32).to_le_bytes())
                    .map_err(|_| ())?;
                input.write_all(&payload).map_err(|_| ())?;
                drop(input);
                let mut ack = [0];
                output.read_exact(&mut ack).map_err(|_| ())?;
                Ok(ack[0])
            })();
            payload.fill(0);
            let _ = sender.send(result);
        });
    if io_thread.is_err() {
        return Err(StartError::Uncertain {
            status_path: path,
            reason: "worker handoff unavailable",
        });
    }
    match await_launch_ack(&mut worker, &receiver, STARTUP_TIMEOUT) {
        Ok(affinity_warning) => Ok(StartedVoiceWorker {
            status_path: path,
            affinity_warning,
        }),
        Err(AckError::Failed(reason)) => Err(StartError::Failed {
            status_path: path,
            reason,
        }),
        Err(AckError::Uncertain(reason)) => Err(StartError::Uncertain {
            status_path: path,
            reason,
        }),
    }
}

fn read_request(mut input: impl Read) -> Result<VoiceLaunchRequest, ()> {
    let mut length = [0; 4];
    input.read_exact(&mut length).map_err(|_| ())?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_REQUEST {
        return Err(());
    }
    let mut payload = vec![0; length];
    input.read_exact(&mut payload).map_err(|_| ())?;
    let request = serde_json::from_slice(&payload).map_err(|_| ());
    payload.fill(0);
    request
}

// Reject an elevated worker before it reads the account session. The pseudo
// handle is the current process; OpenProcessToken returns an owned handle.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn ensure_worker_unelevated() -> Result<(), ()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process: *mut std::ffi::c_void,
            access: u32,
            token: *mut *mut std::ffi::c_void,
        ) -> i32;
    }
    let mut raw = std::ptr::null_mut();
    // SAFETY: -1 is the current-process pseudo handle; raw is writable.
    if unsafe { OpenProcessToken((-1isize) as *mut _, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(());
    }
    // SAFETY: successful OpenProcessToken transfers ownership of a valid handle.
    let token = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut size = 0;
    // SAFETY: the live token and both properly sized output buffers are valid.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle().cast(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    } == 0
        || size != std::mem::size_of::<TOKEN_ELEVATION>() as u32
        || elevation.TokenIsElevated != 0
    {
        return Err(());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn ensure_worker_unelevated() -> Result<(), ()> {
    Err(())
}

fn now() -> Result<u64, ()> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| ())
}

// Renew halfway through short tickets, or five minutes before a longer expiry.
fn renewal_at(now: u64, expiry: u64) -> Result<u64, ()> {
    let lifetime = expiry.checked_sub(now).ok_or(())?;
    if lifetime < MIN_TICKET_LIFETIME {
        return Err(());
    }
    Ok(expiry - RENEW_MARGIN.min(lifetime / 2))
}

struct Status {
    file: std::fs::File,
    acknowledge: Option<std::io::Stdout>,
    last: Option<&'static str>,
}
impl Status {
    fn set(&mut self, value: &'static str) -> std::io::Result<()> {
        let written = writeln!(self.file, "{value}").and_then(|()| self.file.flush());
        if let Err(error) = written {
            if let Some(mut output) = self.acknowledge.take() {
                let _ = output.write_all(b"F");
                let _ = output.flush();
            }
            return Err(error);
        }
        self.last = Some(value);
        let code = match value {
            "running" => Some(b'R'),
            "running_affinity_warning" => Some(b'A'),
            "session_ended" => Some(b'S'),
            "session_check_failed" => Some(b'C'),
            "shadow_blocked" => Some(b'B'),
            "launch_failed" => Some(b'L'),
            "install_unverified" => Some(b'I'),
            "worker_failed" => Some(b'F'),
            _ => None,
        };
        if let (Some(code), Some(mut output)) = (code, self.acknowledge.take()) {
            // A disconnected parent must not stop tracking an already spawned game.
            let _ = output.write_all(&[code]);
            let _ = output.flush();
        }
        Ok(())
    }
}

/// Parse only complete records so a reader racing an append never mistakes a
/// partial state for a terminal failure. Unknown complete records fail closed.
pub(crate) fn latest_status(bytes: &[u8]) -> Result<Option<&str>, ()> {
    let mut latest = None;
    for record in bytes.split_inclusive(|byte| *byte == b'\n') {
        if !record.ends_with(b"\n") {
            break;
        }
        let line = std::str::from_utf8(&record[..record.len() - 1]).map_err(|_| ())?;
        match line {
            "starting"
            | "running"
            | "running_affinity_warning"
            | "exited"
            | "session_ended"
            | "session_check_failed"
            | "session_check_recovered"
            | "renewal_failed"
            | "renewal_recovered"
            | "shadow_blocked"
            | "launch_failed"
            | "install_unverified"
            | "worker_failed" => latest = Some(line),
            _ => return Err(()),
        }
    }
    Ok(latest)
}

#[derive(Debug, PartialEq, Eq)]
enum SessionCheck {
    Ended,
    Unavailable,
}

trait Lifecycle {
    fn child_exited(&mut self) -> Result<bool, ()>;
    fn check_session(&mut self) -> Result<(), SessionCheck>;
    fn renew(&mut self) -> Result<u64, ()>;
    fn now(&mut self) -> Result<u64, ()>;
    fn sleep(&mut self, duration: Duration);
    fn status(&mut self, value: &'static str) -> Result<(), ()>;
}

fn monitor<T: Lifecycle>(runtime: &mut T, expiry: u64, affinity_warning: bool) -> Result<(), ()> {
    // Status I/O failure must not abandon an already-spawned game.
    let _ = runtime.status(if affinity_warning {
        "running_affinity_warning"
    } else {
        "running"
    });
    let current = runtime.now()?;
    let mut renew_at = renewal_at(current, expiry).unwrap_or(current);
    let mut renewal_failed = false;
    let mut session_check_failed = false;
    loop {
        if runtime.child_exited()? {
            return runtime.status("exited");
        }
        match runtime.check_session() {
            Err(SessionCheck::Ended) => return runtime.status("session_ended"),
            Err(SessionCheck::Unavailable) => {
                if !session_check_failed {
                    let _ = runtime.status("session_check_failed");
                    session_check_failed = true;
                }
                runtime.sleep(CHECK_INTERVAL);
                continue;
            }
            Ok(()) if session_check_failed => {
                let _ = runtime.status("session_check_recovered");
                session_check_failed = false;
            }
            Ok(()) => {}
        }
        if runtime.child_exited()? {
            return runtime.status("exited");
        }
        let current = runtime.now()?;
        if current >= renew_at {
            // Do not cancel a refresh mid-transaction: token rotation must be
            // committed under the lock even if the child exits in the meantime.
            let renewed = runtime.renew();
            if runtime.child_exited()? {
                return runtime.status("exited");
            }
            let current = runtime.now()?;
            match renewed.and_then(|expiry| renewal_at(current, expiry)) {
                Ok(next) => {
                    renew_at = next;
                    if renewal_failed {
                        let _ = runtime.status("renewal_recovered");
                        renewal_failed = false;
                    }
                }
                Err(()) => {
                    if !renewal_failed {
                        let _ = runtime.status("renewal_failed");
                        renewal_failed = true;
                    }
                    renew_at = current.saturating_add(RENEW_RETRY_SECONDS);
                }
            };
        }
        runtime.sleep(CHECK_INTERVAL);
    }
}

struct Live<'a> {
    child: Child,
    runtime: tokio::runtime::Runtime,
    request: &'a VoiceLaunchRequest,
    status: &'a mut Status,
}
impl Lifecycle for Live<'_> {
    fn child_exited(&mut self) -> Result<bool, ()> {
        self.child.try_wait().map(|s| s.is_some()).map_err(|_| ())
    }
    fn check_session(&mut self) -> Result<(), SessionCheck> {
        self.runtime
            .block_on(crate::auth::check_voice_session(
                &self.request.state_path,
                &self.request.account_id,
                &self.request.session_id,
            ))
            .map_err(|error| match error {
                crate::auth::VoiceSessionError::Ended(_) => SessionCheck::Ended,
                crate::auth::VoiceSessionError::Unavailable(_) => SessionCheck::Unavailable,
            })
    }
    fn renew(&mut self) -> Result<u64, ()> {
        self.runtime
            .block_on(crate::auth::renew_voice_ticket(
                &self.request.state_path,
                &self.request.account_id,
                &self.request.session_id,
            ))
            .map_err(|_| ())
    }
    fn now(&mut self) -> Result<u64, ()> {
        now()
    }
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn status(&mut self, value: &'static str) -> Result<(), ()> {
        self.status.set(value).map_err(|_| ())
    }
}

/// Entry point invoked before Tauri and the single-instance plugin are started.
pub fn run_voice_launch_worker() -> i32 {
    if ensure_worker_unelevated().is_err() {
        return 1;
    }
    let request = match read_request(std::io::stdin().lock()) {
        Ok(r) => r,
        Err(()) => return 2,
    };
    let Some(path) = request.status_path() else {
        return 2;
    };
    let file = match std::fs::OpenOptions::new().append(true).open(path) {
        Ok(f) => f,
        Err(_) => return 2,
    };
    let mut status = Status {
        file,
        acknowledge: Some(std::io::stdout()),
        last: None,
    };
    if run(&request, &mut status).is_err() {
        if status.last != Some("worker_failed") {
            let _ = status.set("worker_failed");
        }
        return 1;
    }
    0
}

fn game_args(request: &VoiceLaunchRequest) -> Vec<String> {
    let mut args = request.args.clone();
    args.extend([
        format!("-AUTH_LOGIN={}", request.username),
        "-AUTH_TYPE=exchangecode".into(),
        format!("-epicuserid={}", request.account_id),
    ]);
    ncp_host::with_window_mode(ncp_host::with_dx12(args, request.dx12), request.windowed)
}

pub(crate) fn still_current(
    sequence: u64,
    expires_at: chrono::DateTime<chrono::Utc>,
    floor: u64,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    sequence >= floor && expires_at > now
}

// Only raw signed data goes in; a frontend-supplied parsed entry cannot grant
// authority. Verification always uses the compiled trust root and live policy.
fn verify_signed_manifest(
    signed: &SignedLaunchManifest,
    floor: u64,
) -> Result<ncp_manifest::Manifest, ()> {
    if !signed.bounded() {
        return Err(());
    }
    let signatures = ncp_manifest::ManifestSignatures {
        minisig: signed.minisig.clone(),
        slh_dsa: signed.slh_dsa.clone(),
    };
    let version = semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| ())?;
    ncp_manifest::Manifest::load_and_verify(
        signed.json.as_bytes(),
        &signatures,
        &crate::trust_root::trust_root(),
        chrono::Utc::now(),
        &version,
        floor,
    )
    .map_err(|_| ())
}

// Read the replay floor again at the actual authorization point, not at fetch.
fn verify_current_install(
    request: &VoiceLaunchRequest,
    root: &std::path::Path,
) -> Result<(u64, chrono::DateTime<chrono::Utc>), ()> {
    let state = ncp_host::state::read(&request.state_path)
        .map_err(|_| ())?
        .ok_or(())?;
    let manifest =
        verify_signed_manifest(&request.signed_manifest, state.highest_manifest_sequence)?;
    #[cfg(debug_assertions)]
    let dev_preview = crate::convergence::dev_preview_entry();
    #[cfg(not(debug_assertions))]
    let dev_preview: Option<ncp_manifest::ConvergenceEntry> = None;
    let entry = dev_preview
        .as_ref()
        .or(manifest.convergence.as_ref())
        .ok_or(())?;
    let installed = if dev_preview.is_some() {
        ncp_host::convergence_install::installed(root, entry)
    } else {
        ncp_host::convergence_install::installed_current_with_evidence(
            root,
            entry,
            &crate::trust_root::trust_root(),
        )
    };
    if !matches!(installed, Ok(true)) {
        return Err(());
    }
    let latest = ncp_host::state::read(&request.state_path)
        .map_err(|_| ())?
        .ok_or(())?;
    if !still_current(
        manifest.sequence,
        manifest.expires_at,
        latest.highest_manifest_sequence,
        chrono::Utc::now(),
    ) {
        return Err(());
    }
    Ok((manifest.sequence, manifest.expires_at))
}

fn run(request: &VoiceLaunchRequest, status: &mut Status) -> Result<(), ()> {
    if request.validate().is_err() {
        status.set("launch_failed").map_err(|_| ())?;
        return Ok(());
    }
    let time = now()?;
    if renewal_at(time, request.expires_at).is_err() {
        status.set("launch_failed").map_err(|_| ())?;
        return Ok(());
    }
    let root = request.executable.ancestors().nth(4).ok_or(())?;
    let _game_lock = match ncp_host::game_folder_lock::acquire(root, Duration::from_secs(2)) {
        Ok(guard) => guard,
        Err(_) => {
            status.set("launch_failed").map_err(|_| ())?;
            return Ok(());
        }
    };
    let Some(install) = ncp_host::check_install(&request.executable, PathBuf::new()) else {
        status.set("launch_failed").map_err(|_| ())?;
        return Ok(());
    };
    if install.root != root || !ncp_host::plugin_supports_env_auth(root) {
        status.set("launch_failed").map_err(|_| ())?;
        return Ok(());
    }
    let others = ncp_host::known_other_roots(&install.root);
    let inherited_path = std::env::var_os("PATH");
    if ncp_host::scan_ut4ac_shadows(&install.root, &others, inherited_path.as_deref())
        .iter()
        .any(|finding| finding.blocks_launch)
    {
        status.set("shadow_blocked").map_err(|_| ())?;
        return Ok(());
    }
    let sanitized_path = inherited_path
        .as_deref()
        .and_then(|path| ncp_host::sanitize_child_path(path, &install.root, &others));
    let runtime = tokio::runtime::Runtime::new().map_err(|_| ())?;
    match runtime.block_on(crate::auth::check_voice_session(
        &request.state_path,
        &request.account_id,
        &request.session_id,
    )) {
        Err(crate::auth::VoiceSessionError::Ended(_)) => {
            status.set("session_ended").map_err(|_| ())?;
            return Ok(());
        }
        Err(crate::auth::VoiceSessionError::Unavailable(_)) => {
            status.set("session_check_failed").map_err(|_| ())?;
            return Ok(());
        }
        Ok(()) => {}
    }
    if renewal_at(now()?, request.expires_at).is_err() {
        status.set("launch_failed").map_err(|_| ())?;
        return Ok(());
    }
    // The guard remains held through spawn and until the child has exited.
    // Freshness and the replay floor are checked here, inside that guard.
    let (manifest_sequence, manifest_expiry) =
        match verify_current_install(request, _game_lock.canonical_root()) {
            Ok(policy) => policy,
            Err(()) => {
                status.set("install_unverified").map_err(|_| ())?;
                return Ok(());
            }
        };
    match runtime.block_on(crate::auth::check_voice_session(
        &request.state_path,
        &request.account_id,
        &request.session_id,
    )) {
        Err(crate::auth::VoiceSessionError::Ended(_)) => {
            status.set("session_ended").map_err(|_| ())?;
            return Ok(());
        }
        Err(crate::auth::VoiceSessionError::Unavailable(_)) => {
            status.set("session_check_failed").map_err(|_| ())?;
            return Ok(());
        }
        Ok(()) => {}
    }
    if renewal_at(now()?, request.expires_at).is_err() {
        status.set("launch_failed").map_err(|_| ())?;
        return Ok(());
    }
    let latest_floor = ncp_host::state::read(&request.state_path)
        .ok()
        .flatten()
        .map(|state| state.highest_manifest_sequence);
    if !latest_floor.is_some_and(|floor| {
        still_current(
            manifest_sequence,
            manifest_expiry,
            floor,
            chrono::Utc::now(),
        )
    }) {
        status.set("install_unverified").map_err(|_| ())?;
        return Ok(());
    }
    let args = game_args(request);
    let mut env = vec![(
        "NCP_AUTH_PASSWORD".to_string(),
        request.exchange_code.clone(),
    )];
    if let Some(path) = sanitized_path {
        env.push(("PATH".to_string(), path.to_string_lossy().into_owned()));
    }
    let (child, affinity_warning) =
        match ncp_host::launch_owned(&request.executable, &args, &request.options, &env) {
            Ok(child) => (child, false),
            Err(ncp_host::launch::OwnedLaunchError::Affinity { child, .. }) => (child, true),
            Err(ncp_host::launch::OwnedLaunchError::BeforeSpawn(_)) => {
                status.set("launch_failed").map_err(|_| ())?;
                return Ok(());
            }
        };
    let mut live = Live {
        child,
        runtime,
        request,
        status,
    };
    let result = monitor(&mut live, request.expires_at, affinity_warning);
    if result.is_err() {
        let _ = live.status.set("worker_failed");
    }
    let waited = wait_after_monitor(&mut live.child, result);
    if waited.is_ok() && live.status.last != Some("exited") {
        live.status.set("exited").map_err(|_| ())?;
    }
    waited
}

// Losing the voice session must not release game-folder coordination while
// the directly spawned game is still running.
fn wait_after_monitor(child: &mut Child, monitor_result: Result<(), ()>) -> Result<(), ()> {
    let wait = child.wait().map(|_| ()).map_err(|_| ());
    monitor_result.and(wait)
}
