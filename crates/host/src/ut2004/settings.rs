//! Comparing and writing ini values, and reading them from another player's
//! files.
//!
//! The files are edited line by line ([`crate::ut99::ini::IniDoc`]), so
//! everything a preset does not name stays byte for byte. The game rewrites
//! both files when it exits: callers write only while it is closed.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use ncp_manifest::ut2004::{refused_setting, IniFile, Setting};
use serde::Serialize;
use tempfile::NamedTempFile;

use super::backup;
use crate::fs_util::annotate;
use crate::ut99::commit::{finish, persist_over};
use crate::ut99::ini::IniDoc;

/// Largest settings file read from a folder the player picked.
const MAX_IMPORT_BYTES: u64 = 32 * 1024 * 1024;

/// One value that differs from what is wanted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// The file it is in.
    pub file: IniFile,
    /// Its section.
    pub section: String,
    /// Its key.
    pub key: String,
    /// The values now; empty when the key is not there.
    pub current: Vec<String>,
    /// The values wanted.
    pub wanted: Vec<String>,
}

/// The setting that starts the game in full screen, or in a window. The game
/// has no command-line option for it, and does not keep an Alt+Enter.
#[must_use]
pub fn full_screen(on: bool) -> Setting {
    Setting {
        file: IniFile::Ut2004,
        section: "WinDrv.WindowsClient".into(),
        key: "StartupFullscreen".into(),
        values: vec![if on { "True" } else { "False" }.into()],
    }
}

/// Whether `s` names a renderer whose library isn't in `system`: the game
/// would not start with it.
fn lacks_renderer(system: &Path, s: &Setting) -> bool {
    s.key.eq_ignore_ascii_case("RenderDevice")
        && !s
            .values
            .first()
            .and_then(|v| v.split('.').next())
            .is_some_and(|library| system.join(format!("{library}.dll")).is_file())
}

/// Which of `settings` the files in `system` do not have yet. A renderer
/// this copy of the game lacks is left out.
///
/// # Errors
///
/// A settings file that can't be read, the missing one of a game never
/// started included.
pub fn diff(system: &Path, settings: &[Setting]) -> io::Result<Vec<Change>> {
    let mut changes = Vec::new();
    for file in IniFile::ALL {
        let mut of_file = settings.iter().filter(|s| s.file == file).peekable();
        if of_file.peek().is_none() {
            continue;
        }
        let doc = load(system, file)?;
        for s in of_file {
            if lacks_renderer(system, s) {
                continue;
            }
            let current = doc.get_all(&s.section, &s.key);
            // A single setting takes its last line.
            let same = match s.values.as_slice() {
                [one] => current.last().is_some_and(|c| same_value(c, one)),
                many => current == *many,
            };
            if !same {
                changes.push(Change {
                    file,
                    section: s.section.clone(),
                    key: s.key.clone(),
                    current: current.into_iter().map(String::from).collect(),
                    wanted: s.values.clone(),
                });
            }
        }
    }
    Ok(changes)
}

/// Write `settings` into the files of the install at `root`, after a backup
/// into `backups`. Returns how many values changed; with none, nothing is
/// written or backed up.
///
/// # Errors
///
/// Any I/O error, or a value the file can't hold. A failure on the second
/// file puts the first one back.
pub fn apply(root: &Path, settings: &[Setting], backups: &Path, reason: &str) -> io::Result<usize> {
    let system = root.join("System");
    let changes = diff(&system, settings)?;
    if changes.is_empty() {
        return Ok(0);
    }
    let mut files = Vec::new();
    for file in IniFile::ALL {
        let mut of_file = changes.iter().filter(|c| c.file == file).peekable();
        if of_file.peek().is_none() {
            continue;
        }
        let mut doc = load(&system, file)?;
        for c in of_file {
            let values: Vec<&str> = c.wanted.iter().map(String::as_str).collect();
            doc.set_all(&c.section, &c.key, &values)
                .map_err(io::Error::other)?;
        }
        files.push((file, doc.to_bytes()));
    }
    backup::take(backups, root, reason)?;
    write_files(&system, &files)?;
    Ok(changes.len())
}

/// Replace settings files in `system`, each in one step; when one can't be
/// written, those before it get their old bytes back.
pub(super) fn write_files(system: &Path, files: &[(IniFile, Vec<u8>)]) -> io::Result<()> {
    let mut done: Vec<(IniFile, Option<Vec<u8>>)> = Vec::new();
    for (file, bytes) in files {
        let path = system.join(file.name());
        let old = fs::read(&path).ok();
        if let Err(e) = write_one(&path, bytes) {
            for (file, old) in done {
                if let Some(old) = old {
                    let _ = write_one(&system.join(file.name()), &old);
                }
            }
            return Err(e);
        }
        done.push((*file, old));
    }
    Ok(())
}

fn write_one(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        return Err(io::Error::other(format!(
            "{} is set to read-only. Turn that off in its Properties, then try again.",
            path.display()
        )));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut tmp = NamedTempFile::new_in(dir).map_err(|e| annotate(e, "write in", dir))?;
    tmp.write_all(bytes)
        .map_err(|e| annotate(e, "write", path))?;
    persist_over(finish(tmp)?, path).map_err(|e| annotate(e, "replace", path))
}

pub(super) fn load(system: &Path, file: IniFile) -> io::Result<IniDoc> {
    IniDoc::load(&system.join(file.name())).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            io::Error::other(format!(
                "{} isn't there yet. Start UT2004 once and close it, then try again.",
                file.name()
            ))
        } else {
            e
        }
    })
}

/// Whether two values mean the same to the game: `True` and `true`, `0` and
/// `0.000000`.
fn same_value(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    a.eq_ignore_ascii_case(b)
        || matches!((a.parse::<f64>(), b.parse::<f64>()), (Ok(x), Ok(y)) if (x - y).abs() < 1e-7)
}

/// Sections an import reads. Everything else in a shared file (saved
/// passwords, server lists, whole mod configurations) is left out.
const IMPORT_SECTIONS: &[(IniFile, &str)] = &[
    (IniFile::Ut2004, "WinDrv.WindowsClient"),
    (IniFile::Ut2004, "D3DDrv.D3DRenderDevice"),
    (IniFile::Ut2004, "D3D9Drv.D3D9RenderDevice"),
    (IniFile::Ut2004, "D3D11Drv.D3D11RenderDevice"),
    (IniFile::Ut2004, "OpenGLDrv.OpenGLRenderDevice"),
    (IniFile::Ut2004, "ALAudio.ALAudioSubsystem"),
    (IniFile::Ut2004, "IpDrv.TcpNetDriver"),
    (IniFile::Ut2004, "Engine.LevelInfo"),
    (IniFile::User, "Engine.PlayerInput"),
    (IniFile::User, "Engine.Player"),
    (IniFile::User, "Engine.PlayerController"),
    (IniFile::User, "XGame.xPawn"),
];

/// Mods whose own sections an import also reads: brightskins, hitsounds and
/// scoreboards live there.
const IMPORT_MODS: &[&str] = &["3spn", "ws3spn", "utcomp"];

/// Keys that suit one player or monitor: an import leaves them out unless
/// asked for, and a preset, which is for everyone, should not set them.
#[must_use]
pub fn is_personal(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "sensitivity",
        "fov",
        "viewport",
        "refreshrate",
        "brightness",
        "contrast",
        "gamma",
        "volume",
        "invertmouse",
        "multiplier",
        "startupfullscreen",
        "adapternumber",
        "maxclientframerate",
        "charactername",
        "doubleclicktime",
        "voice",
        "announcer",
        "handedness",
    ]
    .iter()
    .any(|p| key.contains(p))
}

/// The settings an import takes from the files in `folder` (or its `System`
/// folder): those of [`IMPORT_SECTIONS`] and [`IMPORT_MODS`], without
/// anything [`refused_setting`] names, and without the personal ones unless
/// `personal`.
///
/// # Errors
///
/// Neither file is there, or one can't be read.
pub fn read_import(folder: &Path, personal: bool) -> io::Result<Vec<Setting>> {
    let folder = [folder.to_path_buf(), folder.join("System")]
        .into_iter()
        .find(|dir| IniFile::ALL.iter().any(|f| dir.join(f.name()).is_file()))
        .ok_or_else(|| io::Error::other("There is no UT2004.ini or User.ini in that folder."))?;
    let mut settings: Vec<Setting> = Vec::new();
    for file in IniFile::ALL {
        let path = folder.join(file.name());
        if !path.is_file() {
            continue;
        }
        if fs::metadata(&path)?.len() > MAX_IMPORT_BYTES {
            return Err(io::Error::other(format!(
                "{} is too large to be a settings file.",
                path.display()
            )));
        }
        let doc = IniDoc::parse(&fs::read(&path).map_err(|e| annotate(e, "read", &path))?);
        let mut seen = std::collections::HashSet::new();
        for section in doc.section_names() {
            let lower = section.to_ascii_lowercase();
            let wanted = IMPORT_SECTIONS
                .iter()
                .any(|(f, s)| *f == file && s.eq_ignore_ascii_case(section))
                || IMPORT_MODS.iter().any(|m| lower.starts_with(m));
            if !wanted || !seen.insert(lower) {
                continue;
            }
            let mut keys = std::collections::HashSet::new();
            for (key, _) in doc.entries(section) {
                if !keys.insert(key.to_ascii_lowercase())
                    || refused_setting(section, key).is_some()
                    || (!personal && is_personal(key))
                {
                    continue;
                }
                settings.push(Setting {
                    file,
                    section: section.to_string(),
                    key: key.to_string(),
                    values: doc
                        .get_all(section, key)
                        .into_iter()
                        .map(String::from)
                        .collect(),
                });
            }
        }
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(ut2004: &str, user: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("game/System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("UT2004.ini"), ut2004).unwrap();
        fs::write(system.join("User.ini"), user).unwrap();
        dir
    }

    fn set(file: IniFile, section: &str, key: &str, values: &[&str]) -> Setting {
        Setting {
            file,
            section: section.into(),
            key: key.into(),
            values: values.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn a_renderer_the_game_lacks_is_left_out() {
        let dir = game("[Engine.Engine]\nRenderDevice=D3DDrv.D3DRenderDevice\n", "");
        let system = dir.path().join("game/System");
        let wanted = [set(
            IniFile::Ut2004,
            "Engine.Engine",
            "RenderDevice",
            &["D3D9Drv.D3D9RenderDevice"],
        )];
        assert!(diff(&system, &wanted).unwrap().is_empty());
        fs::write(system.join("D3D9Drv.dll"), "").unwrap();
        assert_eq!(diff(&system, &wanted).unwrap().len(), 1);
    }

    #[test]
    fn applies_only_what_differs_and_keeps_the_rest() {
        let ini = "[WinDrv.WindowsClient]\r\nDecals=True\r\nGamma=1.2\r\n\r\n[IpDrv.MasterServerLink]\r\nMasterServerList=a\r\nMasterServerList=b\r\n";
        let dir = game(ini, "[Engine.PlayerInput]\r\nMouseSmoothingMode=0\r\n");
        let (root, backups) = (dir.path().join("game"), dir.path().join("backups"));
        let wanted = [
            set(
                IniFile::Ut2004,
                "WinDrv.WindowsClient",
                "Decals",
                &["False"],
            ),
            set(
                IniFile::Ut2004,
                "IpDrv.MasterServerLink",
                "MasterServerList",
                &["c", "d", "e"],
            ),
            set(
                IniFile::User,
                "Engine.PlayerInput",
                "MouseSmoothingMode",
                &["0.000"],
            ),
        ];
        assert_eq!(apply(&root, &wanted, &backups, "test").unwrap(), 2);
        assert_eq!(
            fs::read_to_string(root.join("System/UT2004.ini")).unwrap(),
            "[WinDrv.WindowsClient]\r\nDecals=False\r\nGamma=1.2\r\n\r\n[IpDrv.MasterServerLink]\r\nMasterServerList=c\r\nMasterServerList=d\r\nMasterServerList=e\r\n"
        );
        assert_eq!(backup::list(&backups).len(), 1);
        // Again: nothing to do, no second backup.
        assert_eq!(apply(&root, &wanted, &backups, "test").unwrap(), 0);
        assert_eq!(backup::list(&backups).len(), 1);
    }

    #[test]
    fn a_read_only_second_file_leaves_the_first_as_it_was() {
        let dir = game("[A]\r\nx=1\r\n", "[B]\r\ny=1\r\n");
        let root = dir.path().join("game");
        let user = root.join("System/User.ini");
        let mut perm = fs::metadata(&user).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&user, perm.clone()).unwrap();
        let wanted = [
            set(IniFile::Ut2004, "A", "x", &["2"]),
            set(IniFile::User, "B", "y", &["2"]),
        ];
        let failed = apply(&root, &wanted, &dir.path().join("backups"), "test");
        assert!(failed.unwrap_err().to_string().contains("read-only"));
        assert_eq!(
            fs::read_to_string(root.join("System/UT2004.ini")).unwrap(),
            "[A]\r\nx=1\r\n"
        );
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(&user, perm).unwrap();
    }

    #[test]
    fn full_screen_changes_only_its_own_line() {
        let (tmp, backups) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let system = tmp.path().join("System");
        fs::create_dir(&system).unwrap();
        let ini = "[WinDrv.WindowsClient]\r\nStartupFullscreen=False\r\nX=1\r\n[SDLDrv.SDLClient]\r\nStartupFullscreen=False\r\n";
        fs::write(system.join("UT2004.ini"), ini).unwrap();
        fs::write(system.join("User.ini"), "").unwrap();
        let on = [full_screen(true)];
        assert_eq!(diff(&system, &on).unwrap().len(), 1);
        assert_eq!(apply(tmp.path(), &on, backups.path(), "test").unwrap(), 1);
        assert!(diff(&system, &on).unwrap().is_empty());
        assert_eq!(
            fs::read_to_string(system.join("UT2004.ini")).unwrap(),
            ini.replacen("False", "True", 1)
        );
    }

    #[test]
    fn an_import_leaves_out_secrets_binds_and_personal_values() {
        let dir = game(
            "[Engine.Engine]\nSavedPasswords=(Server=\"1.1.1.1\",Password=\"x\")\nRenderDevice=Evil.Dev\n[WinDrv.WindowsClient]\nDecals=False\nBrightness=0.9\nMouseInputClass=WinDrv.Raw\n[Engine.GameEngine]\nServerPackages=Evil\n",
            "[DefaultPlayer]\nName=someone\n[Engine.PlayerController]\nStatsPassword=x\nDefaultFOV=100\nbLandingShake=False\n[Engine.Input]\nF1=suicide\n[WS3SPN_V21.Misc_Player]\nbUseBrightskins=True\n",
        );
        let folder = dir.path().join("game");
        let keys = |personal| -> Vec<String> {
            read_import(&folder, personal)
                .unwrap()
                .into_iter()
                .map(|s| s.key)
                .collect()
        };
        assert_eq!(keys(false), ["Decals", "bLandingShake", "bUseBrightskins"]);
        assert_eq!(
            keys(true),
            [
                "Decals",
                "Brightness",
                "DefaultFOV",
                "bLandingShake",
                "bUseBrightskins"
            ]
        );
    }
}
