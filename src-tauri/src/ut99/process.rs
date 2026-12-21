//! Whether the launcher's own copy of UT99 runs.
//!
//! Players keep several copies of the game, so a process only counts when
//! its program is `UnrealTournament.exe` AND that program is inside the
//! install root the caller guards (`game`, and `game.old` / `game.new`,
//! which a switch moves; anything under the root counts). Another copy
//! elsewhere is not ours: it holds none of our files and saves none of our
//! settings.
//!
//! A process of that name whose program path can't be read (one started
//! elevated, for example) counts as running: it may be ours, and the safe
//! side for the player's files is to wait for it.
//!
//! Upstream's `is_game_running` (any process of a name, used by UT4) is left
//! as it is.

use std::path::{Path, PathBuf};

/// The game's program, as every build names it.
const GAME_EXE: &str = "UnrealTournament.exe";

/// One running process, as far as the probe needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Running {
    /// The process name the system reports (Windows drops `.exe` for some).
    pub name: String,
    /// The program's path; `None` when it can't be read.
    pub exe: Option<PathBuf>,
}

/// The processes running now, with their program paths. Local only.
pub(super) fn processes() -> Vec<Running> {
    use sysinfo::{ProcessRefreshKind, System, UpdateKind};
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessRefreshKind::new().with_exe(UpdateKind::OnlyIfNotSet));
    sys.processes()
        .values()
        .map(|p| Running {
            name: p.name().to_string(),
            // An empty path is one the system could not read.
            exe: p
                .exe()
                .filter(|e| !e.as_os_str().is_empty())
                .map(Path::to_path_buf),
        })
        .collect()
}

/// Whether the game runs from inside `root`, looking at the processes now.
pub(super) fn game_running_in(root: &Path) -> bool {
    running_in(root, &processes(), cfg!(windows))
}

/// Whether a process of `procs` is the game inside `root` (see the module
/// documentation). `fold_case` compares paths without regard to ASCII case,
/// as Windows does.
pub(super) fn running_in(root: &Path, procs: &[Running], fold_case: bool) -> bool {
    // The root as recorded and as resolved on disk: the system reports the
    // program's resolved path, which can differ from the recorded spelling.
    let roots: Vec<Vec<String>> = std::iter::once(root.to_path_buf())
        .chain(std::fs::canonicalize(root).ok())
        .map(|r| components(&r.to_string_lossy(), fold_case))
        .collect();
    procs.iter().any(|p| match &p.exe {
        // The safe side: a program of this name that can't be placed may be
        // ours.
        None => is_game_name(&p.name),
        Some(exe) => {
            let exe = components(&exe.to_string_lossy(), fold_case);
            exe.last().is_some_and(|name| is_game_name(name))
                && roots.iter().any(|r| inside(r, &exe))
        }
    })
}

/// Whether a process or file name is the game's program, ASCII case ignored,
/// with or without `.exe`.
fn is_game_name(name: &str) -> bool {
    let stem = GAME_EXE.trim_end_matches(".exe");
    let name = name.to_ascii_lowercase();
    name.trim_end_matches(".exe") == stem.to_ascii_lowercase()
}

/// The components of a path written as text, spelled one way: the verbatim
/// prefixes (`\\?\C:\`, `\\?\UNC\server\share`, `\??\`) are dropped, `/` and
/// `\` both separate, empty and `.` components go, and with `fold_case` every
/// component is in ASCII lower case. A share keeps a leading `\\` marker so
/// it never equals a path on a drive.
fn components(path: &str, fold_case: bool) -> Vec<String> {
    let (share, rest) = if let Some(rest) = path
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\??\UNC\"))
    {
        (true, rest)
    } else if let Some(rest) = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\??\"))
    {
        (false, rest)
    } else if let Some(rest) = path.strip_prefix(r"\\").or_else(|| path.strip_prefix("//")) {
        (true, rest)
    } else {
        (false, path)
    };
    share
        .then(|| r"\\".to_string())
        .into_iter()
        .chain(
            rest.split(['/', '\\'])
                .filter(|c| !c.is_empty() && *c != ".")
                .map(|c| {
                    if fold_case {
                        c.to_ascii_lowercase()
                    } else {
                        c.to_string()
                    }
                }),
        )
        .collect()
}

/// Whether `path` is strictly inside `root`, component by component.
fn inside(root: &[String], path: &[String]) -> bool {
    !root.is_empty() && path.len() > root.len() && path[..root.len()] == *root
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(exe: &str) -> Running {
        Running {
            name: GAME_EXE.into(),
            exe: Some(PathBuf::from(exe)),
        }
    }

    fn within(root: &str, exe: &str) -> bool {
        inside(&components(root, true), &components(exe, true))
    }

    #[test]
    fn a_copy_outside_the_root_is_not_ours() {
        let root = Path::new(r"C:\Users\p\AppData\Local\UnrealTournament99");
        let other = game(r"C:\Games\UnrealTournament\System\UnrealTournament.exe");
        assert!(!running_in(root, &[other], true));
    }

    #[test]
    fn our_copy_counts_in_every_tree_of_the_root_and_any_letter_case() {
        let root = Path::new(r"C:\Users\p\AppData\Local\UnrealTournament99");
        for exe in [
            r"C:\Users\p\AppData\Local\UnrealTournament99\game\System64\UnrealTournament.exe",
            r"c:\users\P\APPDATA\local\unrealtournament99\GAME\system\unrealtournament.EXE",
            r"C:\Users\p\AppData\Local\UnrealTournament99\game.old\System\UnrealTournament.exe",
            r"C:\Users\p\AppData\Local\UnrealTournament99\game.new\System64\UnrealTournament.exe",
        ] {
            assert!(running_in(root, &[game(exe)], true), "{exe}");
        }
    }

    #[test]
    fn a_game_named_process_whose_path_cant_be_read_counts() {
        let root = Path::new(r"C:\UT99");
        let unreadable = Running {
            name: "UnrealTournament".into(),
            exe: None,
        };
        assert!(running_in(root, &[unreadable], true));
        // Another program with an unreadable path does not.
        let other = Running {
            name: "explorer.exe".into(),
            exe: None,
        };
        assert!(!running_in(root, &[other], true));
    }

    #[test]
    fn another_program_inside_the_root_is_not_the_game() {
        let root = Path::new(r"C:\UT99");
        let ucc = Running {
            name: "UCC.exe".into(),
            exe: Some(PathBuf::from(r"C:\UT99\game\System\UCC.exe")),
        };
        assert!(!running_in(root, &[ucc], true));
    }

    #[test]
    fn verbatim_and_plain_spellings_are_the_same_path() {
        assert!(within(
            r"\\?\C:\UT99",
            r"C:\UT99\game\System\UnrealTournament.exe"
        ));
        assert!(within(
            r"C:\UT99",
            r"\\?\C:\UT99\game\System\UnrealTournament.exe"
        ));
        assert!(within(
            r"\\?\UNC\server\share\UT99",
            r"\\server\share\UT99\game\System\UnrealTournament.exe"
        ));
        assert!(within(
            r"\\server\share\UT99",
            r"\\?\UNC\server\share\UT99\game\System\UnrealTournament.exe"
        ));
        // A share is never a drive path with the same names.
        assert!(!within(
            r"\\server\share",
            r"C:\server\share\game\UnrealTournament.exe"
        ));
    }

    #[test]
    fn case_separators_and_a_trailing_separator_do_not_matter() {
        assert!(within(
            r"C:\ut99\",
            r"c:/UT99/game/System/UnrealTournament.exe"
        ));
        assert!(within(
            r"C:/UT99/",
            r"C:\UT99\game\System\UnrealTournament.exe"
        ));
    }

    #[test]
    fn a_sibling_folder_with_the_same_start_is_not_inside() {
        assert!(!within(
            r"C:\UnrealTournament99",
            r"C:\UnrealTournament99-old\game\System\UnrealTournament.exe"
        ));
        // The root itself is not inside itself.
        assert!(!within(r"C:\UT99", r"C:\UT99"));
    }

    #[test]
    fn without_case_folding_case_counts() {
        assert!(!inside(
            &components("/home/p/UT99", false),
            &components("/home/p/ut99/game/UnrealTournament.exe", false)
        ));
        assert!(inside(
            &components("/home/p/UT99", false),
            &components("/home/p/UT99/game/UnrealTournament.exe", false)
        ));
    }
}
