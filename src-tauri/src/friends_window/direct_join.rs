//! Foreground-only handoff to the selected Windows game instance.
#[cfg(windows)]
#[allow(unsafe_code)]
mod platform {
    use std::{
        path::{Path, PathBuf},
        sync::{Arc, OnceLock},
        time::Duration,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, HWND, STILL_ACTIVE, WAIT_TIMEOUT},
        System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
            WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        },
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, GetKeyState, GetKeyboardLayout, SendInput, VkKeyScanExW, INPUT,
                INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
            },
            WindowsAndMessaging::{
                EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
                IsWindowVisible, SetForegroundWindow,
            },
        },
    };
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    const CHANGED: &str = "The selected UT4 game changed, stopped, or is ambiguous.";
    struct Target {
        path: PathBuf,
        pid: u32,
        start: u64,
        window: isize,
        handle: isize,
    }
    impl Drop for Target {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle as _);
            }
        }
    }
    fn same(a: &Path, b: &Path) -> bool {
        a.to_str()
            .zip(b.to_str())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    }
    fn selected(app: &tauri::AppHandle) -> Result<PathBuf, &'static str> {
        let path = crate::commands::state_path(app)
            .ok()
            .and_then(|p| ncp_host::state::read(&p).ok().flatten())
            .and_then(|s| s.install_path)
            .ok_or("Select a valid UT4 installation first.")?;
        let install = ncp_host::check_install(&path, Default::default())
            .ok_or("Select a valid UT4 installation first.")?;
        std::fs::canonicalize(install.executable)
            .map_err(|_| "Cannot resolve the selected UT4 executable.")
    }
    fn process_ids(path: &Path) -> Result<Vec<u32>, &'static str> {
        let mut sys = sysinfo::System::new();
        sys.refresh_processes();
        let mut ids = Vec::new();
        for (pid, p) in sys.processes() {
            match p.exe().and_then(|p| std::fs::canonicalize(p).ok()) {
                Some(exe) if same(&exe, path) => ids.push(pid.as_u32()),
                None if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(p.name())) =>
                {
                    return Err(
                        "Cannot inspect a possible UT4 instance; check permissions or elevation.",
                    )
                }
                _ => {}
            }
        }
        Ok(ids)
    }
    unsafe extern "system" fn enum_window(hwnd: HWND, data: isize) -> i32 {
        let state = &mut *(data as *mut (u32, Vec<isize>));
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == state.0 && IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 {
            state.1.push(hwnd as isize);
        }
        1
    }
    fn window(pid: u32) -> Result<isize, &'static str> {
        let mut state = (pid, Vec::new());
        if unsafe { EnumWindows(Some(enum_window), &mut state as *mut _ as isize) } == 0 {
            return Err("Cannot enumerate game windows.");
        }
        if state.1.len() != 1 {
            return Err(
                "The selected UT4 must have exactly one visible, non-minimized game window.",
            );
        }
        Ok(state.1[0])
    }
    fn process_details(handle: isize) -> Result<(u64, PathBuf), &'static str> {
        let mut c = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut e = c;
        let mut k = c;
        let mut u = c;
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let mut exit = 0;
        unsafe {
            if WaitForSingleObject(handle as _, 0) != WAIT_TIMEOUT
                || GetExitCodeProcess(handle as _, &mut exit) == 0
                || exit != STILL_ACTIVE as u32
                || GetProcessTimes(handle as _, &mut c, &mut e, &mut k, &mut u) == 0
                || QueryFullProcessImageNameW(handle as _, 0, buf.as_mut_ptr(), &mut len) == 0
            {
                return Err(CHANGED);
            }
        }
        use std::os::windows::ffi::OsStringExt;
        buf.truncate(len as usize);
        let path = std::fs::canonicalize(PathBuf::from(std::ffi::OsString::from_wide(&buf)))
            .map_err(|_| CHANGED)?;
        Ok((
            ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64,
            path,
        ))
    }
    fn capture(app: &tauri::AppHandle) -> Result<Target, &'static str> {
        let path = selected(app)?;
        let ids = process_ids(&path)?;
        let pid = super::unique_pid(&ids)?;
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err("Cannot inspect the selected UT4 process; check permissions or elevation.");
        }
        let mut target = Target {
            path,
            pid,
            start: 0,
            window: 0,
            handle: handle as isize,
        };
        let (start, actual) = process_details(target.handle)?;
        if !same(&actual, &target.path) {
            return Err(CHANGED);
        }
        target.start = start;
        target.window = window(pid)?;
        Ok(target)
    }
    fn revalidate(app: &tauri::AppHandle, target: &Target) -> Result<(), &'static str> {
        let selected = selected(app)?;
        let ids = process_ids(&target.path)?;
        let current_window = window(target.pid)?;
        let (start, path) = process_details(target.handle)?;
        if !same(&selected, &target.path)
            || !same(&path, &target.path)
            || !super::identity_matches(
                target.pid,
                target.start,
                target.window,
                &ids,
                start,
                current_window,
            )
        {
            return Err(CHANGED);
        }
        Ok(())
    }
    fn foreground(target: &Target) -> bool {
        let mut pid = 0;
        let hwnd = target.window as HWND;
        if process_details(target.handle).is_err() {
            return false;
        }
        unsafe {
            GetForegroundWindow() == hwnd
                && IsWindowVisible(hwnd) != 0
                && IsIconic(hwnd) == 0
                && GetWindowThreadProcessId(hwnd, &mut pid) != 0
                && pid == target.pid
        }
    }
    fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
    fn inject(target: &Target, inputs: &[INPUT]) -> Result<(), &'static str> {
        super::checked_inject(foreground(target), inputs.len(), || unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            ) as usize
        })
    }
    fn send(app: &tauri::AppHandle, target: &Target, command: &str) -> Result<(), &'static str> {
        revalidate(app, target)?;
        for vk in [0x10, 0x11, 0x12, 0x5b, 0x5c] {
            if unsafe { GetAsyncKeyState(vk) } < 0 {
                return Err("Release Shift, Ctrl, Alt, and Windows keys before joining.");
            }
        }
        if unsafe { SetForegroundWindow(target.window as HWND) } == 0 {
            return Err("Could not activate the game window; check focus and elevation.");
        }
        std::thread::sleep(Duration::from_millis(300));
        revalidate(app, target)?;
        if !foreground(target) {
            return Err("The selected game is not the foreground window.");
        }
        let thread =
            unsafe { GetWindowThreadProcessId(target.window as HWND, std::ptr::null_mut()) };
        let layout = unsafe { GetKeyboardLayout(thread) };
        if thread == 0 || layout.is_null() {
            return Err("Cannot determine the game keyboard layout.");
        }
        if unsafe { GetKeyState(0x14) } & 1 != 0 {
            return Err("Turn Caps Lock off before joining.");
        }
        let keys: Vec<_> = command
            .encode_utf16()
            .map(|c| super::decode_key(unsafe { VkKeyScanExW(c, layout) }))
            .collect::<Result<_, _>>()?;
        inject(
            target,
            &[
                key(0x10, 0, 0),
                key(0xc0, 0, 0),
                key(0xc0, 0, KEYEVENTF_KEYUP),
                key(0x10, 0, KEYEVENTF_KEYUP),
            ],
        )?;
        std::thread::sleep(Duration::from_millis(250));
        super::type_command(&keys, |stroke| {
            for vk in [0x10, 0x11, 0x12, 0x5b, 0x5c] {
                if unsafe { GetAsyncKeyState(vk) } < 0 {
                    return Err("A modifier key is pressed; input may be partial.");
                }
            }
            if unsafe { GetKeyboardLayout(thread) } != layout
                || unsafe { GetKeyState(0x14) } & 1 != 0
            {
                return Err("Keyboard layout or Caps Lock changed; input may be partial.");
            }
            let result = match stroke {
                Some((vk, true)) => inject(
                    target,
                    &[
                        key(0x10, 0, 0),
                        key(vk, 0, 0),
                        key(vk, 0, KEYEVENTF_KEYUP),
                        key(0x10, 0, KEYEVENTF_KEYUP),
                    ],
                ),
                Some((vk, false)) => inject(target, &[key(vk, 0, 0), key(vk, 0, KEYEVENTF_KEYUP)]),
                None => inject(target, &[key(0x0d, 0, 0), key(0x0d, 0, KEYEVENTF_KEYUP)]),
            };
            if result.is_ok() {
                std::thread::sleep(Duration::from_millis(if stroke.is_some() {
                    4
                } else {
                    250
                }));
            }
            result
        })?;
        if !foreground(target) {
            return Err("Game focus changed; input may be partial.");
        }
        Ok(())
    }
    pub async fn join(
        app: tauri::AppHandle,
        friend_id: String,
    ) -> Result<super::DirectJoinResult, String> {
        if !super::super::valid_id(&friend_id) {
            return Err("Invalid friend account ID.".into());
        }
        let _guard = LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .try_lock()
            .map_err(|_| "A direct join is already in progress.")?;
        crate::auth::read_friends_opt_in(&app)
            .map_err(|_| "Enable Convergence voice and friends first.")?;
        let target = Arc::new(capture(&app)?);
        revalidate(&app, &target)?;
        let check_app = app.clone();
        let check_target = target.clone();
        let registration = tokio::time::timeout(
            Duration::from_secs(16),
            super::super::detached_operation(crate::auth::register_friend_match_checked(
                app.clone(),
                friend_id.clone(),
                move || {
                    revalidate(&check_app, &check_target)
                        .map_err(|_| "DIRECT_PRECHECK_FAILED".to_string())
                },
            )),
        )
        .await;
        let reg = match registration {
            Ok(Ok(Ok(reg))) => reg,
            Ok(Ok(Err(e))) if e == "DIRECT_PRECHECK_FAILED" => return Err("The selected game changed, stopped, became ambiguous or cannot be inspected; registration was not sent. Check permissions or elevation.".into()),
            _ => return Err("Could not confirm registration; it may have succeeded. Check before retrying.".into()),
        };
        let value = serde_json::to_value(reg).unwrap_or_default();
        let command = super::super::join_command(&value, &friend_id).ok_or(
            "Registration completed, but connection details are invalid; check before retrying.",
        )?;
        send(&app, &target, &command).map_err(|e| {
            format!(
                "Registration completed; {e} Input may be partial; check the game before retrying."
            )
        })?;
        Ok(super::DirectJoinResult {
            message: "Join input sent to the game; entry is not guaranteed.",
        })
    }
}
#[derive(serde::Serialize)]
pub struct DirectJoinResult {
    pub message: &'static str,
}
#[tauri::command]
pub async fn ut4_join_friend_direct(
    app: tauri::AppHandle,
    friend_id: String,
) -> Result<DirectJoinResult, String> {
    #[cfg(windows)]
    {
        platform::join(app, friend_id).await
    }
    #[cfg(not(windows))]
    {
        let _ = (app, friend_id);
        Err("Direct friend joining is available only on Windows.".into())
    }
}

fn identity_matches(
    pid: u32,
    start: u64,
    window: isize,
    ids: &[u32],
    current_start: u64,
    current_window: isize,
) -> bool {
    ids == [pid] && start == current_start && window == current_window
}
fn checked_inject<F: FnOnce() -> usize>(
    foreground: bool,
    expected: usize,
    send: F,
) -> Result<(), &'static str> {
    if !foreground {
        return Err("Game focus changed; input may be partial.");
    }
    if send() != expected {
        return Err("Windows rejected or partially sent input; check elevation and game state.");
    }
    Ok(())
}
fn unique_pid(ids: &[u32]) -> Result<u32, &'static str> {
    match ids {
        [] => Err("Start the selected UT4 installation before joining."),
        [pid] => Ok(*pid),
        _ => Err(
            "Multiple instances of the selected UT4 installation are running; close the extras.",
        ),
    }
}
fn decode_key(encoded: i16) -> Result<(u16, bool), &'static str> {
    if encoded == -1 || (encoded as u16 >> 8) & !1 != 0 {
        return Err("The game keyboard layout cannot type the join command safely.");
    }
    Ok(((encoded as u16) & 0xff, (encoded as u16 & 0x100) != 0))
}
fn type_command<F>(keys: &[(u16, bool)], mut emit: F) -> Result<(), &'static str>
where
    F: FnMut(Option<(u16, bool)>) -> Result<(), &'static str>,
{
    for &key in keys {
        emit(Some(key))?;
    }
    emit(None)
}
