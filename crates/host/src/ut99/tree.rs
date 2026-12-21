//! The game's own files of a built tree: their sizes and digests, PG's
//! published list of them, and the checks of a tree against both.
//!
//! Three places use them:
//!
//! - [`super::stage`] hashes every file it recorded from the tree's final
//!   bytes ([`hash_files`]) into [`BuildRecord::hashes`].
//! - Before a freshly built tree is put in use, its hashes are compared with
//!   PG's published list for that build and architecture ([`compare`]): a
//!   file missing, one too many, or one with other bytes stops the install.
//! - Verify reads the installed tree again ([`check_installed`]) and names
//!   every file of the build that is missing or no longer has its bytes.
//!
//! PG's list ([`TreeList`]) is a JSON document named by the signed manifest
//! with its size and SHA-256 (`windows_amd64_tree`, `windows_x86_tree` of a
//! build). It is only read, never run, and refused whole when one rule is
//! broken ([`verify_list`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ncp_manifest::ut99::{Arch, Artifact};
use ncp_manifest::Sha256Digest;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::record::{is_launcher_marker, is_rewritten, BuildRecord, FileHash};
use super::stage::{APPROVED_IMAGE, GAME_EXE};
use crate::zip_safety::is_safe_entry;

/// Schema version of [`TreeList`] this launcher understands.
pub const TREE_SCHEMA: u32 = 1;

/// Largest list accepted. The 469f tree has about 1 600 files, each about
/// 150 bytes in the list.
pub const MAX_LIST_BYTES: u64 = 4 * 1024 * 1024;

/// Most files a list may name.
pub const MAX_LIST_FILES: usize = 20_000;

/// Largest single file a list may name. The biggest game file (a texture
/// package) is about 60 MB.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;

/// Longest path a list may name, in bytes.
pub const MAX_PATH_LEN: usize = 240;

/// How many file names a refusal or a summary names before it only counts.
pub const NAMED: usize = 3;

/// How often hashing reports progress.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Read buffer for hashing.
const BUFFER: usize = 1024 * 1024;

/// The architecture as the list and its URL spell it.
#[must_use]
pub fn arch_name(arch: Arch) -> &'static str {
    match arch {
        Arch::WindowsAmd64 => "windows_amd64",
        Arch::WindowsX86 => "windows_x86",
    }
}

/// Why a published list was refused.
#[derive(Debug, Error)]
pub enum TreeListError {
    /// Larger than [`MAX_LIST_BYTES`], or than the manifest names.
    #[error("PG's file list of the game is larger than {max} bytes")]
    TooLarge {
        /// The most that was allowed.
        max: u64,
    },
    /// Shorter than the manifest says.
    #[error("PG's file list of the game has {actual} bytes, the signed manifest says {expected}")]
    SizeMismatch {
        /// The size the manifest names.
        expected: u64,
        /// The size that arrived.
        actual: u64,
    },
    /// Not the file the manifest signs.
    #[error("PG's file list of the game does not match the signed manifest")]
    DigestMismatch,
    /// Not JSON of the expected shape.
    #[error("PG's file list of the game can't be read: {0}")]
    Unreadable(String),
    /// Made for another build, architecture or patch archive than the one
    /// it is to check.
    #[error("PG's file list is for another game build ({0})")]
    OtherBuild(String),
    /// A rule is broken; the whole list is refused.
    #[error("PG's file list of the game was refused: {what}: {rule}")]
    Refused {
        /// The entry (its path) or part of the list.
        what: String,
        /// The rule it breaks.
        rule: &'static str,
    },
}

/// The build a list must be for.
#[derive(Debug, Clone, Copy)]
pub struct ListedBuild<'a> {
    /// OldUnreal's release tag.
    pub tag: &'a str,
    /// The patch archive's architecture.
    pub arch: Arch,
    /// SHA-256 of the patch archive the tree is built from.
    pub patch_sha256: Sha256Digest,
}

/// PG's list of every file of a built tree, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeList {
    /// Every file, by its path as listed (`/`-separated).
    pub files: BTreeMap<String, FileHash>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListDoc {
    schema: u32,
    tag: String,
    arch: String,
    patch_sha256: Sha256Digest,
    image_sha256: Sha256Digest,
    files: Vec<ListFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFile {
    path: String,
    size_bytes: u64,
    sha256: Sha256Digest,
}

/// The most bytes to download for the list `descriptor` names.
///
/// # Errors
///
/// [`TreeListError::TooLarge`] for a descriptor over [`MAX_LIST_BYTES`].
pub fn download_limit(descriptor: &Artifact) -> Result<u64, TreeListError> {
    if descriptor.size_bytes > MAX_LIST_BYTES {
        return Err(TreeListError::TooLarge {
            max: MAX_LIST_BYTES,
        });
    }
    Ok(descriptor.size_bytes)
}

/// Check downloaded list bytes against the manifest's `descriptor`, parse
/// them and check every rule: the list is for `build` and the game image
/// compiled into the launcher ([`APPROVED_IMAGE`]), names between one and
/// [`MAX_LIST_FILES`] files sorted by path, each a safe relative path of at
/// most [`MAX_PATH_LEN`] bytes, none twice (also not when compared without
/// regard to ASCII case), none bigger than [`MAX_FILE_BYTES`], none the
/// launcher's own record, and the game program among them.
///
/// # Errors
///
/// A size or digest mismatch, unreadable JSON, a list for another build, or
/// the first rule broken.
pub fn verify_list(
    descriptor: &Artifact,
    bytes: &[u8],
    build: &ListedBuild<'_>,
) -> Result<TreeList, TreeListError> {
    let actual = bytes.len() as u64;
    if actual > descriptor.size_bytes || actual > MAX_LIST_BYTES {
        return Err(TreeListError::TooLarge {
            max: descriptor.size_bytes.min(MAX_LIST_BYTES),
        });
    }
    if actual != descriptor.size_bytes {
        return Err(TreeListError::SizeMismatch {
            expected: descriptor.size_bytes,
            actual,
        });
    }
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    if &digest != descriptor.sha256.as_bytes() {
        return Err(TreeListError::DigestMismatch);
    }
    let doc: ListDoc =
        serde_json::from_slice(bytes).map_err(|e| TreeListError::Unreadable(e.to_string()))?;
    if doc.schema != TREE_SCHEMA {
        return Err(refuse("schema", "this launcher reads schema 1 only"));
    }
    if doc.tag != build.tag {
        return Err(TreeListError::OtherBuild(format!("it is for {}", doc.tag)));
    }
    if doc.arch != arch_name(build.arch) {
        return Err(TreeListError::OtherBuild(format!("it is for {}", doc.arch)));
    }
    if doc.patch_sha256 != build.patch_sha256 {
        return Err(TreeListError::OtherBuild(
            "it is for another patch archive".to_string(),
        ));
    }
    if Sha256Digest::from_hex(APPROVED_IMAGE).ok() != Some(doc.image_sha256) {
        return Err(refuse("image_sha256", "it names another game image"));
    }
    if doc.files.is_empty() || doc.files.len() > MAX_LIST_FILES {
        return Err(refuse("files", "between 1 and 20000 files are allowed"));
    }
    let mut seen = HashSet::with_capacity(doc.files.len());
    let mut previous: Option<&str> = None;
    for file in &doc.files {
        let path = file.path.as_str();
        if let Err(rule) = check_path(path) {
            return Err(refuse(path, rule));
        }
        if previous.is_some_and(|p| p >= path) {
            return Err(refuse(path, "the files must be sorted by path, each once"));
        }
        if !seen.insert(path.to_ascii_lowercase()) {
            return Err(refuse(path, "listed twice under another spelling"));
        }
        if file.size_bytes > MAX_FILE_BYTES {
            return Err(refuse(path, "larger than any game file"));
        }
        previous = Some(path);
    }
    if !seen.contains(&GAME_EXE.to_ascii_lowercase()) {
        return Err(refuse("files", "the game program is not listed"));
    }
    Ok(TreeList {
        files: doc
            .files
            .into_iter()
            .map(|f| {
                (
                    f.path,
                    FileHash {
                        size_bytes: f.size_bytes,
                        sha256: f.sha256,
                    },
                )
            })
            .collect(),
    })
}

/// Windows device names, which name no file in any folder (with any
/// extension).
const RESERVED_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Whether `path` is a path a list or a record may name for a game file: a
/// relative path of plain names joined by `/`, at most [`MAX_PATH_LEN`]
/// bytes, no `.` or `..`, no drive, no character Windows refuses, no name
/// ending in a dot or a space, no device name, and not the launcher's own
/// record. `Err` with the rule broken.
fn check_path(path: &str) -> Result<(), &'static str> {
    if path.len() > MAX_PATH_LEN
        || !is_safe_entry(path)
        || path.contains('\\')
        || path.split('/').any(str::is_empty)
    {
        return Err("not a plain relative path");
    }
    for part in path.split('/') {
        if part.ends_with(['.', ' ']) {
            return Err("a name ends in a dot or a space");
        }
        let stem = part.split('.').next().unwrap_or(part).to_ascii_lowercase();
        if RESERVED_NAMES.contains(&stem.as_str()) {
            return Err("a name is reserved by Windows");
        }
    }
    if is_launcher_marker(path) {
        return Err("a file the launcher writes about the tree is not a game file");
    }
    Ok(())
}

/// Why [`check_installed`] stopped without an answer. Each reads as one
/// sentence for the tab.
#[derive(Debug, Error)]
pub enum GameCheckError {
    /// The tree's record names a path that is not a plain path inside the
    /// game folder, or one path twice: nothing was read.
    #[error(
        "The record of this install names {path:?}, which is not a file of the game folder ({rule}), so nothing was checked. To get an install that can be checked, click Clean reinstall."
    )]
    BadRecord {
        /// The path as recorded.
        path: String,
        /// The rule it breaks.
        rule: &'static str,
    },
    /// A folder or file inside the game folder is a link or junction to
    /// another place: nothing was read through it.
    #[error(
        "{} is a link or junction, which the launcher does not read through, so the check stopped. Make it a plain folder or file, then click Verify again.",
        .0.display()
    )]
    Linked(PathBuf),
    /// A file could not be read.
    #[error("Couldn't read the game's files: {0}")]
    Io(#[from] io::Error),
}

/// Refuse a record whose [`BuildRecord::hashes`] names a path that breaks a
/// rule of [`check_path`], or one path twice ignoring ASCII case. The
/// record is a file in the game folder anything could have changed, so its
/// paths are trusted no more than a downloaded list's.
///
/// # Errors
///
/// [`GameCheckError::BadRecord`] naming the first such path.
pub fn check_record_paths(record: &BuildRecord) -> Result<(), GameCheckError> {
    let mut seen = HashSet::with_capacity(record.hashes.len());
    // The launcher's own markers are never checked; see `check_installed`.
    for path in record.hashes.keys().filter(|p| !is_launcher_marker(p)) {
        check_path(path).map_err(|rule| GameCheckError::BadRecord {
            path: path.clone(),
            rule,
        })?;
        if !seen.insert(path.to_ascii_lowercase()) {
            return Err(GameCheckError::BadRecord {
                path: path.clone(),
                rule: "it is named twice under another spelling",
            });
        }
    }
    Ok(())
}

fn refuse(what: impl Into<String>, rule: &'static str) -> TreeListError {
    TreeListError::Refused {
        what: what.into(),
        rule,
    }
}

/// Size and SHA-256 of the file at `path`, read through `buffer`, adding
/// each read to `on_bytes`.
pub(crate) fn hash_file(
    path: &Path,
    buffer: &mut [u8],
    on_bytes: &mut impl FnMut(u64),
) -> io::Result<FileHash> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    loop {
        let n = file.read(buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        size += n as u64;
        on_bytes(n as u64);
    }
    Ok(FileHash {
        size_bytes: size,
        sha256: Sha256Digest::from_bytes(hasher.finalize().into()),
    })
}

/// Reports `(done, total)` bytes at most every [`PROGRESS_INTERVAL`], and at
/// the start and the end.
struct Throttle<F: FnMut(u64, u64)> {
    report: F,
    done: u64,
    total: u64,
    last: Instant,
}

impl<F: FnMut(u64, u64)> Throttle<F> {
    fn new(total: u64, mut report: F) -> Self {
        report(0, total);
        Self {
            report,
            done: 0,
            total,
            last: Instant::now(),
        }
    }

    fn add(&mut self, bytes: u64) {
        self.done = self.done.saturating_add(bytes);
        if self.last.elapsed() >= PROGRESS_INTERVAL {
            self.last = Instant::now();
            (self.report)(self.done.min(self.total), self.total);
        }
    }

    fn end(mut self) {
        (self.report)(self.total, self.total);
    }
}

/// The size and SHA-256 of each of `files` (paths from `tree`, `/`-separated)
/// as they are on disk now. `on_progress(done, total)` counts bytes read.
///
/// # Errors
///
/// Any file that can't be read, annotated with its path.
pub fn hash_files(
    tree: &Path,
    files: &BTreeSet<String>,
    on_progress: impl FnMut(u64, u64),
) -> io::Result<BTreeMap<String, FileHash>> {
    let paths: Vec<(&String, PathBuf)> = files.iter().map(|f| (f, join(tree, f))).collect();
    let mut total = 0u64;
    for (_, path) in &paths {
        let meta = fs::metadata(path).map_err(|e| crate::fs_util::annotate(e, "read", path))?;
        total = total.saturating_add(meta.len());
    }
    let mut progress = Throttle::new(total, on_progress);
    let mut buffer = vec![0u8; BUFFER];
    let mut out = BTreeMap::new();
    for (key, path) in paths {
        let hash = hash_file(&path, &mut buffer, &mut |n| progress.add(n))
            .map_err(|e| crate::fs_util::annotate(e, "read", &path))?;
        out.insert(key.clone(), hash);
    }
    progress.end();
    Ok(out)
}

/// `relative` (`/`-separated) under `tree`.
fn join(tree: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(tree.to_path_buf(), |p, c| p.join(c))
}

/// How a file of a built tree differs from PG's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Difference {
    /// PG lists it; the tree does not have it.
    Missing(String),
    /// The tree has it; PG does not list it.
    Extra(String),
    /// Both have it, with another size or digest.
    Changed(String),
}

impl Difference {
    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::Missing(p) | Self::Extra(p) | Self::Changed(p) => p,
        }
    }
}

/// Compare the hashes of a freshly built tree (`staged`, its record's
/// [`BuildRecord::hashes`]) with PG's list. Paths are matched without regard
/// to ASCII case, as the game finds them on Windows. The launcher's own
/// markers ([`super::record::LAUNCHER_MARKERS`]) count on neither side.
/// Empty when they agree.
#[must_use]
pub fn compare(staged: &BTreeMap<String, FileHash>, list: &TreeList) -> Vec<Difference> {
    let listed: HashMap<String, (&String, &FileHash)> = list
        .files
        .iter()
        .filter(|(p, _)| !is_launcher_marker(p))
        .map(|(p, h)| (p.to_ascii_lowercase(), (p, h)))
        .collect();
    let built: HashMap<String, &FileHash> = staged
        .iter()
        .filter(|(p, _)| !is_launcher_marker(p))
        .map(|(p, h)| (p.to_ascii_lowercase(), h))
        .collect();
    let mut out: Vec<Difference> = list
        .files
        .keys()
        .filter(|p| !is_launcher_marker(p))
        .filter(|p| !built.contains_key(&p.to_ascii_lowercase()))
        .map(|p| Difference::Missing(p.clone()))
        .collect();
    for (path, hash) in staged.iter().filter(|(p, _)| !is_launcher_marker(p)) {
        match listed.get(&path.to_ascii_lowercase()) {
            None => out.push(Difference::Extra(path.clone())),
            Some((_, want)) if *want != hash => out.push(Difference::Changed(path.clone())),
            Some(_) => {}
        }
    }
    out
}

/// One sentence naming up to [`NAMED`] of `differences`, for a refusal.
#[must_use]
pub fn describe(differences: &[Difference]) -> String {
    let named: Vec<String> = differences
        .iter()
        .take(NAMED)
        .map(|d| match d {
            Difference::Missing(p) => format!("{} is missing", windows_path(p)),
            Difference::Extra(p) => format!("{} should not be there", windows_path(p)),
            Difference::Changed(p) => format!("{} has other bytes", windows_path(p)),
        })
        .collect();
    let more = differences.len().saturating_sub(NAMED);
    if more > 0 {
        format!("{} and {more} more", named.join(", "))
    } else {
        named.join(", ")
    }
}

/// `path` as Windows spells it (`System\Core.dll`).
#[must_use]
pub fn windows_path(path: &str) -> String {
    path.replace('/', "\\")
}

/// What [`check_installed`] found in the game's own files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameCheck {
    /// The tree's record holds the hashes of its files. `false` for a tree
    /// built by a launcher before they were recorded.
    pub recorded: bool,
    /// Files compared: those of [`super::record::REWRITTEN_FILES`] are not.
    pub checked: usize,
    /// Files of the build the tree does not have, sorted.
    pub missing: Vec<String>,
    /// Files of the build the tree has with another size or bytes, sorted.
    pub changed: Vec<String>,
}

impl GameCheck {
    /// Whether every file checked is as built.
    #[must_use]
    pub fn intact(&self) -> bool {
        self.missing.is_empty() && self.changed.is_empty()
    }
}

/// Read the installed tree at `game`, whose record is `record`, and name
/// every file of its build that is missing or differs: from the record's
/// [`BuildRecord::hashes`], and from PG's `list` for the build when one is
/// given (a file either names counts). Files neither names are the
/// player's and are not read, and so are the recorded files the game or the
/// player rewrites ([`is_rewritten`]), changed or missing. A file with
/// another size than expected is not hashed. `on_progress(done, total)` counts bytes read.
///
/// The record's paths are checked first ([`check_record_paths`]), and each
/// file is reached without following a link ([`plain_file`]), so nothing
/// outside the game folder is ever read.
///
/// # Errors
///
/// [`GameCheckError::BadRecord`] before anything is read;
/// [`GameCheckError::Linked`] for a folder or file on the way that is a
/// link or junction; [`GameCheckError::Io`] for a file that can't be read.
pub fn check_installed(
    game: &Path,
    record: &BuildRecord,
    list: Option<&TreeList>,
    on_progress: impl FnMut(u64, u64),
) -> Result<GameCheck, GameCheckError> {
    check_record_paths(record)?;
    // Each file once, by lower-cased path, with what each source expects.
    let mut expected: BTreeMap<String, (String, Vec<FileHash>)> = BTreeMap::new();
    let sources = record
        .hashes
        .iter()
        .chain(list.into_iter().flat_map(|l| l.files.iter()));
    // The launcher's own markers are not the game's files: never read nor
    // reported (a record written before they were left out may name one).
    // Nor are the recorded files the game or the player rewrites: changed or
    // missing, they are the player's. Only an installed tree skips them; a
    // freshly built one is compared whole ([`compare`]).
    for (path, hash) in sources.filter(|(p, _)| !is_launcher_marker(p) && !is_rewritten(p)) {
        expected
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| (path.clone(), Vec::new()))
            .1
            .push(*hash);
    }
    let total = expected
        .values()
        .map(|(_, hashes)| hashes.first().map_or(0, |h| h.size_bytes))
        .fold(0u64, u64::saturating_add);
    let mut progress = Throttle::new(total, on_progress);
    let mut buffer = vec![0u8; BUFFER];
    let mut out = GameCheck {
        recorded: !record.hashes.is_empty(),
        checked: expected.len(),
        ..GameCheck::default()
    };
    for (path, hashes) in expected.into_values() {
        let Some(file) = plain_file(game, &path)? else {
            out.missing.push(path);
            continue;
        };
        let len = fs::symlink_metadata(&file)
            .map_err(|e| crate::fs_util::annotate(e, "read", &file))?
            .len();
        if hashes.iter().any(|h| h.size_bytes != len) {
            progress.add(hashes[0].size_bytes);
            out.changed.push(path);
            continue;
        }
        let hash = hash_file(&file, &mut buffer, &mut |n| progress.add(n))
            .map_err(|e| crate::fs_util::annotate(e, "read", &file))?;
        if hashes.iter().any(|h| *h != hash) {
            out.changed.push(path);
        }
    }
    progress.end();
    Ok(out)
}

/// The file at `relative` (`/`-separated plain names, see [`check_path`])
/// in the folder `tree`, each part spelled any way, reached without
/// following a link: `None` when there is no file there (a folder where it
/// belongs counts as none).
///
/// Every folder on the way and the file itself are looked at without
/// following them ([`fs::symlink_metadata`]); a link or, on Windows, a
/// junction among them stops the walk. Each is looked at right before it is
/// used: one swapped for a link in that moment is not caught, as in
/// [`super::links`].
///
/// # Errors
///
/// [`GameCheckError::Linked`] naming the first link on the way, `tree`
/// itself included; [`GameCheckError::Io`] for a folder that can't be read.
pub fn plain_file(tree: &Path, relative: &str) -> Result<Option<PathBuf>, GameCheckError> {
    if fs::symlink_metadata(tree)
        .map_err(|e| crate::fs_util::annotate(e, "read folder", tree))?
        .file_type()
        .is_symlink()
    {
        return Err(GameCheckError::Linked(tree.to_path_buf()));
    }
    let parts: Vec<&str> = relative.split('/').collect();
    let mut at = tree.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        let Some(next) = child(&at, part)? else {
            return Ok(None);
        };
        let kind = fs::symlink_metadata(&next)
            .map_err(|e| crate::fs_util::annotate(e, "read", &next))?
            .file_type();
        if kind.is_symlink() {
            return Err(GameCheckError::Linked(next));
        }
        let last = i + 1 == parts.len();
        match (last, kind.is_dir(), kind.is_file()) {
            (false, true, _) | (true, _, true) => at = next,
            _ => return Ok(None),
        }
    }
    Ok(Some(at))
}

/// The entry `name` of the folder `dir`, as spelled on disk: the exact name
/// when it is there, else one spelled otherwise ignoring ASCII case. Never
/// follows a link.
fn child(dir: &Path, name: &str) -> Result<Option<PathBuf>, GameCheckError> {
    let exact = dir.join(name);
    match fs::symlink_metadata(&exact) {
        Ok(_) => return Ok(Some(exact)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(crate::fs_util::annotate(e, "read", &exact).into()),
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(crate::fs_util::annotate(e, "read folder", dir).into()),
    };
    Ok(entries
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
        .map(|e| e.path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(size: u64, fill: u8) -> FileHash {
        FileHash {
            size_bytes: size,
            sha256: Sha256Digest::from_bytes([fill; 32]),
        }
    }

    fn digest_of(bytes: &[u8]) -> Sha256Digest {
        Sha256Digest::from_bytes(Sha256::digest(bytes).into())
    }

    fn patch() -> Sha256Digest {
        Sha256Digest::from_bytes([2; 32])
    }

    fn build() -> ListedBuild<'static> {
        ListedBuild {
            tag: "v469f-rc7",
            arch: Arch::WindowsAmd64,
            patch_sha256: patch(),
        }
    }

    fn doc(files: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "schema": 1,
            "tag": "v469f-rc7",
            "arch": "windows_amd64",
            "patch_sha256": patch().to_string(),
            "image_sha256": APPROVED_IMAGE,
            "files": files,
        })
    }

    fn file(path: &str, size: u64, fill: u8) -> serde_json::Value {
        serde_json::json!({
            "path": path,
            "size_bytes": size,
            "sha256": Sha256Digest::from_bytes([fill; 32]).to_string(),
        })
    }

    fn listed(value: &serde_json::Value) -> Result<TreeList, TreeListError> {
        let bytes = serde_json::to_vec(value).unwrap();
        let descriptor = Artifact {
            url: "https://launcher.test/ut99/tree/v469f-rc7/windows_amd64/x.json".into(),
            sha256: digest_of(&bytes),
            size_bytes: bytes.len() as u64,
        };
        verify_list(&descriptor, &bytes, &build())
    }

    fn good() -> serde_json::Value {
        doc(serde_json::json!([
            file("Maps/CTF-Face.unr", 10, 1),
            file("System/Core.dll", 20, 2),
            file("System/UnrealTournament.exe", 30, 3),
        ]))
    }

    #[test]
    fn a_good_list_reads_with_every_file() {
        let list = listed(&good()).unwrap();
        assert_eq!(list.files.len(), 3);
        assert_eq!(list.files["System/Core.dll"], hash(20, 2));
    }

    #[test]
    fn a_list_for_another_build_architecture_or_patch_is_refused() {
        for (key, value) in [
            ("tag", serde_json::json!("v469f-rc8")),
            ("arch", serde_json::json!("windows_x86")),
            (
                "patch_sha256",
                serde_json::json!(Sha256Digest::from_bytes([9; 32]).to_string()),
            ),
        ] {
            let mut d = good();
            d[key] = value;
            assert!(
                matches!(listed(&d), Err(TreeListError::OtherBuild(_))),
                "{key}"
            );
        }
        let mut d = good();
        d["image_sha256"] = serde_json::json!(Sha256Digest::from_bytes([9; 32]).to_string());
        assert!(matches!(listed(&d), Err(TreeListError::Refused { .. })));
    }

    #[test]
    fn unsafe_unsorted_doubled_or_oversized_entries_refuse_the_whole_list() {
        let exe = file("System/UnrealTournament.exe", 30, 3);
        for files in [
            serde_json::json!([file("../System/Core.dll", 1, 1), exe.clone()]),
            serde_json::json!([file("/System/Core.dll", 1, 1), exe.clone()]),
            serde_json::json!([file("System\\Core.dll", 1, 1), exe.clone()]),
            serde_json::json!([file("System//Core.dll", 1, 1), exe.clone()]),
            serde_json::json!([file("C:/Core.dll", 1, 1), exe.clone()]),
            serde_json::json!([exe.clone(), file("Maps/A.unr", 1, 1)]),
            serde_json::json!([file("SYSTEM/UnrealTournament.exe", 1, 1), exe.clone()]),
            serde_json::json!([exe.clone(), exe.clone()]),
            serde_json::json!([file("launcher-build.json", 1, 1), exe.clone()]),
            serde_json::json!([file(".made-by-the-launcher", 1, 1), exe.clone()]),
            serde_json::json!([file("Maps/A.unr", MAX_FILE_BYTES + 1, 1), exe.clone()]),
            serde_json::json!([file("Maps/A.unr", 1, 1)]),
            serde_json::json!([]),
        ] {
            assert!(
                matches!(
                    listed(&doc(files.clone())),
                    Err(TreeListError::Refused { .. })
                ),
                "{files}"
            );
        }
        let mut extra = good();
        extra["note"] = serde_json::json!("x");
        assert!(matches!(listed(&extra), Err(TreeListError::Unreadable(_))));
    }

    #[test]
    fn bytes_that_are_not_the_signed_list_are_refused() {
        let bytes = serde_json::to_vec(&good()).unwrap();
        let descriptor = Artifact {
            url: "https://launcher.test/x.json".into(),
            sha256: digest_of(&bytes),
            size_bytes: bytes.len() as u64,
        };
        let mut other = bytes.clone();
        let last = other.len() - 2;
        other[last] = b' ';
        assert!(matches!(
            verify_list(&descriptor, &other, &build()),
            Err(TreeListError::DigestMismatch)
        ));
        assert!(matches!(
            verify_list(&descriptor, &bytes[..bytes.len() - 1], &build()),
            Err(TreeListError::SizeMismatch { .. })
        ));
        let mut longer = bytes.clone();
        longer.push(b' ');
        assert!(matches!(
            verify_list(&descriptor, &longer, &build()),
            Err(TreeListError::TooLarge { .. })
        ));
        let huge = Artifact {
            size_bytes: MAX_LIST_BYTES + 1,
            ..descriptor
        };
        assert!(matches!(
            download_limit(&huge),
            Err(TreeListError::TooLarge { .. })
        ));
    }

    #[test]
    fn a_built_tree_is_compared_file_by_file_ignoring_case() {
        let list = listed(&good()).unwrap();
        let mut staged: BTreeMap<String, FileHash> = list.files.clone();
        assert!(compare(&staged, &list).is_empty());
        // The same file spelled otherwise is the same file.
        let face = staged.remove("Maps/CTF-Face.unr").unwrap();
        staged.insert("maps/ctf-face.unr".into(), face);
        assert!(compare(&staged, &list).is_empty());

        staged.remove("System/Core.dll");
        staged.insert("System/Extra.u".into(), hash(1, 7));
        staged.insert("System/UnrealTournament.exe".into(), hash(30, 4));
        let found = compare(&staged, &list);
        assert_eq!(
            found,
            [
                Difference::Missing("System/Core.dll".into()),
                Difference::Extra("System/Extra.u".into()),
                Difference::Changed("System/UnrealTournament.exe".into()),
            ]
        );
        assert_eq!(
            describe(&found),
            "System\\Core.dll is missing, System\\Extra.u should not be there, System\\UnrealTournament.exe has other bytes"
        );
        let mut more = found.clone();
        more.push(Difference::Missing("Maps/A.unr".into()));
        assert!(describe(&more).ends_with(" and 1 more"));
    }

    fn record_of(game: &Path, files: &[&str]) -> BuildRecord {
        let files: BTreeSet<String> = files.iter().map(|f| (*f).to_string()).collect();
        let hashes = hash_files(game, &files, |_, _| {}).unwrap();
        BuildRecord {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
            sha256: patch(),
            files,
            hashes,
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
    }

    #[test]
    fn the_installed_tree_names_missing_and_changed_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        fs::create_dir_all(game.join("System")).unwrap();
        fs::create_dir_all(game.join("Maps")).unwrap();
        fs::write(game.join("System/Core.dll"), b"core").unwrap();
        fs::write(game.join("System/Engine.dll"), b"engine").unwrap();
        fs::write(game.join("Maps/CTF-Face.unr"), b"face").unwrap();
        let record = record_of(
            game,
            &["System/Core.dll", "System/Engine.dll", "Maps/CTF-Face.unr"],
        );
        let seen = std::cell::RefCell::new(Vec::new());
        let ok =
            check_installed(game, &record, None, |d, t| seen.borrow_mut().push((d, t))).unwrap();
        assert!(ok.intact() && ok.recorded);
        assert_eq!(ok.checked, 3);
        assert_eq!(seen.borrow().last(), Some(&(14, 14)));

        // The player's own file is never looked at.
        fs::write(game.join("System/User.ini"), b"mine").unwrap();
        fs::remove_file(game.join("System/Engine.dll")).unwrap();
        // Same size, other bytes; and another size.
        fs::write(game.join("System/Core.dll"), b"CORE").unwrap();
        fs::write(game.join("Maps/CTF-Face.unr"), b"longer face").unwrap();
        let found = check_installed(game, &record, None, |_, _| {}).unwrap();
        assert_eq!(found.missing, ["System/Engine.dll"]);
        assert_eq!(found.changed, ["Maps/CTF-Face.unr", "System/Core.dll"]);
    }

    #[test]
    fn the_published_list_counts_too_and_a_record_without_hashes_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        fs::create_dir_all(game.join("System")).unwrap();
        fs::write(game.join("System/Core.dll"), b"core").unwrap();
        let mut record = record_of(game, &["System/Core.dll"]);
        record.hashes.clear();
        let list = TreeList {
            files: [
                ("System/Core.dll".to_string(), hash(4, 1)),
                ("System/Gone.dll".to_string(), hash(4, 1)),
            ]
            .into(),
        };
        let found = check_installed(game, &record, Some(&list), |_, _| {}).unwrap();
        assert!(!found.recorded);
        assert_eq!(found.missing, ["System/Gone.dll"]);
        assert_eq!(found.changed, ["System/Core.dll"]);
        let none = check_installed(game, &record, None, |_, _| {}).unwrap();
        assert_eq!((none.recorded, none.checked), (false, 0));
    }

    #[test]
    fn a_record_naming_a_path_out_of_the_game_folder_is_refused_before_anything_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir_all(game.join("System")).unwrap();
        fs::create_dir_all(dir.path().join("outside")).unwrap();
        fs::write(dir.path().join("outside/file"), b"secret").unwrap();
        fs::write(game.join("System/Core.dll"), b"core").unwrap();
        for bad in [
            "../outside/file",
            "System/../../outside/file",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "System\\Core.dll",
            "System/CON.dll",
            "System/Core.dll.",
            "System/NUL.u",
        ] {
            let mut record = record_of(&game, &["System/Core.dll"]);
            record.hashes.insert(bad.to_string(), hash(6, 1));
            let read = std::cell::Cell::new(false);
            let err = check_installed(&game, &record, None, |_, _| read.set(true)).unwrap_err();
            assert!(
                matches!(err, GameCheckError::BadRecord { ref path, .. } if path == bad),
                "{bad}: {err}"
            );
            assert!(!read.get(), "{bad}: nothing is read");
        }
        // The same path twice under another spelling.
        let mut record = record_of(&game, &["System/Core.dll"]);
        record.hashes.insert("system/core.dll".into(), hash(4, 1));
        assert!(matches!(
            check_installed(&game, &record, None, |_, _| {}),
            Err(GameCheckError::BadRecord { .. })
        ));
        assert!(err_text_names_reinstall(&record));
    }

    fn err_text_names_reinstall(record: &BuildRecord) -> bool {
        check_record_paths(record)
            .unwrap_err()
            .to_string()
            .contains("click Clean reinstall")
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_or_file_linked_out_of_the_game_folder_stops_the_check() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        let outside = dir.path().join("outside");
        fs::create_dir_all(game.join("Maps")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("Core.dll"), b"core").unwrap();
        fs::write(game.join("Maps/CTF-Face.unr"), b"face").unwrap();
        let record = record_of(&game, &["Maps/CTF-Face.unr"]);
        let record = BuildRecord {
            hashes: record
                .hashes
                .into_iter()
                .chain([("System/Core.dll".to_string(), hash(4, 1))])
                .collect(),
            ..record
        };

        // A managed folder that is a link to another place.
        symlink(&outside, game.join("System")).unwrap();
        let err = check_installed(&game, &record, None, |_, _| {}).unwrap_err();
        assert!(
            matches!(&err, GameCheckError::Linked(p) if *p == game.join("System")),
            "{err}"
        );
        assert!(err.to_string().contains("does not read through"), "{err}");

        // A plain folder holding a file that is a link to another place.
        fs::remove_file(game.join("System")).unwrap();
        fs::create_dir_all(game.join("System")).unwrap();
        symlink(outside.join("Core.dll"), game.join("System/Core.dll")).unwrap();
        let err = check_installed(&game, &record, None, |_, _| {}).unwrap_err();
        assert!(
            matches!(&err, GameCheckError::Linked(p) if *p == game.join("System/Core.dll")),
            "{err}"
        );

        // The game folder itself.
        let linked_game = dir.path().join("linked-game");
        symlink(&game, &linked_game).unwrap();
        assert!(matches!(
            check_installed(&linked_game, &record, None, |_, _| {}),
            Err(GameCheckError::Linked(_))
        ));
    }

    /// The staging sentinel is in the tree and may be named by a record
    /// written before markers were left out of the hashes: Verify neither
    /// reads nor reports it.
    #[test]
    fn verify_skips_only_the_files_the_game_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        let recorded = [
            "System/Core.dll",
            "System/UnrealEd.ini",
            "System/mplaynow.ini",
            "System/Default.ini",
            "System/DefUser.ini",
            "Maps/UnrealEd.ini",
        ];
        for f in recorded {
            fs::create_dir_all(game.join(f).parent().unwrap()).unwrap();
            fs::write(game.join(f), f.as_bytes()).unwrap();
        }
        let record = record_of(game, &recorded);
        let list = TreeList {
            files: record.hashes.clone(),
        };
        // Before the switch every listed entry still counts.
        let mut fewer = record.hashes.clone();
        fewer.remove("System/UnrealEd.ini");
        assert_eq!(
            compare(&fewer, &list),
            [Difference::Missing("System/UnrealEd.ini".into())]
        );
        // The game appends its window position on exit; the other one is
        // deleted.
        let mut edited = fs::read(game.join("System/UnrealEd.ini")).unwrap();
        edited.extend_from_slice(b"[GameLog]\r\nX=0\r\nY=0\r\nW=512\r\nH=384\r\n");
        fs::write(game.join("System/UnrealEd.ini"), edited).unwrap();
        fs::remove_file(game.join("System/mplaynow.ini")).unwrap();
        for given in [None, Some(&list)] {
            let found = check_installed(game, &record, given, |_, _| {}).unwrap();
            assert!(found.intact(), "{found:?}");
            assert_eq!(found.checked, 4);
        }
        // Every other recorded file is still compared, a same-named one in
        // another folder too.
        for f in [
            "System/Core.dll",
            "System/Default.ini",
            "System/DefUser.ini",
            "Maps/UnrealEd.ini",
        ] {
            fs::write(game.join(f), b"other").unwrap();
        }
        let found = check_installed(game, &record, Some(&list), |_, _| {}).unwrap();
        assert_eq!(
            found.changed,
            [
                "Maps/UnrealEd.ini",
                "System/Core.dll",
                "System/Default.ini",
                "System/DefUser.ini"
            ]
        );
        assert_eq!(found.checked, 4);
    }

    #[test]
    fn verify_says_nothing_about_the_launchers_own_markers() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        fs::create_dir_all(game.join("System")).unwrap();
        fs::write(game.join("System/Core.dll"), b"core").unwrap();
        fs::write(game.join(".made-by-the-launcher"), b"this build's nonce").unwrap();
        let mut record = record_of(game, &["System/Core.dll"]);
        record.files.insert(".made-by-the-launcher".into());
        // Another build's nonce, as recorded by an older launcher.
        record
            .hashes
            .insert(".made-by-the-launcher".into(), hash(17, 9));
        let found = check_installed(game, &record, None, |_, _| {}).unwrap();
        assert!(found.intact(), "{found:?}");
        assert_eq!(found.checked, 1);
        // On either side of a comparison it counts as nothing too.
        let list = TreeList {
            files: [
                (
                    "System/Core.dll".to_string(),
                    record.hashes["System/Core.dll"],
                ),
                ("launcher-build.json".to_string(), hash(3, 3)),
            ]
            .into(),
        };
        assert!(compare(&record.hashes, &list).is_empty());
    }
}
