//! Private JSON-lines controller for the embedded Windows Forms friends window.
pub mod direct_join;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const MAX_LINE: usize = 1_048_576;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum Request {
    #[serde(rename = "list")]
    List { id: i32 },
    #[serde(rename = "join")]
    Join { id: i32, friend_id: String },
}
impl Request {
    fn id(&self) -> i32 {
        match self {
            Self::List { id } | Self::Join { id, .. } => *id,
        }
    }
}
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn parse_request(line: &[u8], expected: i32) -> Result<Request, ()> {
    if line.len() > MAX_LINE || !line.ends_with(b"\n") {
        return Err(());
    }
    let request: Request = serde_json::from_slice(line).map_err(|_| ())?;
    if request.id() != expected || expected <= 0 {
        return Err(());
    }
    if let Request::Join { friend_id, .. } = &request {
        if !valid_id(friend_id) {
            return Err(());
        }
    }
    Ok(request)
}

#[derive(Deserialize)]
struct SourceList {
    friends: Vec<SourceFriend>,
    presence_error: Option<String>,
}
#[derive(Deserialize)]
struct SourceFriend {
    account_id: String,
    display_name: String,
    status: String,
    direction: String,
    presence: SourcePresence,
}
#[derive(Deserialize)]
struct SourcePresence {
    status: String,
    game: Option<SourceGame>,
}
#[derive(Deserialize)]
struct SourceGame {
    allow_join_in_progress: bool,
    open_public_players: u32,
    open_private_players: u32,
}
#[derive(Serialize)]
struct Row {
    id: String,
    name: String,
    relationship: &'static str,
    presence: &'static str,
    joinable: bool,
}
#[derive(Serialize)]
struct ListResult {
    friends: Vec<Row>,
    warning: Option<&'static str>,
}
fn convert_list(value: serde_json::Value) -> Result<ListResult, ()> {
    let source: SourceList = serde_json::from_value(value).map_err(|_| ())?;
    if source.friends.len() > 1000 {
        return Err(());
    }
    let mut ids = HashSet::new();
    let mut rows = Vec::with_capacity(source.friends.len());
    for friend in source.friends {
        if !valid_id(&friend.account_id)
            || !ids.insert(friend.account_id.clone())
            || friend.display_name.trim().is_empty()
            || friend.display_name.encode_utf16().count() > 128
            || friend.display_name.chars().any(char::is_control)
        {
            return Err(());
        }
        let relationship = match (friend.status.as_str(), friend.direction.as_str()) {
            ("ACCEPTED", "INBOUND" | "OUTBOUND") => "Friend",
            ("PENDING", "INBOUND") => "Incoming request",
            ("PENDING", "OUTBOUND") => "Outgoing request",
            _ => return Err(()),
        };
        let (presence, joinable) = match (relationship, friend.presence.status.as_str()) {
            ("Friend", "in_match") => {
                let game = friend.presence.game.ok_or(())?;
                (
                    "Online (In Match)",
                    game.allow_join_in_progress
                        && (game.open_public_players > 0 || game.open_private_players > 0),
                )
            }
            ("Friend", "unknown" | "unavailable") => ("Unknown", false),
            ("Incoming request" | "Outgoing request", "not_applicable") => ("N/A", false),
            _ => return Err(()),
        };
        rows.push(Row {
            id: friend.account_id,
            name: friend.display_name,
            relationship,
            presence,
            joinable,
        });
    }
    Ok(ListResult {
        friends: rows,
        warning: source
            .presence_error
            .map(|_| "Presence lookup unavailable; some friends may be in a match."),
    })
}
fn response(id: i32, result: Result<serde_json::Value, &str>) -> Vec<u8> {
    let value = match result {
        Ok(result) => serde_json::json!({"id": id, "ok": true, "result": result}),
        Err(error) => serde_json::json!({"id": id, "ok": false, "error": error}),
    };
    let mut bytes = serde_json::to_vec(&value).expect("JSON value");
    bytes.push(b'\n');
    if bytes.len() > MAX_LINE {
        return response(id, Err("Friends list is too large."));
    }
    bytes
}

fn join_command(value: &serde_json::Value, friend_id: &str) -> Option<String> {
    if !valid_id(friend_id) || value.get("friend_id")?.as_str()? != friend_id {
        return None;
    }
    let address: std::net::Ipv4Addr = value.get("address")?.as_str()?.parse().ok()?;
    if address.is_unspecified() || address.is_multicast() || address.is_broadcast() {
        return None;
    }
    let port = u16::try_from(value.get("port")?.as_u64()?)
        .ok()
        .filter(|p| *p != 0)?;
    Some(format!("open {address}:{port}?Friend={friend_id}"))
}

// Dropping the receiver only detaches the bridge; rotating-token operations
// must finish and persist their refreshed session under the existing auth lock.
fn detached_operation<F, T>(operation: F) -> tokio::sync::oneshot::Receiver<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    tauri::async_runtime::spawn(async move {
        let result = operation.await;
        let _ = tx.send(result);
    });
    rx
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::process::CommandExt;
    use std::{
        io::{BufReader, Read, Write},
        process::{Child, Command, Stdio},
        sync::atomic::{AtomicBool, AtomicU64, Ordering},
        sync::{mpsc, Arc, Mutex, OnceLock},
        time::Duration,
    };
    const SCRIPT: &str = include_str!("../../tools/Convergence-FriendsWindow.ps1");
    const BOOTSTRAP: &str = "$i=[Console]::OpenStandardInput();$n=0;while(($c=$i.ReadByte()) -ne 10){if($c -lt 48 -or $c -gt 57 -or $n -gt 104857){exit 2};$n=$n*10+$c-48};if($n -lt 1 -or $n -gt 1048576){exit 2};$b=New-Object byte[] $n;for($j=0;$j -lt $n;$j++){ $v=$i.ReadByte();if($v -lt 0){exit 2};$b[$j]=$v };$s=[Text.UTF8Encoding]::new($false,$true).GetString($b);& ([scriptblock]::Create($s))";
    struct Session {
        id: u64,
        child: Arc<Mutex<Child>>,
    }
    static SESSION: OnceLock<Mutex<Option<Session>>> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(1);
    fn session() -> &'static Mutex<Option<Session>> {
        SESSION.get_or_init(|| Mutex::new(None))
    }
    fn kill(child: &Arc<Mutex<Child>>) {
        if let Ok(mut child) = child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn remove(id: u64, terminate: bool) {
        let child = session().lock().ok().and_then(|mut slot| {
            if slot.as_ref().is_some_and(|s| s.id == id) {
                slot.take()
            } else {
                None
            }
        });
        if let Some(s) = child {
            if terminate {
                kill(&s.child);
            }
        }
    }
    pub fn shutdown() {
        let child = session().lock().ok().and_then(|mut s| s.take());
        if let Some(s) = child {
            kill(&s.child);
        }
    }
    fn powershell() -> Result<std::path::PathBuf, String> {
        use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
        let mut buf = vec![0u16; 32768];
        #[allow(unsafe_code)]
        let len = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 || len >= buf.len() {
            return Err("Could not locate Windows PowerShell.".into());
        }
        buf.truncate(len);
        let dir = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf));
        #[cfg(target_pointer_width = "32")]
        let system = if dir.join("Sysnative").is_dir() {
            "Sysnative"
        } else {
            "System32"
        };
        #[cfg(target_pointer_width = "64")]
        let system = "System32";
        Ok(dir
            .join(system)
            .join(r"WindowsPowerShell\v1.0\powershell.exe"))
    }
    async fn execute(app: tauri::AppHandle, request: Request) -> Vec<u8> {
        let id = request.id();
        let result = match request {
            Request::List { .. } => {
                match tokio::time::timeout(
                    Duration::from_secs(16),
                    detached_operation(crate::auth::ut4_friends_list(app)),
                )
                .await
                {
                    Ok(Ok(Ok(list))) => serde_json::to_value(list)
                        .ok()
                        .and_then(|v| convert_list(v).ok())
                        .and_then(|v| serde_json::to_value(v).ok())
                        .ok_or("Could not display friends list."),
                    _ => Err(
                        "Could not load friends. Check sign-in and friends settings and try again.",
                    ),
                }
            }
            Request::Join { friend_id, .. } => {
                let joined = direct_join::ut4_join_friend_direct(app, friend_id).await;
                return match joined {
                    Ok(result) => {
                        response(id, Ok(serde_json::to_value(result).unwrap_or_default()))
                    }
                    Err(error) => response(id, Err(&error)),
                };
            }
        };
        response(id, result)
    }
    enum Event {
        Line(Vec<u8>),
        Closed,
        StartupError,
    }
    fn read_stdout(mut stdout: impl Read, tx: mpsc::SyncSender<Event>, pending: Arc<AtomicBool>) {
        let mut stdout = BufReader::new(&mut stdout);
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        loop {
            match stdout.read(&mut b) {
                Ok(1) => {
                    line.push(b[0]);
                    if line.len() > MAX_LINE {
                        let _ = tx.try_send(Event::Closed);
                        return;
                    }
                    if b[0] == b'\n' {
                        if pending.swap(true, Ordering::SeqCst) {
                            let _ = tx.try_send(Event::Closed);
                            return;
                        }
                        if tx.try_send(Event::Line(std::mem::take(&mut line))).is_err() {
                            return;
                        }
                    }
                }
                _ => {
                    let _ = tx.try_send(Event::Closed);
                    return;
                }
            }
        }
    }
    fn worker(
        app: tauri::AppHandle,
        id: u64,
        child: Arc<Mutex<Child>>,
        mut stdin: std::process::ChildStdin,
        stdout: std::process::ChildStdout,
        mut stderr: std::process::ChildStderr,
        startup: mpsc::SyncSender<Result<(), String>>,
    ) {
        let (tx, rx) = mpsc::sync_channel(2);
        let pending = Arc::new(AtomicBool::new(false));
        let tx2 = tx.clone();
        let reader_pending = pending.clone();
        std::thread::spawn(move || read_stdout(stdout, tx2, reader_pending));
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            let mut first = true;
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if first {
                    let _ = tx.try_send(Event::StartupError);
                    first = false;
                }
            }
        });
        if writeln!(stdin, "{}", SCRIPT.len())
            .and_then(|_| stdin.write_all(SCRIPT.as_bytes()))
            .and_then(|_| stdin.flush())
            .is_err()
        {
            let _ = startup.send(Err("Could not start friends window.".into()));
            remove(id, true);
            return;
        }
        let mut expected = 1i32;
        let mut started = false;
        while let Ok(event) = rx.recv() {
            let line = match event {
                Event::Line(line) => line,
                Event::Closed => break,
                Event::StartupError if !started => break,
                Event::StartupError => continue,
            };
            let Ok(request) = parse_request(&line, expected) else {
                break;
            };
            if !started {
                if !matches!(request, Request::List { .. }) {
                    break;
                }
                started = true;
                let _ = startup.try_send(Ok(()));
            }
            let Some(next) = expected.checked_add(1) else {
                break;
            };
            expected = next;
            let response = tauri::async_runtime::block_on(async {
                let work = execute(app.clone(), request);
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        result = &mut work => break Some(result),
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {
                            let active = session().lock().map(|slot| slot.as_ref().is_some_and(|s| s.id == id)).unwrap_or(false);
                            if !active { break None; }
                            match rx.try_recv() {
                                Ok(Event::StartupError) | Err(mpsc::TryRecvError::Empty) => {},
                                _ => break None,
                            }
                        }
                    }
                }
            });
            let Some(response) = response else {
                break;
            };
            pending.store(false, Ordering::SeqCst);
            let (write_tx, write_rx) = mpsc::sync_channel(1);
            std::thread::spawn(move || {
                let result = stdin.write_all(&response).and_then(|_| stdin.flush());
                let _ = write_tx.send((stdin, result));
            });
            match write_rx.recv_timeout(Duration::from_secs(3)) {
                Ok((returned, Ok(()))) => stdin = returned,
                _ => {
                    remove(id, true);
                    return;
                }
            }
        }
        if !started {
            let _ = startup.try_send(Err("Friends window failed to start or disconnected.".into()));
            remove(id, true);
            return;
        }
        drop(stdin);
        loop {
            let done = child
                .lock()
                .map(|mut c| c.try_wait().map(|s| s.is_some()).unwrap_or(true))
                .unwrap_or(true);
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        remove(id, false);
    }
    pub fn open(app: tauri::AppHandle) -> Result<(), String> {
        crate::auth::read_friends_opt_in(&app)
            .map_err(|_| "Enable Convergence voice and friends first.".to_string())?;
        let mut slot = session()
            .lock()
            .map_err(|_| "Friends controller unavailable.")?;
        if slot.is_some() {
            return Err("Friends window is already open.".into());
        }
        let mut child = Command::new(powershell()?)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                BOOTSTRAP,
            ])
            .creation_flags(0x08000000)
            .env(
                "CONVERGENCE_FRIENDS_CONTROLLER_PID",
                std::process::id().to_string(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "Could not start Windows PowerShell for friends window.")?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Friends pipe unavailable.".into());
        };
        let child = Arc::new(Mutex::new(child));
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        *slot = Some(Session {
            id,
            child: child.clone(),
        });
        drop(slot);
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || worker(app, id, child, stdin, stdout, stderr, tx));
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                remove(id, true);
                Err(e)
            }
            Err(_) => {
                remove(id, true);
                Err("Friends window startup timed out or disconnected.".into())
            }
        }
    }
}
#[tauri::command]
pub async fn open_convergence_friends_window(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(move || windows::open(app))
            .await
            .map_err(|_| "Friends controller unavailable.".to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err("Friends window is available only on Windows.".into())
    }
}
#[tauri::command]
pub fn close_convergence_friends_window(_app: tauri::AppHandle) {
    shutdown();
}
pub fn shutdown() {
    #[cfg(windows)]
    windows::shutdown();
}
