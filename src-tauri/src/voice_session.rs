//! Helpers for the separate opt-in Convergence voice launch path.
//!
//! Activation requires verified service configuration and an approved DLL
//! identified by a verified signed offer and installation.

use ncp_manifest::Sha256Digest;

const MAGIC: &[u8; 8] = b"NCPVOICE";
const FORMAT_VERSION: u8 = 1;
const TICKET_LENGTH: usize = 57;
const TICKET_VERSION: u8 = 1;
const KEY_LENGTH: usize = 32;
pub(crate) const BLOB_LENGTH: usize = MAGIC.len() + 1 + TICKET_LENGTH + KEY_LENGTH;
#[cfg(any(windows, test))]
const EXPECTED_OAUTH_CLIENT_ID: &str = "34a02cf8f4414e29b15921876da36f9a";
#[cfg(any(windows, test))]
const MIN_TICKET_TTL_SECONDS: u64 = 60 * 60;
#[cfg(any(windows, test))]
const CONFIGURATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

// Fail closed until the maintainer builds the DLLs from source and inserts the
// exact vivoxsdk_x64.dll digest produced by that reviewed toolchain. The signed
// launcher manifest must independently name the same digest before use.
const APPROVED_DLLS: &[Sha256Digest] = &[];

pub(crate) fn supports_session_mode(digest: &Sha256Digest) -> bool {
    APPROVED_DLLS.contains(digest)
}

#[cfg(any(windows, test))]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceConfiguration {
    oauth_client_id: String,
    relay_key_provisioned: bool,
    ticket_ttl_seconds: u64,
}

#[cfg(any(windows, test))]
fn service_configuration_approved(response: &str) -> bool {
    serde_json::from_str::<ServiceConfiguration>(response).is_ok_and(|configuration| {
        configuration
            .oauth_client_id
            .eq_ignore_ascii_case(EXPECTED_OAUTH_CLIENT_ID)
            && configuration.relay_key_provisioned
            && configuration.ticket_ttl_seconds >= MIN_TICKET_TTL_SECONDS
    })
}

#[cfg(any(windows, test))]
fn service_endpoint(base_url: &str, path: &str) -> Result<String, String> {
    let parsed =
        url::Url::parse(base_url).map_err(|_| "voice service URL is invalid".to_string())?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(
            "voice service URL must be an HTTPS origin without credentials or query parameters"
                .into(),
        );
    }
    Ok(format!("{}/{}", base_url.trim_end_matches('/'), path))
}

#[cfg(windows)]
pub(crate) async fn service_configuration_verified(base_url: &str) -> Result<bool, String> {
    let configuration_url = service_endpoint(base_url, "configuration")?;
    let client = ncp_net::Client::credential_client().map_err(|error| error.to_string())?;
    let request = ncp_net::post_json(&client, &configuration_url, &[], "{}".to_string(), 4 * 1024);
    let response = tokio::time::timeout(CONFIGURATION_TIMEOUT, request)
        .await
        .map_err(|_| "voice service configuration request timed out".to_string())?
        .map_err(|error| format!("voice service configuration request failed: {error}"))?;
    Ok(service_configuration_approved(&response))
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnrollmentError {
    #[cfg(any(windows, test))]
    SignedOut,
    CodeMint,
    AccountUnavailable,
    #[cfg(any(windows, test))]
    InvalidCode,
    #[cfg(any(windows, test))]
    ClientUnavailable,
    RequestFailed,
    TimedOut,
    #[cfg(any(windows, test))]
    InvalidClock,
    InvalidResponse,
    InvalidTicket,
    InvalidRelayKey,
    InvalidCredentials,
}

#[cfg(any(windows, test))]
impl EnrollmentError {
    pub(crate) fn warning(self) -> String {
        let reason = match self {
            #[cfg(any(windows, test))]
            Self::SignedOut => "sign in to enroll",
            Self::CodeMint => "could not obtain an enrollment code",
            Self::AccountUnavailable => "account ID unavailable or invalid",
            #[cfg(any(windows, test))]
            Self::InvalidCode => "invalid enrollment code",
            #[cfg(any(windows, test))]
            Self::ClientUnavailable => "enrollment client unavailable",
            Self::RequestFailed => "enrollment request failed",
            Self::TimedOut => "enrollment timed out",
            #[cfg(any(windows, test))]
            Self::InvalidClock => "system clock is invalid",
            Self::InvalidResponse => "invalid enrollment response",
            Self::InvalidTicket => "invalid enrollment ticket",
            Self::InvalidRelayKey => "missing or invalid relay key",
            Self::InvalidCredentials => "invalid or expired enrollment credentials",
        };
        format!("Convergence voice is disabled: {reason}. This game will launch without voice.")
    }
}

/// Mint and redeem the enrollment code before minting the game's distinct code.
/// Enrollment failure is deliberately nonfatal; the game code is still minted.
#[cfg(any(windows, test))]
#[allow(dead_code)]
pub(crate) async fn prepare_codes<M, MF, E, EF, T>(
    access_token: &str,
    mint: M,
    enroll: E,
) -> Result<(String, Result<T, EnrollmentError>), String>
where
    M: FnMut(String) -> MF,
    MF: std::future::Future<Output = Result<String, String>>,
    E: FnOnce(String) -> EF,
    EF: std::future::Future<Output = Result<T, EnrollmentError>>,
{
    prepare_codes_with_timeout(
        access_token,
        mint,
        enroll,
        std::time::Duration::from_secs(5),
    )
    .await
}

#[cfg(any(windows, test))]
async fn prepare_codes_with_timeout<M, MF, E, EF, T>(
    access_token: &str,
    mut mint: M,
    enroll: E,
    timeout: std::time::Duration,
) -> Result<(String, Result<T, EnrollmentError>), String>
where
    M: FnMut(String) -> MF,
    MF: std::future::Future<Output = Result<String, String>>,
    E: FnOnce(String) -> EF,
    EF: std::future::Future<Output = Result<T, EnrollmentError>>,
{
    // A cancelled mint can still invalidate a later game code on the server.
    let voice = match mint(access_token.to_owned()).await {
        Ok(code) => tokio::time::timeout(timeout, enroll(code))
            .await
            .unwrap_or(Err(EnrollmentError::TimedOut)),
        Err(_) => Err(EnrollmentError::CodeMint),
    };
    let game = mint(access_token.to_owned()).await?;
    Ok((game, voice))
}

#[cfg(any(windows, test))]
#[allow(dead_code)]
pub(crate) async fn prepare_with_refresh<R, RF, M, MF, E, EF, T>(
    refresh: R,
    mint: M,
    enroll: E,
) -> Result<(String, Result<T, EnrollmentError>), String>
where
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = Result<String, String>>,
    M: FnMut(String) -> MF,
    MF: std::future::Future<Output = Result<String, String>>,
    E: FnOnce(String) -> EF,
    EF: std::future::Future<Output = Result<T, EnrollmentError>>,
{
    let access_token = refresh().await?;
    prepare_codes(&access_token, mint, enroll).await
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CredentialError {
    InvalidTicket,
    AccountMismatch,
    Expired,
    InvalidTransportKey,
}

#[cfg(any(windows, test))]
#[derive(serde::Deserialize)]
struct EnrollmentResponse {
    ticket: String,
    relay_key: String,
}

pub(crate) fn decode_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0; N];
    for (out, pair) in bytes.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        let digit = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        };
        *out = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Some(bytes)
}

/// Parse only the expected ticket service response. Never include a response
/// body in errors: it may contain a relay key.
#[cfg(any(windows, test))]
#[allow(dead_code)]
fn parse_enrollment(
    response: &str,
    account: &[u8; 16],
    now: u64,
) -> Result<[u8; BLOB_LENGTH], EnrollmentError> {
    let parsed: EnrollmentResponse =
        serde_json::from_str(response).map_err(|_| EnrollmentError::InvalidResponse)?;
    let ticket =
        decode_hex::<TICKET_LENGTH>(&parsed.ticket).ok_or(EnrollmentError::InvalidTicket)?;
    let key =
        decode_hex::<KEY_LENGTH>(&parsed.relay_key).ok_or(EnrollmentError::InvalidRelayKey)?;
    encode(&ticket, &key, account, now).map_err(|_| EnrollmentError::InvalidCredentials)
}

/// Redeem the one-use enrollment code only after the deployment configuration
/// has been verified by `service_configuration_verified`.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) async fn enroll(
    base_url: &str,
    exchange_code: &str,
    account: &[u8; 16],
) -> Result<[u8; BLOB_LENGTH], EnrollmentError> {
    if exchange_code.is_empty() || exchange_code.len() > 256 {
        return Err(EnrollmentError::InvalidCode);
    }
    let enroll_url =
        service_endpoint(base_url, "enroll").map_err(|_| EnrollmentError::RequestFailed)?;
    let client =
        ncp_net::Client::credential_client().map_err(|_| EnrollmentError::ClientUnavailable)?;
    let body = serde_json::json!({"exchange_code": exchange_code}).to_string();
    let response = ncp_net::post_json(&client, &enroll_url, &[], body, 16 * 1024)
        .await
        .map_err(|_| EnrollmentError::RequestFailed)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| EnrollmentError::InvalidClock)?
        .as_secs();
    parse_enrollment(&response, account, now)
}

/// Encodes the agreed CurrentUser-DPAPI plaintext after verifying the account
/// and expiry encoded in the service response. Authenticity is verified by the
/// relay; this parser does not claim to verify the ticket's signature.
#[allow(dead_code)]
pub(crate) fn encode(
    ticket: &[u8],
    relay_key: &[u8],
    expected_account: &[u8; 16],
    now: u64,
) -> Result<[u8; BLOB_LENGTH], CredentialError> {
    if ticket.len() != TICKET_LENGTH || ticket[0] != TICKET_VERSION {
        return Err(CredentialError::InvalidTicket);
    }
    if &ticket[1..17] != expected_account {
        return Err(CredentialError::AccountMismatch);
    }
    let expires_at = u64::from_be_bytes(
        ticket[17..25]
            .try_into()
            .map_err(|_| CredentialError::InvalidTicket)?,
    );
    if expires_at <= now {
        return Err(CredentialError::Expired);
    }
    if relay_key.len() != KEY_LENGTH {
        return Err(CredentialError::InvalidTransportKey);
    }
    let mut result = [0; BLOB_LENGTH];
    result[..MAGIC.len()].copy_from_slice(MAGIC);
    result[MAGIC.len()] = FORMAT_VERSION;
    let start = MAGIC.len() + 1;
    result[start..start + TICKET_LENGTH].copy_from_slice(ticket);
    result[start + TICKET_LENGTH..].copy_from_slice(relay_key);
    Ok(result)
}

/// Produce a raw CurrentUser DPAPI blob, with no optional entropy, for the DLL.
#[cfg(windows)]
#[allow(dead_code, unsafe_code)]
fn protect(plaintext: &[u8; BLOB_LENGTH]) -> Result<Vec<u8>, std::io::Error> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: BLOB_LENGTH as u32,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: input and output refer to live, appropriately sized buffers; all
    // optional arguments are null, leaving DPAPI scoped to the current user.
    let result = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if output.pbData.is_null() || output.cbData == 0 {
        if !output.pbData.is_null() {
            // SAFETY: output was allocated by DPAPI.
            unsafe { LocalFree(output.pbData.cast()) };
        }
        return Err(std::io::Error::other("DPAPI returned an empty blob"));
    }
    // SAFETY: DPAPI returned output.cbData bytes at output.pbData.
    let protected =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    // SAFETY: output was allocated by DPAPI and was copied above.
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(protected)
}

// A lease has no Drop cleanup: the launcher can exit while the game is still
// using, or may later reload, the DLL. An unconfirmed exit must retain the file.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) struct SessionFile(std::path::PathBuf);

#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct SessionFileError {
    pub(crate) stage: &'static str,
    pub(crate) source: std::io::Error,
}

#[cfg(windows)]
impl SessionFileError {
    fn at(stage: &'static str, source: std::io::Error) -> Self {
        Self { stage, source }
    }
}

#[cfg(windows)]
#[allow(dead_code)]
impl SessionFile {
    pub(crate) fn create(
        directory: &std::path::Path,
        plaintext: &[u8; BLOB_LENGTH],
    ) -> Result<Self, SessionFileError> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = std::fs::canonicalize(directory)
            .map_err(|error| SessionFileError::at("session directory lookup", error))?;
        let encrypted =
            protect(plaintext).map_err(|error| SessionFileError::at("DPAPI protection", error))?;
        for _ in 0..128 {
            let path = directory.join(format!(
                "voice-{}-{}.bin",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(SessionFileError::at("session file creation", error)),
            };
            if let Err(error) = file.write_all(&encrypted).and_then(|()| file.sync_all()) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(SessionFileError::at("session file write", error));
            }
            return Ok(Self(path));
        }
        Err(SessionFileError::at(
            "session filename allocation",
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "cannot allocate session file",
            ),
        ))
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn wait_and_cleanup(self, mut child: std::process::Child) -> std::io::Result<()> {
        child.wait()?;
        std::fs::remove_file(self.0)
    }
}

#[cfg(windows)]
pub(crate) fn session_directory() -> Option<std::path::PathBuf> {
    Some(
        dirs::data_local_dir()?
            .join("netcodeplus-launcher")
            .join("voice-sessions"),
    )
}

#[cfg(windows)]
fn valid_session_filename(name: &str) -> bool {
    let Some(stem) = name
        .strip_prefix("voice-")
        .and_then(|s| s.strip_suffix(".bin"))
    else {
        return false;
    };
    let Some((pid, sequence)) = stem.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && !sequence.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && sequence.bytes().all(|b| b.is_ascii_digit())
}

/// The worker waits on a Windows process object, not just a PID observation.
/// If the PID was reused before OpenProcess, waiting for the replacement is
/// conservative: the original process has already exited.
#[cfg(windows)]
#[allow(unsafe_code)]
fn wait_for_process(pid: u32) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    };
    if pid == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid process id",
        ));
    }
    // SAFETY: OpenProcess returns an owned kernel handle or null.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(()); // The process already exited.
        }
        return Err(error); // Access denied or uncertain state: retain the file.
    }
    // SAFETY: the handle is valid for this wait and then closed exactly once.
    let result = unsafe { WaitForSingleObject(handle, INFINITE) };
    let error = if result == WAIT_OBJECT_0 {
        None
    } else {
        Some(std::io::Error::last_os_error())
    };
    // SAFETY: handle was returned by OpenProcess and is still owned here.
    unsafe { CloseHandle(handle) };
    error.map_or(Ok(()), Err)
}

#[cfg(windows)]
fn cleanup_after_process(directory: &std::path::Path, name: &str, pid: u32) -> std::io::Result<()> {
    if !valid_session_filename(name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid session filename",
        ));
    }
    let path = directory.join(name);
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.file_type().is_file() || meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid session file",
        ));
    }
    wait_for_process(pid)?;
    std::fs::remove_file(path)
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn start_cleanup_worker(file: &SessionFile, pid: u32) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let directory =
        session_directory().ok_or_else(|| std::io::Error::other("no local data directory"))?;
    let directory = std::fs::canonicalize(directory)?;
    if file.path().parent() != Some(directory.as_path()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "session file outside managed directory",
        ));
    }
    let name = file
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| valid_session_filename(s))
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid session filename")
        })?;
    let mut command = Command::new(std::env::current_exe()?);
    command.env_clear();
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }
    command
        .arg("--voice-cleanup-worker")
        .arg(name)
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Entry point for the voice-only cleanup helper. It never opens the keyring or
/// accepts credentials. A failure leaves the DPAPI file in place.
#[cfg(windows)]
pub fn run_cleanup_worker(args: &[String]) -> i32 {
    let (Some(name), Some(pid)) = (args.get(2), args.get(3).and_then(|s| s.parse::<u32>().ok()))
    else {
        return 2;
    };
    let Some(dir) = session_directory() else {
        return 2;
    };
    if cleanup_after_process(&dir, name, pid).is_ok() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(account: [u8; 16], expires: u64) -> [u8; TICKET_LENGTH] {
        let mut ticket = [0x55; TICKET_LENGTH];
        ticket[0] = TICKET_VERSION;
        ticket[1..17].copy_from_slice(&account);
        ticket[17..25].copy_from_slice(&expires.to_be_bytes());
        ticket
    }

    #[test]
    fn service_endpoint_requires_an_https_url_without_credentials_or_query() {
        assert_eq!(
            service_endpoint("https://voice.example.test/api/", "configuration").unwrap(),
            "https://voice.example.test/api/configuration"
        );
        for url in [
            "http://voice.example.test",
            "https://user:password@voice.example.test",
            "https://voice.example.test?redirect=http://other.test",
            "not a url",
        ] {
            assert!(
                service_endpoint(url, "configuration").is_err(),
                "accepted {url}"
            );
        }
    }

    #[test]
    fn writes_exact_agreed_wire_format() {
        let ticket = ticket([0x42; 16], 120);
        let key = [0x19; KEY_LENGTH];
        let blob = encode(&ticket, &key, &[0x42; 16], 100).unwrap();
        assert_eq!(blob.len(), 98);
        assert_eq!(&blob[..8], b"NCPVOICE");
        assert_eq!(blob[8], 1);
        assert_eq!(&blob[9..66], &ticket);
        assert_eq!(&blob[66..], &key);
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn enrollment_finishes_before_game_code_and_failure_is_nonfatal() {
        use std::sync::{Arc, Mutex};
        for should_fail in [false, true] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let mint_calls = Arc::clone(&calls);
            let enroll_calls = Arc::clone(&calls);
            let result = tauri::async_runtime::block_on(prepare_codes(
                "synthetic-access",
                move |token| {
                    let calls = Arc::clone(&mint_calls);
                    async move {
                        assert_eq!(token, "synthetic-access");
                        let mut calls = calls.lock().unwrap();
                        calls.push("mint");
                        Ok(format!("code-{}", calls.len()))
                    }
                },
                move |code| async move {
                    assert_eq!(code, "code-1");
                    enroll_calls.lock().unwrap().push("enroll");
                    if should_fail {
                        Err(EnrollmentError::RequestFailed)
                    } else {
                        Ok("voice")
                    }
                },
            ))
            .unwrap();
            assert_eq!(
                result,
                (
                    "code-3".into(),
                    if should_fail {
                        Err(EnrollmentError::RequestFailed)
                    } else {
                        Ok("voice")
                    }
                )
            );
            assert_eq!(*calls.lock().unwrap(), ["mint", "enroll", "mint"]);
        }
    }

    #[test]
    fn stalled_ticket_service_does_not_prevent_game_code() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let mint_calls = Arc::clone(&calls);
        let result = tauri::async_runtime::block_on(prepare_codes_with_timeout(
            "synthetic-access",
            move |_| {
                let attempt = mint_calls.fetch_add(1, Ordering::SeqCst);
                async move { Ok(format!("code-{attempt}")) }
            },
            |_| async {
                std::future::pending::<()>().await;
                Ok::<(), EnrollmentError>(())
            },
            std::time::Duration::from_millis(20),
        ));
        assert_eq!(
            result,
            Ok(("code-1".to_string(), Err(EnrollmentError::TimedOut)))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(EnrollmentError::TimedOut.warning().contains("timed out"));
    }

    #[test]
    fn production_enrollment_timeout_is_five_seconds() {
        let start = std::time::Instant::now();
        let result = tauri::async_runtime::block_on(prepare_codes(
            "synthetic-access",
            |_| async { Ok("game-code".to_string()) },
            |_| async {
                std::future::pending::<()>().await;
                Ok::<(), EnrollmentError>(())
            },
        ));
        assert_eq!(
            result,
            Ok(("game-code".to_string(), Err(EnrollmentError::TimedOut)))
        );
        assert!(start.elapsed() >= std::time::Duration::from_secs(5));
        assert!(start.elapsed() < std::time::Duration::from_secs(15));
    }

    #[test]
    fn enrollment_warning_preserves_safe_reason_without_response_contents() {
        let response = r#"{"ticket":"synthetic-ticket-secret","relay_key":"synthetic-key-secret"}"#;
        let mut count = 0;
        let (game, voice) = tauri::async_runtime::block_on(prepare_codes(
            "synthetic-access-secret",
            |_| {
                count += 1;
                async move { Ok(format!("code-{count}")) }
            },
            |_| async { parse_enrollment(response, &[0; 16], 0) },
        ))
        .unwrap();
        assert_eq!(game, "code-2");
        let warning = voice.unwrap_err().warning();
        assert!(warning.contains("invalid enrollment ticket"));
        assert!(warning.contains("launch without voice"));
        for secret in [
            "synthetic-ticket-secret",
            "synthetic-key-secret",
            "synthetic-access-secret",
            "code-1",
        ] {
            assert!(!warning.contains(secret));
        }
    }

    #[test]
    fn failed_enrollment_code_mint_sanitizes_underlying_error() {
        let mut count = 0;
        let (game, voice) = tauri::async_runtime::block_on(prepare_codes(
            "access-secret",
            |_| {
                count += 1;
                let attempt = count;
                async move {
                    if attempt == 1 {
                        Err("response with secret-token".into())
                    } else {
                        Ok("game-code".into())
                    }
                }
            },
            |_| async {
                panic!("no enrollment without a code");
                #[allow(unreachable_code)]
                Ok::<(), EnrollmentError>(())
            },
        ))
        .unwrap();
        assert_eq!(game, "game-code");
        let warning = voice.unwrap_err().warning();
        assert!(warning.contains("could not obtain an enrollment code"));
        assert!(!warning.contains("secret"));
    }

    #[test]
    fn one_refresh_precedes_both_codes_and_enrollment() {
        use std::sync::{Arc, Mutex};
        let calls = Arc::new(Mutex::new(Vec::new()));
        let refresh_calls = Arc::clone(&calls);
        let mint_calls = Arc::clone(&calls);
        let enroll_calls = Arc::clone(&calls);
        let result = tauri::async_runtime::block_on(prepare_with_refresh(
            move || async move {
                refresh_calls.lock().unwrap().push("refresh");
                Ok("access".to_string())
            },
            move |token| {
                let calls = Arc::clone(&mint_calls);
                async move {
                    assert_eq!(token, "access");
                    let mut calls = calls.lock().unwrap();
                    calls.push("mint");
                    Ok(format!("code-{}", calls.len()))
                }
            },
            move |code| async move {
                assert_eq!(code, "code-2");
                enroll_calls.lock().unwrap().push("redeem");
                Ok::<_, EnrollmentError>("credential")
            },
        ))
        .unwrap();
        assert_eq!(result, ("code-4".to_string(), Ok("credential")));
        assert_eq!(
            *calls.lock().unwrap(),
            ["refresh", "mint", "redeem", "mint"]
        );
    }

    #[test]
    fn failed_refresh_never_mints_or_enrolls() {
        let result = tauri::async_runtime::block_on(prepare_with_refresh(
            || async { Err::<String, _>("refresh failed".to_string()) },
            |_| async {
                panic!("must not mint after refresh failure");
                #[allow(unreachable_code)]
                Ok::<String, String>(String::new())
            },
            |_| async {
                panic!("must not enroll after refresh failure");
                #[allow(unreachable_code)]
                Ok::<(), EnrollmentError>(())
            },
        ));
        assert_eq!(result, Err("refresh failed".to_string()));
    }

    #[test]
    fn failed_enrollment_mint_still_attempts_game_mint() {
        let mut count = 0;
        let result = tauri::async_runtime::block_on(prepare_codes(
            "synthetic-access",
            |_| {
                count += 1;
                let current = count;
                async move {
                    if current == 1 {
                        Err("enrollment mint failed".into())
                    } else {
                        Ok("game".into())
                    }
                }
            },
            |_| async {
                panic!("must not enroll without a code");
                #[allow(unreachable_code)]
                Ok::<(), EnrollmentError>(())
            },
        ))
        .unwrap();
        assert_eq!(result, ("game".into(), Err(EnrollmentError::CodeMint)));
        assert_eq!(count, 2);
    }

    #[test]
    fn enrollment_response_requires_matching_account_and_unexpired_ticket() {
        let t = ticket([0x42; 16], 120);
        let key = [0x19; KEY_LENGTH];
        let response = serde_json::json!({"ticket": hex(&t), "relay_key": hex(&key)}).to_string();
        let result = parse_enrollment(&response, &[0x42; 16], 100).unwrap();
        assert_eq!(&result[9..66], &t);
        assert_eq!(&result[66..], &key);
        assert!(parse_enrollment(&response, &[0x43; 16], 100).is_err());
        assert!(parse_enrollment(&response, &[0x42; 16], 120).is_err());
    }

    #[test]
    fn enrollment_response_rejects_missing_malformed_or_wrong_sized_fields() {
        let t = hex(&ticket([0x42; 16], 120));
        let key = hex(&[0x19; KEY_LENGTH]);
        for response in [
            String::from("not json"),
            serde_json::json!({"ticket": t}).to_string(),
            serde_json::json!({"ticket": t, "relay_key": "19"}).to_string(),
            serde_json::json!({"ticket": "zz", "relay_key": key}).to_string(),
            serde_json::json!({"ticket": "é", "relay_key": key}).to_string(),
        ] {
            assert!(parse_enrollment(&response, &[0x42; 16], 100).is_err());
        }
        assert_eq!(decode_hex::<1>("aF"), Some([0xaf]));
        assert_eq!(decode_hex::<1>("g0"), None);
    }

    #[cfg(windows)]
    #[test]
    fn cleanup_worker_fixture() {
        let Some(dir) = std::env::var_os("NCP_TEST_WORKER_DIR") else {
            return;
        };
        let name = std::env::var("NCP_TEST_WORKER_NAME").unwrap();
        let pid = std::env::var("NCP_TEST_WORKER_PID")
            .unwrap()
            .parse()
            .unwrap();
        cleanup_after_process(std::path::Path::new(&dir), &name, pid).unwrap();
    }

    #[cfg(windows)]
    #[test]
    #[allow(clippy::zombie_processes)]
    fn launcher_exit_fixture() {
        if std::env::var_os("NCP_TEST_LAUNCHER_EXIT").is_none() {
            return;
        }
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "voice_session::tests::cleanup_worker_fixture"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn game_process_fixture() {
        let Some(path) = std::env::var_os("NCP_TEST_GAME_MARKER") else {
            return;
        };
        let marker = std::path::Path::new(&path);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(marker.exists(), "timed out waiting for test release");
    }

    #[cfg(windows)]
    #[test]
    fn separate_worker_waits_for_game_and_deletes_only_its_session_file() {
        use std::process::{Command, Stdio};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("target")
            .join("voice-worker-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = encode(
            &ticket([0x42; 16], 120),
            &[0x19; KEY_LENGTH],
            &[0x42; 16],
            100,
        )
        .unwrap();
        let lease = SessionFile::create(&dir, &plain).unwrap();
        let path = lease.path().to_owned();
        let name = path.file_name().unwrap().to_str().unwrap();
        let marker = dir.join(format!("release-{}", std::process::id()));
        assert!(!marker.exists());
        let exe = std::env::current_exe().unwrap();
        let mut game = Command::new(&exe)
            .args(["--exact", "voice_session::tests::game_process_fixture"])
            .env("NCP_TEST_GAME_MARKER", &marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut launcher = Command::new(exe)
            .args(["--exact", "voice_session::tests::launcher_exit_fixture"])
            .env("NCP_TEST_LAUNCHER_EXIT", "1")
            .env("NCP_TEST_WORKER_DIR", &dir)
            .env("NCP_TEST_WORKER_NAME", name)
            .env("NCP_TEST_WORKER_PID", game.id().to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let launcher_ok = launcher.wait().unwrap().success();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let retained = path.exists();
        std::fs::write(&marker, b"exit").unwrap();
        let game_ok = game.wait().unwrap().success();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::remove_file(marker).unwrap();
        assert!(
            retained,
            "worker must retain credentials while the game runs"
        );
        assert!(launcher_ok && game_ok);
        assert!(
            !path.exists(),
            "worker must remove credentials after game exit even after launcher exit"
        );
    }

    #[cfg(windows)]
    #[test]
    fn cleanup_rejects_traversal_and_uncertain_process_state() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("target")
            .join("voice-worker-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = encode(
            &ticket([0x42; 16], 120),
            &[0x19; KEY_LENGTH],
            &[0x42; 16],
            100,
        )
        .unwrap();
        let lease = SessionFile::create(&dir, &plain).unwrap();
        let path = lease.path().to_owned();
        assert!(cleanup_after_process(&dir, r"..\voice-1-2.bin", std::process::id()).is_err());
        assert!(
            cleanup_after_process(&dir, path.file_name().unwrap().to_str().unwrap(), 0).is_err()
        );
        assert!(path.exists());
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn session_files_are_unique_and_retained_until_confirmed_child_exit() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("target")
            .join("voice-session-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let plaintext = encode(
            &ticket([0x42; 16], 120),
            &[0x19; KEY_LENGTH],
            &[0x42; 16],
            100,
        )
        .unwrap();
        let first = SessionFile::create(&dir, &plaintext).unwrap();
        let second = SessionFile::create(&dir, &plaintext).unwrap();
        assert!(first.path().is_absolute());
        assert_ne!(first.path(), second.path());
        assert_ne!(std::fs::read(first.path()).unwrap(), plaintext);
        let first_path = first.path().to_owned();
        let second_path = second.path().to_owned();
        drop(second);
        assert!(
            second_path.exists(),
            "unconfirmed exit must retain the file"
        );
        let child = std::process::Command::new(std::env::var_os("ComSpec").unwrap())
            .args(["/C", "exit", "0"])
            .spawn()
            .unwrap();
        assert!(first_path.exists());
        first.wait_and_cleanup(child).unwrap();
        assert!(!first_path.exists());
        std::fs::remove_file(second_path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn missing_session_directory_preserves_failure_stage() {
        let missing = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("missing-voice-session-{}", std::process::id()));
        assert!(!missing.exists());
        let result = SessionFile::create(&missing, &[0; BLOB_LENGTH]);
        let failure = match result {
            Err(error) => error,
            Ok(_) => panic!("missing directory must fail"),
        };
        assert_eq!(failure.stage, "session directory lookup");
        assert_eq!(failure.source.kind(), std::io::ErrorKind::NotFound);
    }

    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn dpapi_blob_round_trips_as_current_user_without_entropy() {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{
            CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        };
        let plain = encode(
            &ticket([0x42; 16], 120),
            &[0x19; KEY_LENGTH],
            &[0x42; 16],
            100,
        )
        .unwrap();
        let encrypted = protect(&plain).unwrap();
        assert_ne!(encrypted, plain);
        let input = CRYPT_INTEGER_BLOB {
            cbData: encrypted.len() as u32,
            pbData: encrypted.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: input and output are valid DPAPI buffers, without optional entropy.
        let success = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        assert_ne!(success, 0, "{}", std::io::Error::last_os_error());
        assert!(!output.pbData.is_null());
        // SAFETY: DPAPI returned output.cbData bytes and owns the allocation.
        let actual =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        // SAFETY: DPAPI allocated output.pbData.
        unsafe { LocalFree(output.pbData.cast()) };
        assert_eq!(actual, plain);
    }

    #[test]
    fn rejects_wrong_account_expired_ticket_and_invalid_inputs() {
        let good = ticket([0x42; 16], 120);
        let key = [0x19; KEY_LENGTH];
        assert_eq!(
            encode(&good, &key, &[0x24; 16], 100),
            Err(CredentialError::AccountMismatch)
        );
        assert_eq!(
            encode(&good, &key, &[0x42; 16], 120),
            Err(CredentialError::Expired)
        );
        assert_eq!(
            encode(&good[..56], &key, &[0x42; 16], 100),
            Err(CredentialError::InvalidTicket)
        );
        assert_eq!(
            encode(&good, &key[..31], &[0x42; 16], 100),
            Err(CredentialError::InvalidTransportKey)
        );
        let mut wrong_version = good;
        wrong_version[0] = 2;
        assert_eq!(
            encode(&wrong_version, &key, &[0x42; 16], 100),
            Err(CredentialError::InvalidTicket)
        );
    }

    #[test]
    fn session_mode_fails_closed_until_the_maintainer_build_is_approved() {
        assert!(!supports_session_mode(&Sha256Digest::from_bytes([0; 32])));
        for digest in [
            "8E2154CBC3F08EFDB027423DB4978C2BA4D8830B155E326C53210E2B1F7E0128",
            "7560EB298D16C97DDC0BBD5EA5AC9A6893BA1DBF2BFE9EAD5B82052C7C4ADB03",
        ] {
            assert!(!supports_session_mode(
                &Sha256Digest::from_hex(digest).unwrap()
            ));
        }
    }

    #[test]
    fn deployment_configuration_must_match_all_security_requirements() {
        let approved = serde_json::json!({
            "oauth_client_id": EXPECTED_OAUTH_CLIENT_ID,
            "relay_key_provisioned": true,
            "ticket_ttl_seconds": MIN_TICKET_TTL_SECONDS,
        })
        .to_string();
        assert!(service_configuration_approved(&approved));

        for rejected in [
            serde_json::json!({
                "oauth_client_id": "00000000000000000000000000000000",
                "relay_key_provisioned": true,
                "ticket_ttl_seconds": MIN_TICKET_TTL_SECONDS,
            }),
            serde_json::json!({
                "oauth_client_id": EXPECTED_OAUTH_CLIENT_ID,
                "relay_key_provisioned": false,
                "ticket_ttl_seconds": MIN_TICKET_TTL_SECONDS,
            }),
            serde_json::json!({
                "oauth_client_id": EXPECTED_OAUTH_CLIENT_ID,
                "relay_key_provisioned": true,
                "ticket_ttl_seconds": MIN_TICKET_TTL_SECONDS - 1,
            }),
            serde_json::json!({
                "oauth_client_id": EXPECTED_OAUTH_CLIENT_ID,
                "relay_key_provisioned": true,
                "ticket_ttl_seconds": MIN_TICKET_TTL_SECONDS,
                "unexpected": true,
            }),
        ] {
            assert!(!service_configuration_approved(&rejected.to_string()));
        }
        assert!(!service_configuration_approved("not json"));
    }
}
