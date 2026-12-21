//! PG's maps and server packages in the game's normal folders (`Maps`,
//! `Textures`, `Sounds`, `Music`, `System`), named by a content index the
//! signed manifest's `content` entry points at.
//!
//! Three parts:
//!
//! - [`verify_index`] checks the downloaded index against the manifest's
//!   digest and then every rule an entry must keep; one broken rule refuses
//!   the whole index.
//! - [`download`] fetches the zip of every file the game lacks into the
//!   launcher's own cache folder, through a [`Fetch`] the caller supplies (the
//!   app's resumable downloader; a fake in the tests), and checks each zip's
//!   digest. The game may run meanwhile: nothing in its folders is touched.
//! - [`place`] puts the files into the game while it is closed (the caller
//!   makes sure of that). Each file is unpacked into a temporary name in its
//!   destination folder, checked (plain SHA-256 and the GUID in the package
//!   header) and moved to its real name with a move that refuses to replace.
//!   A crash at any point leaves at most files under names of the launcher's
//!   own exact shape, which the next run settles; never a partial file under
//!   a real name.
//!
//! Nothing of the player's is ever replaced or deleted. A path that holds the
//! same bytes counts as done; a path that holds other bytes is left as it is
//! and listed. Before downloading, a file of the same path and digest in the
//! previous build kept by an update (`game.old`) is used instead.
//!
//! Every group is placed in this phase; the groups are kept on each entry so
//! a later phase can let the player choose.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use ncp_manifest::ut99::Artifact;
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempPath};
use thiserror::Error;
use zip::CompressionMethod;

use super::boundary::{Closed, Dest};
use super::commit::{self, NotReplaced};
use super::links;
use super::preset::is_device_name;
use super::record::{FileHash, PlacedBatch};

/// Schema version of [`ContentIndex`] this launcher understands.
pub const INDEX_SCHEMA_VERSION: u32 = 1;

/// The most the launcher downloads for the index, whatever the manifest
/// says. About 100 entries are 60 KB. The publish script enforces the same.
pub const MAX_INDEX_BYTES: u64 = 1024 * 1024;

/// The most entries an index may have.
pub const MAX_FILES: usize = 4_000;

/// The largest file (plain, and its zip) an entry may name. The largest live
/// file is 47 MB. The publish script enforces the same.
pub const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// The most all plain files of an index may add up to (659 MiB in December
/// 2026). The downloads add up to less: they are compressed. The publish
/// script enforces the same.
pub const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The longest file name an entry may have.
pub const MAX_NAME_LEN: usize = 64;

/// The folders files may go into, each with the one extension it takes.
pub const FOLDERS: [(&str, &str); 5] = [
    ("Maps", "unr"),
    ("Textures", "utx"),
    ("Sounds", "uax"),
    ("Music", "umx"),
    ("System", "u"),
];

/// Text files a package brings along, by folder and extension: its
/// localisation (`System/*.int`), its own settings (`System/*.ini`) and a
/// notice such as its licence (`Help/*.txt`). Allowed only under a name a
/// `System/*.u` entry of the same group justifies ([`justifies`]); they
/// carry no GUID.
pub const TEXT_FILES: [(&str, &str); 3] = [("System", "int"), ("System", "ini"), ("Help", "txt")];

/// The game's own settings files, never placed whatever an index says: the
/// `System` `.ini` names of a stock 469f RC7 install after a game start,
/// PG's preset and its anticheat (as a launcher-made install has them).
const SETTINGS_FILES: [&str; 15] = [
    "unrealtournament.ini",
    "user.ini",
    "default.ini",
    "defuser.ini",
    "manifest.ini",
    "unrealed.ini",
    "opengldrv.ini",
    "mplaynow.ini",
    "udemo.ini",
    "instagibplus.ini",
    "newctf.ini",
    "ace.ini",
    "acenew.ini",
    "acetemp.ini",
    "nploader.ini",
];

/// Name prefixes of the anticheat's packages: the servers send them and a
/// build switch drops them, so they are never placed.
const ANTICHEAT_PREFIXES: [&str; 3] = ["ace", "iace", "nploader"];

/// Free space kept on each drive on top of what a round needs, as the
/// install does (0.5 GB).
pub const SPACE_RESERVE: u64 = 512 * 1024 * 1024;

/// What a file of ours being placed is called after the file's own name,
/// before its random part ([`OWN_RAND_LEN`]).
const TEMP_MARK: &str = ".ncp-new-";

/// What an earlier copy a mod's update moved aside is called after the
/// file's own name, before its random part ([`OWN_RAND_LEN`]). It stays only
/// until the whole update is in.
const ASIDE_MARK: &str = ".ncp-old-";

/// Length of the random part of [`TEMP_MARK`] and [`ASIDE_MARK`] names: ASCII
/// letters and digits, as `tempfile` makes them. Only a name of exactly this
/// shape is taken for one of ours ([`own_file`]).
const OWN_RAND_LEN: usize = 16;

/// The content index: every file PG's pools or a join need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentIndex {
    /// On-wire schema version, [`INDEX_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// When the index was generated. Informational only.
    pub generated_at: DateTime<Utc>,
    /// The groups a file can belong to (the server files, one per mode).
    pub groups: Vec<Group>,
    /// One entry per file.
    pub files: Vec<ContentFile>,
}

/// One group of files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// Name the entries refer to it by.
    pub id: String,
    /// What a player would see.
    pub label: String,
    /// Always placed, whatever the player chooses.
    #[serde(default)]
    pub always: bool,
    /// Queues whose map pools it holds. Display only.
    #[serde(default)]
    pub queues: Vec<String>,
    /// Leagues whose map pools it holds. Display only.
    #[serde(default)]
    pub leagues: Vec<String>,
    /// A mod's group (RT's aim trainer): the files that are in this group
    /// only are the mod's own and may carry [`ContentFile::replaces`]. Maps,
    /// server packages and a file a mod shares with other groups never do.
    #[serde(rename = "mod", default, skip_serializing_if = "std::ops::Not::not")]
    pub mod_group: bool,
    /// The release its files come from (`v1.3.0`), shown by the tab; at
    /// most [`MAX_VERSION_LEN`] letters, digits, dots and dashes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// The longest [`Group::version`].
pub const MAX_VERSION_LEN: usize = 32;

/// The most earlier copies one entry may name in [`ContentFile::replaces`].
pub const MAX_REPLACES: usize = 20;

/// The most releases one earlier copy may name in [`Earlier::versions`].
pub const MAX_RELEASES: usize = 64;

/// One file to place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFile {
    /// `<Folder>/<File>`, relative to the game folder.
    pub path: String,
    /// The package header's GUID, 32 hex digits. Required for a package
    /// (`.unr`, `.utx`, `.uax`, `.umx`, `.u`); absent for a text file
    /// ([`TEXT_FILES`]), which has no header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guid: Option<String>,
    /// SHA-256 of the plain file.
    pub sha256: Sha256Digest,
    /// Size of the plain file.
    pub size_bytes: u64,
    /// A one-entry zip of the file.
    pub download: Artifact,
    /// The groups it belongs to.
    pub groups: Vec<String>,
    /// Queues and leagues that use it. Display only.
    #[serde(default)]
    pub needed_by: Vec<String>,
    /// Earlier copies PG published under this path, each with the release
    /// it came in. Only on a mod's own file (exactly one group, a mod
    /// group). A file in the game with one of these digests is PG's own old
    /// copy and may be replaced (see [`place`]); any other file there stays.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<Earlier>,
}

/// One earlier copy of a mod's file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Earlier {
    /// SHA-256 of the earlier copy.
    pub sha256: Sha256Digest,
    /// The newest release it came in (as [`Group::version`]), when that
    /// release named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Every release that had these bytes at this path, newest first; its
    /// first is [`Self::version`]. Optional: without it only
    /// [`Self::version`] is known (see [`Self::releases`]), and a launcher
    /// that does not know the field reads only that.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<String>,
}

impl Earlier {
    /// The releases that had these bytes at this path, newest first:
    /// [`Self::versions`] when the index names them, else
    /// [`Self::version`].
    pub fn releases(&self) -> impl Iterator<Item = &str> {
        self.versions
            .iter()
            .map(String::as_str)
            .chain(self.version.as_deref().filter(|_| self.versions.is_empty()))
    }
}

impl ContentFile {
    /// Whether `digest` is one of the earlier copies PG published here.
    #[must_use]
    pub fn is_earlier(&self, digest: &Sha256Digest) -> bool {
        self.replaces.iter().any(|e| e.sha256 == *digest)
    }
}

/// Whether the release lists of `replaces` ([`Earlier::versions`]) are
/// valid for a file of the release `current`: on every entry or on none;
/// each at most [`MAX_RELEASES`] valid versions, the first being the
/// entry's [`Earlier::version`]; no release named twice, as one release had
/// one copy at a path; never `current`, which has the file's own bytes.
fn releases_ok(replaces: &[Earlier], current: Option<&str>) -> bool {
    if replaces.iter().all(|e| e.versions.is_empty()) {
        return true;
    }
    let mut named = HashSet::new();
    replaces.iter().all(|e| {
        !e.versions.is_empty()
            && e.versions.len() <= MAX_RELEASES
            && e.version.as_deref() == e.versions.first().map(String::as_str)
            && e.versions
                .iter()
                .all(|v| version_ok(v) && Some(v.as_str()) != current && named.insert(v.as_str()))
    })
}

/// Whether `v` is a valid version: 1 to [`MAX_VERSION_LEN`] letters,
/// digits, dots and dashes.
fn version_ok(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= MAX_VERSION_LEN
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

impl ContentFile {
    fn folder_and_name(&self) -> (&str, &str) {
        self.path.split_once('/').unwrap_or(("", &self.path))
    }

    /// Whether it is a map.
    #[must_use]
    pub fn is_map(&self) -> bool {
        self.folder_and_name().0.eq_ignore_ascii_case("Maps")
    }

    /// File name of its zip in the cache folder, by the zip's own digest.
    /// Not by the plain file's: two entries may hold the same bytes under
    /// two names (DOM-CampgroundsLE14 and DOM-Campgrounds-sDOM-LE14 do), and
    /// one zip would then overwrite the other's in the cache.
    fn zip_name(&self) -> String {
        format!("{}.zip", self.download.sha256)
    }
}

/// Why content can't be read or placed.
#[derive(Debug, Error)]
pub enum ContentError {
    /// The manifest names a larger index than [`MAX_INDEX_BYTES`], or the host
    /// sent more than the manifest names.
    #[error("the PG maps list is larger than {max} bytes")]
    IndexTooLarge {
        /// The most that was allowed.
        max: u64,
    },
    /// The index download is shorter than the manifest says.
    #[error("the PG maps list has {actual} bytes, the signed manifest says {expected}")]
    IndexSizeMismatch {
        /// The size the manifest names.
        expected: u64,
        /// The size that arrived.
        actual: u64,
    },
    /// The index is not the file the manifest signs.
    #[error("the PG maps list does not match the signed manifest")]
    IndexDigestMismatch,
    /// The index is not JSON of the expected shape.
    #[error("the PG maps list can't be read: {0}")]
    IndexUnreadable(String),
    /// An entry breaks a rule; the whole index is refused.
    #[error("the PG maps list was refused: {what}: {rule}")]
    Refused {
        /// The entry (its path) or part of the index.
        what: String,
        /// The rule it breaks.
        rule: &'static str,
    },
    /// A drive has too little free space; the round stopped and is tried
    /// again next time. Finished files and partial downloads are kept.
    #[error("Not enough free disk space for PG maps: about {} MB needed, {} MB free.", mb(*needed), mb(*free))]
    NoSpace {
        /// Bytes needed, the reserve included.
        needed: u64,
        /// Bytes free.
        free: u64,
    },
    /// The work was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// The installed game folder was replaced while the round ran (an
    /// install, update or switch, a Reinstall, going back): nothing more is
    /// placed by it; a new round starts for the new folder.
    #[error("the game folder was replaced meanwhile")]
    TreeChanged,
    /// A newer signed manifest names another index or none, or the one that
    /// named this index expired: nothing more is placed from it; a new round
    /// takes what the manifest names now.
    #[error("PG's maps list changed meanwhile")]
    ListChanged,
    /// An update or going back of the game was interrupted and is not
    /// finished yet: nothing goes into the game and nothing is taken from the
    /// build kept aside until it is.
    #[error("PG maps wait until the interrupted game update is finished.")]
    SwitchPending,
    /// The game folder is not one the launcher made (no valid build record,
    /// or a link): nothing is placed into it.
    #[error("the game folder isn't one the launcher made")]
    NotOurs,
    /// Our game runs: a repair moves nothing of the player's while it does.
    #[error("the game is running")]
    GameRunning,
    /// A file operation failed.
    #[error("couldn't {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// On which path.
        path: PathBuf,
        /// The error.
        source: io::Error,
    },
}

/// Bytes as whole MB (2^20), rounded up.
fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

/// Refuse when the drive of `dir` has less than `bytes` plus
/// [`SPACE_RESERVE`] free. A drive whose free space can't be read is not
/// refused.
fn check_space(layout: Layout<'_>, dir: &Path, bytes: u64) -> Result<(), ContentError> {
    if bytes == 0 {
        return Ok(());
    }
    let needed = bytes.saturating_add(SPACE_RESERVE);
    match (layout.free_space)(dir) {
        Some(free) if free < needed => Err(ContentError::NoSpace { needed, free }),
        _ => Ok(()),
    }
}

/// Refuse a step that needs `cache_bytes` on the cache's drive and
/// `game_bytes` on the game's: one figure when they share a drive.
fn check_budget(layout: Layout<'_>, cache_bytes: u64, game_bytes: u64) -> Result<(), ContentError> {
    if layout.shared_drive {
        check_space(layout, layout.game, cache_bytes.saturating_add(game_bytes))
    } else {
        check_space(layout, layout.cache, cache_bytes)?;
        check_space(layout, layout.game, game_bytes)
    }
}

fn io_error<'a>(
    action: &'static str,
    path: &'a Path,
) -> impl FnOnce(io::Error) -> ContentError + 'a {
    move |source| ContentError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

// ---- the index -------------------------------------------------------------

/// The index entry of the manifest to download and the most bytes to accept
/// for it, or `None` when the manifest names none.
///
/// # Errors
///
/// [`ContentError::IndexTooLarge`] for an entry over [`MAX_INDEX_BYTES`].
pub fn index_download_limit(
    content: Option<&Artifact>,
) -> Result<Option<(&Artifact, u64)>, ContentError> {
    let Some(content) = content else {
        return Ok(None);
    };
    if content.size_bytes > MAX_INDEX_BYTES {
        return Err(ContentError::IndexTooLarge {
            max: MAX_INDEX_BYTES,
        });
    }
    Ok(Some((content, content.size_bytes)))
}

/// Check downloaded index bytes against the manifest's entry, parse them and
/// check every rule (see [`check_rules`]).
///
/// `stock` holds the paths of the installed build (its record's file list);
/// an entry may not use the file name of any of them.
///
/// # Errors
///
/// A size or digest mismatch, unreadable JSON, or the first rule broken.
pub fn verify_index(
    descriptor: &Artifact,
    bytes: &[u8],
    stock: &BTreeSet<String>,
) -> Result<ContentIndex, ContentError> {
    let actual = bytes.len() as u64;
    if actual > descriptor.size_bytes || actual > MAX_INDEX_BYTES {
        return Err(ContentError::IndexTooLarge {
            max: descriptor.size_bytes.min(MAX_INDEX_BYTES),
        });
    }
    if actual != descriptor.size_bytes {
        return Err(ContentError::IndexSizeMismatch {
            expected: descriptor.size_bytes,
            actual,
        });
    }
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    if &digest != descriptor.sha256.as_bytes() {
        return Err(ContentError::IndexDigestMismatch);
    }
    let index: ContentIndex =
        serde_json::from_slice(bytes).map_err(|e| ContentError::IndexUnreadable(e.to_string()))?;
    check_rules(&index, stock)?;
    Ok(index)
}

fn refuse(what: impl Into<String>, rule: &'static str) -> ContentError {
    ContentError::Refused {
        what: what.into(),
        rule,
    }
}

/// Every rule of the index:
///
/// - the schema version is [`INDEX_SCHEMA_VERSION`]; at most [`MAX_FILES`]
///   entries; group ids are not empty and appear once;
/// - each path is `<Folder>/<File>`, one folder level, the folder one of
///   [`FOLDERS`] with its extension (`Maps/*.unr`, `Textures/*.utx`,
///   `Sounds/*.uax`, `Music/*.umx`, `System/*.u`), or a text file
///   `System/*.int` / `System/*.ini` whose base name is the base name of a
///   `System/*.u` entry sharing a group, alone or followed by letters
///   (`AimTrainer.int`, `AimTrainerMoves.ini` beside `AimTrainer.u`), and
///   never one of the game's settings files;
/// - the file name is valid on Windows: no control character, none of
///   `<>:"/\|?*`, no leading or trailing dot or space, not a device name, at
///   most [`MAX_NAME_LEN`] characters (`[`, `]`, `(`, `)` are allowed);
/// - not the name of a file the game ships (`stock`), and not an anticheat
///   package (`ACE*`, `IACE*`, `NPLoader*`);
/// - a package's name without its extension is not that of a package the
///   game ships, nor of another package of the index (ASCII case ignored):
///   the game finds a package by that name alone, whatever its folder;
/// - `guid` is 32 hex digits for a package and absent for a text file;
/// - no path twice (ASCII case ignored);
/// - each file and its zip at most [`MAX_FILE_BYTES`], all files together at
///   most [`MAX_TOTAL_BYTES`];
/// - the download is HTTPS;
/// - each entry is in at least one group, and only in groups the index has;
/// - a group's `version` is 1 to [`MAX_VERSION_LEN`] letters, digits, dots
///   and dashes;
/// - `replaces` only on an entry whose groups are all mod groups (`mod`),
///   at most [`MAX_REPLACES`] digests, none twice, never the entry's own.
///
/// # Errors
///
/// [`ContentError::Refused`] naming the first entry and rule broken.
pub fn check_rules(index: &ContentIndex, stock: &BTreeSet<String>) -> Result<(), ContentError> {
    if index.schema_version != INDEX_SCHEMA_VERSION {
        return Err(refuse(
            "schema_version",
            "this launcher reads version 1 only",
        ));
    }
    if index.files.len() > MAX_FILES {
        return Err(refuse("files", "the list has too many entries"));
    }
    let mut group_ids = HashSet::new();
    let mut mod_groups = HashSet::new();
    for group in &index.groups {
        if group.id.is_empty() {
            return Err(refuse("groups", "a group has no id"));
        }
        if !group_ids.insert(group.id.as_str()) {
            return Err(refuse(group.id.clone(), "the group id appears twice"));
        }
        if group.version.as_deref().is_some_and(|v| !version_ok(v)) {
            return Err(refuse(
                group.id.clone(),
                "the version must be letters, digits, dots and dashes",
            ));
        }
        if group.mod_group {
            mod_groups.insert(group.id.as_str());
        }
    }
    let stock_names: HashSet<String> = stock
        .iter()
        .map(|p| p.rsplit('/').next().unwrap_or(p).to_ascii_lowercase())
        .collect();
    let stock_packages: HashSet<String> = stock
        .iter()
        .filter(|p| is_package_path(p))
        .map(|p| base_name(p).to_ascii_lowercase())
        .collect();
    let mut packages = HashSet::new();
    let mut seen = HashSet::new();
    let mut total = 0u64;
    let mut texts = Vec::new();
    for file in &index.files {
        let what = || file.path.clone();
        let (name, package) = check_path(&file.path).map_err(|rule| refuse(what(), rule))?;
        let lower = name.to_ascii_lowercase();
        if stock_names.contains(&lower) {
            return Err(refuse(what(), "the game ships a file of this name"));
        }
        if ANTICHEAT_PREFIXES.iter().any(|p| lower.starts_with(p)) {
            return Err(refuse(what(), "anticheat packages are never placed"));
        }
        if package {
            if !file
                .guid
                .as_ref()
                .is_some_and(|g| g.len() == 32 && g.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(refuse(what(), "the GUID is not 32 hex digits"));
            }
        } else {
            if SETTINGS_FILES.contains(&lower.as_str()) {
                return Err(refuse(
                    what(),
                    "the game's own settings files are never placed",
                ));
            }
            if file.guid.is_some() {
                return Err(refuse(what(), "a text file has no GUID"));
            }
            texts.push(file);
        }
        if !seen.insert(file.path.to_ascii_lowercase()) {
            return Err(refuse(what(), "the path appears twice"));
        }
        if package {
            let stem = base_name(&file.path).to_ascii_lowercase();
            if stock_packages.contains(&stem) {
                return Err(refuse(what(), "the game ships a package of this name"));
            }
            if !packages.insert(stem) {
                return Err(refuse(what(), "two packages have this name"));
            }
        }
        if file.size_bytes > MAX_FILE_BYTES || file.download.size_bytes > MAX_FILE_BYTES {
            return Err(refuse(what(), "the file is larger than allowed"));
        }
        total = total.saturating_add(file.size_bytes);
        if total > MAX_TOTAL_BYTES {
            return Err(refuse(what(), "the files add up to more than allowed"));
        }
        if !file.download.url.starts_with("https://") {
            return Err(refuse(what(), "the download is not HTTPS"));
        }
        if file.groups.is_empty() {
            return Err(refuse(what(), "the file is in no group"));
        }
        if file.groups.iter().any(|g| !group_ids.contains(g.as_str())) {
            return Err(refuse(
                what(),
                "the file is in a group the list does not have",
            ));
        }
        if !file.replaces.is_empty() {
            if !matches!(file.groups.as_slice(), [g] if mod_groups.contains(g.as_str())) {
                return Err(refuse(
                    what(),
                    "only a mod's own files (one group, a mod's) replace earlier copies",
                ));
            }
            let digests: HashSet<_> = file.replaces.iter().map(|e| e.sha256).collect();
            let current = index
                .groups
                .iter()
                .find(|g| g.id == file.groups[0])
                .and_then(|g| g.version.as_deref());
            if file.replaces.len() > MAX_REPLACES
                || digests.contains(&file.sha256)
                || digests.len() != file.replaces.len()
                || file
                    .replaces
                    .iter()
                    .any(|e| e.version.as_deref().is_some_and(|v| !version_ok(v)))
                || !releases_ok(&file.replaces, current)
            {
                return Err(refuse(what(), "the earlier copies are not a valid list"));
            }
        }
    }
    for text in texts {
        let base = base_name(&text.path);
        let help = text
            .path
            .split('/')
            .next()
            .unwrap_or("")
            .eq_ignore_ascii_case("Help");
        let justified = index.files.iter().any(|u| {
            u.groups.iter().any(|g| text.groups.contains(g))
                && u.path.to_ascii_lowercase().ends_with(".u")
                && u.path
                    .get(..7)
                    .is_some_and(|f| f.eq_ignore_ascii_case("System/"))
                && justifies(base_name(&u.path), base, help)
        });
        if !justified {
            return Err(refuse(
                text.path.clone(),
                "no package of its group has this base name",
            ));
        }
    }
    Ok(())
}

/// The file name of `path` without its extension.
fn base_name(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Whether `path` names a package by its extension: one of [`FOLDERS`]'
/// extensions, in any folder.
fn is_package_path(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| FOLDERS.iter().any(|&(_, e)| ext.eq_ignore_ascii_case(e)))
}

/// Whether a package of base name `package` brings the text file of base
/// name `text` (ASCII case ignored): in `System` the same name, or it
/// followed by letters; in `Help` (`help`) any name that starts with it.
fn justifies(package: &str, text: &str, help: bool) -> bool {
    text.len() >= package.len()
        && text.is_char_boundary(package.len())
        && text[..package.len()].eq_ignore_ascii_case(package)
        && (help
            || text[package.len()..]
                .bytes()
                .all(|b| b.is_ascii_alphabetic()))
}

/// The file name of `path` and whether it is a package (else a text file),
/// or the rule it breaks.
fn check_path(path: &str) -> Result<(&str, bool), &'static str> {
    let mut parts = path.split('/');
    let (Some(folder), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err("the path must be one folder and a file name");
    };
    let Some(canonical) = canonical_folder(folder) else {
        return Err("the folder must be Maps, Textures, Sounds, Music, System or Help");
    };
    let extension = FOLDERS
        .iter()
        .find(|(f, _)| *f == canonical)
        .map(|&(_, e)| e);
    if name.chars().count() > MAX_NAME_LEN {
        return Err("the file name is too long");
    }
    if name.is_empty()
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return Err("the file name has characters Windows does not allow");
    }
    if name.starts_with(['.', ' ']) || name.ends_with(['.', ' ']) {
        return Err("the file name starts or ends with a dot or a space");
    }
    let stem = name.split('.').next().unwrap_or(name);
    if is_device_name(stem.trim_end()) {
        return Err("the file name is reserved by Windows");
    }
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty() && extension.is_some_and(|e| ext.eq_ignore_ascii_case(e)) =>
        {
            Ok((name, true))
        }
        Some((stem, ext))
            if !stem.is_empty()
                && TEXT_FILES
                    .iter()
                    .any(|&(f, e)| f == canonical && ext.eq_ignore_ascii_case(e)) =>
        {
            Ok((name, false))
        }
        _ => Err("the extension does not belong in that folder"),
    }
}

/// The game folder `folder` names, spelled as the game spells it.
fn canonical_folder(folder: &str) -> Option<&'static str> {
    FOLDERS
        .iter()
        .chain(&TEXT_FILES)
        .map(|&(f, _)| f)
        .find(|f| f.eq_ignore_ascii_case(folder))
}

// ---- package header --------------------------------------------------------

/// Tag at the start of every Unreal package.
const PACKAGE_TAG: u32 = 0x9E2A_83C1;

/// The GUID in the header of the package at `path`, as 32 upper-case hex
/// digits (four little-endian 32-bit words), or `None` when it is not a
/// package. Packages before version 68 keep it as the last heritage entry.
///
/// # Errors
///
/// A read failure.
pub fn package_guid(path: &Path) -> io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = [0u8; 44];
    if len < head.len() as u64 {
        return Ok(None);
    }
    file.read_exact(&mut head)?;
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    if word(0) != PACKAGE_TAG {
        return Ok(None);
    }
    let version = u16::from_le_bytes([head[4], head[5]]);
    let at = if version >= 68 {
        36
    } else {
        let count = u64::from(word(36));
        let offset = u64::from(word(40));
        if count == 0 {
            return Ok(None);
        }
        offset + (count - 1) * 16
    };
    if at.saturating_add(16) > len {
        return Ok(None);
    }
    let mut guid = [0u8; 16];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut guid)?;
    Ok(Some(
        guid.chunks_exact(4)
            .map(|c| format!("{:08X}", u32::from_le_bytes([c[0], c[1], c[2], c[3]])))
            .collect(),
    ))
}

// ---- where things are -------------------------------------------------------

/// The folders a sync reads and writes, and how their free space is read.
#[derive(Clone, Copy)]
pub struct Layout<'a> {
    /// The game in use.
    pub game: &'a Path,
    /// The previous build kept by an update, to copy files from instead of
    /// downloading them. Only read.
    pub previous: Option<&'a Path>,
    /// The launcher's own folder for downloaded zips.
    pub cache: &'a Path,
    /// Free bytes on the drive of a folder, `None` when unknown (the app
    /// passes `ncp_host::disk::available_space`; the tests a fake).
    pub free_space: &'a dyn Fn(&Path) -> Option<u64>,
    /// The game and the cache are on the same drive (see [`same_volume`]):
    /// their needs are then one budget against one free-space figure.
    pub shared_drive: bool,
    /// Whether the index being placed is still approved: the newest
    /// verified manifest names its digest and has not expired. A caller may
    /// hold its own copy of the index for a whole batch, so this is asked
    /// inside the boundary right before each file or mod set is committed
    /// ([`Enter`]). Once it says no, nothing more goes in from this index:
    /// the round stops with [`ContentError::ListChanged`] before the next
    /// file or set, and a set is checked before its first move, so it never
    /// stops half way (the app passes its manifest check; the tests a fake).
    pub list_current: &'a dyn Fn() -> bool,
}

/// The way into the boundary for one commit of PG's files: runs the commit
/// with the boundary's guard ([`super::boundary::Closed`]) right after the
/// root is proved the launcher's and the game found closed, plus the
/// caller's own checks (the same tree still installed, no switch pending).
/// `Ok(true)` when it ran and succeeded; `Ok(false)` when the game runs:
/// nothing ran, the zips stay for later; an error stops the round (a root
/// that is no longer the launcher's, another tree, the commit's own
/// error). The app enters [`super::boundary::with_closed_owned_game`] with
/// its install slot; the tests a fake.
pub type Enter<'a> = dyn Fn(&mut dyn FnMut(&Closed<'_>) -> Result<(), ContentError>) -> Result<bool, ContentError>
    + 'a;

/// Whether `a` and `b` (or their nearest existing parents) are on the same
/// volume. Unknown counts as the same, the safer budget.
#[must_use]
pub fn same_volume(a: &Path, b: &Path) -> bool {
    fn existing(p: &Path) -> Option<&Path> {
        p.ancestors().find(|a| a.exists())
    }
    let (Some(a), Some(b)) = (existing(a), existing(b)) else {
        return true;
    };
    volume_of(a).zip(volume_of(b)).is_none_or(|(a, b)| a == b)
}

#[cfg(unix)]
fn volume_of(p: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).ok().map(|m| m.dev().to_string())
}

#[cfg(windows)]
fn volume_of(p: &Path) -> Option<String> {
    let full = fs::canonicalize(p).ok()?;
    match full.components().next()? {
        std::path::Component::Prefix(prefix) => {
            Some(prefix.as_os_str().to_string_lossy().to_ascii_lowercase())
        }
        _ => None,
    }
}

#[cfg(not(any(unix, windows)))]
fn volume_of(_p: &Path) -> Option<String> {
    None
}

/// Where a file the game lacks can come from without a download.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// Its zip, downloaded and checked earlier.
    Zip(PathBuf),
    /// The same file in the previous build.
    Previous(PathBuf),
}

/// Where one file stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Standing {
    /// The game has it, same bytes.
    InGame,
    /// The game has another file at the path; it is left alone.
    Other,
    /// Not in the game yet, but here without a download.
    Ready(Source),
    /// Must be downloaded.
    Missing,
    /// A mod's own file not in the game, held back with the rest of the mod
    /// because another of its files is the player's: never fetched nor
    /// placed while that is so.
    Held,
    /// A link or junction under the file's name: neither it nor what it
    /// points to is read, replaced or moved.
    Linked,
    /// PG's earlier copy of a mod's own file, held back with the rest of
    /// the mod because another of its files is the player's: left as it is
    /// until the whole release can go in.
    HeldEarlier,
}

/// A folder of a tree, read once: its path as spelled on disk and the files
/// in it by lower-cased name.
/// A folder as found on disk, with its files by lower-cased name.
type Found = (PathBuf, HashMap<String, PathBuf>);

#[derive(Default)]
struct Listing {
    folders: HashMap<String, Option<Found>>,
}

impl Listing {
    /// The folder `folder` of `tree` under any spelling, and its files.
    fn folder(&mut self, tree: &Path, folder: &str) -> Result<Option<&Found>, ContentError> {
        let key = folder.to_ascii_lowercase();
        if !self.folders.contains_key(&key) {
            let found = find_folder(tree, folder)?;
            let read = match found {
                Some(path) => {
                    let mut files = HashMap::new();
                    for entry in fs::read_dir(&path).map_err(io_error("read folder", &path))? {
                        let entry = entry.map_err(io_error("read folder", &path))?;
                        if let Ok(name) = entry.file_name().into_string() {
                            files.insert(name.to_ascii_lowercase(), entry.path());
                        }
                    }
                    Some((path, files))
                }
                None => None,
            };
            self.folders.insert(key.clone(), read);
        }
        Ok(self.folders.get(&key).and_then(Option::as_ref))
    }

    /// The file `path` (`Folder/Name`) of `tree` under any spelling.
    fn file(&mut self, tree: &Path, path: &str) -> Result<Option<PathBuf>, ContentError> {
        let (folder, name) = path.split_once('/').unwrap_or(("", path));
        Ok(self
            .folder(tree, folder)?
            .and_then(|(_, files)| files.get(&name.to_ascii_lowercase()).cloned()))
    }
}

/// The file `path` (`Folder/Name`) of the game folder `game` under any
/// spelling of the folder and the name.
///
/// # Errors
///
/// [`ContentError::Io`] when a folder can't be read.
pub fn find_file(game: &Path, path: &str) -> Result<Option<PathBuf>, ContentError> {
    Listing::default().file(game, path)
}

/// The child folder `name` of `tree` under any spelling of it. A link or
/// junction of that name is refused ([`links`]): nothing is read or written
/// through one.
fn find_folder(tree: &Path, name: &str) -> Result<Option<PathBuf>, ContentError> {
    let entries = match fs::read_dir(tree) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error("read folder", tree)(e)),
    };
    for entry in entries {
        let entry = entry.map_err(io_error("read folder", tree))?;
        if !entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
        {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type().map_err(io_error("read folder", tree))?;
        if file_type.is_dir() {
            return Ok(Some(path));
        }
        if file_type.is_symlink() {
            links::plain_folder(&path).map_err(io_error("use folder", &path))?;
        }
    }
    Ok(None)
}

/// Why a file is not read: its name is a link or junction.
const LINKED: &str = "it is a link or junction, which the launcher does not read through";

/// Whether `path` is a link or junction, looked at without following it
/// ([`links::kind`]).
fn is_link(path: &Path) -> Result<bool, ContentError> {
    links::kind(path)
        .map(|kind| kind == links::Kind::Link)
        .map_err(io_error("read", path))
}

/// Open `path` for reading; a link or junction is refused before anything
/// opens or reads what it points to.
fn open_plain(path: &Path) -> Result<File, ContentError> {
    if is_link(path)? {
        return Err(io_error("read", path)(io::Error::other(LINKED)));
    }
    File::open(path).map_err(io_error("open", path))
}

fn sha256_of(path: &Path) -> Result<Sha256Digest, ContentError> {
    let mut file = open_plain(path)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(io_error("read", path))?;
    Ok(Sha256Digest::from_bytes(hasher.finalize().into()))
}

/// Whether the file at `path` is `file` (size, then digest). Its size is
/// looked at without following a link.
fn holds(path: &Path, file: &ContentFile) -> Result<bool, ContentError> {
    let len = fs::symlink_metadata(path)
        .map_err(io_error("read", path))?
        .len();
    Ok(len == file.size_bytes && sha256_of(path)? == file.sha256)
}

/// Whether the file at `path` is an earlier copy of `file` PG published
/// ([`ContentFile::replaces`]), which may be replaced.
fn is_earlier_copy(path: &Path, file: &ContentFile) -> Result<bool, ContentError> {
    Ok(!file.replaces.is_empty() && file.is_earlier(&sha256_of(path)?))
}

/// The files of one mod that go in together ([`place_set`]), never one by
/// one: its own files the game does not hold with the new bytes, on the
/// first install as on an update, so a file the mod must ship with (its
/// licence) is never missing beside the others.
type UpdateSet = Vec<usize>;

#[cfg(test)]
thread_local! {
    /// Tests: how many surveys ran on this thread.
    static SURVEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Tests count the surveys here ([`SURVEYS`]).
#[cfg(test)]
fn count_survey() {
    SURVEYS.with(|n| n.set(n.get() + 1));
}

/// Nothing happens outside tests.
#[cfg(not(test))]
#[inline]
fn count_survey() {}

/// Where every file of `index` stands, in index order, and the mods' sets.
///
/// A mod goes in all or nothing: when one of its own files is in the game
/// with bytes PG never published there (the player changed it), none of
/// its earlier copies is replaced and none of its missing files is placed,
/// so what the game holds of the mod stays as it was.
fn survey(
    index: &ContentIndex,
    layout: Layout<'_>,
) -> Result<(Vec<Standing>, Vec<UpdateSet>), ContentError> {
    count_survey();
    let mut game = Listing::default();
    let mut previous = Listing::default();
    let mut out = Vec::with_capacity(index.files.len());
    let mut earlier = Vec::with_capacity(index.files.len());
    for file in &index.files {
        let (standing, old) = match game.file(layout.game, &file.path)? {
            // Looked at before anything reads it: never followed.
            Some(path) if is_link(&path)? => (Standing::Linked, false),
            Some(path) if holds(&path, file)? => (Standing::InGame, false),
            // PG's own old copy: fetched and replaced like a missing file.
            Some(path) if is_earlier_copy(&path, file)? => {
                (not_in_game(file, layout, &mut previous)?, true)
            }
            Some(_) => (Standing::Other, false),
            None => (not_in_game(file, layout, &mut previous)?, false),
        };
        out.push(standing);
        earlier.push(old);
    }
    let mut sets = Vec::new();
    for group in index.groups.iter().filter(|g| g.mod_group) {
        let own: Vec<usize> = (0..index.files.len())
            .filter(|&i| matches!(index.files[i].groups.as_slice(), [g] if *g == group.id))
            .collect();
        if own
            .iter()
            .any(|&i| matches!(out[i], Standing::Other | Standing::Linked))
        {
            for &i in &own {
                if earlier[i] {
                    out[i] = Standing::HeldEarlier;
                } else if matches!(out[i], Standing::Ready(_) | Standing::Missing) {
                    out[i] = Standing::Held;
                }
            }
        } else {
            let set: UpdateSet = own
                .into_iter()
                .filter(|&i| out[i] != Standing::InGame)
                .collect();
            if !set.is_empty() {
                sets.push(set);
            }
        }
    }
    Ok((out, sets))
}

/// Where a file stands that the game lacks (or has an earlier copy of):
/// here without a download, or to be downloaded.
fn not_in_game(
    file: &ContentFile,
    layout: Layout<'_>,
    previous: &mut Listing,
) -> Result<Standing, ContentError> {
    let zip = layout.cache.join(file.zip_name());
    if fs::metadata(&zip).is_ok_and(|m| m.len() == file.download.size_bytes) {
        return Ok(Standing::Ready(Source::Zip(zip)));
    }
    Ok(match layout.previous {
        Some(tree) => match previous.file(tree, &file.path)? {
            Some(path) if !is_link(&path)? && holds(&path, file)? => {
                Standing::Ready(Source::Previous(path))
            }
            _ => Standing::Missing,
        },
        None => Standing::Missing,
    })
}

// ---- status ----------------------------------------------------------------

/// Where the content stands, for the tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    /// Files in the index.
    pub files: usize,
    /// Maps in the index.
    pub maps: usize,
    /// Files the game has (same bytes).
    pub files_in_game: usize,
    /// Maps the game has (same bytes).
    pub maps_in_game: usize,
    /// Files here and waiting to be placed (the game was running).
    pub files_ready: usize,
    /// Files still to download.
    pub files_missing: usize,
    /// Maps among them.
    pub maps_missing: usize,
    /// Paths where the game has another file of the same name, left alone.
    pub other: Vec<String>,
    /// Paths of the files the game does not have with PG's bytes and does
    /// not have under another's either: still to download, here and waiting
    /// to be placed, or held back with the rest of their mod.
    pub absent: Vec<String>,
    /// Paths where the game has a link or junction: not checked, nothing
    /// read through it, and left as it is.
    pub linked: Vec<String>,
    /// Paths of PG's earlier copies of a mod's files, held back with the
    /// mod because another of its files is the player's ([`Self::other`]).
    pub held: Vec<String>,
    /// Download bytes of the whole index.
    pub bytes_total: u64,
    /// Download bytes of the files the game has or that are here.
    pub bytes_done: u64,
}

impl Totals {
    fn from_survey(index: &ContentIndex, standings: &[Standing]) -> Self {
        let mut t = Self {
            files: index.files.len(),
            ..Self::default()
        };
        for (file, standing) in index.files.iter().zip(standings) {
            t.bytes_total += file.download.size_bytes;
            if file.is_map() {
                t.maps += 1;
            }
            match standing {
                Standing::InGame => {
                    t.files_in_game += 1;
                    t.maps_in_game += usize::from(file.is_map());
                    t.bytes_done += file.download.size_bytes;
                }
                Standing::Other => {
                    t.other.push(file.path.clone());
                    t.bytes_done += file.download.size_bytes;
                }
                Standing::Ready(_) => {
                    t.files_ready += 1;
                    t.bytes_done += file.download.size_bytes;
                    t.absent.push(file.path.clone());
                }
                Standing::Missing => {
                    t.files_missing += 1;
                    t.maps_missing += usize::from(file.is_map());
                    t.absent.push(file.path.clone());
                }
                // Counted as settled: nothing is fetched for it.
                Standing::Held => {
                    t.bytes_done += file.download.size_bytes;
                    t.absent.push(file.path.clone());
                }
                Standing::Linked => {
                    t.bytes_done += file.download.size_bytes;
                    t.linked.push(file.path.clone());
                }
                Standing::HeldEarlier => {
                    t.bytes_done += file.download.size_bytes;
                    t.held.push(file.path.clone());
                }
            }
        }
        t
    }
}

/// Where the content stands, read from disk without changing anything.
///
/// # Errors
///
/// A folder or file that can't be read.
pub fn totals(index: &ContentIndex, layout: Layout<'_>) -> Result<Totals, ContentError> {
    Ok(Totals::from_survey(index, &survey(index, layout)?.0))
}

// ---- download --------------------------------------------------------------

/// Why one download failed.
#[derive(Debug)]
pub enum FetchError {
    /// The cancel flag was set; the partial file is kept for next time.
    Cancelled,
    /// Anything else; the file is tried again next round.
    Failed(String),
}

/// Downloads one file. The app's implementation is the resumable downloader;
/// the tests' a fake.
pub trait Fetch {
    /// Download `url` (exactly `size` bytes) into `part`, resuming what is
    /// there, calling `on_bytes` with the bytes of `part` so far.
    ///
    /// # Errors
    ///
    /// [`FetchError`].
    fn fetch(
        &mut self,
        url: &str,
        size: u64,
        part: &Path,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<(), FetchError>;
}

/// Progress of a download round.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Progress {
    /// Files the game has or that are here.
    pub files_done: usize,
    /// Files in the index.
    pub files_total: usize,
    /// Download bytes done (whole files plus the current one so far).
    pub bytes_done: u64,
    /// Download bytes of the whole index.
    pub bytes_total: u64,
}

/// What a download round did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Downloaded {
    /// Files downloaded and checked.
    pub fetched: Vec<String>,
    /// Files whose download failed or was refused (another digest), with why.
    pub failed: Vec<(String, String)>,
    /// Files the launcher moved into the game during the round under a name
    /// that was free (the game was closed). A file that got there first, put
    /// there by someone else, is not one of them.
    pub placed: Vec<String>,
    /// Files of a mod's release whose earlier copy of PG's the launcher
    /// replaced with the new one during the round.
    pub updated: Vec<String>,
    /// Files that failed their checks when placed, with why.
    pub place_failed: Vec<(String, String)>,
    /// Files of a mod's release that were here and checked but stayed out
    /// of the game in this round: another file of the release changed while
    /// the round ran, so the release the game had stays. Files that were the
    /// player's before the round began are not among them.
    pub held_back: Vec<String>,
}

impl Downloaded {
    /// Whether the round left out a file it could have put in: a download
    /// that failed, a file that failed its checks, or a release held back.
    #[must_use]
    pub fn incomplete(&self) -> bool {
        !self.failed.is_empty() || !self.place_failed.is_empty() || !self.held_back.is_empty()
    }
}

/// Download the zip of every file the game lacks and that is not here
/// already, into the cache folder, and check each zip's size and digest. A
/// zip that is not the signed one is deleted.
///
/// Each file and each mod set goes into the game through `enter` ([`Enter`]),
/// after its bytes are unpacked and checked: the game is looked for and the
/// root proved right before each commit. While it opens, what is here is
/// placed first and each downloaded file is placed (and its zip deleted)
/// right after it is checked, so the round needs room for one zip and one
/// file at a time. Once it finds the game running, nothing more goes in and
/// zips pile up in the cache for a later [`place`]; the round then needs room
/// for every zip still to fetch and every file not yet placed, less the zips
/// already here when both are on one drive. An error from it (another tree,
/// a root that is no longer the launcher's) stops the round without writing
/// anything more; zips already downloaded stay in the cache. Free space
/// is checked before the round and before each file; when short, the round
/// stops with [`ContentError::NoSpace`] before fetching anything it can't
/// keep, and finished files and partial downloads stay.
///
/// A mod's own files ([`UpdateSet`], on the first install as on an update)
/// are never placed file by file: their zips stay in the cache until the
/// whole set is here, and then it goes in with [`place_set`] (first thing
/// in a round, so a set an earlier round left half done is finished before
/// anything else). Its zips and files all count in the space check up front.
///
/// Also removes from the cache what the index no longer needs: zips and
/// partial downloads of files not in it, and zips of files the game has.
///
/// # Errors
///
/// [`ContentError::Cancelled`] when `cancel` is set (partial downloads are
/// kept), [`ContentError::NoSpace`], [`ContentError::ListChanged`] when the
/// index is no longer approved at a commit ([`Layout::list_current`]), an
/// error of `enter`, or a folder that can't be used. A single file's failure
/// is reported in [`Downloaded`] and does not stop the others.
pub fn download(
    index: &ContentIndex,
    layout: Layout<'_>,
    fetch: &mut dyn Fetch,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&Progress),
    enter: &Enter<'_>,
) -> Result<Downloaded, ContentError> {
    let mut done = Downloaded::default();
    download_into(index, layout, fetch, cancel, on_progress, enter, &mut done).map(|()| done)
}

/// [`download`], recording what it did in `done` as it goes: what went into
/// the game before an error stays there for the caller.
///
/// # Errors
///
/// As [`download`].
pub fn download_into(
    index: &ContentIndex,
    layout: Layout<'_>,
    fetch: &mut dyn Fetch,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&Progress),
    enter: &Enter<'_>,
    done: &mut Downloaded,
) -> Result<(), ContentError> {
    let mut c = Committed {
        done,
        notes: PlacedBatch::default(),
    };
    let end = download_noting(index, layout, fetch, cancel, on_progress, enter, &mut c);
    write_notes(&mut c.notes, enter);
    end
}

/// What a round committed so far: the report, and the notes of the files
/// it moved in that are not written yet ([`PlacedBatch`]).
struct Committed<'d> {
    done: &'d mut Downloaded,
    notes: PlacedBatch,
}

/// Write the notes `notes` still holds, inside the boundary. When the game
/// can't be entered now they are not written: their files are then the
/// player's to a later switch, set aside, never lost.
fn write_notes(notes: &mut PlacedBatch, enter: &Enter<'_>) {
    if notes.is_empty() {
        return;
    }
    match enter(&mut |inside| {
        notes.write(inside);
        Ok(())
    }) {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!("PG content: the game started, the files just placed are not noted");
        }
        Err(e) => tracing::warn!(error = %e, "PG content: the files just placed are not noted"),
    }
}

/// [`download_into`], holding the notes of what it moves in in `c`.
fn download_noting(
    index: &ContentIndex,
    layout: Layout<'_>,
    fetch: &mut dyn Fetch,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&Progress),
    enter: &Enter<'_>,
    c: &mut Committed<'_>,
) -> Result<(), ContentError> {
    // The cache and its parent are the launcher's own folders: never a link.
    links::plain_below(layout.cache.parent().unwrap_or(layout.cache), layout.cache)
        .map_err(io_error("use folder", layout.cache))?;
    fs::create_dir_all(layout.cache).map_err(io_error("create folder", layout.cache))?;
    let (mut standings, sets) = survey(index, layout)?;
    prune_cache(index, &standings, layout.cache)?;
    let in_set: HashSet<usize> = sets.iter().flatten().copied().collect();

    // While the game is closed, what is here goes in first: it frees zips.
    // Each file and each set enters the boundary on its own.
    let mut interleave = enter(&mut |inside| remove_stale_temps(inside, index, layout.game))?;
    if interleave {
        interleave = place_sets(index, &sets, &mut standings, layout, enter, cancel, c)?;
        for (i, file) in index.files.iter().enumerate() {
            if !interleave {
                break;
            }
            let Standing::Ready(source) = standings[i].clone() else {
                continue;
            };
            if in_set.contains(&i) {
                continue;
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(ContentError::Cancelled);
            }
            check_space(layout, layout.game, file.size_bytes)?;
            interleave = place_at(file, &source, i, &mut standings, layout, enter, c)?;
        }
    }

    let totals = Totals::from_survey(index, &standings);
    let mut progress = Progress {
        files_done: totals.files - totals.files_missing,
        files_total: totals.files,
        bytes_done: totals.bytes_done,
        bytes_total: totals.bytes_total,
    };
    let pending: Vec<usize> = (0..index.files.len())
        .filter(|&i| standings[i] == Standing::Missing)
        .collect();
    // Only what this round still has to fetch and place counts. A mod's
    // update set piles up whole: all its zips still to fetch, then all its
    // files at once while they are staged.
    if interleave {
        let peak = |f: &ContentFile| (remaining(layout.cache, f), f.size_bytes);
        let singles = || pending.iter().filter(|i| !in_set.contains(i));
        let set_zips: u64 = pending
            .iter()
            .filter(|i| in_set.contains(i))
            .map(|&i| remaining(layout.cache, &index.files[i]))
            .sum();
        let set_files: u64 = in_set.iter().map(|&i| index.files[i].size_bytes).sum();
        if layout.shared_drive {
            let most = singles()
                .map(|&i| {
                    let (z, p) = peak(&index.files[i]);
                    z + p
                })
                .max()
                .unwrap_or(0);
            check_budget(layout, 0, most + set_zips + set_files)?;
        } else {
            let zip = singles()
                .map(|&i| peak(&index.files[i]).0)
                .max()
                .unwrap_or(0);
            let plain = singles()
                .map(|&i| peak(&index.files[i]).1)
                .max()
                .unwrap_or(0);
            check_budget(layout, zip + set_zips, plain + set_files)?;
        }
    } else {
        check_piled(index, layout, &standings, &pending)?;
    }
    on_progress(&progress);

    for (k, &i) in pending.iter().enumerate() {
        let file = &index.files[i];
        if cancel.load(Ordering::Relaxed) {
            return Err(ContentError::Cancelled);
        }
        if interleave {
            check_budget(layout, remaining(layout.cache, file), file.size_bytes)?;
        } else {
            check_piled(index, layout, &standings, &pending[k..])?;
        }
        let zip = layout.cache.join(file.zip_name());
        let part = part_path(layout.cache, file);
        let base = progress.bytes_done;
        let mut report = |bytes: u64| {
            let p = Progress {
                bytes_done: base + bytes.min(file.download.size_bytes),
                ..progress.clone()
            };
            on_progress(&p);
        };
        if let Err(why) = fetch_checked(fetch, file, &part, &mut report)? {
            tracing::warn!(file = %file.path, reason = %why, "PG content: download failed");
            c.done.failed.push((file.path.clone(), why));
            continue;
        }
        in_cache(&zip)?;
        fs::rename(&part, &zip).map_err(io_error("keep download", &zip))?;
        c.done.fetched.push(file.path.clone());
        standings[i] = Standing::Ready(Source::Zip(zip.clone()));
        if interleave && !in_set.contains(&i) {
            // A game started meanwhile: the rest piles up for later.
            interleave = place_at(file, &Source::Zip(zip), i, &mut standings, layout, enter, c)?;
        }
        progress.files_done += 1;
        progress.bytes_done = base + file.download.size_bytes;
        on_progress(&progress);
    }
    // A mod's set goes in once all of it is here.
    if interleave {
        place_sets(index, &sets, &mut standings, layout, enter, cancel, c)?;
    }
    Ok(())
}

/// Put each set of `sets` that is all here into the game, each through
/// `enter` on its own. `false` once the game was found running: nothing
/// more is placed in this round.
fn place_sets(
    index: &ContentIndex,
    sets: &[UpdateSet],
    standings: &mut [Standing],
    layout: Layout<'_>,
    enter: &Enter<'_>,
    cancel: &AtomicBool,
    c: &mut Committed<'_>,
) -> Result<bool, ContentError> {
    for set in sets {
        if !place_set(index, set, standings, layout, enter, cancel, c)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Place file `i` from `source` ([`place_ready`]). `false` when the game was
/// found running: it stays where it was.
fn place_at(
    file: &ContentFile,
    source: &Source,
    i: usize,
    standings: &mut [Standing],
    layout: Layout<'_>,
    enter: &Enter<'_>,
    c: &mut Committed<'_>,
) -> Result<bool, ContentError> {
    Ok(match place_ready(file, source, layout, enter, c)? {
        Some(standing) => {
            standings[i] = standing;
            true
        }
        None => false,
    })
}

/// The budget while zips pile up: every zip of `pending` still to fetch,
/// and every file not in the game yet; on one drive less the zips here,
/// which placing frees.
fn check_piled(
    index: &ContentIndex,
    layout: Layout<'_>,
    standings: &[Standing],
    pending: &[usize],
) -> Result<(), ContentError> {
    let fetch_left: u64 = pending
        .iter()
        .map(|&i| remaining(layout.cache, &index.files[i]))
        .sum();
    let mut plain = 0u64;
    let mut zips_here = 0u64;
    for (i, (file, standing)) in index.files.iter().zip(standings).enumerate() {
        match standing {
            Standing::Ready(source) => {
                plain += file.size_bytes;
                if matches!(source, Source::Zip(_)) {
                    zips_here += file.download.size_bytes;
                }
            }
            Standing::Missing if pending.contains(&i) => plain += file.size_bytes,
            Standing::Missing
            | Standing::InGame
            | Standing::Other
            | Standing::Held
            | Standing::Linked
            | Standing::HeldEarlier => {}
        }
    }
    let game = if layout.shared_drive {
        plain.saturating_sub(zips_here)
    } else {
        plain
    };
    check_budget(layout, fetch_left, game)
}

/// Place one file that is here, record it, then delete its zip once it is
/// settled. Returns where it stands afterwards, or `None` when the game
/// was found running right before the move: nothing changed and the zip
/// stays. Only a file the launcher moved in counts as placed, and it is
/// recorded before its zip is deleted, so a zip that can't be deleted
/// never hides a file that went in.
fn place_ready(
    file: &ContentFile,
    source: &Source,
    layout: Layout<'_>,
    enter: &Enter<'_>,
    c: &mut Committed<'_>,
) -> Result<Option<Standing>, ContentError> {
    let Some(result) = place_one(file, source, layout, enter, &mut c.notes)? else {
        return Ok(None);
    };
    let standing = match result {
        Ok(Placement::Committed) => {
            c.done.placed.push(file.path.clone());
            Standing::InGame
        }
        Ok(Placement::Skipped) => Standing::InGame,
        Err(why) => {
            tracing::warn!(file = %file.path, reason = %why, "PG content: file refused");
            c.done.place_failed.push((file.path.clone(), why));
            Standing::Missing
        }
    };
    if let Source::Zip(zip) = source {
        in_cache(zip)?;
        fs::remove_file(zip).map_err(io_error("delete", zip))?;
    }
    Ok(Some(standing))
}

/// How often one file is tried within a round before it waits for the next.
const FETCH_ATTEMPTS: usize = 3;

/// Download `file`'s zip into `part` and check its digest, trying up to
/// [`FETCH_ATTEMPTS`] times. A network failure keeps the partial to resume
/// from; a zip of another digest (or a partial that can't be resumed) is
/// deleted first. The inner error is why the last attempt failed.
fn fetch_checked(
    fetch: &mut dyn Fetch,
    file: &ContentFile,
    part: &Path,
    report: &mut dyn FnMut(u64),
) -> Result<Result<(), String>, ContentError> {
    // The downloader appends to the partial file: never through a link, and
    // never into a folder that is one.
    in_cache(part)?;
    if fs::symlink_metadata(part).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(io_error("download into", part)(io::Error::other(
            "it is a link, which the launcher does not write through",
        )));
    }
    let mut why = String::new();
    for attempt in 1..=FETCH_ATTEMPTS {
        match fetch.fetch(&file.download.url, file.download.size_bytes, part, report) {
            Ok(()) if sha256_of(part)? == file.download.sha256 => return Ok(Ok(())),
            Ok(()) => {
                in_cache(part)?;
                fs::remove_file(part).map_err(io_error("delete", part))?;
                why = "the download does not match the signed list".into();
            }
            Err(FetchError::Cancelled) => return Err(ContentError::Cancelled),
            Err(FetchError::Failed(e)) => {
                // A partial that is not shorter than the zip can't be resumed.
                if fs::metadata(part).is_ok_and(|m| m.len() >= file.download.size_bytes) {
                    in_cache(part)?;
                    fs::remove_file(part).map_err(io_error("delete", part))?;
                }
                why = e;
            }
        }
        tracing::info!(file = %file.path, attempt, reason = %why, "PG content: download attempt failed");
    }
    Ok(Err(why))
}

fn part_path(cache: &Path, file: &ContentFile) -> PathBuf {
    cache.join(format!("{}.part", file.zip_name()))
}

/// The cache folder `path` (a zip or partial download) is in, and the
/// launcher's `downloads` folder above it, looked at right before `path` is
/// written, renamed or deleted: refused when either is a link or junction
/// or a file ([`links::plain_below`]), so nothing is written or deleted
/// behind one.
fn in_cache(path: &Path) -> Result<(), ContentError> {
    let cache = path.parent().unwrap_or(path);
    links::plain_below(cache.parent().unwrap_or(cache), cache)
        .map_err(io_error("use folder", cache))
}

/// Delete the zip `zip` of the cache once it is no longer needed, unless the
/// cache became a link ([`in_cache`]); a failure only leaves it for the next
/// round's prune.
fn remove_zip(zip: &Path) {
    match in_cache(zip) {
        Ok(()) => remove_own(zip),
        Err(e) => {
            tracing::warn!(path = %zip.display(), error = %e, "PG content: a zip is kept, its folder is a link")
        }
    }
}

/// Bytes of `file`'s zip still to download (a partial download counts).
fn remaining(cache: &Path, file: &ContentFile) -> u64 {
    let have = fs::metadata(part_path(cache, file)).map_or(0, |m| m.len());
    file.download.size_bytes.saturating_sub(have)
}

/// Delete from the cache every zip or partial download no file of `index`
/// still waits for. Other files in the folder are not ours and stay.
fn prune_cache(
    index: &ContentIndex,
    standings: &[Standing],
    cache: &Path,
) -> Result<(), ContentError> {
    let waiting: HashSet<String> = index
        .files
        .iter()
        .zip(standings)
        .filter(|(_, s)| matches!(s, Standing::Missing | Standing::Ready(Source::Zip(_))))
        .map(|(f, _)| f.download.sha256.to_string())
        .collect();
    for entry in fs::read_dir(cache).map_err(io_error("read folder", cache))? {
        let entry = entry.map_err(io_error("read folder", cache))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(sha) = name
            .strip_suffix(".zip.part")
            .or_else(|| name.strip_suffix(".zip"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        if !waiting.contains(sha) {
            in_cache(&entry.path())?;
            fs::remove_file(entry.path()).map_err(io_error("delete", &entry.path()))?;
        }
    }
    Ok(())
}

// ---- place -----------------------------------------------------------------

/// What a place round did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Placed {
    /// Files put into the game.
    pub placed: Vec<String>,
    /// Files that failed their checks, with why. Their zip is deleted, so
    /// they are downloaded again next round.
    pub failed: Vec<(String, String)>,
    /// Where the content stands afterwards.
    pub totals: Totals,
}

/// Put every file that is here (a checked zip in the cache, or the same file
/// in the previous build) into the game, each through `enter` ([`Enter`]):
/// the game is looked for and the root proved right before each commit, and
/// once the game is found running nothing more goes in.
///
/// Each file goes into a temporary name in its destination folder, is
/// checked (plain SHA-256, GUID in the package header) and is moved to its
/// real name with a move that refuses to replace. Its zip is deleted from
/// the cache once the file is placed, so the cache never doubles what the
/// maps take on disk. A file there already
/// (under any letter case) is never replaced, except a mod's update
/// ([`place_set`]), which goes in first and whole. What a crashed earlier
/// run left beside an index file under a name of ours is settled first
/// ([`remove_stale_temps`]).
///
/// # Errors
///
/// [`ContentError::Cancelled`] between files when `cancel` is set,
/// [`ContentError::ListChanged`] when the index is no longer approved right
/// before a file or set would go in ([`Layout::list_current`]; what went in
/// before stays), an error of `enter`, or a game folder that can't be used.
/// A file that fails its checks is reported in [`Placed::failed`] and does
/// not stop the others.
pub fn place(
    index: &ContentIndex,
    layout: Layout<'_>,
    enter: &Enter<'_>,
    cancel: &AtomicBool,
) -> Result<Placed, ContentError> {
    if !enter(&mut |inside| remove_stale_temps(inside, index, layout.game))? {
        return Ok(Placed {
            totals: totals(index, layout)?,
            ..Placed::default()
        });
    }
    let (mut standings, sets) = survey(index, layout)?;
    // Nothing here to place: this survey is the answer, not a second one.
    if !standings.iter().any(|s| matches!(s, Standing::Ready(_))) {
        return Ok(Placed {
            totals: Totals::from_survey(index, &standings),
            ..Placed::default()
        });
    }
    // Each file placed frees its zip; on one drive only the growth counts,
    // plus the largest zip that is still there while its file is written.
    let ready = || {
        index
            .files
            .iter()
            .zip(&standings)
            .filter_map(|(f, s)| match s {
                Standing::Ready(source) => Some((f, source)),
                _ => None,
            })
    };
    let plain: u64 = ready().map(|(f, _)| f.size_bytes).sum();
    let place_left = if layout.shared_drive {
        let zips = || {
            ready()
                .filter(|(_, s)| matches!(s, Source::Zip(_)))
                .map(|(f, _)| f.download.size_bytes)
        };
        plain.saturating_sub(zips().sum()) + zips().max().unwrap_or(0)
    } else {
        plain
    };
    check_space(layout, layout.game, place_left)?;
    let mut done = Downloaded::default();
    let mut c = Committed {
        done: &mut done,
        notes: PlacedBatch::default(),
    };
    let end = place_here(index, &sets, &mut standings, layout, enter, cancel, &mut c);
    write_notes(&mut c.notes, enter);
    end?;
    Ok(Placed {
        placed: done.placed.into_iter().chain(done.updated).collect(),
        failed: done.place_failed,
        totals: totals(index, layout)?,
    })
}

/// The placing of [`place`]: each set of `sets`, then each other file that
/// is here, until the game is found running.
fn place_here(
    index: &ContentIndex,
    sets: &[UpdateSet],
    standings: &mut [Standing],
    layout: Layout<'_>,
    enter: &Enter<'_>,
    cancel: &AtomicBool,
    c: &mut Committed<'_>,
) -> Result<(), ContentError> {
    // A game started meanwhile stops the placing; the rest waits.
    if !place_sets(index, sets, standings, layout, enter, cancel, c)? {
        return Ok(());
    }
    let in_set: HashSet<usize> = sets.iter().flatten().copied().collect();
    for (i, file) in index.files.iter().enumerate() {
        let Standing::Ready(source) = standings[i].clone() else {
            continue;
        };
        if in_set.contains(&i) {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(ContentError::Cancelled);
        }
        check_space(layout, layout.game, file.size_bytes)?;
        if place_ready(file, &source, layout, enter, c)?.is_none() {
            break;
        }
    }
    Ok(())
}

/// Which file of ours a name in an index file's folder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Own {
    /// A file being placed ([`TEMP_MARK`]).
    Temp,
    /// An earlier copy moved aside by a mod's update ([`ASIDE_MARK`]).
    Aside,
}

/// Whether `entry` is a file of ours beside the index file named `name`:
/// exactly `<name><mark>` and [`OWN_RAND_LEN`] ASCII letters or digits,
/// compared without regard to ASCII case. Any other name, however alike
/// (`AimTrainerMoves.ini.tmp-backup`, a longer or shorter random part, an
/// extension after it), is not ours. An index file's own name always ends in
/// a dot and an extension, so it never has this shape.
fn own_file(entry: &str, name: &str) -> Option<Own> {
    let rest = entry
        .get(..name.len())
        .filter(|head| head.eq_ignore_ascii_case(name))
        .and_then(|_| entry.get(name.len()..))?;
    [(TEMP_MARK, Own::Temp), (ASIDE_MARK, Own::Aside)]
        .into_iter()
        .find_map(|(mark, own)| {
            let random = rest
                .get(..mark.len())
                .filter(|m| m.eq_ignore_ascii_case(mark))
                .and_then(|_| rest.get(mark.len()..))?;
            (random.len() == OWN_RAND_LEN && random.bytes().all(|b| b.is_ascii_alphanumeric()))
                .then_some(own)
        })
}

/// A new empty file of ours beside `name` in `folder`, named
/// `<name><mark><random>`; the name is free when it is made.
fn own_temp(folder: &Path, name: &str, mark: &str) -> Result<NamedTempFile, ContentError> {
    tempfile::Builder::new()
        .prefix(&format!("{name}{mark}"))
        .rand_bytes(OWN_RAND_LEN)
        .tempfile_in(folder)
        .map_err(io_error("create temporary file", folder))
}

#[cfg(test)]
type NoReplaceHook = Box<dyn FnMut(&Path, &Path) -> io::Result<()>>;

#[cfg(test)]
thread_local! {
    /// Tests: run right before [`move_to_free_name`] moves, with its two
    /// paths. It may put a file at the destination (one that appears at
    /// that moment); an error stands for a drive where a move that can't
    /// replace is not possible.
    static BEFORE_NO_REPLACE: std::cell::RefCell<Option<NoReplaceHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests change the disk or refuse the move here ([`BEFORE_NO_REPLACE`]).
#[cfg(test)]
fn before_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    BEFORE_NO_REPLACE.with(|hook| hook.borrow_mut().as_mut().map_or(Ok(()), |f| f(from, to)))
}

/// Tests change the disk or refuse the move here; nothing happens outside
/// them.
#[cfg(not(test))]
#[inline]
fn before_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    Ok(())
}

/// Move `from` to `to` with a move that can't replace anything: `Ok(false)`,
/// and nothing moved, when `to` is taken ([`super::no_replace`], shared with
/// the switch code). It never deletes `from`, and where no such move works
/// it fails with both files where they are: there is no look-then-move.
fn move_to_free_name(from: &Path, to: &Path) -> io::Result<bool> {
    before_no_replace(from, to)?;
    super::no_replace::move_to_free_name(from, to)
}

/// Settle an earlier copy a crashed mod update left moved aside at `aside`:
/// back to its own name when that is free (the update had not put the new
/// file there yet); deleted when the name is taken and it holds PG's bytes
/// (the new or an earlier copy); otherwise left as it is. When it can't be
/// moved back (see [`move_to_free_name`]) it stays aside for the next run.
fn settle_aside(
    _inside: &Closed<'_>,
    aside: &Path,
    game: &Path,
    folder: &Path,
    file: &ContentFile,
) -> Result<(), ContentError> {
    let (_, name) = file.folder_and_name();
    if find_file(game, &file.path)?.is_none() {
        match move_to_free_name(aside, &folder.join(name)) {
            Ok(true) => return Ok(()),
            // Taken meanwhile: settled below like a taken name.
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(
                    path = %aside.display(),
                    error = %e,
                    "PG content: couldn't put an earlier copy back; it stays aside"
                );
                return Ok(());
            }
        }
    }
    let digest = sha256_of(aside)?;
    if digest == file.sha256 || file.is_earlier(&digest) {
        fs::remove_file(aside).map_err(io_error("delete", aside))?;
    }
    Ok(())
}

/// Clean up what a crashed earlier run left beside index files: delete its
/// files being placed, and settle the earlier copies a mod's update had
/// moved aside ([`settle_aside`]). Only names of exactly our shape
/// ([`own_file`]) are looked at; nothing else is touched.
fn remove_stale_temps(
    inside: &Closed<'_>,
    index: &ContentIndex,
    game: &Path,
) -> Result<(), ContentError> {
    let mut by_folder: HashMap<String, Vec<&ContentFile>> = HashMap::new();
    for file in &index.files {
        let (folder, _) = file.folder_and_name();
        by_folder
            .entry(folder.to_ascii_lowercase())
            .or_default()
            .push(file);
    }
    for (folder, files) in by_folder {
        let Some(path) = find_folder(game, &folder)? else {
            continue;
        };
        // Listed first: putting a file back changes the folder.
        let mut found = Vec::new();
        for entry in fs::read_dir(&path).map_err(io_error("read folder", &path))? {
            let entry = entry.map_err(io_error("read folder", &path))?;
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Ok(entry_name) = entry.file_name().into_string() else {
                continue;
            };
            if let Some((file, own)) = files
                .iter()
                .find_map(|f| own_file(&entry_name, f.folder_and_name().1).map(|o| (*f, o)))
            {
                found.push((entry.path(), file, own));
            }
        }
        for (at, file, own) in found {
            match own {
                Own::Temp => fs::remove_file(&at).map_err(io_error("delete", &at))?,
                Own::Aside => settle_aside(inside, &at, game, &path, file)?,
            }
        }
    }
    Ok(())
}

/// One file written under a temporary name in its destination folder and
/// checked, waiting to be moved to its real name.
struct Staged {
    tmp: TempPath,
    /// Its real name.
    target: PathBuf,
}

/// Write `file` from `source` under a temporary name in its folder and check
/// it: plain SHA-256, and the GUID of a package. A missing folder is made
/// first, through `enter`. The outer error stops the round (the game folder
/// can't be used); `None` when the game runs and the folder could not be
/// made; the inner error is this file failing its checks. A dropped
/// [`Staged`] deletes its temporary file.
fn stage_one(
    file: &ContentFile,
    source: &Source,
    game: &Path,
    enter: &Enter<'_>,
) -> Result<Option<Result<Staged, String>>, ContentError> {
    let (folder_name, name) = file.folder_and_name();
    let folder = match find_folder(game, folder_name)? {
        Some(path) => path,
        None => {
            let canonical = canonical_folder(folder_name).unwrap_or(folder_name);
            let path = game.join(canonical);
            let made = enter(&mut |inside| {
                let dest = inside
                    .folder(canonical)
                    .map_err(io_error("use folder", &path))?;
                fs::create_dir(dest.path()).map_err(io_error("create folder", &path))
            })?;
            if !made {
                return Ok(None);
            }
            path
        }
    };
    let mut tmp = own_temp(&folder, name, TEMP_MARK)?;
    let written = match source {
        Source::Zip(zip) => unpack(zip, file, &mut tmp)?,
        Source::Previous(path) => copy_limited(path, file, &mut tmp)?,
    };
    if let Err(why) = written {
        return Ok(Some(Err(why)));
    }
    let tmp = finish_temp(tmp)?;
    if sha256_of(&tmp)? != file.sha256 {
        return Ok(Some(Err("the file does not match the signed list".into())));
    }
    if let Some(want) = &file.guid {
        let guid = package_guid(&tmp).map_err(io_error("read", &tmp))?;
        if !guid.is_some_and(|g| g.eq_ignore_ascii_case(want)) {
            return Ok(Some(Err(
                "the package is not the build the list names".into()
            )));
        }
    }
    Ok(Some(Ok(Staged {
        tmp,
        target: folder.join(name),
    })))
}

/// The place of `target` (a path in the game in use) made by the guard,
/// right before a move into it ([`Closed::file_at`]): refused when its
/// folder or a folder above it became a link, or when it is not in the
/// guard's game.
fn dest_in<'a>(inside: &Closed<'a>, target: &Path) -> Result<Dest<'a>, ContentError> {
    inside
        .file_at(target)
        .map_err(io_error("use folder", target.parent().unwrap_or(target)))
}

/// What became of a file that reached its move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    /// The launcher moved it in.
    Committed,
    /// Another file got to its name first: that file stays and the launcher
    /// placed nothing.
    Skipped,
}

/// Place one file from `source` with a move that refuses to replace
/// ([`commit::place_new`]): a file there already (under any spelling)
/// stays. The file is unpacked and checked first; the move happens through
/// `enter`, and a file moved in is noted in `notes`. The outer error stops
/// the round ([`ContentError::ListChanged`] when the index is no longer
/// approved right before the move); the inner one is this file failing its
/// checks. `None` when the game runs right before the move: nothing is
/// moved.
fn place_one(
    file: &ContentFile,
    source: &Source,
    layout: Layout<'_>,
    enter: &Enter<'_>,
    notes: &mut PlacedBatch,
) -> Result<Option<Result<Placement, String>>, ContentError> {
    let staged = match stage_one(file, source, layout.game, enter)? {
        None => return Ok(None),
        Some(Ok(staged)) => staged,
        Some(Err(why)) => return Ok(Some(Err(why))),
    };
    let mut staged = Some(staged);
    let mut placement = Placement::Skipped;
    let entered = enter(&mut |inside| {
        if !(layout.list_current)() {
            return Err(ContentError::ListChanged);
        }
        let Some(Staged { tmp, target }) = staged.take() else {
            return Ok(());
        };
        let dest = dest_in(inside, &target)?;
        match commit::place_new(inside, tmp, &dest) {
            Ok(()) => {
                notes.add(inside, placed_as(file));
                placement = Placement::Committed;
                Ok(())
            }
            // Something got there first (under this spelling): it stays.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(io_error("place file", &target)(e)),
        }
    })?;
    Ok(entered.then_some(Ok(placement)))
}

/// `file` as the launcher places it, for the game's record
/// ([`PlacedBatch`]): its index path, size and digest, which
/// the file was checked against right before it went in.
fn placed_as(file: &ContentFile) -> (String, FileHash) {
    (
        file.path.clone(),
        FileHash {
            size_bytes: file.size_bytes,
            sha256: file.sha256,
        },
    )
}

// ---- repair ----------------------------------------------------------------

/// What [`replace_differing`] did, also when it stopped part-way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replaced {
    /// Index paths that hold PG's bytes now.
    pub replaced: Vec<String>,
    /// For each replaced path whose file of the player's was there: where
    /// that file is now (the kept folder).
    pub kept: Vec<(String, PathBuf)>,
    /// Index paths whose file of the player's is where it was, and why PG's
    /// copy did not go in.
    pub failed: Vec<(String, String)>,
    /// Index paths whose file of the player's could not be put back after
    /// PG's copy failed to go in, with where that file is now.
    pub stranded: Vec<(String, PathBuf)>,
    /// Index paths asked for that are a link or junction in the game: the
    /// link and what it points to are left as they are.
    pub linked: Vec<String>,
    /// Index paths asked for that were not tried because the repair
    /// stopped (a cancel, the game started, an error): the player's file
    /// is where it was.
    pub untouched: Vec<String>,
    /// Index paths of a repaired mod's other files that PG's copy went into
    /// with the release, under a name that was free.
    pub placed: Vec<String>,
    /// Index paths of a repaired mod's other files whose earlier copy of
    /// PG's was replaced with the release's.
    pub updated: Vec<String>,
}

impl Replaced {
    /// Whether `path` has an outcome already.
    fn settled(&self, path: &str) -> bool {
        self.replaced.iter().any(|p| p == path)
            || self.failed.iter().any(|(p, _)| p == path)
            || self.stranded.iter().any(|(p, _)| p == path)
    }

    /// Every path of `personal` failed for `why`.
    fn fail(&mut self, index: &ContentIndex, personal: &[usize], why: &str) {
        for &i in personal {
            self.failed
                .push((index.files[i].path.clone(), why.to_string()));
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: run right before a repair moves PG's checked copy to its
    /// name, with the temporary file and the name; an error stands for a
    /// move that fails there.
    static BEFORE_REPAIR_PLACE: std::cell::RefCell<Option<NoReplaceHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests fail the move of a repair here ([`BEFORE_REPAIR_PLACE`]).
#[cfg(test)]
fn before_repair_place(tmp: &Path, to: &Path) -> io::Result<()> {
    BEFORE_REPAIR_PLACE.with(|hook| hook.borrow_mut().as_mut().map_or(Ok(()), |f| f(tmp, to)))
}

/// Nothing happens outside tests.
#[cfg(not(test))]
#[inline]
fn before_repair_place(_tmp: &Path, _to: &Path) -> io::Result<()> {
    Ok(())
}

/// One piece of a repair: one file on its own, or a mod's release.
struct RepairJob {
    /// The files PG's copy goes in for, in index order: one file, or
    /// every file of a mod the game does not hold with PG's new bytes.
    files: Vec<usize>,
    /// Among them, the files of the player's: moved into the kept folder.
    personal: Vec<usize>,
    /// Every file of the mod, also the ones the game holds with PG's bytes
    /// already: those are not fetched, but must still hold them when the
    /// release goes in.
    members: Vec<usize>,
    /// Why the mod can't be repaired now (a file of it is a link, or
    /// another file of the player's that was not asked for).
    blocked: Option<&'static str>,
}

/// The mod group `file` belongs to alone, if any: its own file.
fn own_mod<'i>(index: &'i ContentIndex, file: &ContentFile) -> Option<&'i str> {
    let [g] = file.groups.as_slice() else {
        return None;
    };
    index
        .groups
        .iter()
        .find(|group| group.mod_group && group.id == *g)
        .map(|group| group.id.as_str())
}

/// What a repair of `paths` does, from a survey of the game; the asked
/// paths that are links go into `out` at once.
fn repair_jobs(
    index: &ContentIndex,
    layout: Layout<'_>,
    paths: &[String],
    out: &mut Replaced,
) -> Result<Vec<RepairJob>, ContentError> {
    links::plain_below(layout.cache.parent().unwrap_or(layout.cache), layout.cache)
        .map_err(io_error("use folder", layout.cache))?;
    fs::create_dir_all(layout.cache).map_err(io_error("create folder", layout.cache))?;
    let (standings, _) = survey(index, layout)?;
    let asked = |f: &ContentFile| paths.iter().any(|p| p.eq_ignore_ascii_case(&f.path));
    let mut jobs = Vec::new();
    let mut mods: HashSet<&str> = HashSet::new();
    for (i, (file, standing)) in index.files.iter().zip(&standings).enumerate() {
        match standing {
            Standing::Linked if asked(file) => out.linked.push(file.path.clone()),
            Standing::Other if asked(file) => match own_mod(index, file) {
                None => jobs.push(RepairJob {
                    files: vec![i],
                    personal: vec![i],
                    members: vec![i],
                    blocked: None,
                }),
                Some(g) if mods.insert(g) => {
                    let own: Vec<usize> = (0..index.files.len())
                        .filter(|&k| own_mod(index, &index.files[k]) == Some(g))
                        .collect();
                    let blocked = own.iter().find_map(|&k| match standings[k] {
                        Standing::Linked => Some("another file of its mod is a link"),
                        Standing::Other if !asked(&index.files[k]) => {
                            Some("another file of its mod changed since Verify")
                        }
                        _ => None,
                    });
                    jobs.push(RepairJob {
                        members: own.clone(),
                        personal: own
                            .iter()
                            .copied()
                            .filter(|&k| standings[k] == Standing::Other)
                            .collect(),
                        files: own
                            .into_iter()
                            .filter(|&k| standings[k] != Standing::InGame)
                            .collect(),
                        blocked,
                    });
                }
                Some(_) => {}
            },
            _ => {}
        }
    }
    Ok(jobs)
}

/// The downloads of a repair and their progress.
struct Fetching<'f> {
    fetch: &'f mut dyn Fetch,
    on_progress: &'f mut dyn FnMut(&Progress),
    progress: Progress,
}

impl Fetching<'_> {
    /// PG's zip of `file`, here and checked: taken from the cache or
    /// downloaded into it. The inner error is why the download failed.
    fn zip(
        &mut self,
        layout: Layout<'_>,
        file: &ContentFile,
    ) -> Result<Result<PathBuf, String>, ContentError> {
        let zip = layout.cache.join(file.zip_name());
        let have = fs::metadata(&zip).is_ok_and(|m| m.len() == file.download.size_bytes);
        if !have {
            check_space(layout, layout.cache, remaining(layout.cache, file))?;
            let part = part_path(layout.cache, file);
            let base = self.progress.bytes_done;
            let progress = self.progress.clone();
            let on_progress = &mut *self.on_progress;
            let mut report = |bytes: u64| {
                on_progress(&Progress {
                    bytes_done: base + bytes.min(file.download.size_bytes),
                    ..progress.clone()
                });
            };
            if let Err(why) = fetch_checked(self.fetch, file, &part, &mut report)? {
                tracing::warn!(file = %file.path, reason = %why, "PG content repair: download failed, the player's file stays");
                return Ok(Err(why));
            }
            in_cache(&zip)?;
            fs::rename(&part, &zip).map_err(io_error("keep download", &zip))?;
        }
        self.progress.bytes_done += file.download.size_bytes;
        self.progress.files_done += 1;
        (self.on_progress)(&self.progress);
        Ok(Ok(zip))
    }
}

/// The path of `path` from the game folder `game`, `/`-separated.
fn relative_in(game: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(game)
        .ok()
        .and_then(Path::to_str)
        .map(|r| r.replace('\\', "/"))
}

/// Put PG's copy in place of each file of `paths` (index paths) the game
/// holds under that name with bytes PG never published there, the player's
/// file giving way: the one place a file under a PG name does.
///
/// An ordinary file goes on its own ([`repair_one`]). A mod's own file
/// goes with its whole release ([`repair_mod`]): every file of the mod the
/// game lacks or holds in PG's earlier copy is downloaded, unpacked and
/// checked first; only then are the player's files of it moved into the
/// kept folder and the release placed as one set. A failure or cancel
/// before that changes nothing; a failure during the moves undoes them and
/// puts the player's files back. Nothing is ever deleted but temporary
/// copies, the earlier copies of a release that went in, and the zips of
/// files placed. `on_progress` counts the download bytes of these files.
///
/// Returns what it did; when it stops part-way, also why: what it did up
/// to there stays in the first part. [`ContentError::GameRunning`] when
/// the game runs right before a move, [`ContentError::ListChanged`] when
/// the index is no longer approved, [`ContentError::Cancelled`] between
/// files and during a download, [`ContentError::NoSpace`], an error of
/// `enter`, or a folder that can't be used. Files replaced before such a
/// stop stay replaced; the others are untouched ([`Replaced::untouched`]).
#[allow(clippy::too_many_arguments)]
pub fn replace_differing(
    index: &ContentIndex,
    layout: Layout<'_>,
    enter: &Enter<'_>,
    paths: &[String],
    fetch: &mut dyn Fetch,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&Progress),
    keep: &mut dyn FnMut(&Closed<'_>, &str) -> Result<PathBuf, String>,
) -> (Replaced, Result<(), ContentError>) {
    let mut out = Replaced::default();
    let jobs = match repair_jobs(index, layout, paths, &mut out) {
        Ok(jobs) => jobs,
        Err(e) => return (out, Err(e)),
    };
    let fetched: Vec<&ContentFile> = jobs
        .iter()
        .flat_map(|j| j.files.iter().map(|&i| &index.files[i]))
        .collect();
    let mut fetching = Fetching {
        fetch,
        on_progress,
        progress: Progress {
            files_done: 0,
            files_total: fetched.len(),
            bytes_done: 0,
            bytes_total: fetched.iter().map(|f| f.download.size_bytes).sum(),
        },
    };
    (fetching.on_progress)(&fetching.progress);
    let mut notes = PlacedBatch::default();
    let mut end = Ok(());
    for (k, job) in jobs.iter().enumerate() {
        let done = if cancel.load(Ordering::Relaxed) {
            Err(ContentError::Cancelled)
        } else if own_mod(index, &index.files[job.files[0]]).is_none() {
            repair_one(
                index,
                job.files[0],
                layout,
                enter,
                &mut fetching,
                keep,
                &mut out,
                &mut notes,
            )
        } else {
            repair_mod(
                index,
                job,
                layout,
                enter,
                &mut fetching,
                keep,
                &mut out,
                &mut notes,
            )
        };
        if let Err(e) = done {
            out.untouched = jobs[k..]
                .iter()
                .flat_map(|j| &j.personal)
                .map(|&i| index.files[i].path.clone())
                .filter(|p| !out.settled(p))
                .collect();
            end = Err(e);
            break;
        }
    }
    write_notes(&mut notes, enter);
    (out, end)
}

/// Put PG's copy of file `i` in place of the player's: PG's zip here and
/// checked and the file unpacked beside the player's before anything in the
/// game changes; then, through `enter` and with the index still approved,
/// `keep` moves the player's file (its path from the game folder, as
/// spelled on disk) into the kept folder and PG's copy is moved to its
/// name with a move that never replaces ([`commit::replace_keeping`]). When
/// that move fails, the player's file is moved back; when that fails too,
/// it stays in the kept folder and [`Replaced::stranded`] says where. PG's
/// copy, once in, is noted in `notes`.
#[allow(clippy::too_many_arguments)]
fn repair_one(
    index: &ContentIndex,
    i: usize,
    layout: Layout<'_>,
    enter: &Enter<'_>,
    fetching: &mut Fetching<'_>,
    keep: &mut dyn FnMut(&Closed<'_>, &str) -> Result<PathBuf, String>,
    out: &mut Replaced,
    notes: &mut PlacedBatch,
) -> Result<(), ContentError> {
    let file = &index.files[i];
    let zip = match fetching.zip(layout, file)? {
        Ok(zip) => zip,
        Err(why) => {
            out.failed.push((file.path.clone(), why));
            return Ok(());
        }
    };
    // PG's copy unpacked and checked beside the player's file.
    check_space(layout, layout.game, file.size_bytes)?;
    let staged = match stage_one(file, &Source::Zip(zip.clone()), layout.game, enter)? {
        None => return Err(ContentError::GameRunning),
        Some(Ok(staged)) => staged,
        Some(Err(why)) => {
            // Not the signed file: fetched again next time.
            remove_zip(&zip);
            out.failed.push((file.path.clone(), why));
            return Ok(());
        }
    };
    let mut staged = Some(staged);
    let entered = enter(&mut |inside| {
        if !(layout.list_current)() {
            return Err(ContentError::ListChanged);
        }
        let Some(Staged { tmp, target }) = staged.take() else {
            return Ok(());
        };
        let existing = find_file(layout.game, &file.path)?;
        if let Some(path) = &existing {
            if is_link(path)? {
                // Became a link since: neither it nor its target is touched.
                out.linked.push(file.path.clone());
                return Ok(());
            }
        }
        let dest = dest_in(inside, &target)?;
        let Some(existing) = existing else {
            // Gone meanwhile: nothing of the player's to keep.
            match commit::place_new(inside, tmp, &dest) {
                Ok(()) => {
                    notes.add(inside, placed_as(file));
                    remove_zip(&zip);
                    out.replaced.push(file.path.clone());
                }
                Err(e) => out.failed.push((file.path.clone(), e.to_string())),
            }
            return Ok(());
        };
        let Some(relative) = relative_in(layout.game, &existing) else {
            out.failed
                .push((file.path.clone(), "its name can't be read".into()));
            return Ok(());
        };
        // PG's copy goes in under the index's spelling; the player's file
        // goes back under its own.
        let old = dest_in(inside, &existing)?;
        let mut kept_at = None;
        let placed = commit::replace_keeping(
            inside,
            tmp,
            &old,
            &dest,
            || {
                let at = keep(inside, &relative)?;
                kept_at = Some(at.clone());
                Ok(at)
            },
            |tmp, to| before_repair_place(&tmp, to).and_then(|()| commit::persist_new(tmp, to)),
        );
        match placed {
            Ok(()) => {
                notes.add(inside, placed_as(file));
                remove_zip(&zip);
                out.replaced.push(file.path.clone());
                out.kept
                    .extend(kept_at.take().map(|at| (file.path.clone(), at)));
            }
            Err(NotReplaced::Kept(why)) => out.failed.push((file.path.clone(), why)),
            Err(NotReplaced::Back(e)) => {
                tracing::warn!(file = %file.path, error = %e, "PG content repair: PG's copy did not go in, the player's file went back");
                out.failed.push((file.path.clone(), e.to_string()));
            }
            Err(NotReplaced::Stranded(kept_at, e)) => {
                tracing::warn!(file = %file.path, error = %e, "PG content repair: PG's copy did not go in, the player's file could not go back");
                out.stranded.push((file.path.clone(), kept_at));
            }
        }
        Ok(())
    })?;
    if entered {
        Ok(())
    } else {
        Err(ContentError::GameRunning)
    }
}

/// Put the player's files a set took out back under their names (`kept`:
/// index file, its name, where it is now) with a move that never replaces;
/// one that can't go back is named in [`Replaced::stranded`], the others
/// in [`Replaced::failed`] with `why`.
fn put_back(
    index: &ContentIndex,
    kept: Vec<(usize, PathBuf, PathBuf)>,
    why: &str,
    out: &mut Replaced,
) {
    for (i, original, at) in kept.into_iter().rev() {
        let path = index.files[i].path.clone();
        match move_to_free_name(&at, &original) {
            Ok(true) => out.failed.push((path, why.to_string())),
            Ok(false) | Err(_) => {
                tracing::warn!(file = %path, "PG content repair: the player's file could not go back");
                out.stranded.push((path, at));
            }
        }
    }
}

/// Put a mod's release in place of the player's files of it (`job`): every
/// file of the release the game needs is downloaded, unpacked and checked
/// first, so a failure or cancel there changes nothing. Then, through
/// `enter` with the index still approved, every name is looked at again:
/// any change since (a link, another file of the player's) stops with
/// nothing moved. The player's files of it go into the kept folder
/// (`keep`), then the release goes in back to back as a mod's update does
/// ([`move_in`]: PG's earlier copies aside until the last file is in). When
/// a move fails, the moves done are undone ([`undo`]) and the player's
/// files go back to their names, so the old release is as it was. Every
/// file of the release moved in is noted in `notes`; the player's files in
/// the kept folder and names that already held PG's bytes are not.
#[allow(clippy::too_many_arguments)]
fn repair_mod(
    index: &ContentIndex,
    job: &RepairJob,
    layout: Layout<'_>,
    enter: &Enter<'_>,
    fetching: &mut Fetching<'_>,
    keep: &mut dyn FnMut(&Closed<'_>, &str) -> Result<PathBuf, String>,
    out: &mut Replaced,
    notes: &mut PlacedBatch,
) -> Result<(), ContentError> {
    if let Some(why) = job.blocked {
        out.fail(index, &job.personal, why);
        return Ok(());
    }
    // Every zip of the release first.
    let mut zips = Vec::with_capacity(job.files.len());
    for &i in &job.files {
        match fetching.zip(layout, &index.files[i])? {
            Ok(zip) => zips.push(zip),
            Err(why) => {
                out.fail(index, &job.personal, &why);
                return Ok(());
            }
        }
    }
    check_space(
        layout,
        layout.game,
        job.files.iter().map(|&i| index.files[i].size_bytes).sum(),
    )?;
    let mut staged = Vec::with_capacity(job.files.len());
    for (&i, zip) in job.files.iter().zip(&zips) {
        match stage_one(
            &index.files[i],
            &Source::Zip(zip.clone()),
            layout.game,
            enter,
        )? {
            None => return Err(ContentError::GameRunning),
            Some(Ok(s)) => staged.push(s),
            Some(Err(why)) => {
                remove_zip(zip);
                out.fail(index, &job.personal, &why);
                return Ok(());
            }
        }
    }
    let mut staged = Some(staged);
    let mut placed = false;
    let entered = enter(&mut |inside| {
        if !(layout.list_current)() {
            return Err(ContentError::ListChanged);
        }
        let Some(staged) = staged.take() else {
            return Ok(());
        };
        // Every destination, looked at again right before the moves.
        let mut slots = Vec::with_capacity(staged.len());
        let mut players = Vec::new();
        for (&i, s) in job.files.iter().zip(&staged) {
            let file = &index.files[i];
            if job.personal.contains(&i) {
                match find_file(layout.game, &file.path)? {
                    Some(path) if is_link(&path)? => {
                        out.fail(index, &job.personal, "another file of its mod is a link");
                        return Ok(());
                    }
                    Some(path) => players.push((i, path)),
                    None => {}
                }
                slots.push(Slot::Free(s.target.clone()));
            } else if let Some(slot) = slot_of(layout.game, file, &s.target)? {
                slots.push(slot);
            } else {
                out.fail(
                    index,
                    &job.personal,
                    "another file of its mod changed since Verify",
                );
                return Ok(());
            }
        }
        // The files of the mod not fetched must still be PG's: one changed
        // meanwhile stops the release, nothing moved.
        for &k in job.members.iter().filter(|k| !job.files.contains(k)) {
            let file = &index.files[k];
            let still = match find_file(layout.game, &file.path)? {
                Some(path) => !is_link(&path)? && holds(&path, file)?,
                None => false,
            };
            if !still {
                out.fail(
                    index,
                    &job.personal,
                    "another file of its mod changed since Verify",
                );
                return Ok(());
            }
        }
        for s in &staged {
            dest_in(inside, &s.target)?;
        }
        // The player's files of the mod go into the kept folder.
        let mut kept: Vec<(usize, PathBuf, PathBuf)> = Vec::with_capacity(players.len());
        let not_kept = |kept: &[(usize, PathBuf, PathBuf)]| -> Vec<usize> {
            job.personal
                .iter()
                .copied()
                .filter(|p| kept.iter().all(|(k, _, _)| k != p))
                .collect()
        };
        for (i, original) in players {
            let moved = relative_in(layout.game, &original)
                .ok_or_else(|| "its name can't be read".to_string())
                .and_then(|relative| keep(inside, &relative));
            match moved {
                Ok(at) => kept.push((i, original, at)),
                Err(why) => {
                    let rest = not_kept(&kept);
                    put_back(index, kept, &why, out);
                    out.fail(index, &rest, &why);
                    return Ok(());
                }
            }
        }
        let mut moved = Vec::with_capacity(staged.len());
        for (k, ((s, slot), &i)) in staged.into_iter().zip(slots).zip(&job.files).enumerate() {
            match move_in(inside, k, s, slot, &index.files[i]) {
                Ok(Some(m)) => moved.push(m),
                Ok(None) => {}
                Err(stopped) => {
                    undo(inside, moved);
                    let why = match stopped {
                        Stopped::Changed => "a file of its mod changed meanwhile".to_string(),
                        Stopped::Failed(e) => e.to_string(),
                    };
                    tracing::warn!(reason = %why, "PG content repair: a mod's release did not go in, the old one stays");
                    let rest = not_kept(&kept);
                    put_back(index, kept, &why, out);
                    out.fail(index, &rest, &why);
                    return Ok(());
                }
            }
        }
        for aside in moved.iter().filter_map(|m| m.aside.as_deref()) {
            remove_own(aside);
        }
        for m in &moved {
            notes.add(inside, placed_as(m.file));
        }
        for &i in &job.personal {
            out.replaced.push(index.files[i].path.clone());
        }
        // The rest of the release that moved in with them.
        for m in moved.iter().filter(|m| {
            job.personal
                .iter()
                .all(|&p| index.files[p].path != m.file.path)
        }) {
            let list = if m.aside.is_some() {
                &mut out.updated
            } else {
                &mut out.placed
            };
            list.push(m.file.path.clone());
        }
        for (i, _, at) in kept {
            out.kept.push((index.files[i].path.clone(), at));
        }
        placed = true;
        Ok(())
    })?;
    if !entered {
        return Err(ContentError::GameRunning);
    }
    if placed {
        for zip in &zips {
            remove_zip(zip);
        }
    }
    Ok(())
}

#[cfg(test)]
type MoveHook = Box<dyn FnMut(usize, &Path) -> io::Result<()>>;

#[cfg(test)]
thread_local! {
    /// Tests: stop a set's moves after this many, as a crash would.
    static CRASH_AFTER_RENAMES: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Tests: run right before move `k` of a set with the path it moves: the
    /// earlier copy it moves aside, or the free name it moves the new file
    /// to. An error stands for that move failing, as on a locked file.
    static BEFORE_MOVE: std::cell::RefCell<Option<MoveHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests stop a set here after `done` moves ([`CRASH_AFTER_RENAMES`]).
#[cfg(test)]
fn crash_point(done: usize) -> Result<(), ContentError> {
    if CRASH_AFTER_RENAMES.with(std::cell::Cell::get) == Some(done) {
        return Err(ContentError::Cancelled);
    }
    Ok(())
}

/// Tests stop a set here; nothing happens outside them.
#[cfg(not(test))]
#[inline]
fn crash_point(_done: usize) -> Result<(), ContentError> {
    Ok(())
}

/// Tests change the disk or fail a move here ([`BEFORE_MOVE`]).
#[cfg(test)]
fn before_move(k: usize, path: &Path) -> io::Result<()> {
    BEFORE_MOVE.with(|hook| hook.borrow_mut().as_mut().map_or(Ok(()), |f| f(k, path)))
}

/// Tests change the disk or fail a move here; nothing happens outside them.
#[cfg(not(test))]
#[inline]
fn before_move(_k: usize, _path: &Path) -> io::Result<()> {
    Ok(())
}

/// Where one file of a mod's update goes, as found right before the moves.
enum Slot {
    /// The name is free: the new file goes there.
    Free(PathBuf),
    /// PG's earlier copy is there: it is moved aside and the new file takes
    /// its name.
    Earlier(PathBuf),
    /// The new bytes are there already.
    Done,
}

/// A move of a set that went in, kept so it can be undone until the whole
/// set is in.
struct Moved<'a> {
    file: &'a ContentFile,
    /// Where the new file is now.
    at: PathBuf,
    /// The earlier copy it replaced, moved aside under a name of ours.
    aside: Option<PathBuf>,
}

/// Why a set's moves stopped. The move that stopped changed nothing.
enum Stopped {
    /// A destination no longer holds what was found before the moves: the
    /// player saved a file there. The old release stays.
    Changed,
    /// A move failed (a locked file, say).
    Failed(ContentError),
}

/// Delete a file of ours that is no longer needed. A failure only leaves it
/// for the next run's [`remove_stale_temps`].
fn remove_own(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        tracing::warn!(path = %path.display(), error = %e, "PG content: couldn't delete a file of ours");
    }
}

/// Where `file` goes in `game`, `free` being its name when none is there.
/// `None` when another file is there: one PG never published at this path.
fn slot_of(game: &Path, file: &ContentFile, free: &Path) -> Result<Option<Slot>, ContentError> {
    let Some(path) = find_file(game, &file.path)? else {
        return Ok(Some(Slot::Free(free.to_path_buf())));
    };
    // A link there is the player's: never read through.
    if is_link(&path)? {
        return Ok(None);
    }
    let digest = sha256_of(&path)?;
    Ok(if digest == file.sha256 {
        Some(Slot::Done)
    } else if file.is_earlier(&digest) {
        Some(Slot::Earlier(path))
    } else {
        None
    })
}

/// Move PG's earlier copy of `file` at `old` aside, under a name of ours
/// beside it, and check it there: under that name nothing saves into it, so
/// what is checked is what gets replaced. A file that is no longer PG's
/// earlier copy (the player saved over it since it was looked at) goes back
/// under its own name and the set stops ([`Stopped::Changed`]).
fn move_aside(k: usize, old: &Path, file: &ContentFile) -> Result<PathBuf, Stopped> {
    let folder = old.parent().unwrap_or(old);
    let (_, name) = file.folder_and_name();
    let aside = reserve_aside(folder, name).map_err(Stopped::Failed)?;
    // Replaces the empty file just made under that name.
    if let Err(e) = before_move(k, old).and_then(|()| commit::rename(old, &aside)) {
        remove_own(&aside);
        return Err(Stopped::Failed(io_error("move aside", old)(e)));
    }
    let still = sha256_of(&aside).map(|d| file.is_earlier(&d));
    if matches!(still, Ok(true)) {
        return Ok(aside);
    }
    match move_to_free_name(&aside, old) {
        Ok(true) => {}
        Ok(false) => tracing::warn!(
            path = %aside.display(),
            "PG content: a changed file stays under this name, its own is taken"
        ),
        Err(e) => tracing::warn!(
            path = %aside.display(),
            error = %e,
            "PG content: couldn't put a changed file back; the next run does"
        ),
    }
    match still {
        Ok(_) => Err(Stopped::Changed),
        Err(e) => Err(Stopped::Failed(e)),
    }
}

/// Move member `k` of a set (`file`, staged as `staged`) to its `slot`,
/// never over anything but the earlier copy checked by [`move_aside`].
/// When it stops, this member changed nothing: its earlier copy is back
/// under its name, or, when the player saved a new file there meanwhile,
/// deleted (it is PG's superseded copy and the player's file stays).
fn move_in<'a>(
    inside: &Closed<'_>,
    k: usize,
    staged: Staged,
    slot: Slot,
    file: &'a ContentFile,
) -> Result<Option<Moved<'a>>, Stopped> {
    let (target, aside) = match slot {
        Slot::Done => return Ok(None),
        Slot::Free(target) => {
            before_move(k, &target)
                .map_err(|e| Stopped::Failed(io_error("place file", &target)(e)))?;
            (target, None)
        }
        Slot::Earlier(old) => {
            let aside = move_aside(k, &old, file)?;
            (old, Some(aside))
        }
    };
    let placed = dest_in(inside, &target)
        .map_err(|e| io::Error::other(e.to_string()))
        .and_then(|dest| commit::place_new(inside, staged.tmp, &dest));
    match placed {
        Ok(()) => Ok(Some(Moved {
            file,
            at: target,
            aside,
        })),
        Err(e) => {
            let taken = e.kind() == io::ErrorKind::AlreadyExists;
            if let Some(aside) = &aside {
                let back = if taken {
                    Ok(false)
                } else {
                    move_to_free_name(aside, &target)
                };
                match back {
                    Ok(true) => {}
                    // The player's new file holds the name: it stays, and
                    // PG's superseded copy goes.
                    Ok(false) => remove_own(aside),
                    Err(why) => tracing::warn!(
                        path = %aside.display(),
                        error = %why,
                        "PG content: couldn't put an earlier copy back; the next run does"
                    ),
                }
            }
            if taken {
                Err(Stopped::Changed)
            } else {
                Err(Stopped::Failed(io_error("place file", &target)(e)))
            }
        }
    }
}

/// A new empty file of ours beside `name` in `folder` under [`ASIDE_MARK`],
/// kept: a file moved over it (the only file it ever replaces) is settled
/// by the next run's [`remove_stale_temps`] when it is left there.
fn reserve_aside(folder: &Path, name: &str) -> Result<PathBuf, ContentError> {
    own_temp(folder, name, ASIDE_MARK)?
        .into_temp_path()
        .keep()
        .map_err(|e| io_error("create temporary file", folder)(e.error))
}

#[cfg(test)]
type UndoHook = Box<dyn FnMut(&Path) -> io::Result<()>>;

#[cfg(test)]
thread_local! {
    /// Tests: run right before [`undo`] reads a file it took out of its
    /// name, with that file's path. It may change the disk (a save under
    /// the name, now free); an error stands for the read failing.
    static BEFORE_UNDO_CHECK: std::cell::RefCell<Option<UndoHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests change the disk or fail the read here ([`BEFORE_UNDO_CHECK`]).
#[cfg(test)]
fn before_undo_check(path: &Path) -> io::Result<()> {
    BEFORE_UNDO_CHECK.with(|hook| hook.borrow_mut().as_mut().map_or(Ok(()), |f| f(path)))
}

/// Tests change the disk or fail the read here; nothing happens outside
/// them.
#[cfg(not(test))]
#[inline]
fn before_undo_check(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Undo the moves of a set that did not complete, last first
/// ([`undo_one`]). Nothing is ever moved over a file that is there, and an
/// earlier copy is never deleted here: what can't be undone now is left
/// for the next run, whose [`remove_stale_temps`] puts an earlier copy back
/// when its name is free and deletes it only once it has read PG's bytes in
/// it while the name is taken; that round then finishes the set.
fn undo(_inside: &Closed<'_>, moved: Vec<Moved<'_>>) {
    for m in moved.into_iter().rev() {
        undo_one(&m);
    }
}

/// Undo one move of a set. The file at the name is taken out under a name
/// of ours first and checked there, where nothing saves into it, so what is
/// checked is what is removed:
///
/// - our new bytes: deleted, and the earlier copy goes back to the name with
///   a move that can't replace ([`move_to_free_name`]); when a file took the
///   name meanwhile (the player saved one), that file stays and so does the
///   earlier copy, aside;
/// - other bytes (the player saved over the new file), or bytes that can't
///   be read: they go back to the name with the same move, and the earlier
///   copy stays aside.
///
/// A file taken out that can't go back stays under the name of ours, which
/// the next run only deletes when it holds PG's bytes.
fn undo_one(m: &Moved<'_>) {
    fn warn(path: &Path, e: &dyn std::fmt::Display) {
        tracing::warn!(path = %path.display(), error = %e, "PG content: couldn't undo a mod file's update; the next run does");
    }
    let folder = m.at.parent().unwrap_or(&m.at);
    let (_, name) = m.file.folder_and_name();
    let out = match reserve_aside(folder, name) {
        Ok(out) => out,
        Err(e) => {
            warn(&m.at, &e);
            return;
        }
    };
    // Replaces the empty file just made under that name.
    if let Err(e) = commit::rename(&m.at, &out) {
        remove_own(&out);
        warn(&m.at, &e);
        return;
    }
    let ours = before_undo_check(&out)
        .map_err(io_error("read", &out))
        .and_then(|()| holds(&out, m.file));
    match ours {
        Ok(true) => {
            if let Some(aside) = &m.aside {
                match move_to_free_name(aside, &m.at) {
                    Ok(true) => {}
                    Ok(false) => tracing::warn!(
                        path = %aside.display(),
                        "PG content: a new file took the name while an update was undone; the earlier copy stays aside"
                    ),
                    Err(e) => warn(aside, &e),
                }
            }
            // Our checked bytes; the zip is kept for the next round.
            remove_own(&out);
        }
        Ok(false) | Err(_) => {
            if let Err(e) = &ours {
                warn(&out, e);
            }
            match move_to_free_name(&out, &m.at) {
                Ok(true) => {}
                Ok(false) => tracing::warn!(
                    path = %out.display(),
                    "PG content: a changed file stays under this name, its own is taken"
                ),
                Err(e) => warn(&out, &e),
            }
        }
    }
}

/// A file of the release is the player's now or no longer PG's (found
/// before the moves, or while they ran): as the survey does, the whole old
/// release stays. Each file of the set whose name is taken counts as the
/// player's from now on; the zips stay until the next round's survey drops
/// them.
fn keep_old_release(
    index: &ContentIndex,
    set: &[usize],
    standings: &mut [Standing],
    game: &Path,
) -> Result<(), ContentError> {
    tracing::warn!(
        "PG content: a mod's file changed before its update went in; the old release stays"
    );
    for &i in set {
        if find_file(game, &index.files[i].path)?.is_some() {
            standings[i] = Standing::Other;
        }
    }
    Ok(())
}

/// Put a mod's set ([`UpdateSet`]) into the game, all files or none.
///
/// Only when every file of the set is here (its zip checked, or the same
/// file in the previous build) are they all written under temporary names
/// and checked (with room for all of them at once). Then every destination
/// is looked at again: a file there that is neither PG's earlier copy nor
/// the new one (the player's) keeps the whole old release
/// ([`keep_old_release`]). So does a file of the release outside the set
/// (one that held PG's bytes when the round began, so it is not fetched)
/// that no longer holds them: changed, gone or a link. Then the files go
/// in back to back ([`move_in`]): an earlier copy is moved aside and
/// checked again before the new file takes its name; a free name only
/// takes the new file while it is still free. The earlier copies stay
/// aside until every file is in.
///
/// On disk when it stops:
///
/// - a file missing, failing its checks or cancelled before the moves: the
///   old release as it was; a file that failed its checks loses its zip and
///   is fetched again, the other zips stay;
/// - a destination taken by the player's file, or a file of the release
///   outside the set changed, before or during the moves: the moves done
///   are undone ([`undo`]), so the old release as it was plus the player's
///   file; the zips stay until the next survey;
/// - a move failing (a locked file): the moves done are undone, so the old
///   release as it was, with every zip kept for the next round; the error
///   stops the round;
/// - only a crash between the moves leaves a mix (and earlier copies aside
///   under names of ours), which the next round settles
///   ([`remove_stale_temps`]) and finishes first.
///
/// Only when every file is in are the files moved in noted and recorded in
/// `c` (a free name as placed, an earlier copy replaced as updated, a name
/// that already held the new bytes as neither), and then the earlier
/// copies and the zips deleted.
///
/// The files are unpacked and checked first; then, through `enter` (the
/// game looked for and the root proved right before), every destination is
/// looked at again and the moves run back to back. When the game runs,
/// nothing is moved, the zips stay, and `false` says that placing stops.
/// The index is checked there too: when it is no longer approved, nothing
/// is moved, the zips stay and the round stops with
/// [`ContentError::ListChanged`].
fn place_set(
    index: &ContentIndex,
    set: &[usize],
    standings: &mut [Standing],
    layout: Layout<'_>,
    enter: &Enter<'_>,
    cancel: &AtomicBool,
    c: &mut Committed<'_>,
) -> Result<bool, ContentError> {
    let sources: Option<Vec<Source>> = set
        .iter()
        .map(|&i| match &standings[i] {
            Standing::Ready(source) => Some(source.clone()),
            _ => None,
        })
        .collect();
    let Some(sources) = sources else {
        return Ok(true);
    };
    check_space(
        layout,
        layout.game,
        set.iter().map(|&i| index.files[i].size_bytes).sum(),
    )?;
    let mut staged = Vec::with_capacity(set.len());
    for (&i, source) in set.iter().zip(&sources) {
        if cancel.load(Ordering::Relaxed) {
            return Err(ContentError::Cancelled);
        }
        let file = &index.files[i];
        match stage_one(file, source, layout.game, enter)? {
            None => return Ok(false),
            Some(Ok(s)) => staged.push(s),
            Some(Err(why)) => {
                tracing::warn!(file = %file.path, reason = %why, "PG content: file refused");
                if let Source::Zip(zip) = source {
                    in_cache(zip)?;
                    fs::remove_file(zip).map_err(io_error("delete", zip))?;
                }
                c.done.place_failed.push((file.path.clone(), why));
                standings[i] = Standing::Missing;
                return Ok(true);
            }
        }
    }
    // The files of the release outside the set: PG's new bytes when the
    // round began, so not fetched; looked at again before the moves.
    let peers: Vec<usize> = set
        .first()
        .and_then(|&i| own_mod(index, &index.files[i]))
        .map(|g| {
            (0..index.files.len())
                .filter(|k| !set.contains(k) && own_mod(index, &index.files[*k]) == Some(g))
                .collect()
        })
        .unwrap_or_default();
    let mut staged = Some(staged);
    // `Some(true)`: the set is in; `Some(false)`: a file of it is the
    // player's, the old release stays.
    let mut outcome = None;
    // The files moved in, each with whether it replaced an earlier copy.
    let mut committed: Vec<(&ContentFile, bool)> = Vec::new();
    let notes = &mut c.notes;
    let entered = enter(&mut |inside| {
        let Some(staged) = staged.take() else {
            return Ok(());
        };
        // Every destination, looked at again right before the moves.
        let mut slots = Vec::with_capacity(set.len());
        for (&i, s) in set.iter().zip(&staged) {
            match slot_of(layout.game, &index.files[i], &s.target)? {
                Some(slot) => slots.push(slot),
                None => {
                    outcome = Some(false);
                    return Ok(());
                }
            }
        }
        for &k in &peers {
            let file = &index.files[k];
            let still = match find_file(layout.game, &file.path)? {
                Some(path) => !is_link(&path)? && holds(&path, file)?,
                None => false,
            };
            if !still {
                outcome = Some(false);
                return Ok(());
            }
        }
        // Checked before the first move, never between two: a set goes in
        // whole or not at all.
        if !(layout.list_current)() {
            return Err(ContentError::ListChanged);
        }
        for s in &staged {
            dest_in(inside, &s.target)?;
        }
        let mut moved = Vec::with_capacity(set.len());
        for (k, ((s, slot), &i)) in staged.into_iter().zip(slots).zip(set).enumerate() {
            crash_point(k)?;
            match move_in(inside, k, s, slot, &index.files[i]) {
                Ok(Some(m)) => moved.push(m),
                Ok(None) => {}
                Err(stopped) => {
                    undo(inside, moved);
                    return match stopped {
                        Stopped::Changed => {
                            outcome = Some(false);
                            Ok(())
                        }
                        Stopped::Failed(e) => Err(e),
                    };
                }
            }
        }
        // Noted as placed by the index's digests, before anything else
        // that can fail.
        for m in &moved {
            notes.add(inside, placed_as(m.file));
        }
        committed = moved.iter().map(|m| (m.file, m.aside.is_some())).collect();
        for aside in moved.iter().filter_map(|m| m.aside.as_deref()) {
            remove_own(aside);
        }
        outcome = Some(true);
        Ok(())
    })?;
    if !entered {
        return Ok(false);
    }
    match outcome {
        Some(true) => {
            for (file, updated) in committed {
                let list = if updated {
                    &mut c.done.updated
                } else {
                    &mut c.done.placed
                };
                list.push(file.path.clone());
            }
            for &i in set {
                standings[i] = Standing::InGame;
            }
            for source in &sources {
                if let Source::Zip(zip) = source {
                    in_cache(zip)?;
                    fs::remove_file(zip).map_err(io_error("delete", zip))?;
                }
            }
            Ok(true)
        }
        Some(false) => {
            c.done
                .held_back
                .extend(set.iter().map(|&i| index.files[i].path.clone()));
            keep_old_release(index, set, standings, layout.game).map(|()| true)
        }
        None => Ok(true),
    }
}

/// Flush the temporary file to disk and close it (Windows refuses to move an
/// open file).
fn finish_temp(tmp: NamedTempFile) -> Result<TempPath, ContentError> {
    let path = tmp.path().to_path_buf();
    commit::finish(tmp).map_err(io_error("write temporary file", &path))
}

/// Copy at most one byte more than the file's size; another length fails.
fn copy_capped(
    mut from: impl Read,
    file: &ContentFile,
    to: &mut NamedTempFile,
) -> Result<Result<(), String>, ContentError> {
    let path = to.path().to_path_buf();
    let copied = io::copy(&mut (&mut from).take(file.size_bytes.saturating_add(1)), to)
        .map_err(io_error("write temporary file", &path))?;
    if copied == file.size_bytes {
        Ok(Ok(()))
    } else {
        Ok(Err(
            "the file has another size than the signed list says".into()
        ))
    }
}

fn copy_limited(
    source: &Path,
    file: &ContentFile,
    to: &mut NamedTempFile,
) -> Result<Result<(), String>, ContentError> {
    let from = open_plain(source)?;
    copy_capped(from, file, to)
}

/// Check the zip's digest and that it holds one file of the entry's name,
/// then unpack that file into `to`.
fn unpack(
    zip_path: &Path,
    file: &ContentFile,
    to: &mut NamedTempFile,
) -> Result<Result<(), String>, ContentError> {
    // Checked and read through one handle ([`super::verified`]).
    let Ok(reader) = super::verified::open(zip_path, &file.download.sha256)
        .map_err(io_error("open", zip_path))?
    else {
        return Ok(Err("the download does not match the signed list".into()));
    };
    let Ok(mut archive) = zip::ZipArchive::new(reader) else {
        return Ok(Err("the download is not a zip".into()));
    };
    // The `zip` crate keeps one entry per name: a second entry of the same
    // name does not count in `len`, so it is asked for separately.
    if archive.len() != 1 || archive.has_duplicate_names() {
        return Ok(Err("the zip must hold exactly one file".into()));
    }
    let (_, name) = file.folder_and_name();
    let Ok(entry) = archive.by_index(0) else {
        return Ok(Err("the zip can't be read".into()));
    };
    let entry_name = entry.name().map(|n| n.to_string()).unwrap_or_default();
    if entry.is_dir() || !entry_name.eq_ignore_ascii_case(name) {
        return Ok(Err("the zip holds another file".into()));
    }
    if !matches!(
        entry.compression(),
        CompressionMethod::Deflated | CompressionMethod::Stored
    ) {
        return Ok(Err("the zip uses an unsupported compression".into()));
    }
    let path = to.path().to_path_buf();
    let mut entry = entry;
    let mut limited = (&mut entry).take(file.size_bytes.saturating_add(1));
    match io::copy(&mut limited, to) {
        Ok(n) if n == file.size_bytes => Ok(Ok(())),
        Ok(_) => Ok(Err(
            "the file has another size than the signed list says".into()
        )),
        // A corrupt deflate stream reads as invalid data; a disk error is ours.
        Err(e)
            if e.kind() == io::ErrorKind::InvalidData
                || e.kind() == io::ErrorKind::UnexpectedEof =>
        {
            Ok(Err("the zip can't be unpacked".into()))
        }
        Err(e) => Err(io_error("write temporary file", &path)(e)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::io::Write;

    use tempfile::TempDir;

    use super::*;

    // ---- fakes --------------------------------------------------------------

    /// A package of `size` bytes (at least 52) with `guid` in a version-69
    /// header and `fill` after it.
    fn package(guid: [u32; 4], size: usize, fill: u8) -> Vec<u8> {
        let mut b = vec![fill; size.max(52)];
        b[..4].copy_from_slice(&PACKAGE_TAG.to_le_bytes());
        b[4..6].copy_from_slice(&69u16.to_le_bytes());
        b[6..36].fill(0);
        for (i, w) in guid.iter().enumerate() {
            b[36 + i * 4..40 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        b
    }

    fn guid_hex(guid: [u32; 4]) -> String {
        guid.iter().map(|w| format!("{w:08X}")).collect()
    }

    fn sha(bytes: &[u8]) -> Sha256Digest {
        Sha256Digest::from_bytes(Sha256::digest(bytes).into())
    }

    fn zip_of(name: &str, bytes: &[u8]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated);
        w.start_file(name, opts).unwrap();
        w.write_all(bytes).unwrap();
        w.finish().unwrap().into_inner()
    }

    /// One file of a test index with the zip its host serves.
    struct Item {
        entry: ContentFile,
        zip: Vec<u8>,
        plain: Vec<u8>,
    }

    fn item(path: &str, n: u32) -> Item {
        let guid = [n, n + 1, n + 2, n + 3];
        let plain = package(guid, 300 + n as usize, n as u8);
        let name = path.split_once('/').unwrap().1;
        let zip = zip_of(name, &plain);
        let entry = ContentFile {
            path: path.to_string(),
            guid: Some(guid_hex(guid)),
            sha256: sha(&plain),
            size_bytes: plain.len() as u64,
            download: Artifact {
                url: format!("https://launcher.test/ut99/content/files/{n}/{name}.zip"),
                sha256: sha(&zip),
                size_bytes: zip.len() as u64,
            },
            groups: vec!["ictf".into()],
            needed_by: vec!["ictf-all".into()],
            replaces: vec![],
        };
        Item { entry, zip, plain }
    }

    fn index_of(items: &[&Item]) -> ContentIndex {
        ContentIndex {
            schema_version: 1,
            generated_at: "2026-12-18T09:00:00Z".parse().unwrap(),
            groups: vec![
                Group {
                    id: "server".into(),
                    label: "Files every PG server sends".into(),
                    always: true,
                    queues: vec![],
                    leagues: vec![],
                    mod_group: false,
                    version: None,
                },
                Group {
                    id: "ictf".into(),
                    label: "iCTF".into(),
                    always: false,
                    queues: vec!["ictf-all".into()],
                    leagues: vec![],
                    mod_group: false,
                    version: None,
                },
            ],
            files: items.iter().map(|i| i.entry.clone()).collect(),
        }
    }

    /// The host: serves bytes by URL, counts requests, can be told to write
    /// part of a file and fail (a dropped connection).
    #[derive(Default)]
    struct FakeHost {
        files: BTreeMap<String, Vec<u8>>,
        requests: RefCell<Vec<String>>,
        drop_after: Option<usize>,
    }

    impl FakeHost {
        fn serving(items: &[&Item]) -> Self {
            Self {
                files: items
                    .iter()
                    .map(|i| (i.entry.download.url.clone(), i.zip.clone()))
                    .collect(),
                ..Self::default()
            }
        }
    }

    impl Fetch for FakeHost {
        fn fetch(
            &mut self,
            url: &str,
            size: u64,
            part: &Path,
            on_bytes: &mut dyn FnMut(u64),
        ) -> Result<(), FetchError> {
            self.requests.borrow_mut().push(url.to_string());
            let body = self
                .files
                .get(url)
                .ok_or(FetchError::Failed("404".into()))?;
            let have = fs::metadata(part).map_or(0, |m| m.len() as usize);
            let end = self
                .drop_after
                .map_or(body.len(), |n| (have + n).min(body.len()));
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(part)
                .unwrap();
            f.write_all(&body[have.min(body.len())..end]).unwrap();
            on_bytes(end as u64);
            if end as u64 != size {
                return Err(FetchError::Failed("connection dropped".into()));
            }
            Ok(())
        }
    }

    struct Setup {
        _dir: TempDir,
        root: PathBuf,
    }

    impl Setup {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().to_path_buf();
            fs::create_dir_all(root.join("game/System")).unwrap();
            Self { _dir: dir, root }
        }
        fn game(&self) -> PathBuf {
            self.root.join("game")
        }
        fn cache(&self) -> PathBuf {
            self.root.join("downloads/content")
        }
        fn layout(&self) -> (PathBuf, PathBuf, PathBuf) {
            (self.game(), self.root.join("game.old"), self.cache())
        }
    }

    fn sync(s: &Setup, index: &ContentIndex, host: &mut FakeHost) -> (Downloaded, Placed) {
        let (game, old, cache) = s.layout();
        let old_ref = old.is_dir().then_some(old.as_path());
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: old_ref,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        // The game is closed: files go in as they arrive.
        let d = download(index, layout, host, &never, &mut |_| {}, &|w: &mut Work<
            '_,
        >| {
            open(&game, w)
        })
        .unwrap();
        let mut p = place(index, layout, &|w: &mut Work<'_>| open(&game, w), &never).unwrap();
        p.placed.splice(0..0, d.placed.iter().cloned());
        p.failed.splice(0..0, d.place_failed.iter().cloned());
        (d, p)
    }

    /// A cancel after the first of two missing maps went in: the round
    /// stops, and what went in is still reported.
    #[test]
    fn a_cancelled_round_still_reports_what_went_in() {
        struct CancelsAfterFirst<'a> {
            inner: FakeHost,
            cancel: &'a AtomicBool,
        }
        impl Fetch for CancelsAfterFirst<'_> {
            fn fetch(
                &mut self,
                url: &str,
                size: u64,
                part: &Path,
                on_bytes: &mut dyn FnMut(u64),
            ) -> Result<(), FetchError> {
                self.inner.fetch(url, size, part, on_bytes)?;
                self.cancel.store(true, Ordering::Relaxed);
                Ok(())
            }
        }
        let s = Setup::new();
        let (a, b) = (item("Maps/CTF-A.unr", 70), item("Maps/CTF-B.unr", 71));
        let index = index_of(&[&a, &b]);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let cancel = AtomicBool::new(false);
        let mut fetch = CancelsAfterFirst {
            inner: FakeHost::serving(&[&a, &b]),
            cancel: &cancel,
        };
        let mut done = Downloaded::default();
        let end = download_into(
            &index,
            layout,
            &mut fetch,
            &cancel,
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
            &mut done,
        );
        assert!(matches!(end, Err(ContentError::Cancelled)), "{end:?}");
        assert_eq!(done.placed, ["Maps/CTF-A.unr"]);
        assert_eq!(fs::read(game.join("Maps/CTF-A.unr")).unwrap(), a.plain);
        assert!(!game.join("Maps/CTF-B.unr").exists());
    }

    /// The commit of tests.
    type Work<'w> = dyn FnMut(&Closed<'_>) -> Result<(), ContentError> + 'w;

    /// The boundary of tests for the game folder `game` (`<root>/game`), the
    /// game closed: the commit runs.
    fn open(game: &Path, work: &mut Work<'_>) -> Result<bool, ContentError> {
        let root = game.parent().unwrap();
        crate::ut99::boundary::testing::guarded(root, |g| work(g)).map(|()| true)
    }

    /// The boundary of tests, the game running: nothing runs.
    fn shut(_: &mut Work<'_>) -> Result<bool, ContentError> {
        Ok(false)
    }

    /// The boundary of tests, the game running whenever `running` says so.
    fn open_unless(
        game: &Path,
        running: &dyn Fn() -> bool,
        work: &mut Work<'_>,
    ) -> Result<bool, ContentError> {
        if running() {
            Ok(false)
        } else {
            open(game, work)
        }
    }

    fn not_running() -> bool {
        false
    }

    /// The list stays approved.
    fn listed() -> bool {
        true
    }

    /// Files of ours beside `name` in `dir` under [`ASIDE_MARK`].
    fn asides(dir: &Path, name: &str) -> Vec<PathBuf> {
        tree(dir)
            .into_iter()
            .filter(|f| f.starts_with(&format!("{name}{ASIDE_MARK}")))
            .map(|f| dir.join(f))
            .collect()
    }

    /// Bytes of every file under `dir`.
    fn used(dir: &Path) -> u64 {
        fs::read_dir(dir).map_or(0, |entries| {
            entries
                .map(|e| e.unwrap().path())
                .map(|p| {
                    if p.is_dir() {
                        used(&p)
                    } else {
                        fs::metadata(&p).unwrap().len()
                    }
                })
                .sum()
        })
    }

    /// Every file under `dir`, relative, `/`-separated, sorted.
    fn tree(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries {
                let e = e.unwrap();
                let name = e.file_name().into_string().unwrap();
                if e.path().is_dir() {
                    out.extend(tree(&e.path()).into_iter().map(|f| format!("{name}/{f}")));
                } else {
                    out.push(name);
                }
            }
        }
        out.sort();
        out
    }

    /// Whether no file under `dir` has a name of ours ([`TEMP_MARK`],
    /// [`ASIDE_MARK`]).
    fn none_of_ours(dir: &Path) -> bool {
        tree(dir)
            .iter()
            .all(|f| !f.contains(TEMP_MARK) && !f.contains(ASIDE_MARK))
    }

    /// A name of ours beside `name`: `<name><mark>` and a random part of
    /// the launcher's shape.
    fn own_name(name: &str, mark: &str) -> String {
        format!("{name}{mark}{}", "a1B2".repeat(OWN_RAND_LEN / 4))
    }

    // ---- sync ---------------------------------------------------------------

    #[test]
    fn a_fresh_install_gets_everything_and_a_second_run_downloads_nothing() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let tex = item("Textures/SGTech1.utx", 10);
        let pkg = item("System/NewCTF_v19.u", 20);
        let odd = item("Maps/DOM-Curse][-sDOM-LE14.unr", 30);
        let index = index_of(&[&map, &tex, &pkg, &odd]);
        let mut host = FakeHost::serving(&[&map, &tex, &pkg, &odd]);
        let (d, p) = sync(&s, &index, &mut host);
        assert_eq!(d.fetched.len(), 4);
        assert_eq!(p.placed.len(), 4);
        assert!(p.failed.is_empty() && d.failed.is_empty());
        for i in [&map, &tex, &pkg, &odd] {
            assert_eq!(fs::read(s.game().join(&i.entry.path)).unwrap(), i.plain);
        }
        assert_eq!(p.totals.files_in_game, 4);
        assert_eq!(p.totals.maps_in_game, 2);
        assert_eq!(p.totals.maps, 2);
        // Nothing of ours is left in the cache or the game.
        assert!(tree(&s.cache()).is_empty(), "{:?}", tree(&s.cache()));
        assert_eq!(tree(&s.game()).len(), 4);

        host.requests.borrow_mut().clear();
        let (d, p) = sync(&s, &index, &mut host);
        assert!(host.requests.borrow().is_empty());
        assert!(d.fetched.is_empty() && p.placed.is_empty());
        assert_eq!(p.totals.files_in_game, 4);
    }

    #[test]
    fn a_zip_holding_one_name_twice_is_refused() {
        let s = Setup::new();
        let mut map = item("Maps/CTF-Twice.unr", 1);
        // Two entries, then the second respelled to the first's name: the
        // last one holds the right bytes.
        let mut w = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let opts =
            zip::write::SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        w.start_file("CTF-Twice.unr", opts).unwrap();
        w.write_all(b"decoy").unwrap();
        w.start_file("CTF-Twicf.unr", opts).unwrap();
        w.write_all(&map.plain).unwrap();
        let mut bytes = w.finish().unwrap().into_inner();
        let (from, to) = (b"CTF-Twicf.unr", b"CTF-Twice.unr");
        let mut at = 0;
        while let Some(n) = bytes[at..].windows(from.len()).position(|w| w == from) {
            bytes[at + n..at + n + to.len()].copy_from_slice(to);
            at += n + to.len();
        }
        let archive = zip::ZipArchive::new(io::Cursor::new(bytes.clone())).unwrap();
        assert!(archive.len() == 1 && archive.has_duplicate_names());
        map.entry.download.sha256 = sha(&bytes);
        map.entry.download.size_bytes = bytes.len() as u64;
        map.zip = bytes;
        let index = index_of(&[&map]);
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&[&map]));
        assert_eq!(
            p.failed,
            vec![(
                "Maps/CTF-Twice.unr".to_string(),
                "the zip must hold exactly one file".to_string()
            )]
        );
        assert!(tree(&s.game()).is_empty(), "{:?}", tree(&s.game()));
    }

    #[test]
    fn folders_are_found_under_any_letter_case() {
        let s = Setup::new();
        fs::create_dir(s.game().join("maps")).unwrap();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        sync(&s, &index, &mut FakeHost::serving(&[&map]));
        assert_eq!(tree(&s.game()), vec!["maps/CTF-Iztac-PG2.unr"]);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_linked_folder_or_partial_download() {
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        let plenty = |_: &Path| Some(u64::MAX);
        let never = AtomicBool::new(false);
        let round = |s: &Setup| {
            let (game, _, cache) = s.layout();
            let layout = Layout {
                game: &game,
                previous: None,
                cache: &cache,
                free_space: &plenty,
                shared_drive: false,
                list_current: &listed,
            };
            download(
                &index,
                layout,
                &mut FakeHost::serving(&[&map]),
                &never,
                &mut |_| {},
                &|w: &mut Work<'_>| open(&game, w),
            )
        };

        // The game's `Maps` is a link to a folder elsewhere.
        let s = Setup::new();
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), s.game().join("Maps")).unwrap();
        let err = round(&s).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(tree(outside.path()).is_empty());

        // The download cache is a link.
        let s = Setup::new();
        let outside = TempDir::new().unwrap();
        fs::create_dir_all(s.root.join("downloads")).unwrap();
        std::os::unix::fs::symlink(outside.path(), s.cache()).unwrap();
        assert!(round(&s).is_err());
        assert!(tree(outside.path()).is_empty());

        // A partial download that is a link to a file elsewhere.
        let s = Setup::new();
        let outside = TempDir::new().unwrap();
        let theirs = outside.path().join("theirs.txt");
        fs::write(&theirs, b"theirs").unwrap();
        fs::create_dir_all(s.cache()).unwrap();
        std::os::unix::fs::symlink(&theirs, part_path(&s.cache(), &map.entry)).unwrap();
        assert!(round(&s).is_err());
        assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
    }

    /// The launcher's `downloads` folder swapped for a link while a zip
    /// downloads: the link is seen right before the finished download is
    /// renamed, and nothing is renamed, written or deleted behind it.
    #[cfg(unix)]
    #[test]
    fn downloads_swapped_for_a_link_during_a_download_gets_nothing_behind_it() {
        struct SwapAfter<'a> {
            inner: FakeHost,
            downloads: &'a Path,
            moved: &'a Path,
            /// Run once the swap is made.
            then: &'a dyn Fn(),
        }
        impl Fetch for SwapAfter<'_> {
            fn fetch(
                &mut self,
                url: &str,
                size: u64,
                part: &Path,
                on_bytes: &mut dyn FnMut(u64),
            ) -> Result<(), FetchError> {
                let got = self.inner.fetch(url, size, part, on_bytes);
                fs::rename(self.downloads, self.moved).unwrap();
                std::os::unix::fs::symlink(self.moved, self.downloads).unwrap();
                (self.then)();
                got
            }
        }
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let stale = item("Maps/CTF-Old.unr", 2);
        let index = index_of(&[&map]);
        let s = Setup::new();
        let (game, _, cache) = s.layout();
        let outside = TempDir::new().unwrap();
        let moved = outside.path().join("moved");
        let downloads = s.root.join("downloads");
        // A zip no file waits for, behind the link: the prune of a later
        // round would delete it in the launcher's own folder.
        let stale_zip = moved.join("content").join(stale.entry.zip_name());
        let put_stale = || fs::write(&stale_zip, &stale.zip).unwrap();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let mut host = SwapAfter {
            inner: FakeHost::serving(&[&map]),
            downloads: &downloads,
            moved: &moved,
            then: &put_stale,
        };
        let err = download(
            &index,
            layout,
            &mut host,
            &AtomicBool::new(false),
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
        )
        .unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        let behind = moved.join("content");
        let mut names = tree(&behind);
        names.sort();
        let mut want = vec![
            format!("{}.part", map.entry.zip_name()),
            stale.entry.zip_name(),
        ];
        want.sort();
        assert_eq!(names, want, "nothing renamed or deleted behind the link");
        assert!(!game.join("Maps").exists());
        // A later round refuses before it prunes anything.
        assert!(download(
            &index,
            layout,
            &mut FakeHost::serving(&[&map]),
            &AtomicBool::new(false),
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
        )
        .is_err());
        assert!(behind.join(stale.entry.zip_name()).is_file());
    }

    #[test]
    fn same_bytes_already_there_are_done_and_other_bytes_are_left_alone_and_listed() {
        let s = Setup::new();
        let same = item("Maps/CTF-Iztac-PG2.unr", 1);
        let theirs = item("System/SmartCTF_4G_FM2.u", 2);
        fs::create_dir(s.game().join("Maps")).unwrap();
        // Another spelling of the same name, with the same bytes.
        fs::write(s.game().join("Maps/ctf-iztac-pg2.UNR"), &same.plain).unwrap();
        fs::write(
            s.game().join("System/smartctf_4g_fm2.u"),
            b"the player's own build",
        )
        .unwrap();
        let index = index_of(&[&same, &theirs]);
        let mut host = FakeHost::serving(&[&same, &theirs]);
        let (d, p) = sync(&s, &index, &mut host);
        assert!(host.requests.borrow().is_empty(), "nothing to download");
        assert!(d.fetched.is_empty() && p.placed.is_empty());
        assert_eq!(p.totals.files_in_game, 1);
        assert_eq!(p.totals.other, vec!["System/SmartCTF_4G_FM2.u".to_string()]);
        assert_eq!(
            fs::read(s.game().join("System/smartctf_4g_fm2.u")).unwrap(),
            b"the player's own build"
        );
        assert_eq!(
            tree(&s.game()),
            vec!["Maps/ctf-iztac-pg2.UNR", "System/smartctf_4g_fm2.u"]
        );
    }

    /// A file whose download or contents fail a check is refused: nothing is
    /// placed, nothing of it is left behind.
    fn refused(mutate: impl FnOnce(&mut Item)) -> (Setup, Downloaded, Placed) {
        let s = Setup::new();
        let mut bad = item("Maps/CTF-Bad.unr", 5);
        mutate(&mut bad);
        let good = item("Maps/CTF-Good.unr", 6);
        let index = index_of(&[&bad, &good]);
        let (d, p) = sync(&s, &index, &mut FakeHost::serving(&[&bad, &good]));
        assert_eq!(tree(&s.game()), vec!["Maps/CTF-Good.unr"]);
        assert!(tree(&s.cache()).is_empty(), "{:?}", tree(&s.cache()));
        (s, d, p)
    }

    #[test]
    fn a_zip_of_another_digest_is_refused() {
        let (_, d, p) = refused(|i| i.zip.push(0));
        // One byte longer than signed: the fake host fails the size.
        assert_eq!(d.failed.len(), 1);
        assert_eq!(p.placed, vec!["Maps/CTF-Good.unr".to_string()]);
        let (_, d, _) = refused(|i| {
            let n = i.zip.len();
            i.zip[n - 1] ^= 0xff;
        });
        assert_eq!(d.failed[0].1, "the download does not match the signed list");
    }

    #[test]
    fn a_plain_file_of_another_digest_is_refused() {
        let (_, d, p) = refused(|i| {
            // The zip is what the list signs, its content is not.
            let mut other = i.plain.clone();
            other[100] ^= 0xff;
            i.zip = zip_of("CTF-Bad.unr", &other);
            i.entry.download.sha256 = sha(&i.zip);
            i.entry.download.size_bytes = i.zip.len() as u64;
        });
        assert!(d.failed.is_empty());
        assert_eq!(
            p.failed,
            vec![(
                "Maps/CTF-Bad.unr".to_string(),
                "the file does not match the signed list".to_string()
            )]
        );
    }

    #[test]
    fn a_package_of_another_guid_is_refused() {
        let (_, _, p) = refused(|i| i.entry.guid = Some("0".repeat(32)));
        assert_eq!(p.failed[0].1, "the package is not the build the list names");
    }

    #[test]
    fn a_zip_holding_another_file_is_refused() {
        let (_, _, p) = refused(|i| {
            i.zip = zip_of("Other.unr", &i.plain);
            i.entry.download.sha256 = sha(&i.zip);
            i.entry.download.size_bytes = i.zip.len() as u64;
        });
        assert_eq!(p.failed[0].1, "the zip holds another file");
    }

    #[test]
    fn while_the_game_runs_downloads_continue_and_nothing_is_placed() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        // The app runs only `download` while the game runs.
        let d = download(
            &index,
            layout,
            &mut FakeHost::serving(&[&map]),
            &never,
            &mut |_| {},
            &shut,
        )
        .unwrap();
        assert_eq!(d.fetched.len(), 1);
        assert!(!s.game().join("Maps").exists());
        let t = totals(&index, layout).unwrap();
        assert_eq!((t.files_ready, t.files_in_game, t.files_missing), (1, 0, 0));
        // Once it is closed, placing needs no download.
        let p = place(&index, layout, &|w: &mut Work<'_>| open(&game, w), &never).unwrap();
        assert_eq!(p.placed.len(), 1);
    }

    #[test]
    fn a_file_of_the_previous_build_is_reused_instead_of_downloaded() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let changed = item("Maps/CTF-Duku-PG1.unr", 2);
        fs::create_dir_all(s.root.join("game.old/maps")).unwrap();
        fs::write(s.root.join("game.old/maps/CTF-Iztac-PG2.unr"), &map.plain).unwrap();
        fs::write(
            s.root.join("game.old/maps/CTF-Duku-PG1.unr"),
            b"another build",
        )
        .unwrap();
        let index = index_of(&[&map, &changed]);
        let mut host = FakeHost::serving(&[&map, &changed]);
        let (_, p) = sync(&s, &index, &mut host);
        assert_eq!(
            *host.requests.borrow(),
            vec![changed.entry.download.url.clone()]
        );
        assert_eq!(p.placed.len(), 2);
        assert_eq!(
            fs::read(s.game().join("Maps/CTF-Iztac-PG2.unr")).unwrap(),
            map.plain
        );
        // The previous build is only read.
        assert!(s.root.join("game.old/maps/CTF-Iztac-PG2.unr").is_file());
    }

    #[test]
    fn a_tree_change_between_download_and_placement_writes_nothing() {
        let s = Setup::new();
        let a = item("Maps/CTF-A.unr", 1);
        let b = item("Maps/CTF-B.unr", 2);
        let index = index_of(&[&a, &b]);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: true,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        // Open at the start of the round; the folder is replaced while the
        // first file downloads.
        let asked = std::cell::Cell::new(0);
        let enter = |work: &mut Work<'_>| {
            asked.set(asked.get() + 1);
            if asked.get() == 1 {
                open(&game, work)
            } else {
                Err(ContentError::TreeChanged)
            }
        };
        let mut host = FakeHost::serving(&[&a, &b]);
        let err = download(&index, layout, &mut host, &never, &mut |_| {}, &enter).unwrap_err();
        assert!(matches!(err, ContentError::TreeChanged));
        // Nothing went into the game; the checked zip is kept (keyed by its
        // digest) and the second file was never fetched.
        assert!(tree(&s.game()).is_empty(), "{:?}", tree(&s.game()));
        assert_eq!(tree(&s.cache()), vec![a.entry.zip_name()]);
        assert_eq!(host.requests.borrow().len(), 1);
    }

    #[test]
    fn a_reinstall_fills_the_new_tree_from_the_kept_one_without_downloading() {
        // After a Reinstall the game folder is a clean tree and the tree
        // before it is game.old, holding every file PG placed there.
        let s = Setup::new();
        let items: Vec<Item> = [
            "Maps/DOM-CampgroundsLE14.unr",
            "Textures/SGTech1.utx",
            "System/NewCTF_v19.u",
        ]
        .iter()
        .zip(1..)
        .map(|(p, n)| item(p, n))
        .collect();
        for i in &items {
            let path = s.root.join("game.old").join(&i.entry.path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, &i.plain).unwrap();
        }
        let refs: Vec<&Item> = items.iter().collect();
        let index = index_of(&refs);
        let mut host = FakeHost::serving(&refs);

        // Game running first: nothing to download, all three wait.
        let (game, old, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: Some(&old),
            cache: &cache,
            free_space: &plenty,
            shared_drive: true,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        download(&index, layout, &mut host, &never, &mut |_| {}, &shut).unwrap();
        assert!(host.requests.borrow().is_empty());
        assert_eq!(totals(&index, layout).unwrap().files_ready, 3);

        // Game closed: all three go in, still without a download, and the
        // kept tree is only read.
        let (d, p) = sync(&s, &index, &mut host);
        assert!(host.requests.borrow().is_empty());
        assert!(d.fetched.is_empty());
        assert_eq!(p.placed.len(), 3);
        assert_eq!(p.totals.files_in_game, 3);
        for i in &items {
            assert_eq!(fs::read(s.game().join(&i.entry.path)).unwrap(), i.plain);
            assert!(s.root.join("game.old").join(&i.entry.path).is_file());
        }
        assert!(tree(&s.cache()).is_empty());
    }

    #[test]
    fn a_new_index_with_one_more_file_fetches_only_that_file() {
        let s = Setup::new();
        let a = item("Maps/CTF-Iztac-PG2.unr", 1);
        let b = item("Textures/SGTech1.utx", 2);
        let c = item("Maps/CTF-Klondike-PG1.unr", 3);
        let mut host = FakeHost::serving(&[&a, &b, &c]);
        sync(&s, &index_of(&[&a, &b]), &mut host);
        host.requests.borrow_mut().clear();
        let (d, p) = sync(&s, &index_of(&[&a, &b, &c]), &mut host);
        assert_eq!(*host.requests.borrow(), vec![c.entry.download.url.clone()]);
        assert_eq!(d.fetched, vec![c.entry.path.clone()]);
        assert_eq!(p.totals.files_in_game, 3);
    }

    #[test]
    fn a_dropped_download_resumes_and_a_cancel_keeps_the_partial() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        let mut host = FakeHost::serving(&[&map]);
        host.drop_after = Some(40);
        let (d, p) = sync(&s, &index, &mut host);
        assert_eq!(d.failed.len(), 1);
        assert!(p.placed.is_empty());
        assert!(!s.game().join("Maps").exists());
        assert_eq!(
            tree(&s.cache()),
            vec![format!("{}.zip.part", map.entry.download.sha256)]
        );

        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            download(&index, layout, &mut host, &cancel, &mut |_| {}, &shut),
            Err(ContentError::Cancelled)
        ));
        assert_eq!(tree(&s.cache()).len(), 1, "the partial download is kept");

        host.drop_after = None;
        let (d, p) = sync(&s, &index, &mut host);
        assert_eq!(d.fetched.len(), 1);
        assert_eq!(p.placed.len(), 1);
    }

    #[test]
    fn a_crash_leaves_no_half_file_under_a_real_name_and_the_next_run_recovers() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        // What a crash mid-unpack leaves: a temporary file of ours with half
        // the bytes, and a partial download.
        fs::create_dir(s.game().join("Maps")).unwrap();
        fs::write(
            s.game()
                .join("Maps")
                .join(own_name("CTF-Iztac-PG2.unr", TEMP_MARK)),
            &map.plain[..100],
        )
        .unwrap();
        fs::create_dir_all(s.cache()).unwrap();
        fs::write(
            s.cache()
                .join(format!("{}.zip.part", map.entry.download.sha256)),
            &map.zip[..10],
        )
        .unwrap();
        // The game's own files whose names only look alike stay.
        fs::write(s.game().join("Maps/CTF-Other.unr.tmp-x"), b"not ours").unwrap();
        // ...and a crash mid-place: the temp file is never under the real name,
        // because the unpack goes through a temporary file first.
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&[&map]));
        assert_eq!(p.placed.len(), 1);
        assert_eq!(
            tree(&s.game()),
            vec!["Maps/CTF-Iztac-PG2.unr", "Maps/CTF-Other.unr.tmp-x"]
        );
        assert_eq!(
            fs::read(s.game().join("Maps/CTF-Iztac-PG2.unr")).unwrap(),
            map.plain
        );
    }

    #[test]
    fn only_names_of_exactly_our_shape_count_as_ours() {
        let name = "AimTrainerMoves.ini";
        assert_eq!(own_file(&own_name(name, TEMP_MARK), name), Some(Own::Temp));
        assert_eq!(
            own_file(&own_name(name, ASIDE_MARK), name),
            Some(Own::Aside)
        );
        // Under any letter case, as Windows lists it.
        assert_eq!(
            own_file(&own_name(name, TEMP_MARK).to_ascii_uppercase(), name),
            Some(Own::Temp)
        );
        let random = "a1B2".repeat(OWN_RAND_LEN / 4);
        for theirs in [
            format!("{name}.tmp-backup"),
            format!("{name}.tmp-{random}"),
            format!("{name}.ncp-new-backup"),
            format!("{name}{TEMP_MARK}{random}x"),
            format!("{name}{TEMP_MARK}{}", &random[1..]),
            format!("{name}{TEMP_MARK}{}-", &random[1..]),
            format!("{name}{TEMP_MARK}{random}.bak"),
            format!("{name}{ASIDE_MARK}{random} (2)"),
            format!("Other.ini{TEMP_MARK}{random}"),
            format!("{name}{TEMP_MARK}"),
            name.to_string(),
        ] {
            assert_eq!(own_file(&theirs, name), None, "{theirs}");
        }
        // The names the launcher makes have that shape.
        let dir = TempDir::new().unwrap();
        for (mark, own) in [(TEMP_MARK, Own::Temp), (ASIDE_MARK, Own::Aside)] {
            let made = own_temp(dir.path(), name, mark).unwrap();
            let made_name = made
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            assert_eq!(own_file(&made_name, name), Some(own), "{made_name}");
        }
    }

    #[test]
    fn a_players_file_named_like_a_temporary_one_is_never_deleted() {
        let items = trainer_items();
        let index = trainer_index(&items);
        let refs: Vec<&Item> = items.iter().collect();
        let s = Setup::new();
        let system = s.game().join("System");
        let random = "a1B2".repeat(OWN_RAND_LEN / 4);
        let theirs = [
            "AimTrainerMoves.ini.tmp-backup".to_string(),
            "AimTrainerMoves.ini.ncp-new-backup".to_string(),
            format!("AimTrainerMoves.ini{TEMP_MARK}{random}.bak"),
            format!("AimTrainer.u{ASIDE_MARK}{random}x"),
        ];
        for name in &theirs {
            fs::write(system.join(name), b"the player's").unwrap();
        }
        // What a crashed run of ours left: a half file being placed.
        let ours = system.join(own_name("AimTrainerMoves.ini", TEMP_MARK));
        fs::write(&ours, b"half").unwrap();
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert!(!ours.exists());
        for name in &theirs {
            assert_eq!(
                fs::read(system.join(name)).unwrap(),
                b"the player's",
                "{name}"
            );
        }
        assert_eq!(
            fs::read(system.join("AimTrainerMoves.ini")).unwrap(),
            items[2].plain
        );
    }

    #[test]
    fn an_earlier_copy_a_crash_left_aside_goes_back_or_goes_only_when_it_is_pgs() {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let system = s.game().join("System");
        // Moved aside, the new file not in yet: back under its own name.
        let u = system.join("AimTrainer.u");
        let u_aside = system.join(own_name("AimTrainer.u", ASIDE_MARK));
        fs::rename(&u, &u_aside).unwrap();
        // Moved aside, the new file in: PG's earlier copy goes.
        fs::write(system.join("AimTrainer.int"), &new[1].plain).unwrap();
        let int_aside = system.join(own_name("AimTrainer.int", ASIDE_MARK));
        fs::write(&int_aside, &old[1].plain).unwrap();
        // Bytes that are not PG's while the name is taken: left as they are.
        let moves_aside = system.join(own_name("AimTrainerMoves.ini", ASIDE_MARK));
        fs::write(&moves_aside, b"my moves").unwrap();
        crate::ut99::boundary::testing::guarded(&s.root, |g| {
            remove_stale_temps(g, &index, &s.game())
        })
        .unwrap();
        assert_eq!(fs::read(&u).unwrap(), old[0].plain);
        assert!(!u_aside.exists());
        assert!(!int_aside.exists());
        assert_eq!(
            fs::read(system.join("AimTrainer.int")).unwrap(),
            new[1].plain
        );
        assert_eq!(fs::read(&moves_aside).unwrap(), b"my moves");
        assert_eq!(
            fs::read(system.join("AimTrainerMoves.ini")).unwrap(),
            old[2].plain
        );
    }

    #[test]
    fn a_failed_unpack_leaves_no_file_under_the_real_name() {
        let s = Setup::new();
        let mut map = item("Maps/CTF-Iztac-PG2.unr", 1);
        // A zip whose entry says it holds fewer bytes than the list: the
        // unpack stops part way, as a crash would.
        let short = map.plain[..map.plain.len() - 1].to_vec();
        map.zip = zip_of("CTF-Iztac-PG2.unr", &short);
        map.entry.download.sha256 = sha(&map.zip);
        map.entry.download.size_bytes = map.zip.len() as u64;
        let index = index_of(&[&map]);
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&[&map]));
        assert_eq!(p.failed.len(), 1);
        assert!(tree(&s.game().join("Maps")).is_empty());
    }

    #[test]
    fn the_cache_drops_what_the_index_no_longer_needs() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        fs::create_dir_all(s.cache()).unwrap();
        let stale = format!("{}.zip", "ab".repeat(32));
        fs::write(s.cache().join(&stale), b"old").unwrap();
        fs::write(s.cache().join("notes.txt"), b"not ours").unwrap();
        sync(&s, &index_of(&[&map]), &mut FakeHost::serving(&[&map]));
        assert_eq!(tree(&s.cache()), vec!["notes.txt"]);
    }

    // ---- free space -----------------------------------------------------------

    #[test]
    fn too_little_space_before_a_round_fetches_and_places_nothing() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        let (game, _, cache) = s.layout();
        let tight = |_: &Path| Some(SPACE_RESERVE);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &tight,
            shared_drive: false,
            list_current: &listed,
        };
        let mut host = FakeHost::serving(&[&map]);
        let never = AtomicBool::new(false);
        let err = download(&index, layout, &mut host, &never, &mut |_| {}, &shut).unwrap_err();
        assert!(matches!(err, ContentError::NoSpace { free, .. } if free == SPACE_RESERVE));
        assert_eq!(
            err.to_string(),
            "Not enough free disk space for PG maps: about 513 MB needed, 512 MB free."
        );
        assert!(host.requests.borrow().is_empty());
        assert!(!s.game().join("Maps").exists());
        // Files already there cost nothing: a round with nothing to do passes.
        let unknown = |_: &Path| None;
        let layout = Layout {
            free_space: &unknown,
            ..layout
        };
        download(&index, layout, &mut host, &never, &mut |_| {}, &shut).unwrap();
        place(&index, layout, &|w: &mut Work<'_>| open(&game, w), &never).unwrap();
        let layout = Layout {
            free_space: &tight,
            ..layout
        };
        download(&index, layout, &mut host, &never, &mut |_| {}, &shut).unwrap();
        assert_eq!(
            place(&index, layout, &|w: &mut Work<'_>| open(&game, w), &never)
                .unwrap()
                .totals
                .files_in_game,
            1
        );
    }

    #[test]
    fn space_running_out_mid_round_keeps_what_was_placed() {
        let s = Setup::new();
        let a = item("Maps/CTF-A.unr", 1);
        let b = item("Maps/CTF-B.unr", 2);
        let c = item("Maps/CTF-C.unr", 3);
        let index = index_of(&[&a, &b, &c]);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        download(
            &index,
            layout,
            &mut FakeHost::serving(&[&a, &b, &c]),
            &never,
            &mut |_| {},
            &shut,
        )
        .unwrap();
        // Room for the round's check and the first file, then the drive fills.
        let probes = std::cell::Cell::new(0);
        let filling = |_: &Path| {
            probes.set(probes.get() + 1);
            Some(if probes.get() <= 2 { u64::MAX } else { 0 })
        };
        let layout = Layout {
            free_space: &filling,
            ..layout
        };
        assert!(matches!(
            place(&index, layout, &|w: &mut Work<'_>| open(&game, w), &never),
            Err(ContentError::NoSpace { .. })
        ));
        assert_eq!(tree(&s.game()), vec!["Maps/CTF-A.unr"]);
        assert_eq!(fs::read(s.game().join("Maps/CTF-A.unr")).unwrap(), a.plain);
        // The other two wait in the cache for the next round.
        let layout = Layout {
            free_space: &plenty,
            ..layout
        };
        let p = place(&index, layout, &|w: &mut Work<'_>| open(&game, w), &never).unwrap();
        assert_eq!(p.placed.len(), 2);
        assert!(tree(&s.cache()).is_empty());
    }

    #[test]
    fn a_partial_download_is_kept_while_space_is_short_and_resumed_after() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        let mut host = FakeHost::serving(&[&map]);
        // Each of the round's attempts gets 10 bytes further.
        host.drop_after = Some(10);
        sync(&s, &index, &mut host);
        let part = s
            .cache()
            .join(format!("{}.zip.part", map.entry.download.sha256));
        let kept = 10 * FETCH_ATTEMPTS as u64;
        assert!(kept < map.entry.download.size_bytes);
        assert_eq!(fs::metadata(&part).unwrap().len(), kept);

        let (game, _, cache) = s.layout();
        let tight = |_: &Path| Some(0);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &tight,
            shared_drive: false,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        host.drop_after = None;
        assert!(matches!(
            download(&index, layout, &mut host, &never, &mut |_| {}, &shut),
            Err(ContentError::NoSpace { .. })
        ));
        assert_eq!(
            fs::metadata(&part).unwrap().len(),
            kept,
            "the partial is kept"
        );

        host.requests.borrow_mut().clear();
        let (d, p) = sync(&s, &index, &mut host);
        assert_eq!(host.requests.borrow().len(), 1);
        assert_eq!(d.fetched.len(), 1);
        assert_eq!(p.placed.len(), 1);
        assert_eq!(
            fs::read(s.game().join("Maps/CTF-Iztac-PG2.unr")).unwrap(),
            map.plain
        );
    }

    #[test]
    fn two_names_with_the_same_bytes_are_both_placed() {
        // DOM-CampgroundsLE14 and DOM-Campgrounds-sDOM-LE14 are one file under
        // two names (same plain digest, same GUID, zips differ by the entry
        // name). Keyed by the plain digest, the second zip would replace the
        // first in the cache and one map would stay "still to download".
        let a = item("Maps/DOM-CampgroundsLE14.unr", 7);
        let mut b = item("Maps/DOM-Campgrounds-sDOM-LE14.unr", 7);
        b.entry.download.url.push_str("?b");
        assert_eq!(a.entry.sha256, b.entry.sha256);
        assert_ne!(a.entry.download.sha256, b.entry.download.sha256);
        let index = index_of(&[&a, &b]);

        // Game closed: placed as they arrive.
        let s = Setup::new();
        let (d, p) = sync(&s, &index, &mut FakeHost::serving(&[&a, &b]));
        assert!(d.failed.is_empty() && p.failed.is_empty());
        assert_eq!(p.totals.files_in_game, 2);

        // Game running: both zips wait side by side, then both go in.
        let s = Setup::new();
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: true,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        download(
            &index,
            layout,
            &mut FakeHost::serving(&[&a, &b]),
            &never,
            &mut |_| {},
            &shut,
        )
        .unwrap();
        assert_eq!(tree(&s.cache()).len(), 2);
        let p = place(&index, layout, &|w: &mut Work<'_>| open(&game, w), &never).unwrap();
        assert_eq!(p.placed.len(), 2);
        assert_eq!(p.totals.files_missing, 0);
        assert_eq!(
            fs::read(s.game().join("Maps/DOM-Campgrounds-sDOM-LE14.unr")).unwrap(),
            b.plain
        );
    }

    #[test]
    fn a_failed_download_is_tried_again_in_the_same_round() {
        /// Fails the first `fails` requests, then serves.
        struct Flaky {
            host: FakeHost,
            fails: usize,
        }
        impl Fetch for Flaky {
            fn fetch(
                &mut self,
                url: &str,
                size: u64,
                part: &Path,
                on: &mut dyn FnMut(u64),
            ) -> Result<(), FetchError> {
                if self.fails > 0 {
                    self.fails -= 1;
                    return Err(FetchError::Failed("timed out".into()));
                }
                self.host.fetch(url, size, part, on)
            }
        }
        let s = Setup::new();
        let map = item("Maps/DOM-Campgrounds-sDOM-LE14.unr", 1);
        let index = index_of(&[&map]);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: true,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        let mut flaky = Flaky {
            host: FakeHost::serving(&[&map]),
            fails: FETCH_ATTEMPTS - 1,
        };
        let d = download(
            &index,
            layout,
            &mut flaky,
            &never,
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
        )
        .unwrap();
        assert!(d.failed.is_empty());
        assert_eq!(d.placed, vec![map.entry.path.clone()]);

        let s = Setup::new();
        let (game, _, cache) = s.layout();
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: true,
            list_current: &listed,
        };
        let mut flaky = Flaky {
            host: FakeHost::serving(&[&map]),
            fails: FETCH_ATTEMPTS,
        };
        let d = download(
            &index,
            layout,
            &mut flaky,
            &never,
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
        )
        .unwrap();
        assert_eq!(
            d.failed,
            vec![(map.entry.path.clone(), "timed out".to_string())]
        );
    }

    #[test]
    fn progress_moves_during_a_file() {
        let s = Setup::new();
        let map = item("Maps/CTF-Iztac-PG2.unr", 1);
        let index = index_of(&[&map]);
        let mut host = FakeHost::serving(&[&map]);
        host.drop_after = Some(10);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: true,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        let mut seen = Vec::new();
        download(
            &index,
            layout,
            &mut host,
            &never,
            &mut |p| seen.push(p.bytes_done),
            &|w: &mut Work<'_>| open(&game, w),
        )
        .unwrap();
        assert!(seen.windows(2).all(|w| w[0] <= w[1]));
        assert!(
            seen.iter()
                .any(|&b| b > 0 && b < map.entry.download.size_bytes),
            "{seen:?}"
        );
    }

    /// Game and cache on one drive with room for all zips alone, and for all
    /// files alone, but not for both at once.
    fn shared_drive_case() -> (Setup, ContentIndex, Vec<Item>, u64) {
        let items: Vec<Item> = (0..3)
            .map(|n| item(&format!("Maps/CTF-{n}.unr"), 40 + n))
            .collect();
        let index = index_of(&items.iter().collect::<Vec<_>>());
        let zips: u64 = items.iter().map(|i| i.entry.download.size_bytes).sum();
        let plain: u64 = items.iter().map(|i| i.entry.size_bytes).sum();
        let largest_zip = items
            .iter()
            .map(|i| i.entry.download.size_bytes)
            .max()
            .unwrap();
        let room = plain.max(zips) + largest_zip;
        assert!(room < zips + plain, "the case must not fit both at once");
        (Setup::new(), index, items, room + SPACE_RESERVE)
    }

    #[test]
    fn one_drive_with_the_game_closed_fills_file_by_file() {
        let (s, index, items, capacity) = shared_drive_case();
        let (game, _, cache) = s.layout();
        let root = s.root.clone();
        let free = move |_: &Path| Some(capacity.saturating_sub(used(&root)));
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &free,
            shared_drive: true,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        let refs: Vec<&Item> = items.iter().collect();
        let d = download(
            &index,
            layout,
            &mut FakeHost::serving(&refs),
            &never,
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
        )
        .unwrap();
        assert_eq!(d.placed.len(), 3);
        assert!(tree(&s.cache()).is_empty());
    }

    #[test]
    fn one_drive_with_the_game_running_stops_before_stranding_zips() {
        let (s, index, items, capacity) = shared_drive_case();
        let (game, _, cache) = s.layout();
        let root = s.root.clone();
        let free = move |_: &Path| Some(capacity.saturating_sub(used(&root)));
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &free,
            shared_drive: true,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        let refs: Vec<&Item> = items.iter().collect();
        let mut host = FakeHost::serving(&refs);
        let err = download(&index, layout, &mut host, &never, &mut |_| {}, &shut).unwrap_err();
        assert!(matches!(err, ContentError::NoSpace { .. }));
        assert!(err
            .to_string()
            .starts_with("Not enough free disk space for PG maps"));
        assert!(host.requests.borrow().is_empty());
        assert!(tree(&s.cache()).is_empty());
        assert!(tree(&s.game()).is_empty());
        // On two drives the same sizes fit: each drive holds only its part.
        let apart = |_: &Path| Some(capacity);
        let layout = Layout {
            free_space: &apart,
            shared_drive: false,
            ..layout
        };
        download(&index, layout, &mut host, &never, &mut |_| {}, &shut).unwrap();
        assert_eq!(tree(&s.cache()).len(), 3);
    }

    #[test]
    fn the_volume_of_two_folders_on_one_drive_is_the_same() {
        let dir = TempDir::new().unwrap();
        assert!(same_volume(
            &dir.path().join("game"),
            &dir.path().join("downloads/content")
        ));
    }

    // ---- header -------------------------------------------------------------

    #[test]
    fn the_guid_is_read_from_new_and_old_headers() {
        let dir = TempDir::new().unwrap();
        let new = dir.path().join("new.u");
        fs::write(
            &new,
            package([0xA115_86E7, 0x4181_20F6, 0xF7B3_92AD, 0x0E85_F235], 64, 0),
        )
        .unwrap();
        assert_eq!(
            package_guid(&new).unwrap().as_deref(),
            Some("A11586E7418120F6F7B392AD0E85F235")
        );

        // Version 61: the last of two heritage entries at offset 64.
        let mut old = vec![0u8; 96];
        old[..4].copy_from_slice(&PACKAGE_TAG.to_le_bytes());
        old[4..6].copy_from_slice(&61u16.to_le_bytes());
        old[36..40].copy_from_slice(&2u32.to_le_bytes());
        old[40..44].copy_from_slice(&64u32.to_le_bytes());
        old[80..84].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        let path = dir.path().join("old.utx");
        fs::write(&path, &old).unwrap();
        assert_eq!(
            package_guid(&path).unwrap().as_deref(),
            Some("11223344000000000000000000000000")
        );

        let not = dir.path().join("not.u");
        fs::write(&not, [0u8; 64]).unwrap();
        assert_eq!(package_guid(&not).unwrap(), None);
    }

    // ---- index --------------------------------------------------------------

    fn stock() -> BTreeSet<String> {
        [
            "Maps/DM-Deck16][.unr",
            "System/Botpack.u",
            "Textures/GenFX.utx",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }

    fn descriptor(bytes: &[u8]) -> Artifact {
        Artifact {
            url: "https://launcher.test/ut99/content/index/0.json".into(),
            sha256: sha(bytes),
            size_bytes: bytes.len() as u64,
        }
    }

    fn good_index() -> ContentIndex {
        index_of(&[
            &item("Maps/CTF-Iztac-PG2.unr", 1),
            &item("System/NewCTF_v19.u", 2),
        ])
    }

    fn rule_of(index: &ContentIndex) -> &'static str {
        match check_rules(index, &stock()) {
            Err(ContentError::Refused { rule, .. }) => rule,
            other => panic!("not refused: {other:?}"),
        }
    }

    fn with_path(path: &str) -> &'static str {
        let mut index = good_index();
        index.files[0].path = path.to_string();
        rule_of(&index)
    }

    #[test]
    fn the_index_is_checked_against_the_manifest() {
        let bytes = serde_json::to_vec(&good_index()).unwrap();
        let d = descriptor(&bytes);
        assert_eq!(verify_index(&d, &bytes, &stock()).unwrap(), good_index());
        let mut longer = bytes.clone();
        longer.push(b' ');
        assert!(matches!(
            verify_index(&d, &longer, &stock()),
            Err(ContentError::IndexTooLarge { .. })
        ));
        assert!(matches!(
            verify_index(&d, &bytes[..bytes.len() - 1], &stock()),
            Err(ContentError::IndexSizeMismatch { .. })
        ));
        let mut other = bytes.clone();
        other[0] = b' ';
        assert!(matches!(
            verify_index(&d, &other, &stock()),
            Err(ContentError::IndexDigestMismatch)
        ));
        let junk = b"{\"schema_version\":1}";
        assert!(matches!(
            verify_index(&descriptor(junk), junk, &stock()),
            Err(ContentError::IndexUnreadable(_))
        ));
    }

    #[test]
    fn an_index_entry_over_the_cap_is_refused_before_download() {
        let mut d = descriptor(b"x");
        assert!(index_download_limit(None).unwrap().is_none());
        assert_eq!(index_download_limit(Some(&d)).unwrap().unwrap().1, 1);
        d.size_bytes = MAX_INDEX_BYTES + 1;
        assert!(matches!(
            index_download_limit(Some(&d)),
            Err(ContentError::IndexTooLarge { .. })
        ));
    }

    #[test]
    fn unknown_fields_are_ignored_for_later_versions() {
        let mut json = serde_json::to_value(good_index()).unwrap();
        json["choices"] = serde_json::json!({"x": 1});
        json["files"][0]["later"] = serde_json::json!(true);
        let bytes = serde_json::to_vec(&json).unwrap();
        assert!(verify_index(&descriptor(&bytes), &bytes, &stock()).is_ok());
    }

    #[test]
    fn rule_schema_version() {
        let mut index = good_index();
        index.schema_version = 2;
        assert_eq!(rule_of(&index), "this launcher reads version 1 only");
    }

    #[test]
    fn rule_folder_by_extension() {
        assert_eq!(
            with_path("Maps/CTF-X.u"),
            "the extension does not belong in that folder"
        );
        assert_eq!(
            with_path("System/X.unr"),
            "the extension does not belong in that folder"
        );
        assert_eq!(
            with_path("Maps/X.int"),
            "the extension does not belong in that folder"
        );
        assert_eq!(
            with_path("System/X.dll"),
            "the extension does not belong in that folder"
        );
        assert_eq!(
            with_path("Help/X.unr"),
            "the extension does not belong in that folder"
        );
        assert_eq!(
            with_path("Docs/X.unr"),
            "the folder must be Maps, Textures, Sounds, Music, System or Help"
        );
        assert_eq!(
            with_path("Maps/.unr"),
            "the file name starts or ends with a dot or a space"
        );
        for ok in [
            "Textures/A.utx",
            "Sounds/A.uax",
            "Music/A.umx",
            "System/A.u",
            "maps/a.UNR",
        ] {
            let mut index = good_index();
            index.files[0].path = ok.into();
            assert!(check_rules(&index, &stock()).is_ok(), "{ok}");
        }
    }

    #[test]
    fn rule_one_folder_level() {
        assert_eq!(
            with_path("Maps/Sub/CTF-X.unr"),
            "the path must be one folder and a file name"
        );
        assert_eq!(
            with_path("CTF-X.unr"),
            "the path must be one folder and a file name"
        );
        assert_eq!(
            with_path("Maps/../System/X.u"),
            "the path must be one folder and a file name"
        );
    }

    #[test]
    fn rule_windows_valid_name() {
        for bad in [
            "Maps/A<B.unr",
            "Maps/A:B.unr",
            "Maps/A\"B.unr",
            "Maps/A|B.unr",
            "Maps/A?.unr",
            "Maps/A*.unr",
            "Maps/A\\B.unr",
            "Maps/A\u{1}.unr",
        ] {
            assert_eq!(
                with_path(bad),
                "the file name has characters Windows does not allow",
                "{bad}"
            );
        }
        assert_eq!(
            with_path("Maps/ CTF.unr"),
            "the file name starts or ends with a dot or a space"
        );
        assert_eq!(
            with_path("Maps/CON.unr"),
            "the file name is reserved by Windows"
        );
        assert_eq!(
            with_path("Maps/com1.unr"),
            "the file name is reserved by Windows"
        );
        for device in [
            "Maps/COM¹.unr",
            "Maps/lpt³.unr",
            "Maps/CONIN$.unr",
            "Maps/conout$.x.unr",
            "Maps/NUL .unr",
        ] {
            assert_eq!(
                with_path(device),
                "the file name is reserved by Windows",
                "{device}"
            );
        }
        let long = format!("Maps/{}.unr", "A".repeat(61));
        assert_eq!(with_path(&long), "the file name is too long");
        for ok in [
            "Maps/DM-Cityzen(fix2).unr",
            "Maps/DOM-Curse][-sDOM-LE14.unr",
            "Maps/COM10.unr",
            "Maps/LPT.unr",
            "Maps/CONSOLE.unr",
            &format!("Maps/{}.unr", "A".repeat(60)),
        ] {
            let mut index = good_index();
            index.files[0].path = ok.into();
            assert!(check_rules(&index, &stock()).is_ok(), "{ok}");
        }
    }

    #[test]
    fn rule_no_stock_name() {
        assert_eq!(
            with_path("Maps/dm-deck16][.unr"),
            "the game ships a file of this name"
        );
        assert_eq!(
            with_path("System/Botpack.u"),
            "the game ships a file of this name"
        );
    }

    #[test]
    fn rule_one_package_per_name() {
        // The game finds a package by its name alone, whatever the folder.
        assert_eq!(
            with_path("Textures/botpack.utx"),
            "the game ships a package of this name"
        );
        assert_eq!(
            with_path("Maps/GenFX.unr"),
            "the game ships a package of this name"
        );
        // The other entry of the index is `System/NewCTF_v19.u`.
        assert_eq!(
            with_path("Textures/newctf_v19.utx"),
            "two packages have this name"
        );
        let mut index = good_index();
        index.files[0].path = "Textures/NewCTF_v20.utx".into();
        assert!(check_rules(&index, &stock()).is_ok());
    }

    #[test]
    fn rule_no_anticheat() {
        for bad in [
            "System/ACEv14g_C.u",
            "System/IACEv14.u",
            "System/NPLoader_v19b.u",
            "System/ace.u",
        ] {
            assert_eq!(
                with_path(bad),
                "anticheat packages are never placed",
                "{bad}"
            );
        }
    }

    #[test]
    fn rule_guid_is_32_hex() {
        for bad in ["", "0123", &"g".repeat(32), &"0".repeat(33)] {
            let mut index = good_index();
            index.files[0].guid = Some(bad.to_string());
            assert_eq!(rule_of(&index), "the GUID is not 32 hex digits");
        }
    }

    #[test]
    fn rule_no_path_twice() {
        let mut index = good_index();
        let mut twin = index.files[0].clone();
        twin.path = twin.path.to_ascii_lowercase();
        index.files.push(twin);
        assert_eq!(rule_of(&index), "the path appears twice");
    }

    #[test]
    fn rule_size_caps() {
        let mut index = good_index();
        index.files[0].size_bytes = MAX_FILE_BYTES + 1;
        assert_eq!(rule_of(&index), "the file is larger than allowed");
        let mut index = good_index();
        index.files[0].download.size_bytes = MAX_FILE_BYTES + 1;
        assert_eq!(rule_of(&index), "the file is larger than allowed");
        let mut index = good_index();
        let template = index.files[0].clone();
        index.files = (0..17)
            .map(|n| ContentFile {
                path: format!("Maps/CTF-{n}.unr"),
                size_bytes: MAX_FILE_BYTES,
                ..template.clone()
            })
            .collect();
        assert_eq!(rule_of(&index), "the files add up to more than allowed");
        let mut index = good_index();
        index.files = (0..=MAX_FILES)
            .map(|n| ContentFile {
                path: format!("Maps/CTF-{n}.unr"),
                ..template.clone()
            })
            .collect();
        assert_eq!(rule_of(&index), "the list has too many entries");
    }

    #[test]
    fn rule_https_download() {
        let mut index = good_index();
        index.files[0].download.url = "http://launcher.test/x.zip".into();
        assert_eq!(rule_of(&index), "the download is not HTTPS");
    }

    #[test]
    fn rule_groups() {
        let mut index = good_index();
        index.files[0].groups.clear();
        assert_eq!(rule_of(&index), "the file is in no group");
        let mut index = good_index();
        index.files[0].groups = vec!["nope".into()];
        assert_eq!(
            rule_of(&index),
            "the file is in a group the list does not have"
        );
        let mut index = good_index();
        index.groups.push(index.groups[0].clone());
        assert_eq!(rule_of(&index), "the group id appears twice");
        let mut index = good_index();
        index.groups[0].id.clear();
        assert_eq!(rule_of(&index), "a group has no id");
    }

    // ---- text files ----------------------------------------------------------

    /// A text file of the group `aimtrainer` (no GUID).
    fn text(path: &str, body: &[u8]) -> Item {
        let name = path.split_once('/').unwrap().1;
        let zip = zip_of(name, body);
        let entry = ContentFile {
            path: path.to_string(),
            guid: None,
            sha256: sha(body),
            size_bytes: body.len() as u64,
            download: Artifact {
                url: format!("https://launcher.test/ut99/content/files/t/{name}.zip"),
                sha256: sha(&zip),
                size_bytes: zip.len() as u64,
            },
            groups: vec!["aimtrainer".into()],
            needed_by: vec!["mod:aimtrainer".into()],
            replaces: vec![],
        };
        Item {
            entry,
            zip,
            plain: body.to_vec(),
        }
    }

    fn trainer_items() -> Vec<Item> {
        trainer_release("v1.3.0", 40)
    }

    /// One release of the trainer: its own files (group `aimtrainer` only),
    /// with bytes that differ per `tag` and `n`.
    fn trainer_release(tag: &str, n: u32) -> Vec<Item> {
        let mut u = item("System/AimTrainer.u", n);
        u.entry.groups = vec!["aimtrainer".into()];
        let mut map = item("Maps/DM-AimRange.unr", n + 100);
        map.entry.groups = vec!["aimtrainer".into()];
        let body = |path: &str| format!("{tag} {path}\r\n").into_bytes();
        vec![
            u,
            text("System/AimTrainer.int", &body("int")),
            text("System/AimTrainerMoves.ini", &body("moves")),
            text("Help/AimTrainer-LICENSE.txt", &body("licence")),
            map,
        ]
    }

    fn trainer_index(items: &[Item]) -> ContentIndex {
        let mut index = index_of(&items.iter().collect::<Vec<_>>());
        index.groups.push(Group {
            id: "aimtrainer".into(),
            label: "Aim trainer by RT".into(),
            always: false,
            queues: vec![],
            leagues: vec![],
            mod_group: true,
            version: Some("v1.3.0".into()),
        });
        index
    }

    /// Every file a round puts in, a map on its own and the trainer's
    /// release as a set, is noted in the game's record with the digest it
    /// was checked against, so a clean tree gone back from can tell it from
    /// the player's; one the player changed afterwards no longer matches.
    #[test]
    fn every_file_placed_is_noted_in_the_games_record() {
        let s = Setup::new();
        crate::ut99::record::BuildRecord {
            tag: "v469f".into(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: Default::default(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: true,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&s.game())
        .unwrap();
        // The record, whose file stands for the tree, is never rewritten.
        let record_bytes = fs::read(s.game().join(crate::ut99::record::RECORD_FILE)).unwrap();
        let map = item("Maps/CTF-Placed.unr", 90);
        let mut items = trainer_items();
        items.push(map);
        let index = trainer_index(&items);
        let refs: Vec<&Item> = items.iter().collect();
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert_eq!(
            fs::read(s.game().join(crate::ut99::record::RECORD_FILE)).unwrap(),
            record_bytes
        );
        let record = crate::ut99::record::BuildRecord::load(&s.game()).unwrap();
        assert_eq!(
            crate::ut99::record::noted_in(&s.game()).len(),
            index.files.len()
        );
        for file in &index.files {
            assert!(
                record.placed_as_is(&s.game(), &file.path).unwrap(),
                "{}",
                file.path
            );
        }
        fs::write(s.game().join("Maps/CTF-Placed.unr"), b"edited").unwrap();
        assert!(!record
            .placed_as_is(&s.game(), "Maps/CTF-Placed.unr")
            .unwrap());
    }

    #[test]
    fn text_files_go_into_system_under_a_name_a_package_of_their_group_justifies() {
        let items = trainer_items();
        let good = trainer_index(&items);
        check_rules(&good, &stock()).unwrap();
        let json = serde_json::to_value(&good).unwrap();
        assert!(json["files"][1].get("guid").is_none(), "no guid written");
        for ok in ["System/AimTrainer.ini", "system/aimtrainerHighScores.INI"] {
            let mut index = good.clone();
            index.files[2].path = ok.into();
            assert!(check_rules(&index, &stock()).is_ok(), "{ok}");
        }
        let with = |change: &dyn Fn(&mut ContentIndex)| {
            let mut index = good.clone();
            change(&mut index);
            rule_of(&index)
        };
        let no_package = "no package of its group has this base name";
        for bad in [
            "System/Other.ini",
            "System/AimTrainer2.ini",
            "System/Aim.ini",
        ] {
            assert_eq!(with(&|i| i.files[2].path = bad.into()), no_package, "{bad}");
        }
        assert_eq!(
            with(&|i| i.files[0].groups = vec!["ictf".into()]),
            no_package
        );
        assert_eq!(
            with(&|i| i.files[2].path = "Maps/AimTrainerMoves.ini".into()),
            "the extension does not belong in that folder"
        );
        assert_eq!(
            with(&|i| i.files[2].guid = Some("0".repeat(32))),
            "a text file has no GUID"
        );
        assert_eq!(
            with(&|i| i.files[0].guid = None),
            "the GUID is not 32 hex digits"
        );
        // Never the game's own settings, even with a package to justify them.
        for settings in [
            "System/User.ini",
            "System/InstaGibPlus.ini",
            "System/UnrealTournament.ini",
        ] {
            let base = base_name(settings).to_string();
            assert_eq!(
                with(&|i| {
                    i.files[0].path = format!("System/{base}.u");
                    i.files[2].path = settings.into();
                }),
                "the game's own settings files are never placed",
                "{settings}"
            );
        }
        let mut stock_int = stock();
        stock_int.insert("System/AimTrainer.int".into());
        assert!(matches!(
            check_rules(&good, &stock_int),
            Err(ContentError::Refused {
                rule: "the game ships a file of this name",
                ..
            })
        ));
    }

    #[test]
    fn a_text_file_is_placed_without_a_guid_and_another_copy_is_left_alone() {
        let items = trainer_items();
        let index = trainer_index(&items);
        let refs: Vec<&Item> = items.iter().collect();
        let s = Setup::new();
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert_eq!(
            fs::read(s.game().join("System/AimTrainerMoves.ini")).unwrap(),
            items[2].plain
        );
        // The player's copy (the trainer saved into it): never overwritten.
        let s = Setup::new();
        fs::write(s.game().join("System/AimTrainerMoves.ini"), b"theirs").unwrap();
        let host = &mut FakeHost::serving(&refs);
        let (_, p) = sync(&s, &index, host);
        assert_eq!(
            p.totals.other,
            vec!["System/AimTrainerMoves.ini".to_string()]
        );
        assert_eq!(
            fs::read(s.game().join("System/AimTrainerMoves.ini")).unwrap(),
            b"theirs"
        );
        // The rest of the mod is held back with it: nothing fetched, nothing
        // placed, nothing waiting.
        assert!(p.placed.is_empty(), "{:?}", p.placed);
        assert!(host.requests.borrow().is_empty());
        assert_eq!((p.totals.files_missing, p.totals.files_ready), (0, 0));
        for i in items
            .iter()
            .filter(|i| i.entry.path != "System/AimTrainerMoves.ini")
        {
            assert!(
                find_file(&s.game(), &i.entry.path).unwrap().is_none(),
                "{}",
                i.entry.path
            );
        }
    }

    #[test]
    fn the_first_install_of_a_mod_waits_for_its_licence() {
        use crate::ut99::aimtrainer::Trainer;
        let items = trainer_items();
        let index = trainer_index(&items);
        let refs: Vec<&Item> = items.iter().collect();
        let licence = "Help/AimTrainer-LICENSE.txt";
        let s = Setup::new();
        let mut host = FakeHost::serving(&refs);
        let url = items[3].entry.download.url.clone();
        assert_eq!(items[3].entry.path, licence);
        host.files.remove(&url);
        let (d, p) = sync(&s, &index, &mut host);
        assert_eq!(d.failed.len(), 1, "{:?}", d.failed);
        assert_eq!(d.failed[0].0, licence);
        // Every other file of the mod is downloaded but none is in the game.
        assert!(p.placed.is_empty(), "{:?}", p.placed);
        for i in &items {
            assert!(
                find_file(&s.game(), &i.entry.path).unwrap().is_none(),
                "{}",
                i.entry.path
            );
        }
        assert_eq!(p.totals.files_ready, items.len() - 1);
        assert_eq!(trainer(&index, &s), Trainer::Absent);
        assert!(none_of_ours(&s.game()));
        // Once the licence can be had, the whole mod goes in together and
        // only the licence is fetched again.
        host.files.insert(url.clone(), items[3].zip.clone());
        host.requests.borrow_mut().clear();
        let (_, p) = sync(&s, &index, &mut host);
        assert_eq!(*host.requests.borrow(), vec![url]);
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert_release(&s, &items);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    #[test]
    fn a_help_text_needs_a_name_starting_with_a_package_of_its_group() {
        let items = trainer_items();
        let good = trainer_index(&items);
        let with = |path: &str, stock: &BTreeSet<String>| {
            let mut index = good.clone();
            index.files[3].path = path.into();
            check_rules(&index, stock)
        };
        for ok in [
            "Help/AimTrainer-LICENSE.txt",
            "help/aimtrainer.TXT",
            "Help/AimTrainer Notes 2.txt",
        ] {
            assert!(with(ok, &stock()).is_ok(), "{ok}");
        }
        let rule = |path: &str, stock: &BTreeSet<String>| match with(path, stock) {
            Err(ContentError::Refused { rule, .. }) => rule,
            other => panic!("{path} not refused: {other:?}"),
        };
        let no_package = "no package of its group has this base name";
        assert_eq!(rule("Help/Other-LICENSE.txt", &stock()), no_package);
        assert_eq!(rule("Help/Aim-LICENSE.txt", &stock()), no_package);
        let wrong = "the extension does not belong in that folder";
        assert_eq!(rule("Help/AimTrainer.int", &stock()), wrong);
        assert_eq!(rule("Help/AimTrainer.htm", &stock()), wrong);
        assert_eq!(rule("System/AimTrainer-LICENSE.txt", &stock()), wrong);
        assert_eq!(rule("Maps/AimTrainer-LICENSE.txt", &stock()), wrong);
        // A stock Help name (the 469f RC7 install has e.g. BonusPackReadme.txt).
        let mut with_help = stock();
        with_help.insert("Help/AimTrainerReadme.txt".into());
        assert_eq!(
            rule("Help/AimTrainerReadme.txt", &with_help),
            "the game ships a file of this name"
        );
        let mut index = good.clone();
        index.files[3].guid = Some("0".repeat(32));
        assert_eq!(rule_of(&index), "a text file has no GUID");
    }

    #[test]
    fn a_help_text_goes_into_a_help_folder_made_when_missing_or_found_in_any_case() {
        let items = trainer_items();
        let index = trainer_index(&items);
        let refs: Vec<&Item> = items.iter().collect();
        let s = Setup::new();
        assert!(!s.game().join("Help").exists());
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert_eq!(
            fs::read(s.game().join("Help/AimTrainer-LICENSE.txt")).unwrap(),
            items[3].plain
        );
        let s = Setup::new();
        fs::create_dir(s.game().join("HELP")).unwrap();
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert!(s.game().join("HELP/AimTrainer-LICENSE.txt").is_file());
        assert_eq!(
            tree(&s.game())
                .iter()
                .filter(|f| f.ends_with("LICENSE.txt"))
                .count(),
            1
        );
    }

    // ---- mod updates -----------------------------------------------------------

    /// The index of release `new` that names `old` (release `old_tag`) as
    /// the earlier copies, file by file.
    fn update_index(old: &[Item], old_tag: &str, new: &[Item], new_tag: &str) -> ContentIndex {
        let mut index = trainer_index(new);
        index.groups.last_mut().unwrap().version = Some(new_tag.into());
        for (f, o) in index.files.iter_mut().zip(old) {
            if f.sha256 != o.entry.sha256 {
                f.replaces = vec![Earlier {
                    sha256: o.entry.sha256,
                    version: Some(old_tag.into()),
                    versions: vec![],
                }];
            }
        }
        index
    }

    fn install(s: &Setup, items: &[Item]) {
        for i in items {
            let path = s.game().join(&i.entry.path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, &i.plain).unwrap();
        }
    }

    fn trainer(index: &ContentIndex, s: &Setup) -> crate::ut99::aimtrainer::Trainer {
        use crate::ut99::aimtrainer::{group_files, state, DigestCache};
        state(&group_files(index), &s.game(), &mut DigestCache::default()).unwrap()
    }

    #[test]
    fn pgs_earlier_release_is_replaced_and_the_new_one_is_ready() {
        use crate::ut99::aimtrainer::{version, Trainer};
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        check_rules(&index, &stock()).unwrap();
        let s = Setup::new();
        install(&s, &old);
        // The complete old release still starts until it is replaced.
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
        let refs: Vec<&Item> = new.iter().collect();
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert!(p.totals.other.is_empty(), "{:?}", p.totals.other);
        for i in &new {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        assert_eq!(trainer(&index, &s), Trainer::Ready);
        assert_eq!(version(&index).as_deref(), Some("v1.4.0"));
        assert!(none_of_ours(&s.game()));
    }

    #[test]
    fn one_customised_file_keeps_the_whole_old_release_and_it_still_starts_as_it_was() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        fs::write(s.game().join("System/AimTrainerMoves.ini"), b"my moves").unwrap();
        let refs: Vec<&Item> = new.iter().collect();
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.placed.is_empty(), "{:?}", p.placed);
        for i in old
            .iter()
            .filter(|i| i.entry.path != "System/AimTrainerMoves.ini")
        {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        assert_eq!(
            fs::read(s.game().join("System/AimTrainerMoves.ini")).unwrap(),
            b"my moves"
        );
        assert_eq!(p.totals.other, ["System/AimTrainerMoves.ini"]);
        assert_eq!(p.totals.held.len(), new.len() - 1, "{:?}", p.totals.held);
        assert_eq!(trainer(&index, &s), Trainer::Differs);
    }

    #[test]
    fn a_mix_of_two_releases_is_updating_not_ready() {
        use crate::ut99::aimtrainer::Trainer;
        let (v12, v13, v14) = (
            trainer_release("v1.2.0", 20),
            trainer_release("v1.3.0", 40),
            trainer_release("v1.4.0", 60),
        );
        let mut index = update_index(&v13, "v1.3.0", &v14, "v1.4.0");
        for (f, o) in index.files.iter_mut().zip(&v12) {
            f.replaces.push(Earlier {
                sha256: o.entry.sha256,
                version: Some("v1.2.0".into()),
                versions: vec![],
            });
        }
        check_rules(&index, &stock()).unwrap();
        let s = Setup::new();
        install(&s, &v13);
        install(&s, &v12[..1]);
        assert_eq!(trainer(&index, &s), Trainer::Updating);
        // Half of the new release in (a round that stopped): still updating.
        let s = Setup::new();
        install(&s, &v13);
        install(&s, &v14[..2]);
        assert_eq!(trainer(&index, &s), Trainer::Updating);
    }

    #[test]
    fn a_file_unchanged_since_the_old_release_counts_for_it() {
        use crate::ut99::aimtrainer::Trainer;
        let old = trainer_release("v1.3.0", 40);
        let mut new = trainer_release("v1.4.0", 60);
        // The licence did not change between the two releases.
        new[3] = text("Help/AimTrainer-LICENSE.txt", &old[3].plain);
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        assert!(index.files[3].replaces.is_empty());
        let s = Setup::new();
        install(&s, &old);
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
    }

    /// The index of the newest of `releases` (oldest first) with every
    /// earlier copy, as the publish side builds it: one entry per earlier
    /// digest, `version` its newest release and, `with_lists`, `versions`
    /// every release that had it, newest first.
    fn history_index(releases: &[(&str, &[Item])], with_lists: bool) -> ContentIndex {
        let (tag, newest) = releases.last().unwrap();
        let mut index = trainer_index(newest);
        index.groups.last_mut().unwrap().version = Some((*tag).into());
        for (k, f) in index.files.iter_mut().enumerate() {
            for (tag, items) in releases.iter().rev().skip(1) {
                let digest = items[k].entry.sha256;
                if digest == f.sha256 {
                    continue;
                }
                match f.replaces.iter_mut().find(|e| e.sha256 == digest) {
                    Some(e) if with_lists => e.versions.push((*tag).into()),
                    Some(_) => {}
                    None => f.replaces.push(Earlier {
                        sha256: digest,
                        version: Some((*tag).into()),
                        versions: if with_lists {
                            vec![(*tag).into()]
                        } else {
                            vec![]
                        },
                    }),
                }
            }
        }
        index
    }

    /// Three releases where the first two share the package and the map:
    /// v1 and v2 differ only in their text files, v3 changes everything.
    fn three_releases() -> [Vec<Item>; 3] {
        [
            trainer_release("v1", 40),
            trainer_release("v2", 40),
            trainer_release("v3", 60),
        ]
    }

    /// The game holding files `take` of each release, by position.
    fn mixed(s: &Setup, parts: &[(&[Item], &[usize])]) {
        for (items, take) in parts {
            for &k in *take {
                install(s, std::slice::from_ref(&items[k]));
            }
        }
    }

    #[test]
    fn a_release_is_matched_on_all_its_files_when_the_list_names_every_release() {
        use crate::ut99::aimtrainer::Trainer;
        let [v1, v2, v3] = three_releases();
        let index = history_index(&[("v1", &v1), ("v2", &v2), ("v3", &v3)], true);
        check_rules(&index, &stock()).unwrap();
        assert_eq!(
            index.files[0].replaces.len(),
            1,
            "one entry for the shared bytes"
        );
        assert_eq!(index.files[0].replaces[0].versions, ["v2", "v1"]);
        // Each old release, whole, is that release.
        for (items, tag) in [(&v1, "v1"), (&v2, "v2")] {
            let s = Setup::new();
            install(&s, items);
            assert_eq!(trainer(&index, &s), Trainer::Older(tag.into()), "{tag}");
        }
        let texts: &[usize] = &[1, 2, 3];
        let packages: &[usize] = &[0, 4];
        // v3's packages with v1's texts, and v1's (= v2's) packages with
        // v3's texts: mixes, never a release.
        for parts in [
            [(v3.as_slice(), packages), (v1.as_slice(), texts)],
            [(v1.as_slice(), packages), (v3.as_slice(), texts)],
        ] {
            let s = Setup::new();
            mixed(&s, &parts);
            assert_eq!(trainer(&index, &s), Trainer::Updating);
        }
    }

    #[test]
    fn an_index_without_release_lists_reads_as_before() {
        use crate::ut99::aimtrainer::Trainer;
        let [v1, v2, v3] = three_releases();
        let index = history_index(&[("v1", &v1), ("v2", &v2), ("v3", &v3)], false);
        check_rules(&index, &stock()).unwrap();
        let json = serde_json::to_value(&index).unwrap();
        assert!(json["files"][0]["replaces"][0].get("versions").is_none());
        // Each earlier copy names only its newest release, so the shared
        // package says v2: a whole v1 is not told from a mix, and v3's
        // packages with v1's texts pass for v1.
        let s = Setup::new();
        install(&s, &v1);
        assert_eq!(trainer(&index, &s), Trainer::Updating);
        let s = Setup::new();
        install(&s, &v2);
        assert_eq!(trainer(&index, &s), Trainer::Older("v2".into()));
        let s = Setup::new();
        mixed(
            &s,
            &[
                (v3.as_slice(), &[0, 4][..]),
                (v1.as_slice(), &[1, 2, 3][..]),
            ],
        );
        assert_eq!(trainer(&index, &s), Trainer::Older("v1".into()));
    }

    #[test]
    fn release_lists_are_checked_and_round_trip() {
        let [v1, v2, v3] = three_releases();
        let good = history_index(&[("v1", &v1), ("v2", &v2), ("v3", &v3)], true);
        let bytes = serde_json::to_vec(&good).unwrap();
        assert_eq!(
            verify_index(&descriptor(&bytes), &bytes, &stock()).unwrap(),
            good
        );
        let json = serde_json::to_value(&good).unwrap();
        assert_eq!(
            json["files"][0]["replaces"][0],
            serde_json::json!({
                "sha256": good.files[0].replaces[0].sha256.to_string(),
                "version": "v2",
                "versions": ["v2", "v1"],
            })
        );
        let invalid = "the earlier copies are not a valid list";
        let with = |what: &str, change: &dyn Fn(&mut Vec<Earlier>)| {
            let mut index = good.clone();
            change(&mut index.files[1].replaces);
            match check_rules(&index, &stock()) {
                Err(ContentError::Refused { rule, .. }) => assert_eq!(rule, invalid, "{what}"),
                other => panic!("{what}: {other:?}"),
            }
        };
        with("not the version first", &|r| {
            r[0].version = Some("v1".into())
        });
        with("no version", &|r| r[0].version = None);
        with("one entry without", &|r| r[1].versions.clear());
        with("a release twice", &|r| r[1].versions.push("v2".into()));
        with("the current release", &|r| r[1].versions.push("v3".into()));
        with("a bad name", &|r| r[1].versions.push("v 0".into()));
        with("too many", &|r| {
            r[1].versions = (0..=MAX_RELEASES).map(|n| format!("v0.{n}")).collect();
            r[1].version = Some("v0.0".into());
        });
        // On every entry or on none: none is the old form.
        let mut index = good.clone();
        for e in &mut index.files[1].replaces {
            e.versions.clear();
        }
        check_rules(&index, &stock()).unwrap();
    }

    #[test]
    fn a_shared_file_with_other_bytes_is_never_touched() {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let mut atropos = item("Textures/Atropos.utx", 80);
        atropos.entry.groups = vec!["aimtrainer".into(), "ictf".into()];
        let mut index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        index.files.push(atropos.entry.clone());
        check_rules(&index, &stock()).unwrap();
        let s = Setup::new();
        install(&s, &old);
        fs::create_dir_all(s.game().join("Textures")).unwrap();
        fs::write(s.game().join("Textures/Atropos.utx"), b"their atropos").unwrap();
        let mut refs: Vec<&Item> = new.iter().collect();
        refs.push(&atropos);
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert_eq!(p.totals.other, vec!["Textures/Atropos.utx".to_string()]);
        assert_eq!(
            fs::read(s.game().join("Textures/Atropos.utx")).unwrap(),
            b"their atropos"
        );
        // Even naming its bytes as an earlier copy refuses the whole list.
        index.files.last_mut().unwrap().replaces = vec![Earlier {
            sha256: sha(b"their atropos"),
            version: None,
            versions: vec![],
        }];
        assert_eq!(
            rule_of(&index),
            "only a mod's own files (one group, a mod's) replace earlier copies"
        );
    }

    #[test]
    fn replaces_only_on_a_mods_own_file_and_versions_are_plain() {
        let earlier = |b: &[u8], v: Option<&str>| Earlier {
            sha256: sha(b),
            version: v.map(str::to_string),
            versions: vec![],
        };
        // A map of a map group.
        let mut index = good_index();
        index.files[0].replaces = vec![earlier(b"old", None)];
        assert_eq!(
            rule_of(&index),
            "only a mod's own files (one group, a mod's) replace earlier copies"
        );
        let base = trainer_index(&trainer_items());
        let with = |change: &dyn Fn(&mut ContentIndex)| {
            let mut index = base.clone();
            change(&mut index);
            check_rules(&index, &stock())
        };
        assert!(with(&|i| i.files[0].replaces = vec![earlier(b"old", Some("v1.2.0"))]).is_ok());
        let invalid = "the earlier copies are not a valid list";
        let own_sha = base.files[0].sha256;
        let lists = [
            (
                "own digest",
                vec![Earlier {
                    sha256: own_sha,
                    version: None,
                    versions: vec![],
                }],
            ),
            (
                "twice",
                vec![earlier(b"a", None), earlier(b"a", Some("v1"))],
            ),
            (
                "too many",
                (0..=MAX_REPLACES)
                    .map(|n| earlier(n.to_string().as_bytes(), None))
                    .collect(),
            ),
            ("bad version", vec![earlier(b"a", Some("v1 beta"))]),
        ];
        for (what, list) in lists {
            match with(&|i| i.files[0].replaces = list.clone()) {
                Err(ContentError::Refused { rule, .. }) => assert_eq!(rule, invalid, "{what}"),
                other => panic!("{what}: {other:?}"),
            }
        }
        // A mod group's file that is also in a map group.
        let two = with(&|i| {
            i.files[0].groups.push("ictf".into());
            i.files[0].replaces = vec![earlier(b"old", None)];
        });
        assert!(matches!(
            two,
            Err(ContentError::Refused {
                rule: "only a mod's own files (one group, a mod's) replace earlier copies",
                ..
            })
        ));
        // The group's version.
        let long = "x".repeat(MAX_VERSION_LEN + 1);
        for bad in ["", "v1.3.0 beta", "v1_3", "ü1", long.as_str()] {
            let r = with(&|i| i.groups.last_mut().unwrap().version = Some(bad.into()));
            assert!(
                matches!(
                    r,
                    Err(ContentError::Refused {
                        rule: "the version must be letters, digits, dots and dashes",
                        ..
                    })
                ),
                "{bad}"
            );
        }
        let longest = "x".repeat(MAX_VERSION_LEN);
        for ok in ["v1.3.0", "1.0-rc2", longest.as_str()] {
            assert!(
                with(&|i| i.groups.last_mut().unwrap().version = Some(ok.into())).is_ok(),
                "{ok}"
            );
        }
        assert!(with(&|i| i.groups.last_mut().unwrap().version = None).is_ok());
    }

    #[test]
    fn an_index_with_version_and_earlier_copies_reads_and_round_trips() {
        let old = trainer_release("v1.3.0", 40);
        let index = update_index(&old, "v1.3.0", &trainer_release("v1.4.0", 60), "v1.4.0");
        let json = serde_json::to_value(&index).unwrap();
        let group = json["groups"].as_array().unwrap().last().unwrap();
        assert_eq!(group["mod"], true);
        assert_eq!(group["version"], "v1.4.0");
        assert_eq!(json["files"][0]["replaces"][0]["version"], "v1.3.0");
        // Map groups carry neither field.
        assert!(
            json["groups"][0].get("mod").is_none() && json["groups"][0].get("version").is_none()
        );
        let bytes = serde_json::to_vec(&index).unwrap();
        assert_eq!(
            verify_index(&descriptor(&bytes), &bytes, &stock()).unwrap(),
            index
        );
    }

    #[test]
    fn a_crash_mid_replace_leaves_the_old_or_the_new_file_never_a_half_one() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        // A crash after the temporary file was written, before the rename:
        // the real name still holds the old copy.
        let half = s
            .game()
            .join(format!("System/{}", own_name("AimTrainer.u", TEMP_MARK)));
        fs::write(&half, &new[0].plain[..10]).unwrap();
        assert_eq!(
            fs::read(s.game().join("System/AimTrainer.u")).unwrap(),
            old[0].plain
        );
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
        // A copy that fails its check is never renamed over the old one.
        let mut bad = index.clone();
        bad.files[0].sha256 = sha(b"not what the zip holds");
        let refs: Vec<&Item> = new.iter().collect();
        let (_, p) = sync(&s, &bad, &mut FakeHost::serving(&refs));
        assert_eq!(p.failed.len(), 1, "{:?}", p.failed);
        assert_eq!(
            fs::read(s.game().join("System/AimTrainer.u")).unwrap(),
            old[0].plain
        );
        assert!(!half.exists());
        // The next round finishes it.
        let (_, p) = sync(&s, &index, &mut FakeHost::serving(&refs));
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert_eq!(
            fs::read(s.game().join("System/AimTrainer.u")).unwrap(),
            new[0].plain
        );
        assert!(none_of_ours(&s.game()));
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    /// One download round with the game closed, with `cancel` and `fetch`.
    fn round(
        s: &Setup,
        index: &ContentIndex,
        fetch: &mut dyn Fetch,
        cancel: &AtomicBool,
    ) -> Result<Downloaded, ContentError> {
        round_while(s, index, fetch, cancel, &not_running)
    }

    /// One download round whose gate opens, with `running` saying whether
    /// the game runs at each commit.
    fn round_while(
        s: &Setup,
        index: &ContentIndex,
        fetch: &mut dyn Fetch,
        cancel: &AtomicBool,
        running: &dyn Fn() -> bool,
    ) -> Result<Downloaded, ContentError> {
        round_with(s, index, fetch, cancel, running, &listed)
    }

    /// One download round whose gate opens, with `running` and `current`
    /// asked at each commit.
    fn round_with(
        s: &Setup,
        index: &ContentIndex,
        fetch: &mut dyn Fetch,
        cancel: &AtomicBool,
        running: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
    ) -> Result<Downloaded, ContentError> {
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: current,
        };
        download(
            index,
            layout,
            fetch,
            cancel,
            &mut |_| {},
            &|work: &mut Work<'_>| open_unless(&game, running, work),
        )
    }

    /// Zips in the cache.
    fn zips_in(s: &Setup) -> usize {
        fs::read_dir(s.cache())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".zip")
            })
            .count()
    }

    /// Place what is here with the game closed.
    fn place_closed(s: &Setup, index: &ContentIndex) -> Placed {
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        place(
            index,
            layout,
            &|w: &mut Work<'_>| open(&game, w),
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    #[test]
    fn a_game_started_while_files_go_in_stops_before_the_next_one_and_keeps_its_zip() {
        let (a, b, c) = (
            item("Maps/CTF-A.unr", 1),
            item("Maps/CTF-B.unr", 2),
            item("Maps/CTF-C.unr", 3),
        );
        let refs = [&a, &b, &c];
        let index = index_of(&refs);
        let s = Setup::new();
        // Closed for the first file (the boundary is entered to settle
        // leftovers, to make `Maps`, and to move it in), running from the
        // second on.
        let asked = std::cell::Cell::new(0);
        let running = || {
            asked.set(asked.get() + 1);
            asked.get() > 3
        };
        let never = AtomicBool::new(false);
        let d = round_while(&s, &index, &mut FakeHost::serving(&refs), &never, &running).unwrap();
        assert_eq!(d.fetched.len(), 3);
        assert_eq!(d.placed, vec!["Maps/CTF-A.unr".to_string()]);
        // Looked at once more, then the rest piled up without asking again;
        // the end of the round asks once more to write the note of CTF-A,
        // which is not written while the game runs.
        assert_eq!(asked.get(), 5);
        assert!(s.game().join("Maps/CTF-A.unr").is_file());
        assert!(!s.game().join("Maps/CTF-B.unr").exists());
        assert!(!s.game().join("Maps/CTF-C.unr").exists());
        assert!(none_of_ours(&s.game()));
        assert_eq!(zips_in(&s), 2);
        // Once the game is closed, they go in without a download.
        let p = place_closed(&s, &index);
        assert_eq!(p.placed.len(), 2, "{:?}", p.placed);
        assert_eq!(p.totals.files_in_game, 3);
        assert_eq!(zips_in(&s), 0);
    }

    #[test]
    fn files_already_here_are_checked_against_a_running_game_one_by_one() {
        let (a, b) = (item("Maps/CTF-A.unr", 1), item("Maps/CTF-B.unr", 2));
        let refs = [&a, &b];
        let index = index_of(&refs);
        let s = Setup::new();
        fs::create_dir_all(s.cache()).unwrap();
        for i in refs {
            fs::write(s.cache().join(i.entry.zip_name()), &i.zip).unwrap();
        }
        let running = || true;
        let host = &mut FakeHost::default();
        let d = round_while(&s, &index, host, &AtomicBool::new(false), &running).unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert!(host.requests.borrow().is_empty());
        assert!(none_of_ours(&s.game()));
        assert!(!s.game().join("Maps").join("CTF-A.unr").exists());
        assert_eq!(zips_in(&s), 2);
    }

    #[test]
    fn a_game_started_before_a_mods_moves_leaves_the_old_release_and_the_zips() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        let running = || true;
        let d = round_while(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
            &running,
        )
        .unwrap();
        assert_eq!(d.fetched.len(), new.len());
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert_release(&s, &old);
        assert_eq!(zips_in(&s), new.len());
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
        // Placed whole once the game is closed.
        let p = place_closed(&s, &index);
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert_release(&s, &new);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    fn assert_release(s: &Setup, items: &[Item]) {
        for i in items {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        assert!(none_of_ours(&s.game()));
    }

    #[test]
    fn a_bad_zip_after_the_first_file_leaves_the_old_release_whole_and_startable() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        let mut host = FakeHost::serving(&refs);
        host.files
            .insert(new[1].entry.download.url.clone(), b"not the zip".to_vec());
        let d = round(&s, &index, &mut host, &AtomicBool::new(false)).unwrap();
        assert_eq!(d.failed.len(), 1, "{:?}", d.failed);
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert_release(&s, &old);
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
        // The next round fetches only the bad one and puts the whole set in.
        let mut host = FakeHost::serving(&refs);
        let d = round(&s, &index, &mut host, &AtomicBool::new(false)).unwrap();
        // (Only the bad file: the partial a bad zip left may take a retry.)
        assert!(host
            .requests
            .borrow()
            .iter()
            .all(|u| *u == new[1].entry.download.url));
        assert_eq!((d.placed.len(), d.updated.len()), (0, new.len()));
        assert_release(&s, &new);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    #[test]
    fn a_cancel_mid_download_leaves_the_old_release_whole_and_startable() {
        use crate::ut99::aimtrainer::Trainer;
        struct CancelAfterOne<'a> {
            host: FakeHost,
            cancel: &'a AtomicBool,
        }
        impl Fetch for CancelAfterOne<'_> {
            fn fetch(
                &mut self,
                url: &str,
                size: u64,
                part: &Path,
                on_bytes: &mut dyn FnMut(u64),
            ) -> Result<(), FetchError> {
                let r = self.host.fetch(url, size, part, on_bytes);
                self.cancel.store(true, Ordering::Relaxed);
                r
            }
        }
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        let cancel = AtomicBool::new(false);
        let mut fetch = CancelAfterOne {
            host: FakeHost::serving(&refs),
            cancel: &cancel,
        };
        assert!(matches!(
            round(&s, &index, &mut fetch, &cancel),
            Err(ContentError::Cancelled)
        ));
        assert_eq!(fetch.host.requests.borrow().len(), 1);
        assert_release(&s, &old);
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
    }

    #[test]
    fn a_crash_between_the_moves_is_a_mix_the_next_round_finishes_first() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        CRASH_AFTER_RENAMES.with(|c| c.set(Some(1)));
        let crashed = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        );
        CRASH_AFTER_RENAMES.with(|c| c.set(None));
        assert!(matches!(crashed, Err(ContentError::Cancelled)));
        assert_eq!(
            fs::read(s.game().join(&new[0].entry.path)).unwrap(),
            new[0].plain
        );
        assert_eq!(
            fs::read(s.game().join(&old[1].entry.path)).unwrap(),
            old[1].plain
        );
        assert_eq!(trainer(&index, &s), Trainer::Updating);
        // The zips stayed: the next round needs no download and finishes it
        // before anything else.
        let mut host = FakeHost::serving(&refs);
        let d = round(&s, &index, &mut host, &AtomicBool::new(false)).unwrap();
        assert!(host.requests.borrow().is_empty());
        assert_eq!((d.placed.len(), d.updated.len()), (0, new.len() - 1));
        assert_release(&s, &new);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    /// `run` with `hook` called right before each move of a set
    /// ([`BEFORE_MOVE`]).
    fn with_move_hook<T>(
        hook: impl FnMut(usize, &Path) -> io::Result<()> + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        BEFORE_MOVE.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        let out = run();
        BEFORE_MOVE.with(|h| *h.borrow_mut() = None);
        out
    }

    #[test]
    fn a_locked_file_mid_update_puts_back_the_files_already_replaced() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        // The second file can't be moved: the first is already replaced.
        let locked = with_move_hook(
            |k, _| {
                if k == 1 {
                    Err(io::Error::from(io::ErrorKind::PermissionDenied))
                } else {
                    Ok(())
                }
            },
            || {
                round(
                    &s,
                    &index,
                    &mut FakeHost::serving(&refs),
                    &AtomicBool::new(false),
                )
            },
        );
        assert!(
            matches!(
                locked,
                Err(ContentError::Io {
                    action: "move aside",
                    ..
                })
            ),
            "{locked:?}"
        );
        // The first file is the old one again; no file of ours is left.
        assert_release(&s, &old);
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
        assert_eq!(tree(&s.cache()).len(), new.len(), "every zip is kept");
        // Once the file can be moved, the next round needs no download and
        // puts the whole set in.
        let mut host = FakeHost::serving(&refs);
        let d = round(&s, &index, &mut host, &AtomicBool::new(false)).unwrap();
        assert!(host.requests.borrow().is_empty());
        assert_eq!((d.placed.len(), d.updated.len()), (0, new.len()));
        assert_release(&s, &new);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
        assert!(tree(&s.cache()).is_empty());
    }

    #[test]
    fn a_file_saved_after_it_was_hashed_is_never_replaced_and_the_old_release_stays() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        // The moves file was PG's earlier copy when it was looked at; the
        // player saves into it right before it would be replaced.
        let d = with_move_hook(
            |k, path| {
                if k == 2 {
                    assert!(path.ends_with("AimTrainerMoves.ini"), "{}", path.display());
                    fs::write(path, b"my moves")?;
                }
                Ok(())
            },
            || {
                round(
                    &s,
                    &index,
                    &mut FakeHost::serving(&refs),
                    &AtomicBool::new(false),
                )
            },
        )
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert_eq!(
            fs::read(s.game().join("System/AimTrainerMoves.ini")).unwrap(),
            b"my moves"
        );
        let rest: Vec<&Item> = old
            .iter()
            .filter(|i| i.entry.path != "System/AimTrainerMoves.ini")
            .collect();
        let check_rest = || {
            for i in &rest {
                assert_eq!(
                    fs::read(s.game().join(&i.entry.path)).unwrap(),
                    i.plain,
                    "{}",
                    i.entry.path
                );
            }
            assert!(none_of_ours(&s.game()));
        };
        check_rest();
        assert_eq!(trainer(&index, &s), Trainer::Differs);
        // The next round sees the player's file and leaves the old release.
        let d = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        check_rest();
        assert_eq!(
            fs::read(s.game().join("System/AimTrainerMoves.ini")).unwrap(),
            b"my moves"
        );
    }

    #[test]
    fn a_destination_that_appears_meanwhile_is_kept_and_the_update_undone() {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        // The old release had no licence: the update puts it at a free name.
        let licence = s.game().join("Help/AimTrainer-LICENSE.txt");
        fs::remove_file(&licence).unwrap();
        let refs: Vec<&Item> = new.iter().collect();
        let d = with_move_hook(
            |k, path| {
                if k == 3 {
                    assert!(
                        path.ends_with("AimTrainer-LICENSE.txt"),
                        "{}",
                        path.display()
                    );
                    fs::write(path, b"my notes")?;
                }
                Ok(())
            },
            || {
                round(
                    &s,
                    &index,
                    &mut FakeHost::serving(&refs),
                    &AtomicBool::new(false),
                )
            },
        )
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert_eq!(fs::read(&licence).unwrap(), b"my notes");
        let without_licence = || {
            for i in old.iter().filter(|i| !i.entry.path.starts_with("Help/")) {
                assert_eq!(
                    fs::read(s.game().join(&i.entry.path)).unwrap(),
                    i.plain,
                    "{}",
                    i.entry.path
                );
            }
            assert!(none_of_ours(&s.game()));
        };
        without_licence();
        // The next round leaves the old release and the player's file.
        let d = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        without_licence();
        assert_eq!(fs::read(&licence).unwrap(), b"my notes");
    }

    #[test]
    fn an_earlier_copy_left_aside_by_a_stopped_update_is_put_back_by_the_next_round() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        // The second earlier copy ends up aside under a name of ours and the
        // round stops before the new file takes its name, as after a crash
        // at that point.
        let stopped = with_move_hook(
            |k, path| {
                if k == 1 {
                    let aside = path.with_file_name(own_name("AimTrainer.int", ASIDE_MARK));
                    fs::rename(path, aside)?;
                    return Err(io::Error::other("stopped"));
                }
                Ok(())
            },
            || {
                round(
                    &s,
                    &index,
                    &mut FakeHost::serving(&refs),
                    &AtomicBool::new(false),
                )
            },
        );
        assert!(stopped.is_err());
        // The first file is the old one again; the second waits aside.
        assert_eq!(
            fs::read(s.game().join("System/AimTrainer.u")).unwrap(),
            old[0].plain
        );
        assert!(!s.game().join("System/AimTrainer.int").exists());
        assert!(!none_of_ours(&s.game()));
        let mut host = FakeHost::serving(&refs);
        let d = round(&s, &index, &mut host, &AtomicBool::new(false)).unwrap();
        assert!(host.requests.borrow().is_empty());
        assert_eq!((d.placed.len(), d.updated.len()), (0, new.len()));
        assert_release(&s, &new);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    /// `run` with `hook` called right before each move that can't replace
    /// ([`BEFORE_NO_REPLACE`]).
    fn with_no_replace_hook<T>(
        hook: impl FnMut(&Path, &Path) -> io::Result<()> + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        BEFORE_NO_REPLACE.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        let out = run();
        BEFORE_NO_REPLACE.with(|h| *h.borrow_mut() = None);
        out
    }

    /// A drive where a move that can't replace is not possible.
    fn no_such_move(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    #[test]
    fn a_move_to_a_free_name_never_replaces_a_file_that_appears_meanwhile() {
        let dir = TempDir::new().unwrap();
        let from = dir.path().join(own_name("AimTrainerMoves.ini", ASIDE_MARK));
        let to = dir.path().join("AimTrainerMoves.ini");
        fs::write(&from, b"set aside").unwrap();
        // The name is free when it is looked at; a file appears right
        // before the move.
        let moved = with_no_replace_hook(
            |_, to| fs::write(to, b"the player's"),
            || move_to_free_name(&from, &to),
        );
        assert!(!moved.unwrap());
        assert_eq!(fs::read(&to).unwrap(), b"the player's");
        assert_eq!(fs::read(&from).unwrap(), b"set aside");
        // Where a move that can't replace is not possible: an error, and
        // both files stay where they are.
        let refused = with_no_replace_hook(no_such_move, || move_to_free_name(&from, &to));
        assert!(refused.is_err());
        assert_eq!(fs::read(&to).unwrap(), b"the player's");
        assert_eq!(fs::read(&from).unwrap(), b"set aside");
        // A free name takes the file.
        fs::remove_file(&to).unwrap();
        assert!(move_to_free_name(&from, &to).unwrap());
        assert!(!from.exists());
        assert_eq!(fs::read(&to).unwrap(), b"set aside");
    }

    #[test]
    fn without_a_move_that_cant_replace_a_changed_file_stays_aside_and_is_never_overwritten() {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        let system = s.game().join("System");
        let moves = system.join("AimTrainerMoves.ini");
        // The player saves into the moves file right before it is replaced,
        // on a drive where it can't be moved back without the risk of
        // replacing something.
        let d = with_no_replace_hook(no_such_move, || {
            with_move_hook(
                |k, path| {
                    if k == 2 {
                        fs::write(path, b"my moves")?;
                    }
                    Ok(())
                },
                || {
                    round(
                        &s,
                        &index,
                        &mut FakeHost::serving(&refs),
                        &AtomicBool::new(false),
                    )
                },
            )
        })
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        // The update was undone as far as a move that can't replace allows:
        // the player's bytes wait under a name of ours, and so do the
        // earlier copies of the files already replaced (putting them back
        // needs that move; nothing is moved over a name meanwhile).
        let aside = || asides(&system, "AimTrainerMoves.ini");
        let kept = aside();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fs::read(&kept[0]).unwrap(), b"my moves");
        assert!(!moves.exists());
        for i in &old[..2] {
            let name = i.entry.folder_and_name().1;
            assert!(!system.join(name).exists(), "{name}");
            let waiting = asides(&system, name);
            assert_eq!(waiting.len(), 1, "{waiting:?}");
            assert_eq!(fs::read(&waiting[0]).unwrap(), i.plain, "{name}");
        }
        for i in &old[3..] {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        // Still on such a drive, the next round can't put it back: the
        // update goes in and the player's bytes stay aside, untouched.
        let d = with_no_replace_hook(no_such_move, || {
            round(
                &s,
                &index,
                &mut FakeHost::serving(&refs),
                &AtomicBool::new(false),
            )
        })
        .unwrap();
        // The three names whose earlier copies wait aside are free: placed
        // there; the two others replace their earlier copies.
        assert_eq!((d.placed.len(), d.updated.len()), (3, 2));
        for i in &new {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        assert_eq!(aside(), kept);
        assert_eq!(fs::read(&kept[0]).unwrap(), b"my moves");
    }

    #[test]
    fn where_the_move_back_works_the_changed_file_returns_to_its_name() {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let refs: Vec<&Item> = new.iter().collect();
        let moves = s.game().join("System/AimTrainerMoves.ini");
        with_no_replace_hook(no_such_move, || {
            with_move_hook(
                |k, path| {
                    if k == 2 {
                        fs::write(path, b"my moves")?;
                    }
                    Ok(())
                },
                || {
                    round(
                        &s,
                        &index,
                        &mut FakeHost::serving(&refs),
                        &AtomicBool::new(false),
                    )
                },
            )
        })
        .unwrap();
        assert!(!moves.exists());
        // The next round, where the move works, puts it back first and then
        // leaves the old release: the player changed a file of it.
        let d = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert_eq!(fs::read(&moves).unwrap(), b"my moves");
        assert!(none_of_ours(&s.game()));
    }

    /// Place what is here with the game closed, `current` asked at each
    /// commit.
    fn place_listed(
        s: &Setup,
        index: &ContentIndex,
        current: &dyn Fn() -> bool,
    ) -> Result<Placed, ContentError> {
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: current,
        };
        place(
            index,
            layout,
            &|w: &mut Work<'_>| open(&game, w),
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn a_list_withdrawn_after_the_first_cached_file_places_no_second_one() {
        let (a, b) = (item("Maps/CTF-A.unr", 1), item("Maps/CTF-B.unr", 2));
        let refs = [&a, &b];
        let index = index_of(&refs);
        let s = Setup::new();
        fs::create_dir_all(s.cache()).unwrap();
        for i in refs {
            fs::write(s.cache().join(i.entry.zip_name()), &i.zip).unwrap();
        }
        // Play holds its own copy of the list. It is approved for the first
        // file's move; a newer manifest withdraws it before the second.
        let asked = std::cell::Cell::new(0);
        let current = || {
            asked.set(asked.get() + 1);
            asked.get() == 1
        };
        let stopped = place_listed(&s, &index, &current);
        assert!(
            matches!(stopped, Err(ContentError::ListChanged)),
            "{stopped:?}"
        );
        assert_eq!(asked.get(), 2);
        assert_eq!(fs::read(s.game().join("Maps/CTF-A.unr")).unwrap(), a.plain);
        assert!(!s.game().join("Maps/CTF-B.unr").exists());
        assert!(none_of_ours(&s.game()));
        // The second zip stays for a list that names it again.
        assert!(!s.cache().join(a.entry.zip_name()).exists());
        assert!(s.cache().join(b.entry.zip_name()).is_file());
        // Withdrawn from the start: nothing goes in.
        let never = || false;
        let stopped = place_listed(&s, &index, &never);
        assert!(
            matches!(stopped, Err(ContentError::ListChanged)),
            "{stopped:?}"
        );
        assert!(!s.game().join("Maps/CTF-B.unr").exists());
        assert!(none_of_ours(&s.game()));
    }

    #[test]
    fn a_list_that_expires_while_a_mods_files_are_staged_moves_none_of_them() {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let mut index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        // One file outside the mod, placed on its own as it arrives (last),
        // before the mod's set goes in at the end of the round.
        let map = item("Maps/CTF-A.unr", 1);
        index.files.push(map.entry.clone());
        let s = Setup::new();
        install(&s, &old);
        let mut refs: Vec<&Item> = new.iter().collect();
        refs.push(&map);
        // The gate opens each time while the list is approved. It is still
        // approved at the map's move and expires while the set's files are
        // written under temporary names, before the set's first move.
        let asked = std::cell::Cell::new(0);
        let current = || {
            asked.set(asked.get() + 1);
            asked.get() == 1
        };
        let stopped = round_with(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
            &not_running,
            &current,
        );
        assert!(
            matches!(stopped, Err(ContentError::ListChanged)),
            "{stopped:?}"
        );
        assert_eq!(asked.get(), 2);
        assert_eq!(
            fs::read(s.game().join("Maps/CTF-A.unr")).unwrap(),
            map.plain
        );
        assert_release(&s, &old);
        assert_eq!(trainer(&index, &s), Trainer::Older("v1.3.0".into()));
        assert_eq!(zips_in(&s), new.len());
        // Approved again, the set goes in whole without a download.
        let mut host = FakeHost::serving(&refs);
        let d = round(&s, &index, &mut host, &AtomicBool::new(false)).unwrap();
        assert!(host.requests.borrow().is_empty());
        assert!(d.place_failed.is_empty(), "{:?}", d.place_failed);
        assert_release(&s, &new);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    /// `run` with `hook` called right before an undo reads the file it took
    /// out of its name ([`BEFORE_UNDO_CHECK`]).
    fn with_undo_hook<T>(
        hook: impl FnMut(&Path) -> io::Result<()> + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        BEFORE_UNDO_CHECK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        let out = run();
        BEFORE_UNDO_CHECK.with(|h| *h.borrow_mut() = None);
        out
    }

    /// The trainer's update with its second file locked, so the first,
    /// already replaced, is undone; `before_second` runs right before the
    /// second file's move fails.
    fn update_with_second_locked(
        s: &Setup,
        index: &ContentIndex,
        new: &[Item],
        mut before_second: impl FnMut() -> io::Result<()> + 'static,
    ) -> Result<Downloaded, ContentError> {
        let refs: Vec<&Item> = new.iter().collect();
        with_move_hook(
            move |k, _| {
                if k == 1 {
                    before_second()?;
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
                Ok(())
            },
            || {
                round(
                    s,
                    index,
                    &mut FakeHost::serving(&refs),
                    &AtomicBool::new(false),
                )
            },
        )
    }

    fn assert_locked(stopped: &Result<Downloaded, ContentError>) {
        assert!(
            matches!(
                stopped,
                Err(ContentError::Io {
                    action: "move aside",
                    ..
                })
            ),
            "{stopped:?}"
        );
    }

    #[test]
    fn a_save_while_an_update_is_undone_is_kept_and_so_is_the_earlier_copy() {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let system = s.game().join("System");
        let package = system.join("AimTrainer.u");
        // The player saves a file under the first file's name right after
        // the undo took the new one out.
        let at = package.clone();
        let stopped = with_undo_hook(
            move |_| fs::write(&at, b"my build"),
            || update_with_second_locked(&s, &index, &new, || Ok(())),
        );
        assert_locked(&stopped);
        assert_eq!(fs::read(&package).unwrap(), b"my build");
        let kept = asides(&system, "AimTrainer.u");
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fs::read(&kept[0]).unwrap(), old[0].plain);
        for i in &old[1..] {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        // The next round deletes PG's earlier copy once it has read it while
        // the name is taken, and keeps the old release: the player changed a
        // file of it.
        let refs: Vec<&Item> = new.iter().collect();
        let d = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert_eq!(fs::read(&package).unwrap(), b"my build");
        assert!(none_of_ours(&s.game()));
    }

    /// The undo can't read the file it took out.
    fn busy(_: &Path) -> io::Result<()> {
        Err(io::Error::other("the file is busy"))
    }

    #[test]
    fn a_players_file_that_cant_be_read_while_an_update_is_undone_goes_back_and_the_earlier_copy_stays(
    ) {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let refs: Vec<&Item> = new.iter().collect();
        // The player saved over the new file before the undo, and the undo
        // can't read it: it goes back under its name and PG's earlier copy
        // stays aside.
        let s = Setup::new();
        install(&s, &old);
        let system = s.game().join("System");
        let package = system.join("AimTrainer.u");
        let at = package.clone();
        let stopped = with_undo_hook(busy, || {
            update_with_second_locked(&s, &index, &new, move || fs::write(&at, b"my build"))
        });
        assert_locked(&stopped);
        assert_eq!(fs::read(&package).unwrap(), b"my build");
        let kept = asides(&system, "AimTrainer.u");
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fs::read(&kept[0]).unwrap(), old[0].plain);
        let d = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(d.placed.is_empty(), "{:?}", d.placed);
        assert_eq!(fs::read(&package).unwrap(), b"my build");
        assert!(none_of_ours(&s.game()));
    }

    #[test]
    fn our_file_that_cant_be_read_while_an_update_is_undone_goes_back_and_the_next_round_finishes()
    {
        use crate::ut99::aimtrainer::Trainer;
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let refs: Vec<&Item> = new.iter().collect();
        // Our own new bytes are under the name, but the undo can't read
        // them: they go back, and PG's earlier copy stays aside.
        let s = Setup::new();
        install(&s, &old);
        let system = s.game().join("System");
        let stopped = with_undo_hook(busy, || {
            update_with_second_locked(&s, &index, &new, || Ok(()))
        });
        assert_locked(&stopped);
        assert_eq!(fs::read(system.join("AimTrainer.u")).unwrap(), new[0].plain);
        let kept = asides(&system, "AimTrainer.u");
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fs::read(&kept[0]).unwrap(), old[0].plain);
        let d = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(d.place_failed.is_empty(), "{:?}", d.place_failed);
        assert_release(&s, &new);
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    // ---- repair ----

    /// Runs [`replace_differing`] for `paths` with `host`, the game closed
    /// unless `running`; `keep` moves a file of the player's into
    /// `<root>/kept/<path>`. Returns what it did and how often `keep` ran.
    fn repair(
        s: &Setup,
        index: &ContentIndex,
        host: &mut FakeHost,
        paths: &[&str],
        running: bool,
    ) -> (Result<Replaced, ContentError>, usize) {
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let probe = move || running;
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let kept = s.root.join("kept");
        let mut moves = 0;
        let mut keep = |_: &Closed<'_>, relative: &str| -> Result<PathBuf, String> {
            moves += 1;
            let to = kept.join(relative);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(game.join(relative), &to).map_err(|e| e.to_string())?;
            Ok(to)
        };
        let paths: Vec<String> = paths.iter().map(|p| (*p).to_string()).collect();
        let never = AtomicBool::new(false);
        let enter = |work: &mut Work<'_>| open_unless(&game, &probe, work);
        let out = replace_differing(
            index,
            layout,
            &enter,
            &paths,
            host,
            &never,
            &mut |_| {},
            &mut keep,
        );
        (out.1.map(|()| out.0), moves)
    }

    /// A map of PG's, and the player's own bytes under its name in the game.
    fn players_copy(s: &Setup) -> (Item, ContentIndex, PathBuf) {
        let map = item("Maps/CTF-Repair.unr", 40);
        let index = index_of(&[&map]);
        let file = s.game().join("Maps/CTF-Repair.unr");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"the player's own map").unwrap();
        (map, index, file)
    }

    #[test]
    fn a_repair_whose_download_fails_leaves_the_players_file_where_it_was() {
        let s = Setup::new();
        let (_, index, file) = players_copy(&s);
        let mut offline = FakeHost::default();
        let (out, moves) = repair(&s, &index, &mut offline, &["Maps/CTF-Repair.unr"], false);
        let out = out.unwrap();
        assert_eq!(out.failed.len(), 1, "{out:?}");
        assert!(out.replaced.is_empty() && out.stranded.is_empty());
        assert_eq!(moves, 0, "nothing of the player's moved");
        assert_eq!(fs::read(&file).unwrap(), b"the player's own map");
        assert!(!s.root.join("kept").exists());
        assert!(none_of_ours(&s.game()));
    }

    #[test]
    fn a_repair_whose_placing_fails_puts_the_players_file_back() {
        let s = Setup::new();
        let (map, index, file) = players_copy(&s);
        let mut host = FakeHost::serving(&[&map]);
        BEFORE_REPAIR_PLACE.with(|h| {
            *h.borrow_mut() = Some(Box::new(|_, _| Err(io::Error::other("the drive refused"))));
        });
        let (out, moves) = repair(&s, &index, &mut host, &["Maps/CTF-Repair.unr"], false);
        BEFORE_REPAIR_PLACE.with(|h| *h.borrow_mut() = None);
        let out = out.unwrap();
        assert_eq!(moves, 1, "moved aside once");
        assert_eq!(out.failed.len(), 1, "{out:?}");
        assert!(out.replaced.is_empty() && out.stranded.is_empty());
        assert_eq!(fs::read(&file).unwrap(), b"the player's own map");
        assert!(
            tree(&s.root.join("kept")).is_empty(),
            "nothing left in kept"
        );
        assert!(none_of_ours(&s.game()));
    }

    #[test]
    fn a_players_file_that_cant_go_back_stays_in_kept_and_is_named() {
        let s = Setup::new();
        let (map, index, file) = players_copy(&s);
        let mut host = FakeHost::serving(&[&map]);
        // Something takes the name the moment PG's copy would go in.
        BEFORE_REPAIR_PLACE.with(|h| {
            *h.borrow_mut() = Some(Box::new(|_, to| {
                fs::write(to, b"someone else's")?;
                Err(io::Error::new(io::ErrorKind::AlreadyExists, "taken"))
            }));
        });
        let (out, _) = repair(&s, &index, &mut host, &["Maps/CTF-Repair.unr"], false);
        BEFORE_REPAIR_PLACE.with(|h| *h.borrow_mut() = None);
        let out = out.unwrap();
        let kept_at = s.root.join("kept/Maps/CTF-Repair.unr");
        assert_eq!(
            out.stranded,
            [("Maps/CTF-Repair.unr".to_string(), kept_at.clone())]
        );
        assert_eq!(fs::read(&kept_at).unwrap(), b"the player's own map");
        assert_eq!(fs::read(&file).unwrap(), b"someone else's");
    }

    #[test]
    fn a_repair_puts_pg_s_copy_in_and_keeps_the_players_or_waits_for_the_game() {
        let s = Setup::new();
        let (map, index, file) = players_copy(&s);
        let mut host = FakeHost::serving(&[&map]);
        // The game runs: PG's copy is downloaded, nothing of the player's moves.
        let (out, moves) = repair(&s, &index, &mut host, &["Maps/CTF-Repair.unr"], true);
        assert!(matches!(out, Err(ContentError::GameRunning)));
        assert_eq!(moves, 0);
        assert_eq!(fs::read(&file).unwrap(), b"the player's own map");
        assert!(none_of_ours(&s.game()));
        // Closed: replaced, the zip downloaded before is used.
        let requests = host.requests.borrow().len();
        let (out, moves) = repair(&s, &index, &mut host, &["Maps/CTF-Repair.unr"], false);
        let out = out.unwrap();
        assert_eq!(out.replaced, ["Maps/CTF-Repair.unr"]);
        assert_eq!(moves, 1);
        assert_eq!(host.requests.borrow().len(), requests, "not fetched again");
        assert_eq!(fs::read(&file).unwrap(), map.plain);
        assert_eq!(
            fs::read(s.root.join("kept/Maps/CTF-Repair.unr")).unwrap(),
            b"the player's own map"
        );
        assert!(tree(&s.cache()).is_empty(), "the zip is gone once placed");
    }

    /// `Maps` is swapped for a link to a folder outside the game while a map
    /// is unpacked into it: the move into it is refused right before it is
    /// made, and nothing lands outside the game.
    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_during_the_unpack_gets_nothing() {
        let s = Setup::new();
        let map = item("Maps/CTF-Link.unr", 41);
        let index = index_of(&[&map]);
        let maps = s.game().join("Maps");
        fs::create_dir_all(&maps).unwrap();
        let outside = s.root.join("outside");
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        // Once a file of ours is in `Maps` (the map is unpacked), the folder
        // moves away and a link to it takes its name.
        let enter = |work: &mut Work<'_>| {
            let staged = fs::read_dir(&maps)
                .map(|mut d| d.next().is_some())
                .unwrap_or(false);
            if staged && !outside.exists() {
                fs::rename(&maps, &outside).unwrap();
                std::os::unix::fs::symlink(&outside, &maps).unwrap();
            }
            open(&game, work)
        };
        let never = AtomicBool::new(false);
        let mut host = FakeHost::serving(&[&map]);
        let err = download(&index, layout, &mut host, &never, &mut |_| {}, &enter).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(!outside.join("CTF-Link.unr").exists(), "nothing outside");
    }

    // ---- linked files ----

    /// Where PG's files stand in `s`, the previous build included when it
    /// is there.
    #[cfg(unix)]
    fn totals_of(s: &Setup, index: &ContentIndex) -> Result<Totals, ContentError> {
        let (game, old, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        totals(
            index,
            Layout {
                game: &game,
                previous: old.is_dir().then_some(old.as_path()),
                cache: &cache,
                free_space: &plenty,
                shared_drive: false,
                list_current: &listed,
            },
        )
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A map whose name in the game is a link to a file outside the install
    /// with PG's exact bytes is not counted as in the game: it is reported
    /// as a link, and is never opened. The outside file is made unreadable
    /// to prove it: a read would fail the whole survey.
    #[cfg(unix)]
    #[test]
    fn a_map_linked_to_pgs_bytes_outside_is_reported_as_a_link_and_never_read() {
        let s = Setup::new();
        let map = item("Maps/CTF-Linked.unr", 50);
        let index = index_of(&[&map]);
        let outside = s.root.join("outside.unr");
        fs::write(&outside, &map.plain).unwrap();
        let at = s.game().join("Maps/CTF-Linked.unr");
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, &at).unwrap();

        let t = totals_of(&s, &index).unwrap();
        assert_eq!(t.linked, ["Maps/CTF-Linked.unr"]);
        assert_eq!(t.files_in_game, 0, "not installed");
        assert!(t.other.is_empty() && t.absent.is_empty(), "{t:?}");

        set_mode(&outside, 0o000);
        let t = totals_of(&s, &index);
        // A round neither fetches nor places anything for it.
        let mut host = FakeHost::serving(&[&map]);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        let d = download(
            &index,
            layout,
            &mut host,
            &never,
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
        );
        set_mode(&outside, 0o644);
        assert_eq!(t.unwrap().linked, ["Maps/CTF-Linked.unr"]);
        let d = d.unwrap();
        assert!(d.fetched.is_empty() && d.placed.is_empty(), "{d:?}");
        assert!(host.requests.borrow().is_empty());
        assert!(fs::symlink_metadata(&at).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&at).unwrap(), outside);
        assert_eq!(fs::read(&outside).unwrap(), map.plain);
    }

    /// A link whose target is not there is a link too, not a missing file
    /// nor an error.
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_is_reported_as_a_link() {
        let s = Setup::new();
        let map = item("Maps/CTF-Dangling.unr", 51);
        let index = index_of(&[&map]);
        let at = s.game().join("Maps/CTF-Dangling.unr");
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(s.root.join("nowhere.unr"), &at).unwrap();
        let t = totals_of(&s, &index).unwrap();
        assert_eq!(t.linked, ["Maps/CTF-Dangling.unr"]);
        assert!(t.absent.is_empty() && t.other.is_empty(), "{t:?}");
        assert!(fs::symlink_metadata(&at).unwrap().file_type().is_symlink());
        assert!(!s.root.join("nowhere.unr").exists());
    }

    /// A file of the previous build that is a link to PG's bytes outside is
    /// not copied from: the map is downloaded instead, and the outside file
    /// (unreadable) is never opened.
    #[cfg(unix)]
    #[test]
    fn a_linked_file_of_the_previous_build_is_not_copied_from() {
        let s = Setup::new();
        let map = item("Maps/CTF-Prev.unr", 52);
        let index = index_of(&[&map]);
        let outside = s.root.join("outside.unr");
        fs::write(&outside, &map.plain).unwrap();
        fs::create_dir_all(s.root.join("game.old/Maps")).unwrap();
        std::os::unix::fs::symlink(&outside, s.root.join("game.old/Maps/CTF-Prev.unr")).unwrap();
        set_mode(&outside, 0o000);
        let t = totals_of(&s, &index);
        let mut host = FakeHost::serving(&[&map]);
        let (d, p) = sync(&s, &index, &mut host);
        set_mode(&outside, 0o644);
        assert_eq!(
            t.unwrap().files_missing,
            1,
            "not ready from the previous build"
        );
        assert_eq!(d.fetched, ["Maps/CTF-Prev.unr"]);
        assert_eq!(p.placed, ["Maps/CTF-Prev.unr"]);
        assert_eq!(
            fs::read(s.game().join("Maps/CTF-Prev.unr")).unwrap(),
            map.plain
        );
    }

    /// Repair asked for a path that is a link leaves the link and its target
    /// as they are and says so.
    #[cfg(unix)]
    #[test]
    fn a_repair_leaves_a_linked_file_and_its_target_alone() {
        let s = Setup::new();
        let map = item("Maps/CTF-Repair.unr", 53);
        let index = index_of(&[&map]);
        let outside = s.root.join("outside.unr");
        fs::write(&outside, b"the player's map elsewhere").unwrap();
        let at = s.game().join("Maps/CTF-Repair.unr");
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, &at).unwrap();
        set_mode(&outside, 0o000);
        let mut host = FakeHost::serving(&[&map]);
        let (out, moves) = repair(&s, &index, &mut host, &["Maps/CTF-Repair.unr"], false);
        set_mode(&outside, 0o644);
        let out = out.unwrap();
        assert_eq!(out.linked, ["Maps/CTF-Repair.unr"]);
        assert!(out.replaced.is_empty() && out.failed.is_empty(), "{out:?}");
        assert_eq!(moves, 0);
        assert!(host.requests.borrow().is_empty());
        assert_eq!(fs::read_link(&at).unwrap(), outside);
        assert_eq!(fs::read(&outside).unwrap(), b"the player's map elsewhere");
        assert!(!s.root.join("kept").exists());
    }

    // ---- repair: a mod's release, and what a stopped repair keeps ----

    /// Runs [`replace_differing`] for `paths` with `fetch` and `cancel`,
    /// the game closed; `keep` moves a file of the player's into
    /// `<root>/kept/<path>`. Returns what it did, how it ended and how
    /// often `keep` ran.
    fn repair_with(
        s: &Setup,
        index: &ContentIndex,
        fetch: &mut dyn Fetch,
        paths: &[&str],
        cancel: &AtomicBool,
    ) -> (Replaced, Result<(), ContentError>, usize) {
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let kept = s.root.join("kept");
        let mut moves = 0;
        let mut keep = |_: &Closed<'_>, relative: &str| -> Result<PathBuf, String> {
            moves += 1;
            let to = kept.join(relative);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(game.join(relative), &to).map_err(|e| e.to_string())?;
            Ok(to)
        };
        let paths: Vec<String> = paths.iter().map(|p| (*p).to_string()).collect();
        let enter = |work: &mut Work<'_>| open(&game, work);
        let (out, end) = replace_differing(
            index,
            layout,
            &enter,
            &paths,
            fetch,
            cancel,
            &mut |_| {},
            &mut keep,
        );
        (out, end, moves)
    }

    /// The old trainer release installed with the player's own moves file,
    /// and the index of the new release: Verify names only the moves file
    /// as the player's; the other old files are PG's, held with the mod.
    fn customised_trainer(s: &Setup) -> (Vec<Item>, Vec<Item>, ContentIndex) {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        install(s, &old);
        fs::write(s.game().join("System/AimTrainerMoves.ini"), b"my moves").unwrap();
        let t = totals_of_game(s, &index);
        assert_eq!(t.other, ["System/AimTrainerMoves.ini"]);
        assert_eq!(t.held.len(), old.len() - 1, "{:?}", t.held);
        (old, new, index)
    }

    fn totals_of_game(s: &Setup, index: &ContentIndex) -> Totals {
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        totals(
            index,
            Layout {
                game: &game,
                previous: None,
                cache: &cache,
                free_space: &plenty,
                shared_drive: false,
                list_current: &listed,
            },
        )
        .unwrap()
    }

    /// The old release as installed, the player's moves file included.
    fn assert_old_release_with_my_moves(s: &Setup, old: &[Item]) {
        for i in old
            .iter()
            .filter(|i| i.entry.path != "System/AimTrainerMoves.ini")
        {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        assert_eq!(
            fs::read(s.game().join("System/AimTrainerMoves.ini")).unwrap(),
            b"my moves"
        );
        assert!(none_of_ours(&s.game()));
    }

    #[test]
    fn repairing_a_customised_trainer_puts_the_whole_new_release_in_and_keeps_the_players_file() {
        use crate::ut99::aimtrainer::Trainer;
        let s = Setup::new();
        let (_, new, index) = customised_trainer(&s);
        let refs: Vec<&Item> = new.iter().collect();
        let never = AtomicBool::new(false);
        let (out, end, moves) = repair_with(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &["System/AimTrainerMoves.ini"],
            &never,
        );
        end.unwrap();
        let kept_at = s.root.join("kept/System/AimTrainerMoves.ini");
        assert_eq!(out.replaced, ["System/AimTrainerMoves.ini"]);
        assert_eq!(
            out.kept,
            [("System/AimTrainerMoves.ini".to_string(), kept_at.clone())]
        );
        assert_eq!(moves, 1);
        // The rest of the release is reported as replaced, the player's
        // file only once (as kept).
        let mut updated = out.updated.clone();
        updated.sort();
        let mut rest: Vec<String> = new
            .iter()
            .map(|i| i.entry.path.clone())
            .filter(|p| p != "System/AimTrainerMoves.ini")
            .collect();
        rest.sort();
        assert_eq!(updated, rest);
        assert!(out.placed.is_empty(), "{:?}", out.placed);
        assert_release(&s, &new);
        assert_eq!(fs::read(&kept_at).unwrap(), b"my moves");
        assert_eq!(trainer(&index, &s), Trainer::Ready);
    }

    /// Repairing the player's trainer file while the trainer's map is
    /// missing puts the map in with the release: it is reported as placed,
    /// the player's file as replaced and kept, each once.
    #[test]
    fn a_repaired_trainer_reports_its_missing_map_as_placed() {
        let s = Setup::new();
        let (new, index) = trainer_without_map(&s);
        fs::write(s.game().join("System/AimTrainerMoves.ini"), b"my moves").unwrap();
        let refs: Vec<&Item> = new.iter().collect();
        let (out, end, _) = repair_with(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &["System/AimTrainerMoves.ini", "Maps/DM-AimRange.unr"],
            &AtomicBool::new(false),
        );
        end.unwrap();
        assert_eq!(out.replaced, ["System/AimTrainerMoves.ini"]);
        assert_eq!(out.placed, ["Maps/DM-AimRange.unr"]);
        assert!(out.updated.is_empty(), "{:?}", out.updated);
        assert_release(&s, &new);
    }

    /// A trainer file that already held PG's bytes is not fetched; edited
    /// by the player while the other files are fetched, the release does
    /// not go in around it: nothing moves, the edit stays.
    #[test]
    fn a_matching_trainer_file_edited_during_the_fetch_stops_the_release() {
        struct EditsFirst<'a> {
            inner: FakeHost,
            edit: &'a Path,
        }
        impl Fetch for EditsFirst<'_> {
            fn fetch(
                &mut self,
                url: &str,
                size: u64,
                part: &Path,
                on_bytes: &mut dyn FnMut(u64),
            ) -> Result<(), FetchError> {
                fs::write(self.edit, b"my new moves").unwrap();
                self.inner.fetch(url, size, part, on_bytes)
            }
        }
        let s = Setup::new();
        let new = trainer_release("v1.4.0", 60);
        let index = trainer_index(&new);
        install(&s, &new);
        let u = s.game().join("System/AimTrainer.u");
        fs::write(&u, b"my own trainer").unwrap();
        fs::remove_file(s.game().join("Maps/DM-AimRange.unr")).unwrap();
        let moves_ini = s.game().join("System/AimTrainerMoves.ini");
        let refs: Vec<&Item> = new.iter().collect();
        let mut fetch = EditsFirst {
            inner: FakeHost::serving(&refs),
            edit: &moves_ini,
        };
        let never = AtomicBool::new(false);
        let (out, end, moves) =
            repair_with(&s, &index, &mut fetch, &["System/AimTrainer.u"], &never);
        end.unwrap();
        assert!(out.replaced.is_empty(), "{out:?}");
        assert_eq!(out.failed.len(), 1, "{out:?}");
        assert_eq!(moves, 0);
        assert_eq!(fs::read(&u).unwrap(), b"my own trainer");
        assert_eq!(fs::read(&moves_ini).unwrap(), b"my new moves");
        assert!(!s.game().join("Maps/DM-AimRange.unr").exists());
    }

    /// Every file of the new release is downloaded before anything moves:
    /// one that fails (the last one here) leaves the old release whole and
    /// the player's file where it was.
    #[test]
    fn a_failed_download_of_a_later_trainer_file_leaves_the_old_release_and_the_players_file() {
        let s = Setup::new();
        let (old, new, index) = customised_trainer(&s);
        let refs: Vec<&Item> = new[..new.len() - 1].iter().collect();
        let never = AtomicBool::new(false);
        let (out, end, moves) = repair_with(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &["System/AimTrainerMoves.ini"],
            &never,
        );
        end.unwrap();
        assert!(out.replaced.is_empty() && out.kept.is_empty(), "{out:?}");
        assert_eq!(out.failed.len(), 1, "{out:?}");
        assert_eq!(out.failed[0].0, "System/AimTrainerMoves.ini");
        assert_eq!(moves, 0, "nothing of the player's moved");
        assert_old_release_with_my_moves(&s, &old);
        assert!(!s.root.join("kept").exists());
    }

    /// A move of the new release fails part-way (a locked file): the moves
    /// done are undone and the player's file goes back to its name.
    #[test]
    fn a_trainer_file_that_cant_go_in_puts_the_old_release_and_the_players_file_back() {
        let s = Setup::new();
        let (old, new, index) = customised_trainer(&s);
        let refs: Vec<&Item> = new.iter().collect();
        let never = AtomicBool::new(false);
        let (out, end, moves) = with_move_hook(
            |k, _| {
                if k == 3 {
                    Err(io::Error::other("the file is locked"))
                } else {
                    Ok(())
                }
            },
            || {
                repair_with(
                    &s,
                    &index,
                    &mut FakeHost::serving(&refs),
                    &["System/AimTrainerMoves.ini"],
                    &never,
                )
            },
        );
        end.unwrap();
        assert_eq!(moves, 1, "kept aside once");
        assert!(
            out.replaced.is_empty() && out.stranded.is_empty(),
            "{out:?}"
        );
        assert_eq!(out.failed.len(), 1, "{out:?}");
        assert_old_release_with_my_moves(&s, &old);
        assert!(
            tree(&s.root.join("kept")).is_empty(),
            "nothing left in kept"
        );
    }

    /// Stops on the second download of a round.
    struct CancelOnSecond {
        host: FakeHost,
        fetched: usize,
    }

    impl Fetch for CancelOnSecond {
        fn fetch(
            &mut self,
            url: &str,
            size: u64,
            part: &Path,
            on_bytes: &mut dyn FnMut(u64),
        ) -> Result<(), FetchError> {
            self.fetched += 1;
            if self.fetched == 2 {
                return Err(FetchError::Cancelled);
            }
            self.host.fetch(url, size, part, on_bytes)
        }
    }

    /// A cancel on the second of two maps: the first stays replaced and the
    /// repair says so, with where the player's file of it is; the second is
    /// named as not tried and is where it was.
    #[test]
    fn a_cancel_on_the_second_map_keeps_what_the_first_did() {
        let s = Setup::new();
        let a = item("Maps/CTF-A.unr", 70);
        let b = item("Maps/CTF-B.unr", 71);
        let index = index_of(&[&a, &b]);
        for name in ["CTF-A.unr", "CTF-B.unr"] {
            fs::create_dir_all(s.game().join("Maps")).unwrap();
            fs::write(s.game().join("Maps").join(name), b"mine").unwrap();
        }
        let never = AtomicBool::new(false);
        let mut fetch = CancelOnSecond {
            host: FakeHost::serving(&[&a, &b]),
            fetched: 0,
        };
        let (out, end, _) = repair_with(
            &s,
            &index,
            &mut fetch,
            &["Maps/CTF-A.unr", "Maps/CTF-B.unr"],
            &never,
        );
        assert!(matches!(end, Err(ContentError::Cancelled)), "{end:?}");
        let kept_at = s.root.join("kept/Maps/CTF-A.unr");
        assert_eq!(out.replaced, ["Maps/CTF-A.unr"]);
        assert_eq!(out.kept, [("Maps/CTF-A.unr".to_string(), kept_at.clone())]);
        assert_eq!(out.untouched, ["Maps/CTF-B.unr"]);
        assert_eq!(fs::read(s.game().join("Maps/CTF-A.unr")).unwrap(), a.plain);
        assert_eq!(fs::read(&kept_at).unwrap(), b"mine");
        assert_eq!(fs::read(s.game().join("Maps/CTF-B.unr")).unwrap(), b"mine");
    }

    /// Play's place with nothing here to place surveys the game once; after
    /// a file goes in, the totals come from a fresh survey and count it.
    #[test]
    fn a_place_with_nothing_ready_surveys_once_and_a_placement_gets_fresh_totals() {
        let s = Setup::new();
        let map = item("Maps/CTF-Once.unr", 80);
        let index = index_of(&[&map]);
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let never = AtomicBool::new(false);
        // The game ran during the download: the zip waits in the cache.
        let mut host = FakeHost::serving(&[&map]);
        download(&index, layout, &mut host, &never, &mut |_| {}, &shut).unwrap();
        let enter = |w: &mut Work<'_>| open(&game, w);

        SURVEYS.with(|n| n.set(0));
        let p = place(&index, layout, &enter, &never).unwrap();
        assert_eq!(p.placed, ["Maps/CTF-Once.unr"]);
        assert_eq!(p.totals.files_in_game, 1, "{:?}", p.totals);
        assert_eq!(p.totals.files_ready, 0);
        assert_eq!(SURVEYS.with(std::cell::Cell::get), 2);

        SURVEYS.with(|n| n.set(0));
        let p = place(&index, layout, &enter, &never).unwrap();
        assert!(p.placed.is_empty());
        assert_eq!(p.totals.files_in_game, 1);
        assert_eq!(SURVEYS.with(std::cell::Cell::get), 1, "one survey");
    }

    // ---- Windows: junctions (no privilege needed) and file links ----

    /// A junction at `at` to the folder `target`, made the way a player
    /// could without any privilege.
    #[cfg(windows)]
    fn junction(at: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink /J: {made:?}");
    }

    /// Every file under `dir` with its bytes.
    #[cfg(windows)]
    fn files_under(dir: &Path) -> Vec<(String, Vec<u8>)> {
        tree(dir)
            .into_iter()
            .map(|f| {
                let bytes = fs::read(dir.join(&f)).unwrap();
                (f, bytes)
            })
            .collect()
    }

    /// `Maps` is a junction to a folder outside the install holding PG's
    /// exact map: the survey stops on the link, not "missing" and not
    /// another error, and a round writes nothing outside.
    #[cfg(windows)]
    #[test]
    fn a_maps_folder_that_is_a_junction_is_refused_as_a_link() {
        let s = Setup::new();
        let map = item("Maps/CTF-Junction.unr", 90);
        let index = index_of(&[&map]);
        let outside = s.root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("CTF-Junction.unr"), &map.plain).unwrap();
        junction(&s.game().join("Maps"), &outside);
        let before = files_under(&outside);

        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let err = totals(&index, layout).unwrap_err();
        assert!(err.to_string().contains("link or junction"), "{err}");
        let never = AtomicBool::new(false);
        let mut host = FakeHost::serving(&[&map]);
        let err = download(
            &index,
            layout,
            &mut host,
            &never,
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
        )
        .unwrap_err();
        assert!(err.to_string().contains("link or junction"), "{err}");
        assert_eq!(files_under(&outside), before, "nothing changed outside");
    }

    /// A map whose own name is a file link to PG's bytes outside: reported
    /// as a link. File links need a privilege on Windows; without it the
    /// case is skipped.
    #[cfg(windows)]
    #[test]
    fn a_map_that_is_a_file_link_is_reported_as_a_link_where_links_can_be_made() {
        let s = Setup::new();
        let map = item("Maps/CTF-FileLink.unr", 91);
        let index = index_of(&[&map]);
        let outside = s.root.join("outside.unr");
        fs::write(&outside, &map.plain).unwrap();
        let at = s.game().join("Maps/CTF-FileLink.unr");
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        if std::os::windows::fs::symlink_file(&outside, &at).is_err() {
            return;
        }
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let t = totals(
            &index,
            Layout {
                game: &game,
                previous: None,
                cache: &cache,
                free_space: &plenty,
                shared_drive: false,
                list_current: &listed,
            },
        )
        .unwrap();
        assert_eq!(t.linked, ["Maps/CTF-FileLink.unr"]);
        assert_eq!(t.files_in_game, 0);
        assert!(t.absent.is_empty() && t.other.is_empty(), "{t:?}");
        assert_eq!(fs::read(&outside).unwrap(), map.plain);
    }

    // ---- the release on every path, what a round reports, its notes ----

    /// A download that does `act` to the game first, as the player or
    /// another program would while it runs.
    struct During<F: FnMut(&str)> {
        inner: FakeHost,
        act: F,
    }

    impl<F: FnMut(&str)> Fetch for During<F> {
        fn fetch(
            &mut self,
            url: &str,
            size: u64,
            part: &Path,
            on_bytes: &mut dyn FnMut(u64),
        ) -> Result<(), FetchError> {
            (self.act)(url);
            self.inner.fetch(url, size, part, on_bytes)
        }
    }

    /// One round of [`download_into`] with the game closed: what it
    /// reported, also when it stopped, and how it ended.
    fn into_game(
        s: &Setup,
        index: &ContentIndex,
        fetch: &mut dyn Fetch,
        cancel: &AtomicBool,
    ) -> (Downloaded, Result<(), ContentError>) {
        let (game, _, cache) = s.layout();
        let plenty = |_: &Path| Some(u64::MAX);
        let layout = Layout {
            game: &game,
            previous: None,
            cache: &cache,
            free_space: &plenty,
            shared_drive: false,
            list_current: &listed,
        };
        let mut done = Downloaded::default();
        let end = download_into(
            index,
            layout,
            fetch,
            cancel,
            &mut |_| {},
            &|w: &mut Work<'_>| open(&game, w),
            &mut done,
        );
        (done, end)
    }

    /// The game as a tree the launcher built: a record at its root.
    fn built(s: &Setup) {
        crate::ut99::record::BuildRecord {
            tag: "v469f".into(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: Default::default(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: true,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&s.game())
        .unwrap();
    }

    /// The paths noted as placed in the game.
    fn noted(s: &Setup) -> Vec<String> {
        crate::ut99::record::noted_in(&s.game())
            .into_keys()
            .collect()
    }

    /// The trainer installed whole but for its map, which a Repair of the
    /// missing file (or an Update) downloads.
    fn trainer_without_map(s: &Setup) -> (Vec<Item>, ContentIndex) {
        let new = trainer_release("v1.4.0", 60);
        let index = trainer_index(&new);
        install(s, &new);
        fs::remove_file(s.game().join("Maps/DM-AimRange.unr")).unwrap();
        let t = totals_of_game(s, &index);
        assert_eq!(t.absent, ["Maps/DM-AimRange.unr"]);
        (new, index)
    }

    /// The map's file is missing and the trainer's moves file matches; the
    /// player edits that file while the map downloads: the map does not go
    /// in around the edit, and the map is not in the game afterwards.
    #[test]
    fn a_trainer_file_edited_while_its_missing_map_downloads_keeps_the_map_out() {
        let s = Setup::new();
        let (new, index) = trainer_without_map(&s);
        let moves = s.game().join("System/AimTrainerMoves.ini");
        let refs: Vec<&Item> = new.iter().collect();
        let mut fetch = During {
            inner: FakeHost::serving(&refs),
            act: |_: &str| fs::write(&moves, b"my new moves").unwrap(),
        };
        let (done, end) = into_game(&s, &index, &mut fetch, &AtomicBool::new(false));
        end.unwrap();
        assert!(
            done.placed.is_empty() && done.updated.is_empty(),
            "{done:?}"
        );
        assert!(!s.game().join("Maps/DM-AimRange.unr").exists());
        // This round's refusal is reported, not a quiet success.
        assert_eq!(done.held_back, ["Maps/DM-AimRange.unr"]);
        assert!(done.incomplete());
        assert_eq!(fs::read(&moves).unwrap(), b"my new moves");
        let t = totals_of_game(&s, &index);
        assert_eq!(t.other, ["System/AimTrainerMoves.ini"]);
        assert_eq!(t.absent, ["Maps/DM-AimRange.unr"]);
        assert!(none_of_ours(&s.game()));
    }

    /// The moves file was the player's before the round began and the map
    /// is missing: that customisation is not this round's refusal, so
    /// nothing is reported as held back.
    #[test]
    fn a_trainer_file_customised_before_the_round_is_not_reported_as_held_back() {
        let s = Setup::new();
        let (new, index) = trainer_without_map(&s);
        fs::write(s.game().join("System/AimTrainerMoves.ini"), b"my moves").unwrap();
        let refs: Vec<&Item> = new.iter().collect();
        let (done, end) = into_game(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        );
        end.unwrap();
        assert!(done.held_back.is_empty(), "{done:?}");
        assert_eq!(
            fs::read(s.game().join("System/AimTrainerMoves.ini")).unwrap(),
            b"my moves"
        );
    }

    /// A file of the trainer that matched when the round began is removed
    /// while the map downloads: the map does not go in either.
    #[test]
    fn a_matching_trainer_file_removed_while_its_map_downloads_keeps_the_map_out() {
        let s = Setup::new();
        let (new, index) = trainer_without_map(&s);
        let int = s.game().join("System/AimTrainer.int");
        let refs: Vec<&Item> = new.iter().collect();
        let mut fetch = During {
            inner: FakeHost::serving(&refs),
            act: |_: &str| {
                let _ = fs::remove_file(&int);
            },
        };
        let (done, end) = into_game(&s, &index, &mut fetch, &AtomicBool::new(false));
        end.unwrap();
        assert!(
            done.placed.is_empty() && done.updated.is_empty(),
            "{done:?}"
        );
        assert!(!s.game().join("Maps/DM-AimRange.unr").exists());
        assert!(!int.exists());
        assert!(none_of_ours(&s.game()));
    }

    /// An Update of the trainer whose moves file already holds the new
    /// release's bytes: edited while the other files download, none of the
    /// release goes in and the old one stays as it was.
    #[test]
    fn an_update_does_not_go_in_around_a_trainer_file_edited_during_the_download() {
        let (old, new) = (trainer_release("v1.3.0", 40), trainer_release("v1.4.0", 60));
        let index = update_index(&old, "v1.3.0", &new, "v1.4.0");
        let s = Setup::new();
        install(&s, &old);
        let moves = s.game().join("System/AimTrainerMoves.ini");
        let new_moves = &new
            .iter()
            .find(|i| i.entry.path == "System/AimTrainerMoves.ini")
            .unwrap()
            .plain;
        fs::write(&moves, new_moves).unwrap();
        let refs: Vec<&Item> = new.iter().collect();
        let mut fetch = During {
            inner: FakeHost::serving(&refs),
            act: |_: &str| fs::write(&moves, b"my new moves").unwrap(),
        };
        let d = round(&s, &index, &mut fetch, &AtomicBool::new(false)).unwrap();
        assert!(d.placed.is_empty() && d.updated.is_empty(), "{d:?}");
        assert!(!d.held_back.is_empty(), "{d:?}");
        assert!(d.incomplete());
        for i in old
            .iter()
            .filter(|i| i.entry.path != "System/AimTrainerMoves.ini")
        {
            assert_eq!(
                fs::read(s.game().join(&i.entry.path)).unwrap(),
                i.plain,
                "{}",
                i.entry.path
            );
        }
        assert_eq!(fs::read(&moves).unwrap(), b"my new moves");
        assert!(none_of_ours(&s.game()));
    }

    /// The player puts map A in while it downloads, then the round is
    /// cancelled during B: the launcher placed nothing, and A is neither
    /// reported nor noted as the launcher's.
    #[test]
    fn a_map_the_player_puts_in_during_its_download_is_not_reported_as_placed() {
        struct PlayerThenCancel {
            inner: FakeHost,
            a: String,
            maps: PathBuf,
        }
        impl Fetch for PlayerThenCancel {
            fn fetch(
                &mut self,
                url: &str,
                size: u64,
                part: &Path,
                on_bytes: &mut dyn FnMut(u64),
            ) -> Result<(), FetchError> {
                if url != self.a {
                    return Err(FetchError::Cancelled);
                }
                fs::create_dir_all(&self.maps).unwrap();
                fs::write(self.maps.join("CTF-A.unr"), b"the player's map").unwrap();
                self.inner.fetch(url, size, part, on_bytes)
            }
        }
        let s = Setup::new();
        built(&s);
        let (a, b) = (item("Maps/CTF-A.unr", 70), item("Maps/CTF-B.unr", 71));
        let index = index_of(&[&a, &b]);
        let mut fetch = PlayerThenCancel {
            inner: FakeHost::serving(&[&a, &b]),
            a: a.entry.download.url.clone(),
            maps: s.game().join("Maps"),
        };
        let (done, end) = into_game(&s, &index, &mut fetch, &AtomicBool::new(false));
        assert!(matches!(end, Err(ContentError::Cancelled)), "{end:?}");
        assert!(done.placed.is_empty(), "{done:?}");
        assert_eq!(done.fetched, ["Maps/CTF-A.unr"]);
        assert_eq!(
            fs::read(s.game().join("Maps/CTF-A.unr")).unwrap(),
            b"the player's map"
        );
        assert!(!s.game().join("Maps/CTF-B.unr").exists());
        assert!(noted(&s).is_empty());
    }

    /// A map goes in but its zip can't be deleted from the cache: the round
    /// stops on that, and the map is still reported and noted.
    #[cfg(unix)]
    #[test]
    fn a_zip_that_cant_be_deleted_never_hides_the_map_that_went_in() {
        use std::os::unix::fs::PermissionsExt;
        let s = Setup::new();
        built(&s);
        let a = item("Maps/CTF-A.unr", 72);
        let index = index_of(&[&a]);
        let cache = s.cache();
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join(a.entry.zip_name()), &a.zip).unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).unwrap();
        let (done, end) = into_game(
            &s,
            &index,
            &mut FakeHost::default(),
            &AtomicBool::new(false),
        );
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(end.is_err(), "{end:?}");
        assert_eq!(done.placed, ["Maps/CTF-A.unr"]);
        assert_eq!(fs::read(s.game().join("Maps/CTF-A.unr")).unwrap(), a.plain);
        assert_eq!(noted(&s), ["Maps/CTF-A.unr"]);
    }

    /// A round that places many maps writes its notes once per batch, not
    /// once per map, and notes every one of them.
    #[test]
    fn a_round_of_many_maps_writes_its_notes_once_per_batch() {
        let s = Setup::new();
        built(&s);
        let n = PlacedBatch::SIZE + 6;
        let maps: Vec<Item> = (0..n)
            .map(|k| item(&format!("Maps/CTF-Batch{k}.unr"), 200 + k as u32))
            .collect();
        let refs: Vec<&Item> = maps.iter().collect();
        let index = index_of(&refs);
        let before = crate::ut99::record::note_writes();
        let d = round(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(d.placed.len(), n);
        assert_eq!(crate::ut99::record::note_writes() - before, 2);
        assert_eq!(noted(&s).len(), n);
    }

    /// A Repair of a customised trainer notes the release it moved in: a
    /// file left as it went in stays with its build, one edited afterwards
    /// or covered by notes that can't be read is the player's. The player's
    /// file in the kept folder is never noted.
    #[test]
    fn a_repaired_trainer_is_noted_and_only_its_untouched_files_stay_with_the_build() {
        let s = Setup::new();
        built(&s);
        let (_, new, index) = customised_trainer(&s);
        let refs: Vec<&Item> = new.iter().collect();
        let (_, end, _) = repair_with(
            &s,
            &index,
            &mut FakeHost::serving(&refs),
            &["System/AimTrainerMoves.ini"],
            &AtomicBool::new(false),
        );
        end.unwrap();
        let mut paths: Vec<String> = new.iter().map(|i| i.entry.path.clone()).collect();
        paths.sort();
        let mut seen = noted(&s);
        seen.sort();
        assert_eq!(seen, paths);
        let record = crate::ut99::record::BuildRecord::load(&s.game()).unwrap();
        for p in &paths {
            assert!(record.placed_as_is(&s.game(), p).unwrap(), "{p}");
        }
        fs::write(s.game().join("System/AimTrainer.int"), b"edited").unwrap();
        assert!(!record
            .placed_as_is(&s.game(), "System/AimTrainer.int")
            .unwrap());
        fs::write(
            s.game().join(crate::ut99::record::PLACED_FILE),
            b"not notes",
        )
        .unwrap();
        assert!(!record
            .placed_as_is(&s.game(), "System/AimTrainerMoves.ini")
            .unwrap());
    }
}
