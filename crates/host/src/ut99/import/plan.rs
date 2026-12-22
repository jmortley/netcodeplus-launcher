//! What the import would change: the other folder's values joined with this
//! install's files and the settings index of its build.
//!
//! A setting of [`policy::list`] is offered when all of these hold:
//!
//! - the installed build reads it: a key of [`policy::INPUT_KEYS`] or an
//!   alias in `[Engine.Input]`, otherwise a key the settings index knows;
//! - the other folder has it and its value passes the checks of
//!   [`validate`];
//! - the game reads it as another value than this install's ([`same`]);
//! - every package it names is in this install, or a crosshair or hit sound
//!   pack the import can copy ([`Pack`]).
//!
//! A unit is offered whole or not at all. What is not offered although it
//! differs is named in the "Kept as it is" list, without its value.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::look;
use super::package;
use super::policy::{self, Group, Item, Key, Kind, Never};
use super::read::{self, find_in, OldFolder};
use crate::ut99::check::{same, Index};
use crate::ut99::ini::{link_refusal, read_game_file, IniDoc};
use crate::ut99::preset::{is_device_name, SettingsFile};

/// The longest value brought over.
pub const MAX_VALUE_CHARS: usize = 1024;

/// The packs PG's preset ships or names (`launcher/ut99/preset/packages.txt`
/// of FragMath: its packs and the package its servers send). Their names
/// are never taken by a copied pack.
pub const PRESET_PACKAGES: [&str; 7] = [
    "ZaxXHair",
    "CrossDot",
    "CustomXHair",
    "1337patsui",
    "finalzjehitsounds",
    "xgamesoundz",
    "InstaGibPlusAssets_v2",
];

/// Package names a copied pack may never take: every file of the current
/// verified content index and every pack of the preset, compared without
/// regard to ASCII case, whatever folder they are in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reserved {
    names: HashSet<String>,
}

impl Reserved {
    /// The names of the content index's files (`Folder/Name.ext` paths) and
    /// of [`PRESET_PACKAGES`].
    pub fn new<'a>(content_paths: impl IntoIterator<Item = &'a str>) -> Self {
        let names = content_paths
            .into_iter()
            .map(|p| p.rsplit('/').next().unwrap_or(p))
            .map(|n| n.split('.').next().unwrap_or(n).to_ascii_lowercase())
            .chain(PRESET_PACKAGES.iter().map(|p| p.to_ascii_lowercase()))
            .collect();
        Self { names }
    }

    /// Whether `package` is reserved.
    #[must_use]
    pub fn has(&self, package: &str) -> bool {
        self.names.contains(&package.to_ascii_lowercase())
    }
}

/// One of this install's settings files as read for the import.
#[derive(Debug, Clone)]
pub struct TargetFile {
    /// Which file.
    pub file: SettingsFile,
    /// Where it is, as spelled on disk; `None` when the install has none.
    pub path: Option<PathBuf>,
    /// Its bytes as read; `None` when the install has none.
    pub bytes: Option<Vec<u8>>,
    /// The file parsed (empty when there is none).
    pub doc: IniDoc,
}

/// This install's game folder and its settings files.
#[derive(Debug, Clone)]
pub struct Target {
    /// The game folder (`<root>/game`).
    pub game: PathBuf,
    /// The three files, in [`SettingsFile::ALL`] order.
    pub files: Vec<TargetFile>,
}

impl Target {
    /// Read this install's settings files and package names.
    ///
    /// # Errors
    ///
    /// A sentence for the tab when a file can't be read, or is damaged.
    pub fn load(game: &Path) -> Result<Self, String> {
        let system = find_in(game, "System")
            .map_err(|e| format!("Couldn't read this install's System folder: {e}."))?
            .unwrap_or_else(|| game.join("System"));
        // The import writes here: a link or junction would carry its writes
        // into another folder.
        crate::ut99::links::plain_below(game, &system)
            .map_err(|e| format!("{e}. Settings can't be brought into this install."))?;
        let mut files = Vec::new();
        for file in SettingsFile::ALL {
            let path = find_in(&system, file.name())
                .map_err(|e| format!("Couldn't read this install's {}: {e}.", file.name()))?;
            let bytes =
                match &path {
                    Some(p) => Some(read_game_file(p).map_err(|e| {
                        format!("Couldn't read this install's {}: {e}.", file.name())
                    })?),
                    None => None,
                };
            let doc = IniDoc::parse(bytes.as_deref().unwrap_or_default());
            if doc.is_undecodable() {
                return Err(format!(
                    "This install's {} is damaged. Restore PG's settings for it first.",
                    file.name()
                ));
            }
            files.push(TargetFile {
                file,
                path,
                bytes,
                doc,
            });
        }
        Ok(Self {
            game: game.to_path_buf(),
            files,
        })
    }

    /// The file `file`.
    #[must_use]
    pub fn file(&self, file: SettingsFile) -> &TargetFile {
        self.files
            .iter()
            .find(|f| f.file == file)
            .unwrap_or(&self.files[0])
    }

    /// The value the game reads for `key`.
    #[must_use]
    pub fn get(&self, key: &Key) -> Option<String> {
        read::get(&self.file(key.file).doc, key.section, &key.key)
    }
}

/// One setting a row writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The file's name.
    pub file: String,
    /// The section.
    pub section: String,
    /// The key.
    pub key: String,
    /// This install's value as the game reads it; `None` when not set.
    pub now: Option<String>,
    /// The value as it stands in the other folder's file; `None` when it
    /// has none there (a value the import works out, or a picture setting
    /// of another renderer).
    pub old: Option<String>,
    /// What the import writes: the other folder's value, or the value the
    /// import works out from it.
    pub yours: String,
}

/// A pack the import copies from the other folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackCopy {
    /// The folder of the game it goes into (`Textures`, `Sounds`).
    pub folder: String,
    /// Its file name.
    pub name: String,
    /// Its size in bytes.
    pub bytes: u64,
}

/// One box of the list: a setting, or a unit of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    /// Stable name of the row, sent back by Import.
    pub id: String,
    /// The group it is in.
    pub group: Group,
    /// What the tab calls it.
    pub label: String,
    /// A unit of several settings.
    pub unit: bool,
    /// What it writes: the settings whose value changes.
    pub entries: Vec<Entry>,
    /// Ticked to start with.
    pub ticked: bool,
    /// One sentence about it, when there is something to say.
    pub note: Option<String>,
    /// Packs copied with it.
    pub packs: Vec<PackCopy>,
    /// Entries of a list that keep this install's value, each with why.
    pub left_out: Vec<String>,
    /// Lines under the row: for the picture rows, each renderer that can't
    /// draw it exactly.
    pub lines: Vec<String>,
    /// A question the player answers before the row is imported; `None`
    /// when there is none. Yes writes `entries`.
    pub question: Option<Question>,
}

/// What the tab asks before a row is imported, and what each answer does:
/// Yes writes the row's entries and copies its packs; No writes `no`
/// instead, copies nothing and leaves the rows of `with` out; no answer
/// writes nothing for the row and leaves the rows of `with` out too
/// ([`super::apply::choose`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Question {
    /// The question, in plain sentences.
    pub text: String,
    /// What the No choice says; `None` when there is no No (PG's crosshair
    /// can't be selected here).
    pub no_label: Option<String>,
    /// What No writes instead of the row's entries.
    pub no: Vec<Entry>,
    /// The sentence the result shows after No; without a No, when the
    /// answer isn't Yes (both crosshairs then stay as they are).
    pub no_line: String,
    /// The rows of the list that come over only with Yes: the crosshair
    /// list and pick, which No replaces with PG's crosshair.
    pub with: Vec<String>,
    /// Digest of the question, its choices and what each one writes; sent
    /// back with the answer.
    pub key: String,
}

/// A group of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupView {
    /// Which group.
    pub group: Group,
    /// What the tab calls it.
    pub label: &'static str,
    /// Its rows; never empty.
    pub rows: Vec<Row>,
    /// Lines under the group.
    pub notes: Vec<String>,
}

/// What the tab shows before anything is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    /// The folder the player picked.
    pub source: String,
    /// The settings files found and read.
    pub found: Vec<String>,
    /// One sentence per file there that was not read.
    pub unread: Vec<String>,
    /// Digest of what was read; sent back by Import.
    pub digest: String,
    /// The groups with something to import.
    pub groups: Vec<GroupView>,
    /// "Kept as it is": one sentence each.
    pub kept: Vec<String>,
    /// The other folder has demos or screenshots, which stay there.
    pub demos: bool,
}

/// Where a pack to copy comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackSource {
    /// The row it belongs to.
    pub row: String,
    /// The pack as the tab shows it.
    pub pack: PackCopy,
    /// The file in the other folder.
    pub path: PathBuf,
    /// SHA-256 of the bytes that passed the check.
    pub sha256: [u8; 32],
}

/// A preview and what Import needs besides it.
#[derive(Debug, Clone)]
pub struct Plan {
    /// What the tab shows.
    pub preview: Preview,
    /// The packs to copy.
    pub packs: Vec<PackSource>,
}

/// Why a value is not brought over.
fn validate(
    key: &Key,
    value: &str,
    pg: Option<&str>,
    single_byte: bool,
) -> Result<(), &'static str> {
    // Each reason completes "<setting> …" or "it …".
    const UNSAFE: &str = "has characters the launcher can't read safely.";
    if value.chars().count() > MAX_VALUE_CHARS {
        return Err("is too long.");
    }
    if single_byte && !value.is_ascii() {
        return Err(UNSAFE);
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(UNSAFE);
    }
    if value.starts_with([' ', '\t'])
        || (value.len() >= 2 && value.starts_with('"') && value.ends_with('"'))
    {
        return Err("can't be written so the game reads it the same.");
    }
    let invalid = "isn't a value this setting takes.";
    if let Some(members) = (key.file == SettingsFile::InstaGibPlus)
        .then(|| policy::enum_members(&key.key))
        .flatten()
    {
        return if members.contains(&value) {
            Ok(())
        } else {
            Err("is a value this version of InstaGibPlus doesn't use.")
        };
    }
    let name = key.key.to_ascii_lowercase();
    if key.section == policy::DEFAULT_PLAYER && name == "name" && value.trim().is_empty() {
        return Err(invalid);
    }
    let Some(pg) = pg.map(str::trim) else {
        return Ok(());
    };
    if pg.eq_ignore_ascii_case("true") || pg.eq_ignore_ascii_case("false") {
        return if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") {
            Ok(())
        } else {
            Err(invalid)
        };
    }
    // A colour: every field one of R, G, B, A with a byte value, and every
    // field PG's value has. The game writes A too where PG's file leaves it
    // out.
    if let Some(fields) = colour(pg) {
        let ok = colour(value).is_some_and(|v| {
            v.iter().all(|(_, x)| (0..=255).contains(x))
                && fields
                    .iter()
                    .all(|(m, _)| v.iter().any(|(n, _)| m.eq_ignore_ascii_case(n)))
        });
        return if ok { Ok(()) } else { Err(invalid) };
    }
    if crate::ut99::check::as_number(pg).is_some() {
        let Some(n) = crate::ut99::check::as_number(value) else {
            return Err(invalid);
        };
        let range: Option<(f64, f64)> = match name.as_str() {
            "desiredfov" | "defaultfov" | "desirednarrowfov" => Some((1.0, 179.0)),
            "mousesensitivity" => Some((f64::MIN_POSITIVE, 1000.0)),
            "opacity" => Some((1.0, 16.0)),
            "crosshaircount" => Some((0.0, 20.0)),
            "crosshair" => Some((0.0, 19.0)),
            "soundvolume" | "musicvolume" => Some((0.0, 255.0)),
            _ => None,
        };
        return match range {
            Some((lo, hi)) if !(lo..=hi).contains(&n) => Err(invalid),
            _ => Ok(()),
        };
    }
    Ok(())
}

/// The fields of a value of the shape `(R=1,G=2,B=3)` with whole numbers;
/// `None` for any other value.
fn colour(value: &str) -> Option<Vec<(String, i64)>> {
    let inner = value.strip_prefix('(')?.strip_suffix(')')?;
    inner
        .split(',')
        .map(|part| {
            let (name, number) = part.split_once('=')?;
            let name = name.trim();
            let ok = name.len() == 1 && "RGBA".contains(name.to_ascii_uppercase().as_str());
            ok.then(|| number.trim().parse().ok().map(|n| (name.to_string(), n)))
                .flatten()
        })
        .collect()
}

/// What a setting's reference must name in its package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ref {
    /// A texture (`Texture` or a subclass): a crosshair or crosshair layer.
    Texture,
    /// A `Sound`: a hit sound.
    Sound,
    /// A class: a player model or voice.
    Class,
    /// A skin: the base name of the model's textures (`blkt` for
    /// `Blkt1` ... `Blkt4`).
    Skin,
    /// A face: the end of the name of the face's textures (`Othello` for
    /// `blkt5Othello`).
    Face,
}

impl Ref {
    /// The folder and extension a pack of this kind is copied into;
    /// `None` for what the import never copies (models, voices, skins).
    fn copy_to(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Texture => Some(("Textures", "utx")),
            Self::Sound => Some(("Sounds", "uax")),
            Self::Class | Self::Skin | Self::Face => None,
        }
    }

    /// Whether `e` is an object this reference can name by `object` (its
    /// groups and name after the package name). A bare name matches that
    /// name in any group, as the game's loader does; `(All)` is a real group
    /// name. Names compare without regard to ASCII case.
    fn matches(self, e: &package::Export, object: &[String]) -> bool {
        let class = e.class.to_ascii_lowercase();
        let Some(name) = e.path.last().map(|n| n.to_ascii_lowercase()) else {
            return false;
        };
        let Some(last) = object.last().map(|n| n.to_ascii_lowercase()) else {
            return false;
        };
        let same_path = e.path.len() == object.len()
            && e.path
                .iter()
                .zip(object)
                .all(|(a, b)| a.eq_ignore_ascii_case(b));
        let named = same_path || (object.len() == 1 && name == last);
        match self {
            Self::Texture => named && class.ends_with("texture"),
            Self::Sound => named && class == "sound",
            Self::Class => named && class == "class",
            Self::Skin => class.ends_with("texture") && name.starts_with(&last),
            Self::Face => class.ends_with("texture") && name.ends_with(&last),
        }
    }
}

/// The package a setting's value names, the object in it, and what kind of
/// object. `None` when the value names no package.
fn names_package(key: &Key, value: &str) -> Option<(String, Vec<String>, Ref)> {
    let lower = key.key.to_ascii_lowercase();
    let player = key.section == policy::DEFAULT_PLAYER;
    let (reference, kind) = if lower.starts_with("crosshairs[") {
        (value.to_string(), Ref::Texture)
    } else if lower.starts_with("crosshairlayers[") {
        (layer_texture(value)?, Ref::Texture)
    } else if lower.starts_with("shitsound[") {
        (value.to_string(), Ref::Sound)
    } else if player && matches!(lower.as_str(), "class" | "voice" | "overrideclass") {
        (value.to_string(), Ref::Class)
    } else if player && lower == "skin" {
        (value.to_string(), Ref::Skin)
    } else if player && lower == "face" {
        (value.to_string(), Ref::Face)
    } else {
        return None;
    };
    let reference = reference.trim();
    if reference.is_empty() || reference.eq_ignore_ascii_case("None") {
        return None;
    }
    let mut parts = reference.split('.');
    let package = parts.next()?.to_string();
    Some((package, parts.map(str::to_string).collect(), kind))
}

/// The file of the package `name` under the game folder `root`, in a folder
/// and with an extension the game loads packages from (any ASCII case).
fn package_file(root: &Path, name: &str) -> Option<PathBuf> {
    [
        ("System", "u"),
        ("Textures", "utx"),
        ("Sounds", "uax"),
        ("Music", "umx"),
        ("Maps", "unr"),
    ]
    .iter()
    .find_map(|(folder, ext)| {
        let dir = find_in(root, folder).ok().flatten()?;
        find_in(&dir, &format!("{name}.{ext}"))
            .ok()
            .flatten()
            // A link is given back without following it: this install's is
            // refused by its reader, the picked folder's is resolved.
            .filter(|p| {
                crate::ut99::links::kind(p).is_ok_and(|k| k == crate::ut99::links::Kind::Link)
                    || fs::metadata(p).is_ok_and(|m| m.is_file())
            })
    })
}

/// The crosshair and hit sound pack files under the game folder `root` that
/// the settings of the import list name, as `value_of` gives their values:
/// for each value of [`policy::list`] that names a package, the file the
/// import's own lookup ([`package_file`]) finds for it, kept only when it is
/// a pack the import copies (a `.utx` in `Textures`, a `.uax` in `Sounds`)
/// with a plain name. The same detection a folder import makes; what a pack
/// holds is not judged. Links come back unfollowed: the caller's reader
/// refuses them.
pub(crate) fn pack_files(root: &Path, value_of: impl Fn(&Key) -> Option<String>) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for item in policy::list() {
        let keys = match item.kind {
            Kind::Single(key) => vec![key],
            Kind::Unit { keys, .. } => keys,
        };
        for key in keys {
            let Some(value) = value_of(&key) else {
                continue;
            };
            let Some((package, _, kind)) = names_package(&key, &value) else {
                continue;
            };
            let Some((folder, ext)) = kind.copy_to() else {
                continue;
            };
            if !plain_package_name(&package) {
                continue;
            }
            let Some(path) = package_file(root, &package) else {
                continue;
            };
            let in_place = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|f| f.eq_ignore_ascii_case(folder));
            if in_place && !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found
}

/// The largest installed package whose table is read to look an object up
/// (`Botpack.u` is about 7 MB).
const MAX_LOOKUP_BYTES: u64 = 128 * 1024 * 1024;

/// The `Texture=` field of an InstaGibPlus crosshair layer.
fn layer_texture(value: &str) -> Option<String> {
    let at = value.to_ascii_lowercase().find("texture=")?;
    let rest = &value[at + "texture=".len()..];
    let text = match rest.strip_prefix('"') {
        Some(quoted) => &quoted[..quoted.find('"')?],
        None => &rest[..rest.find([',', ')']).unwrap_or(rest.len())],
    };
    Some(text.to_string())
}

/// The field `name` of an InstaGibPlus crosshair layer
/// (`(Texture="…",Color=(R=…),bUse=True)`), its quotes taken off; `None`
/// when the layer has no such field. Commas inside quotes or inside a
/// nested `( )` don't end a field.
fn layer_field(value: &str, name: &str) -> Option<String> {
    let inner = value.trim().strip_prefix('(')?.strip_suffix(')')?;
    let mut fields = Vec::new();
    let (mut depth, mut quoted, mut start) = (0i32, false, 0);
    for (i, c) in inner.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                fields.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    fields.push(&inner[start..]);
    fields.iter().find_map(|f| {
        let (k, v) = f.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().trim_matches('"').to_string())
    })
}

/// Whether the game reads the config value `value` of a bool as true.
fn is_true(value: &str) -> bool {
    let v = value.trim();
    v.eq_ignore_ascii_case("true") || v == "1"
}

/// The two InstaGibPlus builds PG's servers run, by how they read the
/// crosshair layers: the next-netcode build draws shapes; the newnet build
/// (ictf-all and the iCTF cup) draws every layer as a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Next,
    Newnet,
}

impl Layout {
    /// How many layers the build reads: its `CrosshairLayers` elements.
    fn layers(self) -> usize {
        let build = match self {
            Self::Next => "next-netcode-",
            Self::Newnet => "master-",
        };
        policy::igplus_len_in(build, "CrosshairLayers")
    }
}

/// A number field of a crosshair layer. A field the line leaves out reads
/// as 0: the layers have no default values.
fn layer_number(value: &str, name: &str) -> f64 {
    layer_field(value, name)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

/// Whether a crosshair layer is in use (`bUse`).
fn layer_in_use(value: &str) -> bool {
    layer_field(value, "bUse").is_some_and(|b| is_true(&b))
}

/// Whether the crosshair layer `value` draws something in `layout`: it is in
/// use and has a size. A picture is drawn ScaleX by ScaleY times its own
/// size; a shape (next-netcode only) is ScaleX by ScaleY pixels, rounded, so
/// below half a pixel it has no row. A picture the game can't load changes
/// neither.
fn layer_draws(value: &str, layout: Layout) -> bool {
    let (x, y) = (layer_number(value, "ScaleX"), layer_number(value, "ScaleY"));
    let shape = layout == Layout::Next && layer_number(value, "Shape") != 0.0;
    let size = |s: f64| if shape { s >= 0.5 } else { s > 0.0 };
    layer_in_use(value) && size(x) && size(y)
}

/// Whether any of `layers` (by slot) draws something in `layout`.
fn shows(layers: &[Option<String>], layout: Layout) -> bool {
    layers
        .iter()
        .take(layout.layers())
        .flatten()
        .any(|v| layer_draws(v, layout))
}

/// The slot of a crosshair layer key (`CrosshairLayers[3]` is 3).
fn layer_slot(key: &Key) -> Option<usize> {
    let lower = key.key.to_ascii_lowercase();
    lower
        .strip_prefix("crosshairlayers[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// What happens to the InstaGibPlus crosshair unit
/// ([`Builder::igplus_crosshair`]).
enum Crosshair {
    /// It comes over as the values say.
    Import,
    /// It comes over as the values say if the player says Yes to this
    /// question.
    Ask(String),
    /// It stays this install's, for this reason.
    Keep(String),
}

/// Whether `name` can be a file name the launcher writes.
pub(crate) fn plain_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 60
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !is_device_name(name)
}

/// What [`build`] needs besides the two folders.
pub struct Context<'a> {
    /// The settings index of the installed build.
    pub index: &'a Index,
    /// Names a copied pack may not take; `None` without a verified content
    /// index, when no pack is copied.
    pub reserved: Option<&'a Reserved>,
}

struct Builder<'a> {
    old: &'a OldFolder,
    target: &'a Target,
    ctx: &'a Context<'a>,
    kept: Vec<String>,
    packs: Vec<PackSource>,
    /// Export tables read for this list, by file; `None` for a file that
    /// isn't a readable package.
    exports: RefCell<HashMap<PathBuf, Option<Rc<Vec<package::Export>>>>>,
    /// Whether this install's file and the other folder's file of a custom
    /// pack hold the same bytes, by the other folder's file.
    same_files: RefCell<HashMap<PathBuf, bool>>,
}

impl Builder<'_> {
    /// Whether the installed build reads `key`.
    fn reads(&self, key: &Key) -> bool {
        if key.file == SettingsFile::User && key.section == policy::INPUT {
            let name = key.key.as_str();
            return policy::INPUT_KEYS
                .iter()
                .any(|k| k.eq_ignore_ascii_case(name))
                || name
                    .strip_prefix("Aliases[")
                    .and_then(|r| r.strip_suffix(']'))
                    .and_then(|n| n.parse::<usize>().ok())
                    .is_some_and(|n| n < policy::ALIASES);
        }
        let marked = |file: SettingsFile, section: &str, k: &str| {
            file == key.file
                && section.eq_ignore_ascii_case(key.section)
                && k.eq_ignore_ascii_case(&key.key)
        };
        self.ctx
            .index
            .known(key.file, key.section, &key.key)
            .is_some()
            && !self
                .ctx
                .index
                .checked
                .iter()
                .any(|c| marked(c.file, &c.section, &c.key))
            && !self
                .ctx
                .index
                .forced
                .iter()
                .any(|c| marked(c.file, &c.section, &c.key))
    }

    fn old_value(&self, key: &Key) -> Option<(String, bool)> {
        let file = self.old.file(key.file)?;
        file.get(key.section, &key.key)
            .map(|v| (v, file.single_byte))
    }

    fn pg_value(&self, key: &Key) -> Option<String> {
        self.ctx
            .index
            .known(key.file, key.section, &key.key)
            .map(|k| k.value.clone())
            .or_else(|| self.target.get(key))
    }

    /// The export table of the package file at `path`, read once per list.
    fn exports(&self, path: &Path) -> Option<Rc<Vec<package::Export>>> {
        if let Some(found) = self.exports.borrow().get(path) {
            return found.clone();
        }
        let read = fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.len() <= MAX_LOOKUP_BYTES)
            .and_then(|_| read_game_file(path).ok())
            .and_then(|bytes| package::read_exports(&bytes))
            .map(Rc::new);
        self.exports
            .borrow_mut()
            .insert(path.to_path_buf(), read.clone());
        read
    }

    /// Whether the package file at `path` has the object `object` of kind
    /// `kind`.
    fn has_object(&self, path: &Path, object: &[String], kind: Ref) -> bool {
        self.exports(path)
            .is_some_and(|exports| exports.iter().any(|e| kind.matches(e, object)))
    }

    /// Whether the files at `ours` and `theirs` hold the same bytes. A file
    /// that can't be read, or is larger than [`MAX_LOOKUP_BYTES`], is not
    /// the same.
    fn same_bytes(&self, ours: &Path, theirs: &Path) -> bool {
        if let Some(found) = self.same_files.borrow().get(theirs) {
            return *found;
        }
        // Neither is read through a link: `theirs` is already a real path.
        let read = |p: &Path| {
            fs::symlink_metadata(p)
                .ok()
                .filter(|m| m.len() <= MAX_LOOKUP_BYTES)
                .and_then(|_| read_game_file(p).ok())
        };
        let same = fs::symlink_metadata(ours)
            .ok()
            .zip(fs::symlink_metadata(theirs).ok())
            .is_some_and(|(a, b)| a.len() == b.len())
            && matches!((read(ours), read(theirs)), (Some(a), Some(b)) if a == b);
        self.same_files
            .borrow_mut()
            .insert(theirs.to_path_buf(), same);
        same
    }

    /// Whether the value naming `object` in the custom pack `package` would
    /// draw or play another object here than in the other folder: this
    /// install's file at `ours` and the other folder's file of that name are
    /// both a pack the import handles (a `.utx` in `Textures`, a `.uax` in
    /// `Sounds`), both have the object, and their bytes differ. A pack of
    /// PG's (a name [`Reserved`] holds, or of [`PRESET_PACKAGES`] while the
    /// content index isn't verified) is PG's to keep and is never compared;
    /// nothing outside the picked folder is read.
    fn other_pack_here(&self, ours: &Path, package: &str, object: &[String], kind: Ref) -> bool {
        let Some((folder, ext)) = kind.copy_to() else {
            return false;
        };
        let in_place = |p: &Path| {
            p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
                && p.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|f| f.eq_ignore_ascii_case(folder))
        };
        let pg = self.ctx.reserved.map_or_else(
            || {
                PRESET_PACKAGES
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(package))
            },
            |r| r.has(package),
        );
        if pg || !in_place(ours) {
            return false;
        }
        let Some(theirs) = package_file(&self.old.root, package)
            .and_then(|p| fs::canonicalize(p).ok())
            .filter(|real| real.starts_with(&self.old.boundary))
        else {
            return false;
        };
        in_place(&theirs)
            && self.has_object(&theirs, object, kind)
            && !self.same_bytes(ours, &theirs)
    }

    /// The file name of this install's custom pack that the value `value`
    /// of `key` names when the other folder's pack of that name holds the
    /// same object with other bytes ([`Self::other_pack_here`]): the same
    /// text draws or plays another object here than there. `None`
    /// otherwise.
    fn differing_pack(&self, key: &Key, value: &str) -> Option<String> {
        let (package, object, kind) = names_package(key, value)?;
        if !plain_package_name(&package) || object.is_empty() {
            return None;
        }
        let path = package_file(&self.target.game, &package)?;
        self.other_pack_here(&path, &package, &object, kind)
            .then(|| path.file_name()?.to_str().map(str::to_string))
            .flatten()
    }

    /// The value of the unit's setting `name` after the import: the one in
    /// `values`, else this install's.
    fn after(&self, keys: &[Key], values: &[(Key, String, bool)], name: &str) -> Option<String> {
        values
            .iter()
            .find(|(k, _, _)| k.key.eq_ignore_ascii_case(name))
            .map(|(_, v, _)| v.clone())
            .or_else(|| {
                let key = keys.iter().find(|k| k.key.eq_ignore_ascii_case(name))?;
                self.target.get(key)
            })
    }

    /// Whether InstaGibPlus's crosshair factory is on after the import.
    fn factory_on(&self, keys: &[Key], values: &[(Key, String, bool)]) -> bool {
        self.after(keys, values, "bUseCrosshairFactory")
            .is_some_and(|v| is_true(&v))
    }

    /// Whether a crosshair layer is in use after the import, whether it
    /// comes over or stays this install's.
    fn layer_drawn(&self, keys: &[Key], values: &[(Key, String, bool)]) -> bool {
        keys.iter()
            .filter(|k| k.key.to_ascii_lowercase().starts_with("crosshairlayers["))
            .any(|k| {
                self.after(keys, values, &k.key)
                    .and_then(|v| layer_field(&v, "bUse"))
                    .is_some_and(|b| is_true(&b))
            })
    }

    /// The crosshair layers after the import, by slot: the one in
    /// `values`, else this install's.
    fn layers_after(&self, keys: &[Key], values: &[(Key, String, bool)]) -> Vec<Option<String>> {
        (0..Layout::Next.layers())
            .map(|i| self.after(keys, values, &format!("CrosshairLayers[{i}]")))
            .collect()
    }

    /// Whether the picture `value` names is missing in the folder the
    /// player picked too, so the old install couldn't load it either: this
    /// install has no such picture (no file of that name, or one without
    /// it), and that folder has no file of that name or one without that
    /// picture. A picture that folder has but this install can't take
    /// (its own file of that name lacks it) is not missing there.
    fn missing_there(&self, key: &Key, value: &str) -> bool {
        let Some((package, object, kind)) = names_package(key, value) else {
            return false;
        };
        if !plain_package_name(&package)
            || object.is_empty()
            || package_file(&self.target.game, &package)
                .is_some_and(|p| self.has_object(&p, &object, kind))
        {
            return false;
        }
        package_file(&self.old.root, &package).is_none_or(|p| {
            fs::canonicalize(p)
                .ok()
                .filter(|real| real.starts_with(&self.old.boundary))
                .is_some_and(|real| !self.has_object(&real, &object, kind))
        })
    }

    /// Whether the value `value` of `key` names a picture this install has.
    fn loads_here(&self, key: &Key, value: &str) -> bool {
        names_package(key, value).is_some_and(|(package, object, kind)| {
            !object.is_empty()
                && package_file(&self.target.game, &package)
                    .is_some_and(|p| self.has_object(&p, &object, kind))
        })
    }

    /// What happens to the InstaGibPlus crosshair unit once the entries
    /// broken here are out of `values` (`before`: the values before that;
    /// `drew`: a layer was in use after the import before that).
    ///
    /// - Switched off in the folder the player picked: its layers aren't in
    ///   use there and come over as they can. Only when this install's
    ///   factory stays on (that folder doesn't set it) and nothing would be
    ///   drawn does this install's crosshair stay.
    /// - Switched on there: the layers after the import must draw something
    ///   on both builds ([`Layout`]), and no layer in use may have lost its
    ///   picture because that folder lacks it too. Otherwise, when the old
    ///   install had the same problem, the player is asked; Yes also leaves
    ///   out the layers in use that draw nothing. When the launcher can't
    ///   bring what made it show there, or Yes would draw nothing at all,
    ///   this install's crosshair stays.
    fn igplus_crosshair(
        &self,
        keys: &[Key],
        before: &[(Key, String, bool)],
        values: &mut Vec<(Key, String, bool)>,
        left_out: &mut Vec<String>,
        drew: bool,
    ) -> Crosshair {
        let old_on = keys
            .iter()
            .find(|k| k.key.eq_ignore_ascii_case("bUseCrosshairFactory"))
            .and_then(|k| self.old_value(k))
            .is_some_and(|(v, _)| is_true(&v));
        // Layers in use whose picture the other folder lacks as well.
        let missing: Vec<(usize, String)> = before
            .iter()
            .filter(|(k, v, _)| {
                layer_in_use(v)
                    && !values.iter().any(|(kept, _, _)| kept.key == k.key)
                    && self.missing_there(k, v)
            })
            .filter_map(|(k, v, _)| Some((layer_slot(k)?, layer_texture(v)?)))
            .collect();
        // The old install's layers, less those whose picture it lacked.
        let source: Vec<Option<String>> = (0..Layout::Next.layers())
            .map(|i| {
                let key = keys.iter().find(|k| layer_slot(k) == Some(i))?;
                if missing.iter().any(|(m, _)| *m == i) {
                    return None;
                }
                self.old_value(key).map(|(v, _)| v)
            })
            .collect();
        let picked = self.old.from.picked();
        let nothing = || {
            let in_use = source.iter().flatten().any(|v| layer_in_use(v));
            if old_on && in_use && !shows(&source, Layout::Next) && !shows(&source, Layout::Newnet)
            {
                format!("in {picked} its layers in use have no width or height, so it shows no crosshair there either.")
            } else if drew {
                "none of its layers can come over, and without one the game shows no crosshair."
                    .to_string()
            } else if old_on {
                format!("in {picked} it is switched on with no layer in use, and with that the game shows no crosshair.")
            } else {
                format!("its layers from {picked} leave no layer in use, and with that the game shows no crosshair.")
            }
        };
        let after = self.layers_after(keys, values);
        if !old_on {
            if !self.factory_on(keys, values) {
                return Crosshair::Import;
            }
            if !shows(&after, Layout::Next) {
                return Crosshair::Keep(nothing());
            }
            // The factory stays this install's: its layers must not stop
            // showing on a server where they show now.
            let here = self.layers_after(keys, &[]);
            if !shows(&after, Layout::Newnet) && shows(&here, Layout::Newnet) {
                return Crosshair::Keep(format!(
                    "with its layers from {picked} it wouldn't show on ictf-all and cup servers, because that game version draws only the first ten layers."
                ));
            }
            return Crosshair::Import;
        }
        let (next, newnet) = (shows(&after, Layout::Next), shows(&after, Layout::Newnet));
        if next && newnet && missing.is_empty() {
            return Crosshair::Import;
        }
        // It showed there with layers that can't come over: the old
        // install didn't have this problem.
        if (!next && shows(&source, Layout::Next)) || (!newnet && shows(&source, Layout::Newnet)) {
            return Crosshair::Keep(if next {
                "on ictf-all and cup servers it wouldn't show, because the layers it needs there can't come over.".to_string()
            } else {
                nothing()
            });
        }
        // Yes leaves out the layers in use that draw nothing.
        let mut yes = values.clone();
        let mut yes_out = Vec::new();
        yes.retain(|(k, v, _)| {
            let empty = layer_slot(k).is_some()
                && layer_in_use(v)
                && !layer_draws(v, Layout::Next)
                && !layer_draws(v, Layout::Newnet)
                && !self.target.get(k).is_some_and(|n| same(&n, v));
            if empty {
                yes_out.push(format!(
                    "{} is left out: it has no width or height, so it draws nothing.",
                    player_name(k)
                ));
            }
            !empty
        });
        let after = self.layers_after(keys, &yes);
        let (next, newnet) = (shows(&after, Layout::Next), shows(&after, Layout::Newnet));
        if !next && !newnet {
            return Crosshair::Keep(nothing());
        }
        *values = yes;
        left_out.extend(yes_out);
        let mut pictures: Vec<&str> = Vec::new();
        for (_, p) in &missing {
            if !pictures.iter().any(|q| q.eq_ignore_ascii_case(p)) {
                pictures.push(p);
            }
        }
        let mut text: Vec<String> = Vec::new();
        let picked = self.old.from.picked();
        match pictures.as_slice() {
            [] => {}
            [one] => text.push(format!(
                "Your crosshair uses the picture {one}, which isn't in {picked}."
            )),
            [first @ .., last] => text.push(format!(
                "Your crosshair uses the pictures {} and {last}, which aren't in {picked}.",
                first.join(", ")
            )),
        }
        if !newnet {
            text.push("On ictf-all and cup servers this crosshair won't show, because that game version draws only the first ten layers.".into());
        }
        if !next {
            text.push("On the other PG servers this crosshair won't show, because its shapes are smaller than one pixel.".into());
        }
        text.push("Your old install had the same problem.".into());
        text.push(
            match pictures.len() {
                0 => "Import the crosshair anyway?",
                1 => "Import the crosshair without it?",
                _ => "Import the crosshair without them?",
            }
            .into(),
        );
        Crosshair::Ask(text.join(" "))
    }

    /// The question about the InstaGibPlus crosshair with `text`, and what
    /// No writes: the factory switched off and PG's crosshair selected (the
    /// crosshair list and pick of PG's settings index); only what differs
    /// from this install is written. No is offered only when PG's settings
    /// index has that crosshair and this install has its picture; without
    /// it, an answer other than Yes leaves both crosshairs of this install
    /// as they are, and the sentence says why.
    fn question(&self, keys: &[Key], text: String) -> Question {
        let mut no = Vec::new();
        let list: Vec<Key> = policy::list()
            .into_iter()
            .find_map(|item| match item.kind {
                Kind::Unit { id, keys, .. } if id == policy::CROSSHAIR_UNIT => Some(keys),
                _ => None,
            })
            .unwrap_or_default();
        let pg = |k: &Key| {
            self.ctx
                .index
                .known(k.file, k.section, &k.key)
                .map(|known| known.value.clone())
        };
        let shown = list
            .iter()
            .find(|k| k.key.eq_ignore_ascii_case("Crosshair"))
            .and_then(pg)
            .and_then(|n| n.trim().parse::<usize>().ok())
            .and_then(|n| {
                list.iter()
                    .find(|k| k.key.eq_ignore_ascii_case(&format!("CrossHairs[{n}]")))
            })
            .and_then(|k| pg(k).map(|v| (k, v)));
        let loads = shown.as_ref().is_some_and(|(k, v)| self.loads_here(k, v));
        if !loads {
            let why = if shown.is_some() {
                "PG's crosshair isn't in this install; click Update to put PG's files back, then import again."
            } else {
                "the launcher doesn't have PG's settings list yet; click Check for updates, then import again."
            };
            return Question {
                text,
                no_label: None,
                no,
                no_line: format!("Your crosshair stays as it is because {why}"),
                with: Vec::new(),
                key: String::new(),
            };
        }
        if let Some(k) = keys
            .iter()
            .find(|k| k.key.eq_ignore_ascii_case("bUseCrosshairFactory"))
        {
            if self.target.get(k).is_some_and(|v| is_true(&v)) {
                no.push(self.entry(k, "False".into()));
            }
        }
        no.extend(list.iter().filter_map(|k| {
            let v = pg(k)?;
            (!self.target.get(k).is_some_and(|n| same(&n, &v))).then(|| self.entry(k, v))
        }));
        Question {
            text,
            no_label: Some("No, use PG's crosshair".into()),
            no,
            no_line:
                "The InstaGibPlus crosshair is switched off, so the game shows PG's crosshair."
                    .into(),
            with: Vec::new(),
            key: String::new(),
        }
    }

    /// What the setting `key` = `value` needs from a package (see
    /// [`build`]): `Ok(None)` when it names no package, or its object is in
    /// the package this install has and the other folder has no custom pack
    /// of that name with other bytes and the same object
    /// ([`Self::other_pack_here`]); `Ok(Some(pack))` when the pack is
    /// copied from the other folder, whose file has the object; otherwise
    /// why the value is broken here and stays out.
    fn entry_pack(&self, row: &str, key: &Key, value: &str) -> Result<Option<PackSource>, String> {
        let Some((package, object, kind)) = names_package(key, value) else {
            return Ok(None);
        };
        let what = match kind {
            Ref::Texture => "picture",
            Ref::Sound => "sound",
            Ref::Class if key.key.eq_ignore_ascii_case("Voice") => "voice",
            Ref::Class => "model",
            Ref::Skin => "skin",
            Ref::Face => "face",
        };
        let object_name = object.join(".");
        if !plain_package_name(&package) || object.is_empty() {
            return Err(format!(
                "its value doesn't name a {what} the game can find."
            ));
        }
        let file_of = |path: &Path| {
            path.file_name()
                .map_or_else(|| package.clone(), |n| n.to_string_lossy().into_owned())
        };
        // The game uses this install's file when it has one. The launcher
        // never replaces it, so a custom pack of the same name with other
        // bytes in the other folder can't bring its object over.
        let picked = self.old.from.picked();
        if let Some(path) = package_file(&self.target.game, &package) {
            if crate::ut99::links::kind(&path).is_ok_and(|k| k == crate::ut99::links::Kind::Link) {
                return Err(link_refusal(&path).to_string());
            }
            if !self.has_object(&path, &object, kind) {
                return Err(format!(
                    "this install's file {} has no {what} named {object_name}.",
                    file_of(&path)
                ));
            }
            if self.other_pack_here(&path, &package, &object, kind) {
                return Err(format!(
                    "this install's file {} differs from the one in {picked}, and the launcher doesn't replace it.",
                    file_of(&path)
                ));
            }
            return Ok(None);
        }
        let Some(source) = package_file(&self.old.root, &package) else {
            return Err(format!(
                "its file {package} is in neither this install nor {picked}."
            ));
        };
        let name = file_of(&source);
        // Nothing outside the folder the player picked is read.
        let Some(source) = fs::canonicalize(&source)
            .ok()
            .filter(|real| real.starts_with(&self.old.boundary))
        else {
            return Err(format!(
                "its file {name} leads outside {picked}, so it isn't copied."
            ));
        };
        if !self.has_object(&source, &object, kind) {
            return Err(format!(
                "the file {name} in {picked} has no {what} named {object_name}."
            ));
        }
        let Some((folder, ext)) = kind.copy_to() else {
            return Err(format!(
                "its file {name} is only in {picked}, and the launcher doesn't copy models, voices or skins."
            ));
        };
        let Some(reserved) = self.ctx.reserved else {
            return Err(format!(
                "its file {name} can be copied only when PG's files are up to date. Try again later."
            ));
        };
        if reserved.has(&package) {
            return Err(format!(
                "PG has a file of the same name as {name}, so yours isn't copied."
            ));
        }
        let in_place = source
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            && source
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|f| f.eq_ignore_ascii_case(folder));
        if !in_place {
            return Err(format!(
                "its file {name} isn't a .{ext} file in {folder}, so it isn't copied."
            ));
        }
        let size = fs::metadata(&source).map_or(u64::MAX, |m| m.len());
        if size > package::MAX_PACK_BYTES {
            return Err(format!(
                "its file {name} is larger than 16 MB, so it isn't copied."
            ));
        }
        let bytes = fs::read(&source)
            .map_err(|e| format!("the launcher couldn't read its file {name} ({e})."))?;
        package::check(&bytes).map_err(|_| {
            format!("its file {name} isn't a package the game can read, so it isn't copied.")
        })?;
        Ok(Some(PackSource {
            row: row.to_string(),
            pack: PackCopy {
                folder: folder.to_string(),
                name,
                bytes: bytes.len() as u64,
            },
            path: source,
            sha256: Sha256::digest(&bytes).into(),
        }))
    }

    /// The packs of a unit, entry by entry, following the rule that a
    /// broken setting is not imported. Each value that changes and names a
    /// package is checked ([`Self::entry_pack`]); one that is broken here is
    /// taken out of `values`, so this install keeps its value for that key
    /// (a list keeps every other entry in its slot). Then:
    ///
    /// - a model left out takes its skin and face with it;
    /// - a pick into a list (`Crosshair`, the hit sound picks) whose slot
    ///   was left out is pointed at what this install showed before the
    ///   import ([`Self::repoint`]).
    ///
    /// Returns the packs to copy and one sentence per entry left out.
    fn unit_packages(
        &self,
        row: &str,
        id: &str,
        values: &mut Vec<(Key, String, bool)>,
    ) -> (Vec<PackSource>, Vec<String>) {
        let mut packs: Vec<PackSource> = Vec::new();
        let mut left_out = Vec::new();
        let mut dropped: Vec<String> = Vec::new();
        values.retain(|(key, value, _)| {
            if self.target.get(key).is_some_and(|n| same(&n, value)) {
                // The same text can still name another file's object here:
                // a pick pointed at it would then not be what it was there.
                let Some(file) = self.differing_pack(key, value) else {
                    return true;
                };
                left_out.push(format!(
                    "{} is left out: this install's file {file} differs from the one in {}, and the launcher doesn't replace it.",
                    player_name(key),
                    self.old.from.picked()
                ));
                dropped.push(key.key.to_ascii_lowercase());
                return false;
            }
            match self.entry_pack(row, key, value) {
                Ok(found) => {
                    if let Some(pack) = found {
                        if !packs
                            .iter()
                            .any(|p| p.pack.name.eq_ignore_ascii_case(&pack.pack.name))
                        {
                            packs.push(pack);
                        }
                    }
                    true
                }
                Err(why) => {
                    left_out.push(format!("{} is left out: {why}", player_name(key)));
                    dropped.push(key.key.to_ascii_lowercase());
                    false
                }
            }
        });
        if id == policy::CHARACTER_UNIT && dropped.iter().any(|k| k == "class") {
            values.retain(|(key, _, _)| {
                let looks = ["skin", "face"]
                    .iter()
                    .any(|k| key.key.eq_ignore_ascii_case(k));
                if looks {
                    left_out.push(format!(
                        "{} is left out, because your model is left out.",
                        player_name(key)
                    ));
                }
                !looks
            });
        }
        let (list, count_key, size, picks, what): (&str, Option<&str>, usize, &[&str], &str) =
            match id {
                policy::CROSSHAIR_UNIT => (
                    "CrossHairs",
                    Some("CrosshairCount"),
                    20,
                    &["Crosshair"],
                    "crosshair",
                ),
                policy::HIT_SOUND_UNIT => (
                    "sHitSound",
                    None,
                    policy::igplus_len("sHitSound"),
                    &[
                        "SelectedHitSound",
                        "SelectedTeamHitSound",
                        "HitSound",
                        "TeamHitSound",
                    ],
                    "hit sound",
                ),
                _ => return (packs, left_out),
            };
        let list_spec = ListSpec {
            list,
            count_key,
            size,
            what,
        };
        for pick in picks {
            if let Some(line) = self.repoint(values, &dropped, &list_spec, pick) {
                left_out.push(line);
            }
        }
        (packs, left_out)
    }

    /// When the old pick `pick` points at a slot of the list that was left
    /// out, point it at what this install showed before the import:
    ///
    /// 1. the slot of the list as it will be after the import that holds
    ///    the value this install's pick showed (its own slot first);
    /// 2. otherwise the left-out slot itself, which keeps this install's
    ///    value, when that is not empty;
    /// 3. otherwise the first slot that is not empty.
    ///
    /// Only slots within the list's count are taken. The pick is then this
    /// install's own (left out of `values`) or the slot found. Returns what
    /// the player ends up with, for the row; `None` when the pick's slot
    /// came over.
    fn repoint(
        &self,
        values: &mut Vec<(Key, String, bool)>,
        dropped: &[String],
        spec: &ListSpec<'_>,
        pick: &str,
    ) -> Option<String> {
        let at = values
            .iter()
            .position(|(k, _, _)| k.key.eq_ignore_ascii_case(pick))?;
        let old_slot = values[at].1.trim().to_string();
        let left_out_slot = format!("{}[{old_slot}]", spec.list).to_ascii_lowercase();
        if !dropped.contains(&left_out_slot) {
            return None;
        }
        let pick_key = values[at].0.clone();
        let key = |i: usize| Key {
            file: pick_key.file,
            section: if spec.list == "CrossHairs" {
                policy::CHALLENGE_HUD
            } else {
                pick_key.section
            },
            key: format!("{}[{i}]", spec.list),
        };
        // The list as it will be: an imported entry, else this install's.
        let merged: Vec<Option<String>> = (0..spec.size)
            .map(|i| {
                let k = key(i);
                values
                    .iter()
                    .find(|(v, _, _)| v.key.eq_ignore_ascii_case(&k.key))
                    .map(|(_, v, _)| v.clone())
                    .or_else(|| self.target.get(&k))
            })
            .collect();
        let count = spec
            .count_key
            .and_then(|c| {
                values
                    .iter()
                    .find(|(k, _, _)| k.key.eq_ignore_ascii_case(c))
                    .map(|(_, v, _)| v.clone())
                    .or_else(|| {
                        self.target.get(&Key {
                            file: SettingsFile::User,
                            section: policy::CHALLENGE_HUD,
                            key: c.to_string(),
                        })
                    })
            })
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(spec.size, |c| c.min(spec.size));
        let usable = |i: usize| {
            i < count
                && merged[i]
                    .as_deref()
                    .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("None"))
        };
        let now_pick = self.target.get(&pick_key);
        let now_slot = now_pick
            .as_deref()
            .and_then(|v| v.trim().parse::<usize>().ok());
        let shown = now_slot.and_then(|i| self.target.get(&key(i)));
        let found = shown.as_deref().and_then(|shown| {
            now_slot
                .into_iter()
                .chain(0..spec.size)
                .find(|&i| usable(i) && merged[i].as_deref().is_some_and(|m| same(m, shown)))
        });
        let picked = player_name(&pick_key);
        let noun = match pick_key.key.to_ascii_lowercase().as_str() {
            "selectedteamhitsound" | "teamhitsound" => "team hit sound",
            _ => spec.what,
        };
        let (slot, line) = if let Some(i) = found {
            (
                i,
                format!("{picked} couldn't come over, so this install's {noun} stays selected."),
            )
        } else if let Some(i) = old_slot.parse::<usize>().ok().filter(|&i| usable(i)) {
            (
                i,
                format!(
                    "{picked} couldn't come over, and this install's {noun} isn't in your list any more, so {} is selected.",
                    player_name(&key(i))
                ),
            )
        } else if let Some(i) = (0..spec.size).find(|&i| usable(i)) {
            (
                i,
                format!(
                    "{picked} couldn't come over, so {}, the first in your list, is selected.",
                    player_name(&key(i))
                ),
            )
        } else {
            values.remove(at);
            return Some(format!(
                "{picked} couldn't come over, so this install's pick stays."
            ));
        };
        if now_slot == Some(slot) {
            values.remove(at);
        } else {
            values[at].1 = slot.to_string();
        }
        Some(line)
    }
}

/// A list a pick points into ([`Builder::repoint`]).
struct ListSpec<'a> {
    /// The list's key without its index (`CrossHairs`).
    list: &'a str,
    /// The key that says how many entries count, when there is one.
    count_key: Option<&'a str>,
    /// How many slots the list has.
    size: usize,
    /// What an entry is, for the row.
    what: &'a str,
}

impl Builder<'_> {
    fn entry(&self, key: &Key, yours: String) -> Entry {
        Entry {
            file: key.file.name().to_string(),
            section: key.section.to_string(),
            key: key.key.clone(),
            now: self.target.get(key),
            old: self.old_value(key).map(|(v, _)| v),
            yours,
        }
    }

    fn single(&mut self, group: Group, key: &Key) -> Option<Row> {
        let (value, single_byte) = self.old_value(key)?;
        let now = self.target.get(key);
        let bind = key.section == policy::INPUT;
        if now.as_deref().is_some_and(|n| same(n, &value))
            || (bind && now.is_none() && value.trim().is_empty())
        {
            return None;
        }
        if !self.reads(key) {
            self.kept.push(format!(
                "{} is left out: this version of the game doesn't use it.",
                player_name(key)
            ));
            return None;
        }
        if let Err(why) = validate(key, &value, self.pg_value(key).as_deref(), single_byte) {
            self.kept
                .push(format!("{} is left out: it {why}", player_name(key)));
            return None;
        }
        let id = format!("{}|{}|{}", key.file.name(), key.section, key.key);
        let packs: Vec<PackSource> = match self.entry_pack(&id, key, &value) {
            Ok(found) => found.into_iter().collect(),
            Err(why) => {
                self.kept
                    .push(format!("{} is left out: {why}", player_name(key)));
                return None;
            }
        };
        let fixed = bind && policy::bind_names_fixed(&value);
        let row = Row {
            id,
            group,
            label: key.key.clone(),
            unit: false,
            entries: vec![self.entry(key, value)],
            ticked: !fixed,
            note: fixed.then(|| "This key changes a setting PG keeps fixed.".to_string()),
            packs: packs.iter().map(|p| p.pack.clone()).collect(),
            left_out: Vec::new(),
            lines: Vec::new(),
            question: None,
        };
        self.packs.extend(packs);
        Some(row)
    }

    fn unit(
        &mut self,
        group: Group,
        id: &str,
        label: &str,
        keys: &[Key],
        notes: &mut Vec<String>,
    ) -> Option<Row> {
        let mut values: Vec<(Key, String, bool)> = keys
            .iter()
            .filter_map(|k| self.old_value(k).map(|(v, s)| (k.clone(), v, s)))
            .collect();
        if values.is_empty() {
            return None;
        }
        let mut fov_note = None;
        if id == policy::MOUSE_UNIT {
            let pawn = |k: &str| Key {
                file: SettingsFile::User,
                section: policy::PLAYER_PAWN,
                key: k.to_string(),
            };
            let has_mode = self.old_value(&pawn("FOVFix")).is_some();
            let fov = self
                .old_value(&pawn("DefaultFOV"))
                .or_else(|| self.old_value(&pawn("DesiredFOV")));
            if let (false, Some((fov, single_byte))) = (has_mode, fov) {
                values.retain(|(k, _, _)| {
                    !["DesiredFOV", "DefaultFOV", "DesiredNarrowFOV", "FOVFix"]
                        .iter()
                        .any(|n| k.key.eq_ignore_ascii_case(n))
                });
                for name in ["DesiredFOV", "DefaultFOV", "DesiredNarrowFOV"] {
                    values.push((pawn(name), fov.clone(), single_byte));
                }
                values.push((pawn("FOVFix"), "0".to_string(), false));
                fov_note = Some(format!(
                    "Your old game had no field of view mode. The import keeps the view you had ({}).",
                    fov.trim()
                ));
            }
        }
        // Only what the build reads comes over; what it doesn't is named.
        let mut unread = Vec::new();
        values.retain(|(k, v, _)| {
            let reads = self.reads(k);
            if !reads && !self.target.get(k).is_some_and(|n| same(&n, v)) {
                unread.push(player_name(k));
            }
            reads
        });
        if values
            .iter()
            .all(|(k, v, _)| self.target.get(k).is_some_and(|n| same(&n, v)))
        {
            return None;
        }
        for (k, v, single_byte) in &values {
            if let Err(why) = validate(k, v, self.pg_value(k).as_deref(), *single_byte) {
                self.kept
                    .push(format!("{label} is left out: {} {why}", player_name(k)));
                return None;
            }
        }
        let row_id = format!("unit:{id}");
        let drew_layer = id == policy::IGPLUS_CROSSHAIR_UNIT && self.layer_drawn(keys, &values);
        let before = if id == policy::IGPLUS_CROSSHAIR_UNIT {
            values.clone()
        } else {
            Vec::new()
        };
        let (mut packs, mut left_out) = self.unit_packages(&row_id, id, &mut values);
        if id == policy::CROSSHAIR_UNIT {
            let value = |name: &str| {
                values
                    .iter()
                    .find(|(k, _, _)| k.key.eq_ignore_ascii_case(name))
                    .map(|(_, v, _)| v.clone())
                    .or_else(|| {
                        let key = keys.iter().find(|k| k.key.eq_ignore_ascii_case(name))?;
                        self.target.get(key)
                    })
                    .and_then(|v| crate::ut99::check::as_number(v.trim()))
            };
            if let (Some(pick), Some(count)) = (value("Crosshair"), value("CrosshairCount")) {
                if pick >= count && count > 0.0 {
                    self.kept.push(format!(
                        "{label} is left out: the crosshair you picked isn't in your list."
                    ));
                    return None;
                }
            }
        }
        for name in unread {
            self.kept.push(format!(
                "{name} is left out: this version of the game doesn't use it."
            ));
        }
        // With the factory on, InstaGibPlus hides the game's crosshair and
        // draws only its layers in use that have a size.
        let mut question = None;
        if id == policy::IGPLUS_CROSSHAIR_UNIT
            && (drew_layer
                || values
                    .iter()
                    .any(|(k, v, _)| !self.target.get(k).is_some_and(|n| same(&n, v))))
        {
            match self.igplus_crosshair(keys, &before, &mut values, &mut left_out, drew_layer) {
                Crosshair::Import => {}
                Crosshair::Ask(text) => {
                    // A pack only a left-out layer named isn't copied.
                    packs.retain(|p| {
                        values.iter().any(|(k, v, _)| {
                            names_package(k, v).is_some_and(|(name, _, _)| {
                                p.pack
                                    .name
                                    .split('.')
                                    .next()
                                    .is_some_and(|stem| stem.eq_ignore_ascii_case(&name))
                            })
                        })
                    });
                    question = Some(self.question(keys, text));
                }
                Crosshair::Keep(why) => {
                    self.kept.extend(left_out);
                    self.kept.push(format!(
                        "{label} is left out: {why} This install's crosshair stays as it is."
                    ));
                    return None;
                }
            }
        }
        let changed: Vec<&(Key, String, bool)> = values
            .iter()
            .filter(|(k, v, _)| !self.target.get(k).is_some_and(|n| same(&n, v)))
            .collect();
        if changed.is_empty() {
            // Nothing comes over; what could not is still named.
            self.kept.extend(left_out);
            return None;
        }
        if let Some(note) = fov_note {
            notes.push(note);
        }
        // A mouse axis bind that also changes a setting PG keeps fixed is
        // offered unticked, as a single bind is; the unit stays whole.
        let fixed_binds: Vec<&str> = changed
            .iter()
            .filter(|(k, v, _)| k.section == policy::INPUT && policy::bind_names_fixed(v))
            .map(|(k, _, _)| k.key.as_str())
            .collect();
        let note = match fixed_binds.as_slice() {
            [] => None,
            [one] => Some(format!("The {one} key changes a setting PG keeps fixed.")),
            many => Some(format!(
                "The {} keys change a setting PG keeps fixed.",
                many.join(" and ")
            )),
        };
        let entries = changed
            .into_iter()
            .map(|(k, v, _)| self.entry(k, v.clone()))
            .collect();
        let row = Row {
            id: row_id,
            group,
            label: label.to_string(),
            unit: true,
            entries,
            ticked: note.is_none(),
            note,
            packs: packs.iter().map(|p| p.pack.clone()).collect(),
            left_out,
            lines: Vec::new(),
            question,
        };
        self.packs.extend(packs);
        Some(row)
    }

    /// The "Kept as it is" lines for everything of the other folder that is
    /// not on the list.
    fn kept_off_list(&mut self, listed: &[Item], picture: bool) {
        let on_list = |file: SettingsFile, section: &str, key: &str| {
            listed.iter().any(|item| {
                let keys: Vec<&Key> = match &item.kind {
                    Kind::Single(k) => vec![k],
                    Kind::Unit { keys, .. } => keys.iter().collect(),
                };
                keys.iter().any(|k| {
                    k.file == file
                        && k.section.eq_ignore_ascii_case(section)
                        && k.key.eq_ignore_ascii_case(key)
                })
            })
        };
        let mut secrets = false;
        let mut devices = false;
        let mut mods = false;
        let mut lines = Vec::new();
        for old in &self.old.files {
            let target = &self.target.file(old.file).doc;
            let mut sections: Vec<&str> = Vec::new();
            for name in old.doc.section_names() {
                if !sections.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                    sections.push(name);
                }
            }
            for section in sections {
                let in_target = target
                    .section_names()
                    .any(|s| s.eq_ignore_ascii_case(section));
                let mut keys: Vec<&str> = Vec::new();
                for (k, _) in old.doc.entries(section) {
                    if !keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
                        keys.push(k);
                    }
                }
                for key in keys {
                    if on_list(old.file, section, key) {
                        continue;
                    }
                    let value = old.get(section, key).unwrap_or_default();
                    let never = policy::never(old.file, section, key);
                    if never == Some(Never::Secret) {
                        secrets |= !value.trim().is_empty();
                        continue;
                    }
                    if !in_target {
                        mods = true;
                        continue;
                    }
                    let now = read::get(target, section, key);
                    let differs = !now.is_some_and(|n| same(&n, &value));
                    match never {
                        Some(Never::Device) => devices |= differs,
                        Some(
                            why @ (Never::Forced(_)
                            | Never::Mouse
                            | Never::Network
                            | Never::PgValue
                            | Never::AimHelp
                            | Never::Speech),
                        ) if differs => {
                            let line = match why {
                                Never::Forced(sentence) => sentence.to_string(),
                                other => format!(
                                    "{} {}",
                                    player_name(&Key {
                                        file: old.file,
                                        section: "",
                                        key: key.to_string(),
                                    }),
                                    other.reason()
                                ),
                            };
                            if !lines.contains(&line) {
                                lines.push(line);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        self.kept.extend(lines);
        if devices {
            self.kept.push(
                if picture {
                    "Other renderer, display and sound device settings stay as they are here. You can change them in the launcher or in the game."
                } else {
                    "Brightness, renderer, display and sound device settings stay as they are here. You can change them in the launcher or in the game."
                }
                .into(),
            );
        }
        if secrets {
            self.kept.push(Never::Secret.reason().into());
        }
        if mods {
            self.kept.push(
                "Settings of server mods (ACE, map vote, NewNet, …) stay out: the servers send them again."
                    .into(),
            );
        }
    }
}

/// The setting `key` as a player knows it, to start a sentence:
/// "Crosshair 18", "Hit sound 3", "Your model", "The F key".
fn player_name(key: &Key) -> String {
    let lower = key.key.to_ascii_lowercase();
    let index = |prefix: &str| {
        lower
            .strip_prefix(prefix)
            .and_then(|r| r.strip_suffix(']'))
            .map(str::to_string)
    };
    let listed = [
        ("crosshairs[", "Crosshair"),
        ("shitsound[", "Hit sound"),
        ("crosshairlayers[", "IG+ crosshair layer"),
        ("weaponpriority[", "Weapon order place"),
        ("aliases[", "Alias"),
        ("skinenemyindexmap[", "Enemy skin map entry"),
        ("skinteamindexmap[", "Team skin map entry"),
    ];
    if let Some(name) = listed
        .iter()
        .find_map(|(prefix, name)| index(prefix).map(|n| format!("{name} {n}")))
    {
        return name;
    }
    let player = key.section == policy::DEFAULT_PLAYER;
    let named = match lower.as_str() {
        "class" if player => "Your model",
        "skin" if player => "Your skin",
        "face" if player => "Your face",
        "voice" if player => "Your voice",
        "overrideclass" if player => "Your forced model",
        "team" if player => "Your team",
        "name" if player => "Your name",
        "crosshair" => "Your selected crosshair",
        "selectedhitsound" => "Your selected hit sound",
        "selectedteamhitsound" => "Your selected team hit sound",
        "hitsound" => "Your selected hit sound (older InstaGibPlus)",
        "teamhitsound" => "Your selected team hit sound (older InstaGibPlus)",
        _ if key.section == policy::INPUT => return format!("The {} key", key.key),
        _ => return key.key.clone(),
    };
    named.to_string()
}

/// Whether the other folder has demos or screenshots.
fn has_demos(old: &OldFolder) -> bool {
    let non_empty = |dir: Option<PathBuf>| {
        dir.and_then(|d| fs::read_dir(d).ok())
            .is_some_and(|mut e| e.next().is_some())
    };
    non_empty(find_in(&old.root, "Demos").ok().flatten())
        || non_empty(find_in(&old.system, "Screenshots").ok().flatten())
}

/// The plan for importing `old` into `target` (see the module docs).
#[must_use]
pub fn build(old: &OldFolder, target: &Target, ctx: &Context<'_>) -> Plan {
    let listed = policy::list();
    let mut b = Builder {
        old,
        target,
        ctx,
        kept: Vec::new(),
        packs: Vec::new(),
        exports: RefCell::new(HashMap::new()),
        same_files: RefCell::new(HashMap::new()),
    };
    let mut groups: Vec<GroupView> = Vec::new();
    for group in Group::ALL {
        let mut rows = Vec::new();
        let mut notes = Vec::new();
        for item in listed.iter().filter(|i| i.group == group) {
            let row = match &item.kind {
                Kind::Single(key) => b.single(group, key),
                Kind::Unit { id, label, keys } => b.unit(group, id, label, keys, &mut notes),
            };
            rows.extend(row);
        }
        if rows.is_empty() {
            continue;
        }
        if group == Group::Mouse {
            let raw = old
                .file(SettingsFile::UnrealTournament)
                .and_then(|f| f.get("WinDrv.WindowsClient", "UseRawHIDInput"))
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
            if !raw {
                notes.push(
                    "Your old game read the mouse through Windows' pointer speed. This install reads it directly, so the same sensitivity can feel different."
                        .into(),
                );
            }
        }
        groups.push(GroupView {
            group,
            label: group.label(),
            rows,
            notes,
        });
    }
    let prepared = look::prepare_known(old, &target.game);
    let picture = look::list(&prepared, old, target, ctx.index);
    // The line about passed-over settings goes under the group when it is there.
    let (skipped_note, skipped_kept) = if picture.rows.is_empty() {
        (None, picture.skipped)
    } else {
        (picture.skipped, None)
    };
    if !picture.rows.is_empty() {
        groups.push(GroupView {
            group: Group::Picture,
            label: Group::Picture.label(),
            rows: picture.rows,
            notes: picture
                .note
                .into_iter()
                .chain(picture.assumed)
                .chain(skipped_note)
                .collect(),
        });
    }
    let has_picture = groups.iter().any(|g| g.group == Group::Picture);
    b.kept_off_list(&listed, has_picture);
    b.kept.extend(picture.kept);
    b.kept.extend(skipped_kept);
    let kept = b.kept;
    let packs = b.packs;
    seal_questions(&mut groups);
    Plan {
        preview: Preview {
            source: old.source.clone(),
            found: old
                .files
                .iter()
                .map(|f| f.file.name().to_string())
                .collect(),
            unread: old
                .unread
                .iter()
                .map(|(f, why)| why.sentence(*f, old.from))
                .collect(),
            digest: look::digest(&old.digest, &prepared.token),
            groups,
            kept,
            demos: has_demos(old),
        },
        packs,
    }
}

/// Each question's rows that come over only with Yes (the crosshair list
/// and pick, when the list has it) and its key: the digest of the
/// question, its choices, what each writes and those rows.
fn seal_questions(groups: &mut [GroupView]) {
    let crosshairs = format!("unit:{}", policy::CROSSHAIR_UNIT);
    let listed = groups
        .iter()
        .flat_map(|g| &g.rows)
        .any(|r| r.id == crosshairs);
    for row in groups.iter_mut().flat_map(|g| g.rows.iter_mut()) {
        let Some(q) = row.question.as_mut() else {
            continue;
        };
        q.with = if listed && row.id != crosshairs {
            vec![crosshairs.clone()]
        } else {
            Vec::new()
        };
        let shown = serde_json::json!({
            "row": row.id,
            "yes": row.entries,
            "packs": row.packs,
            "text": q.text,
            "no_label": q.no_label,
            "no": q.no,
            "no_line": q.no_line,
            "with": q.with,
        });
        q.key = read::hex(&Sha256::digest(shown.to_string().as_bytes()));
    }
}

impl Preview {
    /// Every row, in list order.
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.groups.iter().flat_map(|g| g.rows.iter())
    }
}
