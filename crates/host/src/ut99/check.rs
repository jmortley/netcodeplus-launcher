//! The UT99 tab's settings check: which of the settings PG checks differ in
//! the player's own ini files from PG's preset.
//!
//! The list comes from the preset's settings index (the JSON file the signed
//! manifest names as a build's `preset_settings`): every setting the preset
//! sets, with the text PG wrote for players; the ones marked `check` are the
//! ones compared here. It is downloaded from an untrusted host like every
//! other file; the digest the manifest signs is what makes it trusted.
//!
//! The launcher never changes a value here: it only says what differs. The
//! player's files are read fresh on every check.
//!
//! # How values are compared ([`same`])
//!
//! As the game reads them: spaces around the value do not count (a value in
//! double quotes is already the text inside them, as [`IniDoc::get_all`]
//! reads it, like the game's `FConfigFile::Read`). `True` and `False` match
//! in any case. Two numbers match by value (`1.0` and `1.000000`). Anything
//! else must match exactly.
//!
//! # Which settings apply ([`check`])
//!
//! - A renderer's section only for the renderer the game uses now: all three
//!   renderer lines of `[Engine.Engine]` name it and it is one the tab
//!   offers. Otherwise no renderer section is checked and that is one flag
//!   ([`Flag::Renderer`]).
//! - `[WinDrv.WindowsClient]` only in the Windows launcher,
//!   `[SDLDrv.SDLClient]` only in the Linux launcher ([`Client`]): the
//!   game reads the one of the system it runs on.
//! - Every other checked setting always.
//!
//! # A setting the player's file does not have
//!
//! The game then uses its own built-in value: it reads only the player's
//! file, never `Default.ini`, for a missing key. That value is known only when
//! the index names it (`game_default`, the value the game wrote on its first
//! start for a key OldUnreal's file lacks). With it, a different value is
//! [`Flag::NotSet`]; without it the setting is left out, never guessed.

use std::io;
use std::path::Path;

use ncp_manifest::ut99::Artifact;
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::ini::IniDoc;
use super::preset::SettingsFile;
use super::tune::{self, GameSettings, Renderer};

/// The most the launcher downloads for the settings index, whatever the
/// manifest says. It is about 290 KB in December 2026.
pub const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;

/// The settings index schema this launcher reads.
const INDEX_SCHEMA: u32 = 1;

/// The Windows game's window and input section.
const WINDOWS_CLIENT: &str = "WinDrv.WindowsClient";

/// The Linux game's window and input section.
const SDL_CLIENT: &str = "SDLDrv.SDLClient";

/// Why the settings index can't be used.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IndexError {
    /// The manifest names no settings index for the installed build.
    #[error("PG has no settings list for this game version yet")]
    NotPublished,

    /// The manifest names a larger file than [`MAX_INDEX_BYTES`], or the
    /// host sent more than the manifest names.
    #[error("PG's settings list is larger than {max} bytes")]
    TooLarge {
        /// The most that was allowed.
        max: u64,
    },

    /// The download is shorter than the manifest says.
    #[error("PG's settings list has {actual} bytes, the signed manifest says {expected}")]
    SizeMismatch {
        /// The size the manifest names.
        expected: u64,
        /// The size that arrived.
        actual: u64,
    },

    /// The download is not the file the manifest signs.
    #[error("PG's settings list does not match the signed manifest")]
    DigestMismatch,

    /// The file matches its digest but is not a settings index this launcher
    /// reads.
    #[error("PG's settings list can't be read: {0}")]
    Malformed(String),

    /// The index belongs to another build or another preset than the one the
    /// manifest names with it.
    #[error("PG's settings list belongs to another game version or preset")]
    OtherPreset,
}

/// The index entry to download and the most bytes to accept for it: the
/// size the manifest names, refused outright above [`MAX_INDEX_BYTES`].
///
/// # Errors
///
/// [`IndexError::NotPublished`] without an entry, [`IndexError::TooLarge`]
/// for an entry over the limit.
pub fn download_limit(index: Option<&Artifact>) -> Result<(&Artifact, u64), IndexError> {
    let index = index.ok_or(IndexError::NotPublished)?;
    if index.size_bytes > MAX_INDEX_BYTES {
        return Err(IndexError::TooLarge {
            max: MAX_INDEX_BYTES,
        });
    }
    Ok((index, index.size_bytes))
}

/// Check downloaded bytes against the signed entry.
///
/// # Errors
///
/// [`IndexError::TooLarge`] / [`IndexError::SizeMismatch`] for a body of
/// another length than the entry's, [`IndexError::DigestMismatch`] for other
/// bytes.
pub fn verify(index: &Artifact, bytes: &[u8]) -> Result<(), IndexError> {
    let actual = bytes.len() as u64;
    if actual > index.size_bytes {
        return Err(IndexError::TooLarge {
            max: index.size_bytes,
        });
    }
    if actual != index.size_bytes {
        return Err(IndexError::SizeMismatch {
            expected: index.size_bytes,
            actual,
        });
    }
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    if &digest != index.sha256.as_bytes() {
        return Err(IndexError::DigestMismatch);
    }
    Ok(())
}

/// One setting PG checks, as the index names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The file it is in.
    pub file: SettingsFile,
    /// Its section, as the index spells it.
    pub section: String,
    /// Its key, as the index spells it.
    pub key: String,
    /// PG's value.
    pub value: String,
    /// PG's text for players about it, one entry per comment line.
    pub comment: Vec<String>,
    /// The value the game uses when the player's file lacks the key, when
    /// PG knows it.
    pub game_default: Option<String>,
}

#[derive(Deserialize)]
struct IndexDoc {
    schema: u32,
    build: String,
    #[serde(default)]
    preset_sha256: Option<String>,
    files: Vec<IndexFile>,
}

#[derive(Deserialize)]
struct IndexFile {
    file: String,
    sections: Vec<IndexSection>,
}

#[derive(Deserialize)]
struct IndexSection {
    section: String,
    settings: Vec<IndexSetting>,
}

#[derive(Deserialize)]
struct IndexSetting {
    key: String,
    value: String,
    #[serde(default)]
    comment: Vec<String>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    check: bool,
    #[serde(default)]
    game_default: Option<String>,
    #[serde(default)]
    force: Option<String>,
}

/// A setting the index marks as one the launcher keeps at PG's value (`"force"`). For
/// display and for keeping the launcher's built-in rules
/// ([`super::force::RULES`]) in step with the preset only: the launcher
/// never writes a value because the index says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForceMark {
    /// The file it is in.
    pub file: SettingsFile,
    /// Its section, as the index spells it.
    pub section: String,
    /// Its key, as the index spells it.
    pub key: String,
    /// The index's `force` value (`exact`, `at_most`).
    pub kind: String,
    /// PG's value.
    pub value: String,
}

/// A setting the preset sets, as the index names it: every one that is not
/// commented out, whether checked, forced or neither. The preset is stored
/// complete for player settings, so these are the keys the build reads in
/// the sections the preset has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    /// The file it is in.
    pub file: SettingsFile,
    /// Its section, as the index spells it.
    pub section: String,
    /// Its key, as the index spells it.
    pub key: String,
    /// PG's value.
    pub value: String,
}

/// What the launcher reads from a settings index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Index {
    /// The settings the check compares.
    pub checked: Vec<Checked>,
    /// The settings the index marks as kept at PG's value by the launcher.
    pub forced: Vec<ForceMark>,
    /// Every setting the preset sets ([`Known`]).
    pub known: Vec<Known>,
}

impl Index {
    /// The setting `key` of `section` in `file`, compared as the game
    /// compares names (ASCII case ignored).
    #[must_use]
    pub fn known(&self, file: SettingsFile, section: &str, key: &str) -> Option<&Known> {
        self.known.iter().find(|k| {
            k.file == file
                && k.section.eq_ignore_ascii_case(section)
                && k.key.eq_ignore_ascii_case(key)
        })
    }
}

/// The settings PG checks and the ones it marks as forced, read from a
/// verified index of the build `tag`. `preset` is the preset the manifest
/// names with the index: the index must say it belongs to it. A file the
/// launcher does not know is skipped, as is a commented-out setting line of
/// the preset. A setting the index marks `force`, or one a built-in rule
/// holds ([`super::force::governs`]), is never a checked one: the launcher
/// keeps those itself, so the check never lists them.
///
/// # Errors
///
/// [`IndexError::Malformed`] for JSON of another shape or schema,
/// [`IndexError::OtherPreset`] for an index of another build or preset.
pub fn parse_index(
    bytes: &[u8],
    tag: &str,
    preset: Option<&Sha256Digest>,
) -> Result<Index, IndexError> {
    let doc: IndexDoc =
        serde_json::from_slice(bytes).map_err(|e| IndexError::Malformed(e.to_string()))?;
    if doc.schema != INDEX_SCHEMA {
        return Err(IndexError::Malformed(format!(
            "schema {}, this launcher reads {INDEX_SCHEMA}",
            doc.schema
        )));
    }
    let preset_matches = match preset {
        None => true,
        Some(preset) => doc
            .preset_sha256
            .as_deref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(&preset.to_string())),
    };
    if doc.build != tag || !preset_matches {
        return Err(IndexError::OtherPreset);
    }
    let mut index = Index::default();
    let entries = doc
        .files
        .into_iter()
        .filter_map(|f| SettingsFile::from_name(&f.file).map(|file| (file, f.sections)))
        .flat_map(|(file, sections)| {
            sections.into_iter().flat_map(move |s| {
                let section = s.section;
                s.settings
                    .into_iter()
                    .filter(|e| !e.disabled)
                    .map(move |e| (file, section.clone(), e))
            })
        });
    for (file, section, e) in entries {
        index.known.push(Known {
            file,
            section: section.clone(),
            key: e.key.clone(),
            value: e.value.clone(),
        });
        if let Some(kind) = e.force {
            index.forced.push(ForceMark {
                file,
                section,
                key: e.key,
                kind,
                value: e.value,
            });
        } else if e.check && !super::force::governs(file, &section, &e.key) {
            index.checked.push(Checked {
                file,
                section,
                key: e.key,
                value: e.value,
                comment: e.comment,
                game_default: e.game_default,
            });
        }
    }
    Ok(index)
}

/// Which window and input section the game reads: the one of the system the
/// launcher runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// `[WinDrv.WindowsClient]`.
    Windows,
    /// `[SDLDrv.SDLClient]`.
    Linux,
    /// Neither is checked.
    Neither,
}

impl Client {
    /// The client section of the system this launcher was built for.
    #[must_use]
    pub fn this_system() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Neither
        }
    }
}

/// The player's three settings files, each `None` when the game has none.
#[derive(Debug, Clone, Default)]
pub struct PlayerFiles {
    /// `UnrealTournament.ini`.
    pub game: Option<IniDoc>,
    /// `User.ini`.
    pub user: Option<IniDoc>,
    /// `InstaGibPlus.ini`.
    pub instagibplus: Option<IniDoc>,
}

impl PlayerFiles {
    /// Read the three files from the game's `System` folder. A missing file
    /// is `None`.
    ///
    /// # Errors
    ///
    /// Any other I/O error reading one of them.
    pub fn load(system: &Path) -> io::Result<Self> {
        let read = |file: SettingsFile| match IniDoc::load(&system.join(file.name())) {
            Ok(doc) => Ok(Some(doc)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        Ok(Self {
            game: read(SettingsFile::UnrealTournament)?,
            user: read(SettingsFile::User)?,
            instagibplus: read(SettingsFile::InstaGibPlus)?,
        })
    }

    /// The parsed file `file`, `None` when the game has none.
    #[must_use]
    pub fn doc(&self, file: SettingsFile) -> Option<&IniDoc> {
        match file {
            SettingsFile::UnrealTournament => self.game.as_ref(),
            SettingsFile::User => self.user.as_ref(),
            SettingsFile::InstaGibPlus => self.instagibplus.as_ref(),
        }
    }

    /// The files the game has whose text does not decode
    /// ([`IniDoc::is_undecodable`]), in [`SettingsFile::ALL`] order. Such a
    /// file reads as empty, so nothing in it can be checked or kept: it is
    /// never reported as matching, and never written.
    #[must_use]
    pub fn damaged(&self) -> Vec<SettingsFile> {
        SettingsFile::ALL
            .into_iter()
            .filter(|&file| self.doc(file).is_some_and(IniDoc::is_undecodable))
            .collect()
    }
}

/// One thing the settings check found.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Flag {
    /// The player's file has the setting with another value than PG's.
    Differs {
        /// The file's name.
        file: &'static str,
        /// The section.
        section: String,
        /// The key.
        key: String,
        /// PG's text about the setting.
        comment: Vec<String>,
        /// Every value the file has for it, trimmed, in file order.
        yours: Vec<String>,
        /// PG's value.
        pg: String,
    },
    /// The player's file lacks the setting, and the value the game then
    /// uses differs from PG's.
    NotSet {
        /// The file's name.
        file: &'static str,
        /// The section.
        section: String,
        /// The key.
        key: String,
        /// PG's text about the setting.
        comment: Vec<String>,
        /// The value the game uses without it.
        game_uses: String,
        /// PG's value.
        pg: String,
    },
    /// The three renderer lines of `[Engine.Engine]` do not all name one
    /// renderer the tab offers, so no renderer's settings were checked.
    Renderer {
        /// `GameRenderDevice`, trimmed; `None` when absent.
        game: Option<String>,
        /// `WindowedRenderDevice`.
        windowed: Option<String>,
        /// `RenderDevice`.
        render: Option<String>,
    },
}

/// Which renderer sections a comparison covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The renderer the game uses now, as the tab's Settings check does.
    Active,
    /// Every renderer the tab offers ([`tune::RENDERERS`]): a section of
    /// one of them is checked whichever renderer the game uses now. A
    /// section of any other renderer is never checked.
    Offered,
}

/// Compare the player's files with the settings PG checks. Empty when all is
/// as PG recommends.
#[must_use]
pub fn check(list: &[Checked], files: &PlayerFiles, client: Client) -> Vec<Flag> {
    check_in(list, files, client, Scope::Active)
}

/// [`check`] with the renderer sections of `scope`.
#[must_use]
pub fn check_in(list: &[Checked], files: &PlayerFiles, client: Client, scope: Scope) -> Vec<Flag> {
    let settings = files
        .game
        .as_ref()
        .map(GameSettings::read)
        .unwrap_or_default();
    let renderer = settings.offered_renderer();
    let mut flags = Vec::new();
    if renderer.is_none() {
        let [game, windowed, render] = settings.render_devices;
        flags.push(Flag::Renderer {
            game,
            windowed,
            render,
        });
    }
    for c in list.iter().filter(|c| applies(c, renderer, client, scope)) {
        let values = files
            .doc(c.file)
            .map(|doc| doc.get_all(&c.section, &c.key))
            .unwrap_or_default();
        if values.is_empty() {
            if let Some(game_uses) = c.game_default.as_deref().filter(|d| !same(d, &c.value)) {
                flags.push(Flag::NotSet {
                    file: c.file.name(),
                    section: c.section.clone(),
                    key: c.key.clone(),
                    comment: c.comment.clone(),
                    game_uses: game_uses.trim_ascii().to_string(),
                    pg: c.value.clone(),
                });
            }
        } else if values.iter().any(|v| !same(v, &c.value)) {
            flags.push(Flag::Differs {
                file: c.file.name(),
                section: c.section.clone(),
                key: c.key.clone(),
                comment: c.comment.clone(),
                yours: values.iter().map(|v| v.trim_ascii().to_string()).collect(),
                pg: c.value.clone(),
            });
        }
    }
    flags
}

/// The settings of `list` that [`check_in`] covers and passes without
/// knowing what they read as: the player's file is there but lacks the key,
/// and the settings list has no `game_default` for this build. [`check_in`]
/// can't tell those from a missing key the game reads as PG's value; a
/// caller that must not pass on "unknown" asks this too. A file that isn't
/// there is not looked at.
#[must_use]
pub fn unknown_in<'a>(
    list: &'a [Checked],
    files: &PlayerFiles,
    client: Client,
    scope: Scope,
) -> Vec<&'a Checked> {
    let settings = files
        .game
        .as_ref()
        .map(GameSettings::read)
        .unwrap_or_default();
    let renderer = settings.offered_renderer();
    list.iter()
        .filter(|c| applies(c, renderer, client, scope) && c.game_default.is_none())
        .filter(|c| {
            files
                .doc(c.file)
                .is_some_and(|doc| doc.get_all(&c.section, &c.key).is_empty())
        })
        .collect()
}

/// Whether the comparison of `scope` covers the setting `c` (see the module
/// docs).
fn applies(c: &Checked, renderer: Option<&Renderer>, client: Client, scope: Scope) -> bool {
    if c.file != SettingsFile::UnrealTournament {
        return true;
    }
    let section = c.section.trim_ascii();
    if is_renderer_section(section) {
        match scope {
            Scope::Active => renderer.is_some_and(|r| r.id.eq_ignore_ascii_case(section)),
            Scope::Offered => tune::renderer(section).is_some(),
        }
    } else if section.eq_ignore_ascii_case(WINDOWS_CLIENT) {
        client == Client::Windows
    } else if section.eq_ignore_ascii_case(SDL_CLIENT) {
        client == Client::Linux
    } else {
        true
    }
}

/// A renderer's own settings section: one the tab offers, or any other
/// whose class is a render device.
pub(super) fn is_renderer_section(section: &str) -> bool {
    tune::renderer(section).is_some() || section.to_ascii_lowercase().ends_with("renderdevice")
}

/// Whether the game reads `a` and `b` as the same value (see the module
/// docs).
#[must_use]
pub fn same(a: &str, b: &str) -> bool {
    let (a, b) = (as_read(a), as_read(b));
    if let (Some(a), Some(b)) = (as_bool(a), as_bool(b)) {
        return a == b;
    }
    if let (Some(a), Some(b)) = (as_number(a), as_number(b)) {
        return a == b;
    }
    a == b
}

/// The value without the spaces around it. The quotes around a value the
/// game reads without them are already off: [`IniDoc::get`] and
/// [`IniDoc::get_all`] take them off.
pub(super) fn as_read(value: &str) -> &str {
    value.trim_ascii()
}

fn as_bool(value: &str) -> Option<bool> {
    if value.eq_ignore_ascii_case("true") {
        Some(true)
    } else if value.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

/// A plain decimal number (`-1`, `0.85`, `.5`, `1.000000`); not `inf`,
/// `NaN` or an exponent, which no setting here is written as.
pub(super) fn as_number(value: &str) -> Option<f64> {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let plain = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    (plain(whole) && plain(fraction) && !(whole.is_empty() && fraction.is_empty()))
        .then(|| value.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn entry(body: &[u8]) -> Artifact {
        Artifact {
            url: "https://launcher.ut.banko.gg/ut99/preset/v469f-rc7/x.settings.json".to_string(),
            sha256: Sha256Digest::from_bytes(Sha256::digest(body).into()),
            size_bytes: body.len() as u64,
        }
    }

    const PRESET: [u8; 32] = [5; 32];

    /// A small index in the build script's shape: a checked and an unchecked
    /// setting, a commented-out line, a file the launcher does not know.
    fn index_json(preset_sha256: &str) -> String {
        serde_json::json!({
            "schema": 1,
            "build": "v469f-rc7",
            "preset_sha256": preset_sha256,
            "files": [
                { "file": "User.ini", "sections": [{ "section": "Engine.PlayerPawn", "settings": [
                    { "key": "MouseSmoothThreshold", "value": "0.000000", "comment": ["Spread."],
                      "group": 1, "disabled": false, "visible": true, "check": true, "game_default": "0.070000" },
                    { "key": "MouseSensitivity", "value": "6.000000", "comment": ["Speed."],
                      "group": 2, "disabled": false, "visible": true }
                ]}]},
                { "file": "User.ini", "sections": [{ "section": "Engine.Input", "settings": [
                    { "key": "RightMouse", "value": "zoomtoggle", "comment": ["Alt."],
                      "group": 3, "disabled": true, "visible": true, "check": true },
                    { "key": "RightMouse", "value": "AltFire", "comment": ["Alt."],
                      "group": 3, "disabled": false, "visible": true, "check": true }
                ]}]},
                { "file": "Other.ini", "sections": [{ "section": "X", "settings": [
                    { "key": "Y", "value": "1", "comment": [], "group": 4, "disabled": false,
                      "visible": false, "check": true }
                ]}]},
                { "file": "UnrealTournament.ini", "sections": [{ "section": "D3D9Drv.D3D9RenderDevice", "settings": [
                    { "key": "LODBias", "value": "0.000000", "comment": ["Sharp."], "group": 5,
                      "disabled": false, "visible": true, "force": "at_most" },
                    { "key": "MaxLogTextureSize", "value": "8", "comment": ["Size."], "group": 6,
                      "disabled": false, "visible": true, "check": true }
                ]}]}
            ]
        })
        .to_string()
    }

    #[test]
    fn index_gives_only_checked_settings_of_known_files() {
        let preset = Sha256Digest::from_bytes(PRESET);
        let json = index_json(&preset.to_string().to_uppercase());
        let index = parse_index(json.as_bytes(), "v469f-rc7", Some(&preset)).unwrap();
        // Forced settings are never checked: one marked in the index, and
        // one a built-in rule holds though the index only says "check".
        assert_eq!(
            index.forced,
            [ForceMark {
                file: SettingsFile::UnrealTournament,
                section: "D3D9Drv.D3D9RenderDevice".into(),
                key: "LODBias".into(),
                kind: "at_most".into(),
                value: "0.000000".into(),
            }]
        );
        assert_eq!(
            index.checked,
            [
                Checked {
                    file: SettingsFile::User,
                    section: "Engine.PlayerPawn".into(),
                    key: "MouseSmoothThreshold".into(),
                    value: "0.000000".into(),
                    comment: vec!["Spread.".into()],
                    game_default: Some("0.070000".into()),
                },
                Checked {
                    file: SettingsFile::User,
                    section: "Engine.Input".into(),
                    key: "RightMouse".into(),
                    value: "AltFire".into(),
                    comment: vec!["Alt.".into()],
                    game_default: None,
                },
            ]
        );
    }

    #[test]
    fn index_knows_every_setting_that_is_not_commented_out() {
        let preset = Sha256Digest::from_bytes(PRESET);
        let json = index_json(&preset.to_string());
        let index = parse_index(json.as_bytes(), "v469f-rc7", Some(&preset)).unwrap();
        let known: Vec<(SettingsFile, &str, &str, &str)> = index
            .known
            .iter()
            .map(|k| (k.file, k.section.as_str(), k.key.as_str(), k.value.as_str()))
            .collect();
        assert_eq!(
            known,
            [
                (
                    SettingsFile::User,
                    "Engine.PlayerPawn",
                    "MouseSmoothThreshold",
                    "0.000000"
                ),
                (
                    SettingsFile::User,
                    "Engine.PlayerPawn",
                    "MouseSensitivity",
                    "6.000000"
                ),
                (SettingsFile::User, "Engine.Input", "RightMouse", "AltFire"),
                (
                    SettingsFile::UnrealTournament,
                    "D3D9Drv.D3D9RenderDevice",
                    "LODBias",
                    "0.000000"
                ),
                (
                    SettingsFile::UnrealTournament,
                    "D3D9Drv.D3D9RenderDevice",
                    "MaxLogTextureSize",
                    "8"
                ),
            ]
        );
        // The commented-out `RightMouse=zoomtoggle` is not known; a lookup
        // ignores case.
        assert_eq!(
            index
                .known(SettingsFile::User, "engine.input", "rightmouse")
                .unwrap()
                .value,
            "AltFire"
        );
        assert!(index
            .known(SettingsFile::User, "Engine.Input", "LeftMouse")
            .is_none());
    }

    #[test]
    fn index_of_another_build_preset_or_schema_is_refused() {
        let preset = Sha256Digest::from_bytes(PRESET);
        let json = index_json(&preset.to_string());
        assert_eq!(
            parse_index(json.as_bytes(), "v469f-rc8", Some(&preset)),
            Err(IndexError::OtherPreset)
        );
        let other = Sha256Digest::from_bytes([6; 32]);
        assert_eq!(
            parse_index(json.as_bytes(), "v469f-rc7", Some(&other)),
            Err(IndexError::OtherPreset)
        );
        let schema2 = json.replacen("\"schema\":1", "\"schema\":2", 1);
        assert!(matches!(
            parse_index(schema2.as_bytes(), "v469f-rc7", None),
            Err(IndexError::Malformed(_))
        ));
        assert!(matches!(
            parse_index(b"[]", "v469f-rc7", None),
            Err(IndexError::Malformed(_))
        ));
    }

    #[test]
    fn download_is_held_to_the_signed_size_and_digest() {
        let body = index_json("x");
        let signed = entry(body.as_bytes());
        let (named, limit) = download_limit(Some(&signed)).unwrap();
        assert_eq!(limit, body.len() as u64);
        assert_eq!(verify(named, body.as_bytes()), Ok(()));
        assert_eq!(
            verify(&signed, &body.as_bytes()[1..]),
            Err(IndexError::SizeMismatch {
                expected: body.len() as u64,
                actual: body.len() as u64 - 1
            })
        );
        let mut changed = body.clone().into_bytes();
        changed[0] = b' ';
        assert_eq!(verify(&signed, &changed), Err(IndexError::DigestMismatch));
        assert_eq!(download_limit(None), Err(IndexError::NotPublished));
        let huge = Artifact {
            size_bytes: MAX_INDEX_BYTES + 1,
            ..signed
        };
        assert_eq!(
            download_limit(Some(&huge)),
            Err(IndexError::TooLarge {
                max: MAX_INDEX_BYTES
            })
        );
    }

    #[test]
    fn values_compare_as_the_game_reads_them() {
        for (a, b) in [
            ("True", "true"),
            ("FALSE", "False"),
            ("1.0", "1.000000"),
            ("0", "0.000000"),
            ("-1", "-1.0"),
            (".85", "0.85"),
            ("  True  ", "True"),
            ("SDL3_INPUT_RawInput", "SDL3_INPUT_RawInput"),
        ] {
            assert!(same(a, b), "{a:?} = {b:?}");
        }
        for (a, b) in [
            ("True", "False"),
            ("1", "True"),
            ("0.07", "0.0"),
            ("Off", "off"),
            ("SDL3_INPUT_Standard", "SDL3_INPUT_RawInput"),
            ("", "0"),
            ("inf", "Inf"),
            ("1e0", "1"),
        ] {
            assert!(!same(a, b), "{a:?} != {b:?}");
        }
    }

    fn checked(file: SettingsFile, section: &str, key: &str, value: &str) -> Checked {
        Checked {
            file,
            section: section.into(),
            key: key.into(),
            value: value.into(),
            comment: vec![format!("About {key}.")],
            game_default: None,
        }
    }

    fn game(text: &str) -> PlayerFiles {
        PlayerFiles {
            game: Some(IniDoc::parse(text.as_bytes())),
            ..PlayerFiles::default()
        }
    }

    const D3D11: &str = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
        WindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\n";

    fn renderer_list() -> Vec<Checked> {
        vec![
            checked(
                SettingsFile::UnrealTournament,
                "D3D11Drv.D3D11RenderDevice",
                "UseVSync",
                "False",
            ),
            checked(
                SettingsFile::UnrealTournament,
                "VulkanDrv.VulkanRenderDevice",
                "UseVSync",
                "False",
            ),
            checked(
                SettingsFile::UnrealTournament,
                "GlideDrv.GlideRenderDevice",
                "UseVSync",
                "False",
            ),
        ]
    }

    fn keys(flags: &[Flag]) -> Vec<String> {
        flags
            .iter()
            .map(|f| match f {
                Flag::Differs { section, key, .. } => format!("differs [{section}] {key}"),
                Flag::NotSet { section, key, .. } => format!("not set [{section}] {key}"),
                Flag::Renderer { .. } => "renderer".to_string(),
            })
            .collect()
    }

    #[test]
    fn only_the_renderer_in_use_is_checked() {
        let files = game(&format!(
            "{D3D11}[D3D11Drv.D3D11RenderDevice]\r\nUseVSync=True\r\n\
             [VulkanDrv.VulkanRenderDevice]\r\nUseVSync=True\r\n\
             [GlideDrv.GlideRenderDevice]\r\nUseVSync=True\r\n"
        ));
        let flags = check(&renderer_list(), &files, Client::Windows);
        assert_eq!(
            keys(&flags),
            ["differs [D3D11Drv.D3D11RenderDevice] UseVSync"]
        );
        assert_eq!(
            flags[0],
            Flag::Differs {
                file: "UnrealTournament.ini",
                section: "D3D11Drv.D3D11RenderDevice".into(),
                key: "UseVSync".into(),
                comment: vec!["About UseVSync.".into()],
                yours: vec!["True".into()],
                pg: "False".into(),
            }
        );
    }

    #[test]
    fn renderer_lines_that_disagree_or_name_another_renderer_are_one_flag() {
        let disagree = D3D11.replace(
            "WindowedRenderDevice=D3D11Drv.D3D11RenderDevice",
            "WindowedRenderDevice=VulkanDrv.VulkanRenderDevice",
        );
        let glide = D3D11.replace("D3D11Drv.D3D11RenderDevice", "GlideDrv.GlideRenderDevice");
        for text in [disagree.as_str(), glide.as_str(), "[Engine.Engine]\r\n"] {
            let files = game(&format!(
                "{text}[D3D11Drv.D3D11RenderDevice]\r\nUseVSync=True\r\n\
                 [GlideDrv.GlideRenderDevice]\r\nUseVSync=True\r\n"
            ));
            let flags = check(&renderer_list(), &files, Client::Windows);
            assert_eq!(keys(&flags), ["renderer"], "{text}");
        }
        let flags = check(&renderer_list(), &PlayerFiles::default(), Client::Windows);
        assert_eq!(
            flags,
            [Flag::Renderer {
                game: None,
                windowed: None,
                render: None
            }]
        );
        let files = game(&disagree);
        let flags = check(&[], &files, Client::Windows);
        assert_eq!(
            flags,
            [Flag::Renderer {
                game: Some("D3D11Drv.D3D11RenderDevice".into()),
                windowed: Some("VulkanDrv.VulkanRenderDevice".into()),
                render: Some("D3D11Drv.D3D11RenderDevice".into()),
            }]
        );
    }

    #[test]
    fn client_sections_apply_on_their_own_system_only() {
        let list = [
            checked(
                SettingsFile::UnrealTournament,
                "WinDrv.WindowsClient",
                "UseRawHIDInput",
                "True",
            ),
            checked(
                SettingsFile::UnrealTournament,
                "SDLDrv.SDLClient",
                "MouseInputMode",
                "SDL3_INPUT_RawInput",
            ),
        ];
        let files = game(&format!(
            "{D3D11}[WinDrv.WindowsClient]\r\nUseRawHIDInput=False\r\n\
             [SDLDrv.SDLClient]\r\nMouseInputMode=SDL3_INPUT_Standard\r\n"
        ));
        assert_eq!(
            keys(&check(&list, &files, Client::Windows)),
            ["differs [WinDrv.WindowsClient] UseRawHIDInput"]
        );
        assert_eq!(
            keys(&check(&list, &files, Client::Linux)),
            ["differs [SDLDrv.SDLClient] MouseInputMode"]
        );
        assert!(check(&list, &files, Client::Neither).is_empty());
    }

    #[test]
    fn a_missing_key_is_flagged_only_when_the_game_s_own_value_is_known_and_differs() {
        let mut list = vec![
            checked(
                SettingsFile::User,
                "Engine.PlayerPawn",
                "MouseSmoothThreshold",
                "0.000000",
            ),
            checked(
                SettingsFile::User,
                "Engine.PlayerPawn",
                "bNoMouseSmoothing",
                "True",
            ),
            checked(
                SettingsFile::User,
                "Engine.PlayerPawn",
                "bAlwaysMouseLook",
                "True",
            ),
        ];
        list[0].game_default = Some("0.070000".into());
        list[2].game_default = Some("True".into());
        let files = PlayerFiles {
            game: Some(IniDoc::parse(D3D11.as_bytes())),
            user: Some(IniDoc::parse(b"[Engine.PlayerPawn]\r\nBob=0\r\n")),
            instagibplus: None,
        };
        let flags = check(&list, &files, Client::Windows);
        assert_eq!(
            flags,
            [Flag::NotSet {
                file: "User.ini",
                section: "Engine.PlayerPawn".into(),
                key: "MouseSmoothThreshold".into(),
                comment: vec!["About MouseSmoothThreshold.".into()],
                game_uses: "0.070000".into(),
                pg: "0.000000".into(),
            }]
        );
        // No file at all: the same, the game starts from its own values.
        let files = PlayerFiles {
            user: None,
            ..files
        };
        assert_eq!(
            keys(&check(&list, &files, Client::Windows)),
            ["not set [Engine.PlayerPawn] MouseSmoothThreshold"]
        );
    }

    #[test]
    fn a_repeated_key_is_flagged_when_any_of_its_values_differs() {
        let list = [checked(
            SettingsFile::InstaGibPlus,
            "ClientSettings",
            "bNoSmoothing",
            "True",
        )];
        let files = PlayerFiles {
            game: Some(IniDoc::parse(D3D11.as_bytes())),
            user: None,
            instagibplus: Some(IniDoc::parse(
                b"[ClientSettings]\r\nbNoSmoothing=true\r\nbnosmoothing= False \r\n",
            )),
        };
        let flags = check(&list, &files, Client::Windows);
        assert!(
            matches!(&flags[..], [Flag::Differs { yours, .. }] if yours == &["true", "False"]),
            "{flags:?}"
        );
        let files = PlayerFiles {
            instagibplus: Some(IniDoc::parse(
                b"[clientsettings]\r\nBNOSMOOTHING= TRUE \r\n",
            )),
            ..files
        };
        assert!(check(&list, &files, Client::Windows).is_empty());
    }

    #[test]
    fn files_load_from_the_system_folder_and_a_missing_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("User.ini"),
            "[Engine.PlayerPawn]\r\nBob=0\r\n",
        )
        .unwrap();
        let files = PlayerFiles::load(dir.path()).unwrap();
        assert!(files.game.is_none() && files.instagibplus.is_none());
        assert_eq!(
            files.user.unwrap().get("Engine.PlayerPawn", "Bob"),
            Some("0")
        );
    }

    /// The built preset (FragMath's `just launcher-preset-build --out
    /// /tmp/pg-preset`): its folder, from `UT99_PRESET_DIR`.
    fn built_preset() -> PathBuf {
        PathBuf::from(std::env::var("UT99_PRESET_DIR").unwrap_or_else(|_| "/tmp/pg-preset".into()))
    }

    fn built_list(dir: &Path) -> Vec<Checked> {
        let tag = std::env::var("UT99_PRESET_BUILD").unwrap_or_else(|_| "v469f-rc7".into());
        parse_index(&fs::read(dir.join("settings.json")).unwrap(), &tag, None)
            .unwrap()
            .checked
    }

    /// A launcher-made install right after the install, this PC's display
    /// values written as the install writes them, has nothing to flag, on
    /// both systems. Run with `UT99_PRESET_DIR=/tmp/pg-preset cargo test -p
    /// ncp-host --features ut99 real_preset -- --ignored`.
    #[test]
    #[ignore = "needs a preset built by FragMath's just launcher-preset-build"]
    fn real_preset_install_has_no_flags() {
        let source = built_preset();
        let list = built_list(&source);
        assert!(list.len() >= 10, "{} checked settings", list.len());
        let dir = tempfile::tempdir().unwrap();
        for name in ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"] {
            fs::copy(source.join(name), dir.path().join(name)).unwrap();
        }
        let pc = tune::PcSettings {
            display: Some(crate::ut99::pc::Display {
                width: 3840,
                height: 2160,
                current_hz: 240,
                max_hz: 240,
            }),
        };
        tune::apply_in_build(dir.path(), &tune::pc_edits(&pc)).unwrap();
        let files = PlayerFiles::load(dir.path()).unwrap();
        for client in [Client::Windows, Client::Linux] {
            assert_eq!(check(&list, &files, client), [], "{client:?}");
        }
        // The launcher's required settings hold as installed: nothing to set.
        assert_eq!(super::super::force::fixes(&files), []);
        // Each offered renderer, picked in the tab, has nothing to flag either.
        for r in &tune::RENDERERS {
            tune::apply_in_build(dir.path(), &tune::renderer_edits(r.id).unwrap()).unwrap();
            let files = PlayerFiles::load(dir.path()).unwrap();
            assert_eq!(check(&list, &files, Client::Windows), [], "{}", r.id);
        }
        // The Borderless fullscreen box, either way: nothing PG checks.
        for edits in [
            tune::borderless_edits(3840, 2160).to_vec(),
            tune::fullscreen_edits().to_vec(),
        ] {
            tune::apply_in_build(dir.path(), &edits).unwrap();
            let files = PlayerFiles::load(dir.path()).unwrap();
            assert_eq!(check(&list, &files, Client::Windows), []);
            assert_eq!(super::super::force::fixes(&files), []);
        }
    }

    /// OldUnreal's own files as the player's (`Default.ini` as
    /// `UnrealTournament.ini`, `DefUser.ini` as `User.ini`, no
    /// `InstaGibPlus.ini`), for patch 469f RC7: OpenGL, whose vertical sync
    /// is already off there, and the mouse settings already PG's, except the
    /// old smoothing time, which `DefUser.ini` leaves to the game's own 0.07.
    /// Prints what the tab would list. Run with `UT99_PRESET_DIR=/tmp/pg-preset
    /// UT99_STOCK_DIR=<game>/System cargo test -p ncp-host --features ut99
    /// stock_files -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a built preset and an installed game's System folder"]
    fn stock_files_flags() {
        let list = built_list(&built_preset());
        let stock = PathBuf::from(std::env::var("UT99_STOCK_DIR").unwrap());
        let files = PlayerFiles {
            game: Some(IniDoc::load(&stock.join("Default.ini")).unwrap()),
            user: Some(IniDoc::load(&stock.join("DefUser.ini")).unwrap()),
            instagibplus: None,
        };
        for client in [Client::Windows, Client::Linux] {
            let flags = check(&list, &files, client);
            println!("{client:?}: {} flags", flags.len());
            for flag in &flags {
                println!("  {}", serde_json::to_string(flag).unwrap());
            }
            assert_eq!(
                keys(&flags),
                ["not set [Engine.PlayerPawn] MouseSmoothThreshold"],
                "{client:?}"
            );
        }
    }
}
