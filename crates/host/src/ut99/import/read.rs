//! Reading the settings files of another UT99 folder, the way the game reads
//! them. The folder is only ever read.
//!
//! - The player picks the UT99 folder `F` itself, the one with `System`
//!   inside, and only that folder. The three files are looked
//!   up in `F/System`, then in `F/System64`, matching names without regard
//!   to ASCII case. A folder counts as UT99's when it has
//!   `UnrealTournament.ini`, or a `User.ini` with a `[Botpack.` section.
//!   A `System` folder picked by itself, or any other folder, is refused
//!   with a sentence saying which folder to pick.
//! - `F` must not be the launcher's install root or inside it.
//! - Everything read from it (these files, packs, the renderer's binary)
//!   must be inside `F` after links are resolved; a link that leads out of
//!   it is not followed.
//! - Each file must be a regular file of at most [`MAX_FILE_BYTES`]. It is
//!   opened once and read through that handle; the bytes read are what the
//!   scan's digest covers.
//! - Text: UTF-16 LE with a byte order mark must decode completely, as must
//!   UTF-8 after a byte order mark; other bytes are read as UTF-8 when they
//!   are, and otherwise as one character per byte (a code page that is not
//!   known, so no value with a byte above 0x7F is brought over). A NUL is
//!   not text. A file of fewer than [`MIN_CHARS`] characters is read as
//!   empty, as the game does.
//! - Lines end at CR, LF or CRLF; a section seen twice is one section; a key
//!   is everything before the first `=`, so `Key =1` is not `Key`; the last
//!   line of a key wins ([`OldFile::get`]).

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::ut99::ini::IniDoc;
use crate::ut99::preset::SettingsFile;

/// The largest settings file read (real ones are 10 to 100 KB).
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// A file with fewer characters is empty to the game.
pub const MIN_CHARS: usize = 6;

/// Why a file of the other folder was not read. Its groups are then not
/// offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unread {
    /// Larger than [`MAX_FILE_BYTES`].
    TooLarge,
    /// Not a regular file, or the read failed; the reason.
    Failed(String),
    /// A byte order mark whose text does not decode, or a NUL.
    NotText,
}

impl Unread {
    /// What the tab says about `file` of a source read as `from`.
    #[must_use]
    pub fn sentence(&self, file: SettingsFile, from: Source) -> String {
        let name = file.name();
        let picked = from.picked();
        match self {
            Self::TooLarge => {
                format!("{name} in {picked} is left out: it is larger than 1 MB.")
            }
            Self::Failed(reason) => {
                format!("{name} in {picked} is left out: the launcher couldn't read it ({reason}).")
            }
            Self::NotText => {
                format!("{name} in {picked} is left out: it isn't a valid text file.")
            }
        }
    }
}

/// What the player picked to import from, for the sentences that name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A UT99 folder.
    Folder,
    /// A folder unpacked from an export file ([`super::unpack`]): it has a
    /// [`super::export::MARKER`] of a known format at its top. The marker
    /// tags the layout only; it proves nothing about where the files came
    /// from.
    Export,
}

impl Source {
    /// "the folder you picked" or "the file you picked".
    #[must_use]
    pub const fn picked(self) -> &'static str {
        match self {
            Self::Folder => "the folder you picked",
            Self::Export => "the file you picked",
        }
    }

    /// "this install" or "this file": where the settings came from.
    #[must_use]
    pub const fn this(self) -> &'static str {
        match self {
            Self::Folder => "this install",
            Self::Export => "this file",
        }
    }
}

/// One settings file of the other folder, read.
#[derive(Debug, Clone)]
pub struct OldFile {
    /// Which file.
    pub file: SettingsFile,
    /// The file as parsed; empty for a file under [`MIN_CHARS`].
    pub doc: IniDoc,
    /// Neither UTF-16 nor UTF-8: a value with a character above U+007F
    /// can't be carried safely.
    pub single_byte: bool,
}

impl OldFile {
    /// The value the game reads for `key` in `section`: the last `key` line
    /// across every `section` header, without its trailing spaces and then
    /// without one pair of double quotes around it.
    #[must_use]
    pub fn get(&self, section: &str, key: &str) -> Option<String> {
        get(&self.doc, section, key)
    }
}

/// The value the game reads for `key` in `section` of `doc` (see
/// [`OldFile::get`]).
#[must_use]
pub fn get(doc: &IniDoc, section: &str, key: &str) -> Option<String> {
    doc.entries(section)
        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
        .last()
        .map(|(_, v)| as_game_reads(v).to_string())
}

/// `value` as the game reads it: trailing spaces off, then one pair of
/// double quotes around it.
#[must_use]
pub fn as_game_reads(value: &str) -> &str {
    let value = value.trim_end_matches([' ', '\t']);
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

/// The other folder, read.
#[derive(Debug, Clone)]
pub struct OldFolder {
    /// The folder the player picked.
    pub picked: PathBuf,
    /// What the list and the import's record call it: the folder as picked,
    /// or, for a folder unpacked from an export file, the folder's own name,
    /// which is the export file's name ([`super::unpack`]).
    pub source: String,
    /// A folder or an unpacked export file.
    pub from: Source,
    /// For an export file: the renderer builds its marker names, as
    /// (renderer package, ACE's name of the build). Unchecked text; the
    /// look takes only names of its own table ([`super::look`]).
    pub renderers: Vec<(String, String)>,
    /// The folder the files were found in (`System` or `System64` of
    /// `root`).
    pub system: PathBuf,
    /// The UT99 folder picked, holding the game's `Textures`, `Sounds` and
    /// `Demos`.
    pub root: PathBuf,
    /// `root` with links resolved: nothing outside it is read.
    pub boundary: PathBuf,
    /// The files read, in [`SettingsFile::ALL`] order.
    pub files: Vec<OldFile>,
    /// The files there that were not read, and why.
    pub unread: Vec<(SettingsFile, Unread)>,
    /// SHA-256 over what was read of the three files, as hex.
    pub digest: String,
}

impl OldFolder {
    /// The file `file`, when it was read.
    #[must_use]
    pub fn file(&self, file: SettingsFile) -> Option<&OldFile> {
        self.files.iter().find(|f| f.file == file)
    }
}

/// Why the other folder can't be used. Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderError {
    /// Not a UT99 folder.
    NoSettings,
    /// A `System` folder: its UT99 folder is the one to pick.
    SystemFolder,
    /// A Linux install, whose settings are in `~/.utpg/System`.
    LinuxInstall,
    /// It is the launcher's own install or inside it.
    OwnInstall,
    /// It can't be listed.
    Unreadable(String),
}

impl FolderError {
    /// What the tab says.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::NoSettings => {
                "That folder isn't a UT99 folder. Pick the one that has the System folder inside it.".into()
            }
            Self::SystemFolder => {
                "Pick the UT99 folder itself, the one that has the System folder inside it.".into()
            }
            Self::LinuxInstall => "A Linux install keeps its settings in the .utpg folder in your home folder. Pick that folder.".into(),
            Self::OwnInstall => "That's this launcher's own UT99. Pick your other UT99 folder.".into(),
            Self::Unreadable(reason) => format!("Couldn't read that folder: {reason}."),
        }
    }
}

/// The entry of `dir` named `name` in any ASCII case, as spelled on disk.
pub(crate) fn find_in(dir: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
        {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

/// `path` with links and `..` resolved, or as given when that fails.
fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Read the settings of the UT99 folder `picked` (see the module docs).
/// `install_root` is the launcher's own install root, which is refused.
///
/// # Errors
///
/// [`FolderError`] when the folder can't be used.
pub fn read_folder(picked: &Path, install_root: &Path) -> Result<OldFolder, FolderError> {
    let picked_real = resolved(picked);
    let root_real = resolved(install_root);
    if picked_real.starts_with(&root_real) {
        return Err(FolderError::OwnInstall);
    }
    if !picked_real.is_dir() {
        return Err(FolderError::Unreadable("it isn't a folder".into()));
    }
    let unreadable = |e: io::Error| FolderError::Unreadable(e.to_string());
    for name in ["System", "System64"] {
        let Some(dir) = find_in(picked, name).map_err(unreadable)? else {
            continue;
        };
        let dir_real = resolved(&dir);
        if !dir_real.is_dir() || !dir_real.starts_with(&picked_real) {
            continue;
        }
        if dir_real.starts_with(&root_real) {
            return Err(FolderError::OwnInstall);
        }
        let mut found = Vec::new();
        for file in SettingsFile::ALL {
            if let Some(path) = find_in(&dir, file.name()).map_err(unreadable)? {
                found.push((file, path));
            }
        }
        if found.is_empty() {
            continue;
        }
        let mut files = Vec::new();
        let mut unread = Vec::new();
        let mut hasher = Sha256::new();
        for file in SettingsFile::ALL {
            hasher.update(file.name().as_bytes());
            let Some((_, path)) = found.iter().find(|(f, _)| *f == file) else {
                hasher.update(b"\0absent\0");
                continue;
            };
            match read_limited(path, &picked_real) {
                Ok(bytes) => {
                    hasher.update((bytes.len() as u64).to_le_bytes());
                    hasher.update(&bytes);
                    match parse(&bytes) {
                        Ok((doc, single_byte)) => files.push(OldFile {
                            file,
                            doc,
                            single_byte,
                        }),
                        Err(why) => unread.push((file, why)),
                    }
                }
                Err(why) => {
                    hasher.update(b"\0unread\0");
                    unread.push((file, why));
                }
            }
        }
        // A section name may hold any character (`[ProfileÉquipe]`): the
        // prefix is compared by bytes, never by slicing the text at a byte
        // that can fall inside a character.
        let is_ut99 = files.iter().any(|f| match f.file {
            SettingsFile::UnrealTournament => true,
            SettingsFile::User => f.doc.section_names().any(|s| {
                s.as_bytes()
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"Botpack."))
            }),
            SettingsFile::InstaGibPlus => false,
        }) || unread
            .iter()
            .any(|(f, _)| *f == SettingsFile::UnrealTournament);
        if !is_ut99 {
            continue;
        }
        let marker = export_marker(picked, &picked_real);
        let (from, renderers) = match marker {
            Some(renderers) => (Source::Export, renderers),
            None => (Source::Folder, Vec::new()),
        };
        let source = match picked.file_name() {
            Some(name) if from == Source::Export => name.to_string_lossy().into_owned(),
            _ => picked.display().to_string(),
        };
        return Ok(OldFolder {
            picked: picked.to_path_buf(),
            source,
            from,
            renderers,
            system: dir,
            root: picked.to_path_buf(),
            boundary: picked_real,
            files,
            unread,
            digest: hex(&hasher.finalize()),
        });
    }
    let has = |name: &str| matches!(find_in(picked, name), Ok(Some(_)));
    if has("UnrealTournament.ini") || has("User.ini") {
        Err(FolderError::SystemFolder)
    } else if looks_like_linux(picked) {
        Err(FolderError::LinuxInstall)
    } else {
        Err(FolderError::NoSettings)
    }
}

/// The most renderer entries taken from a marker, and the longest name.
const MAX_MARKER_RENDERERS: usize = 16;
const MAX_MARKER_TEXT: usize = 128;

/// The renderer builds the [`super::export::MARKER`] at the top of `picked`
/// names, when it is a marker of a known format; `None` otherwise. An entry
/// that isn't a plain name and text is passed over, so one malformed entry
/// costs only its own renderer. The marker proves nothing about where the
/// files came from.
fn export_marker(picked: &Path, inside: &Path) -> Option<Vec<(String, String)>> {
    let path = picked.join(super::export::MARKER);
    if !crate::ut99::links::kind(&path).is_ok_and(|k| k == crate::ut99::links::Kind::File) {
        return None;
    }
    let value: serde_json::Value =
        serde_json::from_slice(&read_limited(&path, inside).ok()?).ok()?;
    if value.get("format")?.as_u64()? != u64::from(super::export::FORMAT) {
        return None;
    }
    let renderers = value
        .get("renderers")
        .and_then(serde_json::Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .filter(|(k, v)| k.len() <= MAX_MARKER_TEXT && v.len() <= MAX_MARKER_TEXT)
                .take(MAX_MARKER_RENDERERS)
                .collect()
        })
        .unwrap_or_default();
    Some(renderers)
}

/// A Linux install: the native game program in `System` or `System64`.
fn looks_like_linux(picked: &Path) -> bool {
    let has = |dir: &Path, name: &str| matches!(find_in(dir, name), Ok(Some(_)));
    has(picked, "System64")
        || ["System", "."].iter().any(|d| {
            let dir = picked.join(d);
            has(&dir, "ut-bin") || has(&dir, "ut-bin-amd64") || has(&dir, "ucc-bin")
        })
}

/// Lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The bytes of the regular file at `path`, inside `inside` once links are
/// resolved, read through one handle, at most [`MAX_FILE_BYTES`]. Anything
/// else is refused before it is opened (a pipe would block the open) and
/// again through the handle.
fn read_limited(path: &Path, inside: &Path) -> Result<Vec<u8>, Unread> {
    let failed = |e: io::Error| Unread::Failed(e.to_string());
    let not_a_file = || Unread::Failed("it isn't a file".into());
    let real = fs::canonicalize(path).map_err(failed)?;
    if !real.starts_with(inside) {
        return Err(Unread::Failed(
            "it is a link to a file outside the folder you picked".into(),
        ));
    }
    if !fs::metadata(&real).map_err(failed)?.is_file() {
        return Err(not_a_file());
    }
    let file = File::open(&real).map_err(failed)?;
    if !file.metadata().map_err(failed)?.is_file() {
        return Err(not_a_file());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Unread::TooLarge);
    }
    Ok(bytes)
}

/// Parse `bytes` (see the module docs). Returns the document and whether
/// it was read one character per byte.
pub(crate) fn parse(bytes: &[u8]) -> Result<(IniDoc, bool), Unread> {
    let utf16 = bytes.starts_with(&[0xFF, 0xFE]);
    let utf8_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    if !utf16 && bytes.contains(&0) {
        return Err(Unread::NotText);
    }
    let doc = IniDoc::parse(bytes);
    if doc.is_undecodable() {
        return Err(Unread::NotText);
    }
    let single_byte = !utf16 && !utf8_bom && std::str::from_utf8(bytes).is_err();
    let text = doc.to_bytes();
    let chars = if utf16 {
        (text.len().saturating_sub(2)) / 2
    } else if single_byte {
        text.len()
    } else {
        String::from_utf8_lossy(&text)
            .trim_start_matches('\u{feff}')
            .chars()
            .count()
    };
    if utf16 {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|u| u16::from_le_bytes([u[0], u[1]]))
            .collect();
        if units.contains(&0) {
            return Err(Unread::NotText);
        }
    }
    if chars < MIN_CHARS {
        return Ok((IniDoc::parse(b""), single_byte));
    }
    Ok((doc, single_byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        let mut out = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    struct Folders {
        _dir: tempfile::TempDir,
        old: PathBuf,
        install: PathBuf,
    }

    fn folders() -> Folders {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("OldUT");
        let install = dir.path().join("Launcher");
        fs::create_dir_all(old.join("System")).unwrap();
        fs::create_dir_all(install.join("game/System")).unwrap();
        Folders {
            _dir: dir,
            old,
            install,
        }
    }

    const USER: &str = "[Botpack.ChallengeHUD]\r\nOpacity=10\r\n";

    #[test]
    fn files_are_found_in_system_in_any_case() {
        let f = folders();
        fs::write(f.old.join("System/USER.INI"), USER).unwrap();
        let read = read_folder(&f.old, &f.install).unwrap();
        assert_eq!(read.files.len(), 1);
        assert_eq!(read.root, f.old);
        assert_eq!(read.boundary, fs::canonicalize(&f.old).unwrap());
        assert_eq!(
            read.files[0]
                .get("botpack.challengehud", "OPACITY")
                .as_deref(),
            Some("10")
        );
    }

    #[test]
    fn only_the_ut99_folder_itself_may_be_picked() {
        let f = folders();
        fs::write(f.old.join("System/User.ini"), USER).unwrap();
        // Its System folder: the sentence says which folder to pick.
        let err = read_folder(&f.old.join("System"), &f.install).unwrap_err();
        assert_eq!(err, FolderError::SystemFolder);
        assert_eq!(
            err.sentence(),
            "Pick the UT99 folder itself, the one that has the System folder inside it."
        );
        // A folder above it, or any other folder.
        let err = read_folder(f.old.parent().unwrap(), &f.install).unwrap_err();
        assert_eq!(err, FolderError::NoSettings);
        assert_eq!(
            err.sentence(),
            "That folder isn't a UT99 folder. Pick the one that has the System folder inside it."
        );
        // A 469f tree with only System64 settings.
        fs::remove_file(f.old.join("System/User.ini")).unwrap();
        fs::create_dir(f.old.join("System64")).unwrap();
        fs::write(f.old.join("System64/User.ini"), USER).unwrap();
        let read = read_folder(&f.old, &f.install).unwrap();
        assert!(read.system.ends_with("System64"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_picked_folder_is_not_followed() {
        let f = folders();
        let outside = f.old.parent().unwrap().join("elsewhere.ini");
        fs::write(&outside, "[URL]\r\nMap=Secret\r\n").unwrap();
        fs::write(f.old.join("System/User.ini"), USER).unwrap();
        std::os::unix::fs::symlink(&outside, f.old.join("System/UnrealTournament.ini")).unwrap();
        let read = read_folder(&f.old, &f.install).unwrap();
        assert!(read.file(SettingsFile::UnrealTournament).is_none());
        assert!(matches!(
            read.unread[..],
            [(SettingsFile::UnrealTournament, Unread::Failed(_))]
        ));
        // A System folder that is a link out of it isn't used either.
        let other = f.old.parent().unwrap().join("OtherSystem");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("User.ini"), USER).unwrap();
        let linked = f.old.parent().unwrap().join("Linked");
        fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(&other, linked.join("System")).unwrap();
        assert_eq!(
            read_folder(&linked, &f.install).unwrap_err(),
            FolderError::NoSettings
        );
    }

    #[test]
    fn a_folder_without_settings_is_refused_and_a_linux_one_says_where_to_look() {
        let f = folders();
        assert_eq!(
            read_folder(&f.old, &f.install).unwrap_err(),
            FolderError::NoSettings
        );
        fs::write(f.old.join("System/ut-bin"), b"").unwrap();
        assert_eq!(
            read_folder(&f.old, &f.install).unwrap_err(),
            FolderError::LinuxInstall
        );
        // A User.ini of another game (no Botpack section) is not UT99's.
        fs::write(
            f.old.join("System/User.ini"),
            "[Engine.Input]\r\nF=Fire\r\n",
        )
        .unwrap();
        fs::remove_file(f.old.join("System/ut-bin")).unwrap();
        assert_eq!(
            read_folder(&f.old, &f.install).unwrap_err(),
            FolderError::NoSettings
        );
    }

    #[test]
    fn the_install_root_and_anything_inside_it_are_refused() {
        let f = folders();
        fs::write(f.install.join("game/System/User.ini"), USER).unwrap();
        for picked in [
            f.install.clone(),
            f.install.join("game"),
            f.install.join("game/System"),
        ] {
            assert_eq!(
                read_folder(&picked, &f.install).unwrap_err(),
                FolderError::OwnInstall
            );
        }
    }

    #[test]
    fn the_size_limit_is_inclusive() {
        let f = folders();
        let mut body = USER.as_bytes().to_vec();
        body.resize(MAX_FILE_BYTES as usize, b' ');
        fs::write(f.old.join("System/UnrealTournament.ini"), &body).unwrap();
        let read = read_folder(&f.old, &f.install).unwrap();
        assert!(read.unread.is_empty());
        body.push(b' ');
        fs::write(f.old.join("System/UnrealTournament.ini"), &body).unwrap();
        let read = read_folder(&f.old, &f.install).unwrap();
        assert_eq!(
            read.unread,
            [(SettingsFile::UnrealTournament, Unread::TooLarge)]
        );
        assert!(read.files.is_empty());
    }

    #[test]
    fn a_directory_named_like_a_settings_file_is_not_read() {
        let f = folders();
        fs::create_dir(f.old.join("System/User.ini")).unwrap();
        fs::write(
            f.old.join("System/UnrealTournament.ini"),
            "[URL]\r\nMap=X\r\n",
        )
        .unwrap();
        let read = read_folder(&f.old, &f.install).unwrap();
        assert!(read.file(SettingsFile::User).is_none());
        assert!(matches!(
            read.unread[..],
            [(SettingsFile::User, Unread::Failed(_))]
        ));
    }

    #[test]
    fn a_short_file_is_empty() {
        let (doc, _) = parse(b"[A]\nB").unwrap();
        assert_eq!(doc.section_names().count(), 0);
        let (doc, _) = parse(b"[A]\nB=1").unwrap();
        assert_eq!(get(&doc, "A", "B").as_deref(), Some("1"));
    }

    #[test]
    fn utf16_with_bom_is_read_and_broken_utf16_is_refused() {
        let (doc, single) = parse(&utf16("[Engine.HUD]\r\nHudMode=2\r\n")).unwrap();
        assert!(!single);
        assert_eq!(get(&doc, "Engine.HUD", "HudMode").as_deref(), Some("2"));
        let mut odd = utf16("[Engine.HUD]\r\nHudMode=2\r\n");
        odd.push(b'x');
        assert_eq!(parse(&odd).unwrap_err(), Unread::NotText);
        let mut lone = utf16("[Engine.HUD]\r\nHudMode=");
        lone.extend_from_slice(&0xD800u16.to_le_bytes());
        assert_eq!(parse(&lone).unwrap_err(), Unread::NotText);
    }

    #[test]
    fn utf8_with_bom_is_read_and_a_nul_is_refused() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"[Engine.HUD]\r\nHudMode=1\r\n");
        let (doc, single) = parse(&bytes).unwrap();
        assert!(!single);
        assert_eq!(get(&doc, "Engine.HUD", "HudMode").as_deref(), Some("1"));
        assert_eq!(
            parse(b"[Engine.HUD]\r\nHud\0Mode=1\r\n").unwrap_err(),
            Unread::NotText
        );
    }

    #[test]
    fn a_single_byte_file_is_read_one_character_per_byte() {
        let (doc, single) = parse(b"[DefaultPlayer]\r\nName=J\xF6rg\r\n").unwrap();
        assert!(single);
        assert_eq!(
            get(&doc, "DefaultPlayer", "Name").as_deref(),
            Some("J\u{f6}rg")
        );
    }

    #[test]
    fn the_game_reading_rules_hold() {
        // A bare CR ends a line, so the header after it is a header.
        let (doc, _) = parse(b"[A]\rK=1\r[B]\rK=2\r\n").unwrap();
        assert_eq!(get(&doc, "B", "K").as_deref(), Some("2"));
        assert_eq!(get(&doc, "A", "K").as_deref(), Some("1"));
        // A section twice is one section; a key twice gives the last.
        let (doc, _) = parse(b"[A]\r\nK=1\r\nL=x\r\n[B]\r\n[a]\r\nK=3\r\n").unwrap();
        assert_eq!(get(&doc, "A", "K").as_deref(), Some("3"));
        assert_eq!(get(&doc, "A", "L").as_deref(), Some("x"));
        // `Key =1` is the key `Key `, not `Key`.
        let (doc, _) = parse(b"[A]\r\nKey =1\r\n").unwrap();
        assert_eq!(get(&doc, "A", "Key"), None);
        // Trailing spaces go, then one pair of quotes.
        let (doc, _) = parse(b"[A]\r\nK=\"a b\"  \r\nQ=\"\"x\"\"\r\n").unwrap();
        assert_eq!(get(&doc, "A", "K").as_deref(), Some("a b"));
        assert_eq!(get(&doc, "A", "Q").as_deref(), Some("\"x\""));
    }

    #[test]
    fn reading_changes_nothing_in_the_other_folder() {
        let f = folders();
        let path = f.old.join("System/User.ini");
        fs::write(&path, USER).unwrap();
        let before = (
            fs::read(&path).unwrap(),
            fs::metadata(&path).unwrap().modified().unwrap(),
        );
        let first = read_folder(&f.old, &f.install).unwrap();
        let second = read_folder(&f.old, &f.install).unwrap();
        assert_eq!(first.digest, second.digest);
        let after = (
            fs::read(&path).unwrap(),
            fs::metadata(&path).unwrap().modified().unwrap(),
        );
        assert_eq!(before, after);
        assert_eq!(fs::read_dir(f.old.join("System")).unwrap().count(), 1);
    }

    #[test]
    fn the_digest_follows_the_bytes() {
        let f = folders();
        let path = f.old.join("System/User.ini");
        fs::write(&path, USER).unwrap();
        let first = read_folder(&f.old, &f.install).unwrap().digest;
        fs::write(&path, format!("{USER}Opacity=11\r\n")).unwrap();
        assert_ne!(read_folder(&f.old, &f.install).unwrap().digest, first);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_install_is_refused() {
        let f = folders();
        fs::write(f.install.join("game/System/User.ini"), USER).unwrap();
        let link = f.old.parent().unwrap().join("link");
        std::os::unix::fs::symlink(f.install.join("game"), &link).unwrap();
        assert_eq!(
            read_folder(&link, &f.install).unwrap_err(),
            FolderError::OwnInstall
        );
    }
}
