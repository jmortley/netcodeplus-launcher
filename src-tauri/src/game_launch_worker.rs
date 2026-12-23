//! Headless coordinator for direct Windows shipping-client launches.
//!
//! This is cooperative, not a security boundary. If this worker is killed
//! while its child survives, the lock is lost; external launches do not lock.

#[cfg(windows)]
mod windows {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use ncp_host::{LaunchOptions, OwnedLaunchError};
    use serde::{Deserialize, Serialize};

    const MAX_REQUEST: u64 = 1024 * 1024;
    const UNCERTAIN: &str =
        "Launch outcome is uncertain; the game may already be running. Check before trying again.";

    #[derive(Serialize, Deserialize)]
    struct Request {
        executable: PathBuf,
        args: Vec<String>,
        options: LaunchOptions,
        env: Vec<(String, String)>,
    }

    #[derive(Serialize, Deserialize)]
    enum Reply {
        Started,
        Failed(String),
        Affinity(String),
    }

    // Only the actual validated shipping client is tracked. Preserve the old
    // path for relative paths, other executables and shortcut wrappers.
    fn direct_install(exe: &Path) -> Option<ncp_host::UtInstall> {
        if !exe.is_absolute() {
            return None;
        }
        let install = ncp_host::check_install(exe, PathBuf::new())?;
        let same_spelling = exe
            .to_string_lossy()
            .eq_ignore_ascii_case(&install.executable.to_string_lossy());
        let same_file = match (exe.canonicalize(), install.executable.canonicalize()) {
            (Ok(actual), Ok(expected)) => actual == expected,
            _ => false,
        };
        (same_spelling || same_file).then_some(install)
    }

    pub(crate) fn launch_if_supported(
        exe: &Path,
        args: &[String],
        options: &LaunchOptions,
        env: &[(String, String)],
    ) -> Option<Result<(), String>> {
        direct_install(exe)?;
        Some(handoff(Request {
            executable: exe.to_owned(),
            args: args.to_vec(),
            options: options.clone(),
            env: env.to_vec(),
        }))
    }

    // Clear the serialized request as soon as the pipe write completes, and
    // also on early errors or if the I/O thread cannot be started.
    struct RequestBytes(Vec<u8>);
    impl Drop for RequestBytes {
        fn drop(&mut self) {
            self.0.fill(0);
            std::hint::black_box(&self.0);
        }
    }

    fn handoff(request: Request) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        let bytes = RequestBytes(serde_json::to_vec(&request).map_err(|e| e.to_string())?);
        drop(request);
        if bytes.0.len() as u64 > MAX_REQUEST {
            return Err("Launch request is too large.".into());
        }
        let mut worker = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg("--game-launch-worker")
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start game launch worker: {e}"))?;
        let input = worker.stdin.take().ok_or(UNCERTAIN)?;
        let output = worker.stdout.take().ok_or(UNCERTAIN)?;
        handoff_io(input, output, bytes, Duration::from_secs(30))
    }

    fn handoff_io(
        mut input: impl Write + Send + 'static,
        output: impl Read + Send + 'static,
        bytes: RequestBytes,
        timeout: Duration,
    ) -> Result<(), String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("game-worker-handoff".into())
            .spawn(move || {
                let written = input.write_all(&bytes.0);
                drop(bytes);
                drop(input);
                let response = written.ok().and_then(|()| {
                    let mut line = String::new();
                    BufReader::new(output)
                        .take(MAX_REQUEST + 1)
                        .read_line(&mut line)
                        .ok()
                        .filter(|n| *n > 0 && line.ends_with('\n'))
                        .and_then(|_| serde_json::from_str::<Reply>(&line).ok())
                });
                let _ = sender.send(response);
            })
            .map_err(|_| UNCERTAIN.to_string())?;
        match receiver.recv_timeout(timeout) {
            Ok(Some(Reply::Started)) => Ok(()),
            Ok(Some(Reply::Failed(error))) => Err(error),
            Ok(Some(Reply::Affinity(error))) => Err(format!(
                "The game started but its affinity could not be applied: {error}"
            )),
            _ => Err(UNCERTAIN.into()),
        }
    }

    fn reply(output: &mut impl Write, result: Reply) {
        // If this fails after spawn, the parent must report uncertainty. The
        // worker still holds the lock and waits for the child regardless.
        if serde_json::to_writer(&mut *output, &result).is_ok() {
            let _ = output.write_all(b"\n");
            let _ = output.flush();
        }
    }

    fn apply_sanitized_path(env: &mut Vec<(String, String)>, path: Option<std::ffi::OsString>) {
        if let Some(path) = path {
            env.retain(|(key, _)| !key.eq_ignore_ascii_case("PATH"));
            env.push(("PATH".into(), path.to_string_lossy().into_owned()));
        } else if let Some(last) = env
            .iter()
            .rposition(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        {
            // Command::envs uses the last case-insensitive occurrence on Windows.
            for index in (0..last).rev() {
                if env[index].0.eq_ignore_ascii_case("PATH") {
                    env.remove(index);
                }
            }
        }
    }

    fn run(input: impl Read, mut output: impl Write) {
        let mut request: Request = match serde_json::from_reader(input.take(MAX_REQUEST + 1)) {
            Ok(request) => request,
            Err(_) => {
                reply(
                    &mut output,
                    Reply::Failed("Invalid game launch request.".into()),
                );
                return;
            }
        };
        let Some(install) = direct_install(&request.executable) else {
            reply(
                &mut output,
                Reply::Failed("The direct game executable could not be validated.".into()),
            );
            return;
        };
        let guard = match ncp_host::game_folder_lock::acquire(&install.root, Duration::from_secs(2))
        {
            Ok(guard) => guard,
            Err(error) => {
                reply(
                    &mut output,
                    Reply::Failed(format!("Could not lock the game folder: {error}")),
                );
                return;
            }
        };
        // Revalidate after taking the lock. Preserve the original executable
        // spelling/cwd; only the identity of the protected root is compared.
        let Some(current) = direct_install(&request.executable) else {
            reply(
                &mut output,
                Reply::Failed("The game install changed before launch.".into()),
            );
            return;
        };
        if current.root.canonicalize().ok().as_deref() != Some(guard.canonical_root()) {
            reply(
                &mut output,
                Reply::Failed("The game install changed before launch.".into()),
            );
            return;
        }
        let sanitized_path = match crate::commands::shadow_gate(&request.executable) {
            Ok(path) => path,
            Err(error) => {
                reply(&mut output, Reply::Failed(error));
                return;
            }
        };
        apply_sanitized_path(&mut request.env, sanitized_path);
        let (mut child, response) = match ncp_host::launch::launch_owned_inherit_token(
            &request.executable,
            &request.args,
            &request.options,
            &request.env,
        ) {
            Ok(child) => (child, Reply::Started),
            Err(OwnedLaunchError::BeforeSpawn(error)) => {
                reply(&mut output, Reply::Failed(error.to_string()));
                return;
            }
            Err(OwnedLaunchError::Affinity { source, child }) => {
                (child, Reply::Affinity(source.to_string()))
            }
        };
        reply(&mut output, response);
        // Do not release on an unexpected wait failure: the child may be alive.
        loop {
            match child.wait() {
                Ok(_) => break,
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
        drop(guard);
    }

    pub(super) fn worker() -> i32 {
        run(std::io::stdin().lock(), std::io::stdout().lock());
        0
    }
}

#[cfg(windows)]
pub(crate) use windows::launch_if_supported;

/// Headless entry point; called before the Tauri single-instance plugin.
pub fn run_game_launch_worker() -> i32 {
    #[cfg(windows)]
    {
        windows::worker()
    }
    #[cfg(not(windows))]
    {
        2
    }
}
