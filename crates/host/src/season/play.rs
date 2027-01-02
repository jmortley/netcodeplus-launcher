//! The checks before the game is started, and the start.
//!
//! What is started, where, and with which words is all in this file. It does
//! what the packages' own scripts do for their main menu: `Play Season 6.cmd`
//! with `M`, and `Play.sh`. The scripts themselves are not run.
//!
//! The game keeps its settings in a profile of its own and not where classic
//! UT4 has them. Like the scripts, this refuses to start when there is another
//! game PAK in the installation or in that profile: the game would load it, and
//! then be another game than everybody else's. The PAKs of the browser inside
//! the engine are on the signed list and none of the game's.
//!
//! The name the server suggests for the player goes to the game's own process,
//! in [`NAME_ENV_VAR`], and nowhere else.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

use ncp_manifest::season::{SeasonPackage, Target};
use serde::{Deserialize, Serialize};

use super::unpack::{walk, Tree};
use crate::launch::drop_addon_env;
use crate::plugin_install::AUTH_ENV_VAR;
use crate::vault::{digest, make_and_hold, open_to_read};

/// How deep below the profile a PAK is looked for. Links are followed there,
/// as the game does, so there has to be an end.
const PROFILE_DEPTH: u32 = 16;
/// How long a started game is watched. What is missing on the PC ends it at
/// once.
const WATCH: Duration = Duration::from_secs(3);
/// The most library names that are passed on.
const MAX_NAMES: usize = 8;
/// Where the game looks for the name to suggest to the player. A game that
/// doesn't know it takes no notice.
const NAME_ENV_VAR: &str = "UT_S6_PLAYER_NAME";

/// The name ut4stats suggests for the player in the game, complete and as it
/// wrote it. Nothing here makes one up or corrects one.
#[derive(Clone, PartialEq, Eq)]
pub struct PlayerName(String);

impl PlayerName {
    /// `raw` itself, if all of it is a name the game can use: 2 to 16 of
    /// `a-z`, `0-9`, `_` and `.`, no two periods in a row, and not `player`,
    /// which is what the game calls somebody without a name.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let fits = (2..=16).contains(&raw.len())
            && raw
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.'))
            && !raw.contains("..")
            && raw != "player";
        fits.then(|| Self(raw.to_string()))
    }

    /// The name, for the player's own screen and for the game.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// Who plays is nothing for a log line or an error.
impl std::fmt::Debug for PlayerName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlayerName(hidden)")
    }
}

/// Why the game can't be started as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotReady {
    /// A file of the installation is missing or has another length, or one that
    /// is run has other contents.
    Damaged,
    /// Other game PAKs, which the game would load too.
    Extra(Vec<PathBuf>),
    /// The game's own settings folder can't be made or read.
    Profile,
}

/// A start, ready to be made: one program, its working directory and its
/// arguments. Only [`prepare`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    target: Target,
    program: PathBuf,
    folder: PathBuf,
    arguments: Vec<OsString>,
}

impl Plan {
    /// The system this is for.
    #[must_use]
    pub fn target(&self) -> Target {
        self.target
    }

    /// What is started.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The working directory.
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The arguments, each as the program gets it.
    #[must_use]
    pub fn arguments(&self) -> &[OsString] {
        &self.arguments
    }
}

/// What the game draws with on Windows. Linux has only Vulkan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Renderer {
    /// DirectX 11, which the packages' own scripts use.
    #[default]
    Dx11,
    /// DirectX 12.
    Dx12,
}

/// The arguments for the main menu.
fn arguments(target: Target, renderer: Renderer, profile: &Path) -> Vec<OsString> {
    // The engine refuses to start with two renderers named.
    let first: &[&str] = match (target, renderer) {
        (Target::Windows, Renderer::Dx11) => &["-d3d11", "-NoStartupMovies"],
        (Target::Windows, Renderer::Dx12) => &["-d3d12", "-NoStartupMovies"],
        (Target::Linux, _) => &["-vulkan", "-NoStartupMovies", "-nosplash", "-nohmd"],
    };
    let mut user_dir = OsString::from("-UserDir=");
    user_dir.push(profile);
    first
        .iter()
        .chain(&[
            "-playoffline",
            "-skiplastid",
            "-NoMCP",
            "-nosteam",
            "-NoMessaging",
            "-NoP4",
            "-SaveToUserDir",
            "-UTIsolatedProfile",
        ])
        .map(OsString::from)
        .chain([
            user_dir,
            "-ini:Engine:[HTTP]:bEnableHttp=False,\
             [OnlineSubsystem]:DefaultPlatformService=NULL"
                .into(),
        ])
        .collect()
}

/// PAKs the game would load besides its own: in the installation in `game`, and
/// in `profile`. Nothing is changed.
///
/// # Errors
///
/// [`NotReady`] when one of the two can't be looked through.
pub fn extra_paks(
    game: &Path,
    package: &SeasonPackage,
    profile: &Path,
) -> Result<Vec<PathBuf>, NotReady> {
    let there = walk(game).map_err(|_| NotReady::Damaged)?;
    find_extra(game, there, package, profile)
}

fn find_extra(
    game: &Path,
    there: Tree,
    package: &SeasonPackage,
    profile: &Path,
) -> Result<Vec<PathBuf>, NotReady> {
    let listed = |path: &str| package.files.iter().any(|file| file.path == path);
    let mut extra: Vec<PathBuf> = there
        .files
        .keys()
        .filter(|path| is_pak(Path::new(path)) && !listed(path))
        .map(|path| game.join(path))
        .collect();
    // A link among the content can be a PAK, or a folder of them.
    let content = game.join("UnrealTournament").join("Content");
    extra.extend(
        there
            .odd
            .into_iter()
            .filter(|path| is_pak(path) || path.starts_with(&content)),
    );
    find_paks(&profile.join("Saved"), PROFILE_DEPTH, &mut extra).map_err(|_| NotReady::Profile)?;
    extra.sort();
    Ok(extra)
}

/// Look whether the installation in `game` can be started with the settings in
/// `profile`, and make what is missing of those. On Windows it is to draw with
/// `renderer`. The lengths of all files are compared with the signed list, and
/// the contents of the few that are run and of the small ones a patch added. For
/// the contents of the rest there is Verify: that takes minutes.
///
/// `package` is the game as it is installed
/// ([`ncp_manifest::season::SeasonRelease::installed`]).
///
/// # Errors
///
/// [`NotReady`]
pub fn prepare(
    game: &Path,
    package: &SeasonPackage,
    target: Target,
    renderer: Renderer,
    profile: &Path,
) -> Result<Plan, NotReady> {
    let there = walk(game).map_err(|_| NotReady::Damaged)?;
    let whole = |path: &str, len: u64| there.files.get(path) == Some(&len);
    if !package
        .files
        .iter()
        .all(|file| whole(&file.path, file.unpacked_bytes))
    {
        return Err(NotReady::Damaged);
    }
    let read = |path: &str| {
        path == target.program()
            || target.programs().contains(&path)
            || target.addons().contains(&path)
    };
    for file in package.files.iter().filter(|file| read(&file.path)) {
        let found = open_to_read(&game.join(&file.path)).and_then(|mut opened| {
            digest(&mut opened, &AtomicBool::new(false), &AtomicU64::new(0))
        });
        if found != Ok(Some(file.content_sha256)) {
            return Err(NotReady::Damaged);
        }
    }
    let extra = find_extra(game, there, package, profile)?;
    if !extra.is_empty() {
        return Err(NotReady::Extra(extra));
    }
    make_profile(profile).map_err(|_| NotReady::Profile)?;

    let program = game.join(target.program());
    let folder = match target {
        Target::Windows => program.parent().unwrap_or(game).to_path_buf(),
        Target::Linux => game.to_path_buf(),
    };
    Ok(Plan {
        target,
        program,
        folder,
        arguments: arguments(target, renderer, profile),
    })
}

fn is_pak(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ending| ending.eq_ignore_ascii_case("pak"))
}

/// Every PAK below `folder`, which needn't be there.
fn find_paks(folder: &Path, depth: u32, found: &mut Vec<PathBuf>) -> io::Result<()> {
    let entries = match fs::read_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let path = entry?.path();
        if is_pak(&path) {
            found.push(path);
        } else if depth > 0 && path.is_dir() {
            find_paks(&path, depth - 1, found)?;
        }
    }
    Ok(())
}

/// Seed only missing player preferences from the active classic Saved folder.
/// Cloud files may be unavailable and neither file is required to play. Each
/// import is independent. No classic paths or file contents go to the webview.
pub fn import_settings(classic: &Path, profile: &Path) {
    for (folder, name) in [("Config", "Mod.ini"), ("NetcodePlus", "HUDLayout.json")] {
        let _ = import_one(classic, profile, folder, name);
    }
}

fn import_one(classic: &Path, profile: &Path, folder: &str, name: &str) -> io::Result<()> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let saved = profile.join("Saved");
    let dir = saved.join(folder);
    let dest = dir.join(name);
    if fs::symlink_metadata(&dest).is_ok() {
        return Ok(());
    }
    // Normal reads let Windows hydrate OneDrive files. Documents itself
    // can also be redirected or mapped into a classic Wine prefix.
    let source = classic.join(folder).join(name);
    let meta = fs::symlink_metadata(&source)?;
    if !meta.is_file() || !(1..=LIMIT).contains(&meta.len()) {
        return Ok(());
    }
    let mut bytes = Vec::new();
    fs::File::open(source)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Ok(());
    }
    let _held = profile_folders(profile, &saved, &dir)?;
    write_new(&dest, &bytes)
}

/// Make the folders down to `dir` where they are missing, and keep them from
/// being exchanged while the result lives.
pub(super) fn profile_folders(
    profile: &Path,
    saved: &Path,
    dir: &Path,
) -> io::Result<Vec<fs::File>> {
    let profiles = profile.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let local = profiles.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(local)?;
    [profiles, profile, saved, dir]
        .into_iter()
        .map(|p| make_and_hold(p).map_err(|_| io::ErrorKind::PermissionDenied.into()))
        .collect()
}

/// The folders the game's scripts make, and the one setting they write: match
/// statistics are not sent. Only if there is none yet. A player who changed it
/// keeps what they have.
fn make_profile(profile: &Path) -> io::Result<()> {
    let saved = profile.join("Saved");
    let config = saved.join("Config");
    let _held = profile_folders(profile, &saved, &config)?;
    make_and_hold(&saved.join("Logs")).map_err(|_| io::ErrorKind::PermissionDenied)?;
    let settings = config.join("Mod.ini");
    if fs::symlink_metadata(&settings).is_ok() {
        return Ok(());
    }
    write_new(
        &settings,
        if cfg!(windows) {
            b"[UTPUGS_STATS]\r\nSendStats=False\r\n"
        } else {
            b"[UTPUGS_STATS]\nSendStats=False\n"
        },
    )
}

fn write_new(settings: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = settings.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(settings) {
        Err(e) if e.error.kind() != io::ErrorKind::AlreadyExists => Err(e.error),
        _ => Ok(()),
    }
}

/// Why the game is not running after all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStarted {
    /// The drive or the file doesn't allow programs.
    Forbidden,
    /// The system lacks these libraries. Empty when it lacks the program loader
    /// itself.
    Libraries(Vec<String>),
    /// It ended at once.
    Ended,
    /// The system wouldn't start it.
    Failed,
}

/// The game runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Started {
    /// Linux: there was no Vulkan loader where such things are. The game says
    /// so itself if it really can't find one.
    pub no_vulkan: bool,
}

/// Start the game, and suggest `name` to it if there is one. Waits a moment to
/// see that it doesn't end at once.
///
/// # Errors
///
/// [`NotStarted`]
pub fn start(plan: &Plan, name: Option<&PlayerName>) -> Result<Started, NotStarted> {
    let mut game = command(plan, name).spawn().map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => NotStarted::Forbidden,
        // The program is there, `prepare` saw it. What isn't is the loader it
        // names, which a distribution without the usual C library lacks.
        io::ErrorKind::NotFound if plan.target == Target::Linux => {
            NotStarted::Libraries(Vec::new())
        }
        _ => NotStarted::Failed,
    })?;
    if ended_badly(&mut game) {
        let missing = match plan.target {
            Target::Linux => missing_libraries(&plan.program),
            Target::Windows => Vec::new(),
        };
        return Err(if missing.is_empty() {
            NotStarted::Ended
        } else {
            NotStarted::Libraries(missing)
        });
    }
    // On Linux a program that ended stays in the list of processes until
    // somebody asks how it went.
    #[cfg(unix)]
    std::thread::spawn(move || {
        let _ = game.wait();
    });
    Ok(Started {
        no_vulkan: plan.target == Target::Linux && !has_vulkan(),
    })
}

/// The start as the system gets it.
fn command(plan: &Plan, name: Option<&PlayerName>) -> Command {
    let mut command = Command::new(&plan.program);
    command
        .current_dir(&plan.folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // What changes the renderer or signs in to classic UT4 is not for this
    // game.
    drop_addon_env(&mut command);
    command.env_remove(AUTH_ENV_VAR);
    // Only what the server says now. One the launcher itself was started with
    // is from somewhere else.
    command.env_remove(NAME_ENV_VAR);
    if let Some(name) = name {
        command.env(NAME_ENV_VAR, name.as_str());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        for argument in &plan.arguments {
            command.raw_arg(quoted(argument));
        }
    }
    #[cfg(not(windows))]
    command.args(&plan.arguments);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Closing the launcher's terminal must not close the game.
        command.process_group(0);
        without_appimage(&mut command);
    }
    command
}

/// As in the package's script: what has more in it than a word is in quotes, as
/// a whole. The game reads its command line as one text, so this is what it was
/// tried with. No argument has a quote in it: Windows allows none in a path.
#[cfg(windows)]
fn quoted(argument: &std::ffi::OsStr) -> OsString {
    let word = argument
        .to_str()
        .is_some_and(|text| text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    if word {
        return argument.to_owned();
    }
    let mut text = OsString::from("\"");
    text.push(argument);
    text.push("\"");
    text
}

/// A launcher that runs from an AppImage brings libraries of its own, and tells
/// every program it starts to use those. The game must get the system's.
#[cfg(unix)]
fn without_appimage(command: &mut Command) {
    if std::env::var_os("APPDIR").is_some() {
        for name in ["LD_LIBRARY_PATH", "LD_PRELOAD", "APPDIR", "APPIMAGE"] {
            command.env_remove(name);
        }
    }
}

/// Whether `game` ends within [`WATCH`], and not because all is well.
fn ended_badly(game: &mut Child) -> bool {
    let until = Instant::now() + WATCH;
    while Instant::now() < until {
        match game.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Ok(Some(status)) => return !status.success(),
            Err(_) => return false,
        }
    }
    false
}

/// The libraries `program` needs and this system doesn't have, by the system's
/// own tool. Empty when it can't be told. Only ever asked about the game, which
/// was just started anyway.
fn missing_libraries(program: &Path) -> Vec<String> {
    let mut check = Command::new("ldd");
    #[cfg(unix)]
    without_appimage(&mut check);
    let output = check
        .arg(program)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    output.map_or_else(
        |_| Vec::new(),
        |output| read_ldd(&String::from_utf8_lossy(&output.stdout)),
    )
}

/// The names in lines like `libfoo.so.1 => not found`.
fn read_ldd(text: &str) -> Vec<String> {
    let is_name = |name: &str| {
        name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    };
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|line| line.trim().strip_suffix("=> not found"))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty() && is_name(name))
        .collect();
    names.sort();
    names.dedup();
    names.truncate(MAX_NAMES);
    names
}

/// Whether the Vulkan loader is in one of the usual places.
fn has_vulkan() -> bool {
    const PLACES: [&str; 8] = [
        "/usr/lib/x86_64-linux-gnu",
        "/lib/x86_64-linux-gnu",
        "/usr/lib64",
        "/lib64",
        "/usr/lib",
        "/lib",
        "/usr/local/lib",
        "/run/opengl-driver/lib",
    ];
    let own = std::env::var_os("LD_LIBRARY_PATH").filter(|_| std::env::var_os("APPDIR").is_none());
    PLACES
        .iter()
        .map(PathBuf::from)
        .chain(own.iter().flat_map(std::env::split_paths))
        .any(|place| place.join("libvulkan.so.1").exists())
}

/// Any program in the place of the game's.
#[cfg(test)]
pub(super) fn plan_for_tests(program: &Path, arguments: &[&str]) -> Plan {
    Plan {
        target: Target::Windows,
        program: program.to_path_buf(),
        folder: std::env::temp_dir(),
        arguments: arguments.iter().map(OsString::from).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_libraries_are_read_from_what_ldd_says() {
        let text = "\tlinux-vdso.so.1 (0x00007ffd)\n\
            \tlibopenal.so.1 => not found\n\
            \tlibc.so.6 => /lib64/libc.so.6 (0x00007f)\n\
            \tlibudev.so.1 => not found\n\
            \tlibopenal.so.1 => not found\n\
            \t$(rm -rf ~) => not found\n\
            \t => not found\n";
        assert_eq!(read_ldd(text), ["libopenal.so.1", "libudev.so.1"]);
        assert!(read_ldd("\tnot a dynamic executable\n").is_empty());
        let many: String = (0..50)
            .map(|n| format!("\tlib{n}.so => not found\n"))
            .collect();
        assert_eq!(read_ldd(&many).len(), MAX_NAMES);
    }

    #[cfg(windows)]
    #[test]
    fn what_is_more_than_a_word_is_quoted_as_a_whole() {
        for (argument, expected) in [
            ("-d3d11", "-d3d11"),
            (r"-UserDir=C:\A B\329", r#""-UserDir=C:\A B\329""#),
            ("-ini:A:[B]:c=D,[E]:f=G", "\"-ini:A:[B]:c=D,[E]:f=G\""),
        ] {
            assert_eq!(quoted(argument.as_ref()), expected);
        }
    }

    /// What the program gets is what was meant, spaces and all.
    #[test]
    fn a_started_program_is_given_the_plan_and_nothing_private() {
        let plan = plan_for_tests(Path::new("game"), &["-a", "-UserDir=C:/A B"]);
        let command = command(&plan, None);
        assert_eq!(command.get_program(), "game");
        assert_eq!(command.get_current_dir(), Some(plan.folder()));
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        assert!(removed.iter().any(|name| name == AUTH_ENV_VAR));
        // Also the name, when there is none to suggest.
        assert!(removed.iter().any(|name| name == NAME_ENV_VAR));
        // Nothing is added to what every program gets.
        assert!(command.get_envs().all(|(_, value)| value.is_none()));
    }

    /// The name is one variable more for the game, and changes nothing else.
    #[test]
    fn a_name_is_suggested_in_the_games_environment_only() {
        for target in [Target::Windows, Target::Linux] {
            let plan = Plan {
                arguments: arguments(target, Renderer::Dx12, Path::new("/profiles/329")),
                target,
                ..plan_for_tests(Path::new("game"), &[])
            };
            let name = PlayerName::parse("quiet_fox.7").expect("a name");
            let (with, without) = (command(&plan, Some(&name)), command(&plan, None));
            let mut expected: Vec<_> = without.get_envs().collect();
            for entry in &mut expected {
                if entry.0 == NAME_ENV_VAR {
                    *entry = ("UT_S6_PLAYER_NAME".as_ref(), Some("quiet_fox.7".as_ref()));
                }
            }
            assert_eq!(with.get_envs().collect::<Vec<_>>(), expected);
            assert_eq!(with.get_program(), without.get_program());
            assert_eq!(with.get_current_dir(), without.get_current_dir());
            let arguments: Vec<_> = with.get_args().collect();
            assert_eq!(arguments, without.get_args().collect::<Vec<_>>());
            assert!(!format!("{plan:?} {arguments:?} {name:?}").contains("quiet_fox"));
        }
    }

    /// All of it or nothing: a part of a name, or one put right, would be a name
    /// that nobody gave the player.
    #[test]
    fn a_name_is_one_the_game_can_use() {
        for good in [
            "ab",
            "7.",
            ".fox_",
            "quiet_fox.7",
            "a.b.c_d",
            "players",
            "player_cdb5",
            "long_nickna_ceed",
        ] {
            let name = PlayerName::parse(good).expect(good);
            assert_eq!(name.as_str(), good);
        }
        for bad in [
            "",
            "a",
            "seventeen_letters",
            "player",
            "Player",
            "Fox",
            " fox",
            "fox ",
            "fox\n",
            "fox\r\n",
            "fo\tx",
            "fox\0",
            "\u{1b}[1m",
            "fo x",
            "a..b",
            "..",
            "fox..",
            "fox-7",
            "fox#1234",
            "f\u{f3}x",
            "\u{ff46}\u{ff4f}\u{ff58}",
            "f\u{43e}x",
            "fox\u{202e}",
            "\u{5fcd}\u{8005}",
            "fox?name=x",
            "-fox",
            "%PATH%",
            "$(id)",
            "a\"b",
        ] {
            assert_eq!(PlayerName::parse(bad), None, "{bad:?}");
        }
    }
}
