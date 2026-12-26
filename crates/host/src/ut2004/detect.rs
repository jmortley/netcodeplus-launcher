//! Finding UT2004 installs. Reads only; nothing under the game's registry key
//! but its `Folder` value is looked at, never the CD key beside it.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// The game's program, from the install folder.
pub const GAME_EXE: &str = "System/UT2004.exe";

/// Where an install was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The folder the game's own installer recorded.
    Registry,
    /// A Steam library.
    Steam,
    /// GOG.
    Gog,
    /// A usual folder on a drive.
    Folder,
}

/// One install found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    /// The install folder.
    pub root: PathBuf,
    /// Where it was found.
    pub source: Source,
}

/// Whether `root` holds the game: its program, its core library and maps.
#[must_use]
pub fn is_install(root: &Path) -> bool {
    root.join(GAME_EXE).is_file()
        && root.join("System/Core.dll").is_file()
        && root.join("Maps").is_dir()
}

/// The install folder for what a player picked: the folder itself, or the one
/// above when they picked `System`.
#[must_use]
pub fn from_picked(picked: &Path) -> Option<PathBuf> {
    [Some(picked), picked.parent()]
        .into_iter()
        .flatten()
        .find(|dir| is_install(dir))
        .map(Path::to_path_buf)
}

/// Every install found, the most certain source first, each folder once.
#[must_use]
pub fn installs() -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    for (source, root) in candidates() {
        if !is_install(&root) {
            continue;
        }
        let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        };
        if !found.iter().any(|f| same(&f.root, &root)) {
            // One kind of slash: Steam writes both, and players read this.
            let root = root.components().collect();
            found.push(Found { root, source });
        }
    }
    found
}

/// The library folders listed in Steam's `libraryfolders.vdf`. Only the
/// Windows search uses it.
#[cfg(any(windows, test))]
fn steam_libraries(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let mut quoted = line.split('"').skip(1).step_by(2);
            let key = quoted.next()?;
            let value = quoted.next()?;
            key.eq_ignore_ascii_case("path")
                .then(|| PathBuf::from(value.replace(r"\\", r"\")))
        })
        .collect()
}

#[cfg(windows)]
fn candidates() -> Vec<(Source, PathBuf)> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let mut out = Vec::new();
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
    for base in ["SOFTWARE\\WOW6432Node", "SOFTWARE"] {
        let folder = machine
            .open_subkey(format!("{base}\\Unreal Technology\\Installed Apps\\UT2004"))
            .and_then(|k| k.get_value::<String, _>("Folder"));
        if let Ok(folder) = folder {
            out.push((Source::Registry, PathBuf::from(folder)));
        }
    }

    let steam = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Valve\\Steam")
        .and_then(|k| k.get_value::<String, _>("SteamPath"));
    if let Ok(steam) = steam {
        let steam = PathBuf::from(steam);
        let listed = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf"))
            .map(|vdf| steam_libraries(&vdf))
            .unwrap_or_default();
        for library in std::iter::once(steam).chain(listed) {
            out.push((
                Source::Steam,
                library.join("steamapps/common/Unreal Tournament 2004"),
            ));
        }
    }

    if let Ok(games) = machine.open_subkey("SOFTWARE\\WOW6432Node\\GOG.com\\Games") {
        for game in games.enum_keys().flatten() {
            let Ok(key) = games.open_subkey(&game) else {
                continue;
            };
            let name: String = key.get_value("gameName").unwrap_or_default();
            if name.contains("Unreal Tournament 2004") {
                if let Ok(path) = key.get_value::<String, _>("path") {
                    out.push((Source::Gog, PathBuf::from(path)));
                }
            }
        }
    }

    for drive in ['C', 'D', 'E', 'F', 'G'] {
        for folder in ["UT2004", "Games\\UT2004", "Program Files (x86)\\UT2004"] {
            out.push((Source::Folder, PathBuf::from(format!("{drive}:\\{folder}"))));
        }
    }
    out
}

/// The tab is Windows only, like the UT99 one.
#[cfg(not(windows))]
fn candidates() -> Vec<(Source, PathBuf)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_steam_library_folders() {
        let vdf = r#"
"libraryfolders"
{
    "0"
    {
        "path"		"C:\\Program Files (x86)\\Steam"
        "label"		""
        "apps" { "13230" "123" }
    }
    "1"
    {
        "path"		"F:\\SteamLibrary"
    }
}"#;
        assert_eq!(
            steam_libraries(vdf),
            [
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"F:\SteamLibrary")
            ]
        );
    }

    #[test]
    fn a_picked_system_folder_means_the_install() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(from_picked(root), None);
        std::fs::create_dir_all(root.join("System")).unwrap();
        std::fs::create_dir_all(root.join("Maps")).unwrap();
        std::fs::write(root.join("System/UT2004.exe"), "").unwrap();
        std::fs::write(root.join("System/Core.dll"), "").unwrap();
        assert_eq!(from_picked(root).as_deref(), Some(root));
        assert_eq!(from_picked(&root.join("System")).as_deref(), Some(root));
    }
}
