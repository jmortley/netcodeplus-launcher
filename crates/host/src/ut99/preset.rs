//! Writing PG's settings preset into a newly built game tree.
//!
//! The preset is a zip the signed manifest names for a build
//! ([`ncp_manifest::ut99::Build::preset`]): the game's
//! `System/UnrealTournament.ini`, `System/User.ini` and
//! `System/InstaGibPlus.ini`, plus any texture (`Textures/*.utx`) or sound
//! (`Sounds/*.uax`) package those files name that neither the CD image nor
//! the patch has. Written into a new install before its first start, it means
//! the game never shows its first-run window (which asks for a renderer) and
//! starts with PG's settings.
//!
//! It is written only into the tree of a first install. Its files are not
//! listed in the tree's [`BuildRecord::files`]: from then on they are the
//! player's, so a later build switch carries them over like any setting the
//! player changed, and no update ever writes the preset again.
//!
//! [`apply`] trusts nothing in the archive beyond its digest. Every entry is
//! checked before anything is written, and one entry that breaks a rule fails
//! the whole apply:
//!
//! - files only, each directly in `System`, `Textures` or `Sounds` (one
//!   level, `/` as the only separator), with the extension that folder takes
//!   (`.ini`, `.utx`, `.uax`);
//! - a plain file name: letters, digits, `_` and `-`, one dot before the
//!   extension, at most [`MAX_NAME_LEN`] characters, not a Windows device
//!   name; the crate's zip-slip guard runs on every name as well;
//! - Deflate (or Store), no name twice, at most [`MAX_ENTRIES`] entries and
//!   [`MAX_TOTAL_BYTES`] unpacked.
//!
//! A file the tree already has (compared without regard to ASCII case, as
//! Windows does) is never replaced; it is reported as skipped. Each file is
//! written to a temporary file in its folder, flushed, and moved into place
//! with a move that refuses to replace anything, so a crash leaves either no
//! file or the whole file.
//!
//! The one exception is [`reset_file`], run only when the player asks to put
//! one settings file back to PG's: it replaces that one file in an installed
//! game, after a settings backup when the player wants one ([`super::backup`]). First it places every package of
//! the preset the game does not have yet, so the new file never names a
//! package that is missing; a package already there is never replaced.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ncp_manifest::Sha256Digest;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempPath};
use thiserror::Error;
use zip::CompressionMethod;

use super::boundary::Closed;
use super::commit;
use super::record::{BuildRecord, RECORD_FILE};
use super::tune::{self, PcSettings, TuneError};
use crate::zip_safety::{is_safe_entry, joined_is_within};

/// Most entries a preset may have. The preset is three ini files and a
/// handful of packages.
pub const MAX_ENTRIES: usize = 64;

/// Most bytes a preset may unpack to, all entries together.
pub const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

/// Longest file name a preset entry may have, extension included.
pub const MAX_NAME_LEN: usize = 64;

/// The folders an entry may be in, each with the one extension it takes.
const FOLDERS: [(&str, &str); 3] = [("System", "ini"), ("Textures", "utx"), ("Sounds", "uax")];

/// The game's main settings file, relative to the tree's root.
pub const GAME_INI: &str = "System/UnrealTournament.ini";

/// Windows device names, which can't be used as a file name with any
/// extension.
const DEVICE_NAMES: [&str; 6] = ["con", "prn", "aux", "nul", "conin$", "conout$"];

/// Why a preset could not be written. Nothing is written for any error found
/// while checking the archive ([`Self::Digest`], [`Self::Refused`],
/// [`Self::TooManyEntries`], [`Self::TooLarge`], and [`Self::Zip`] while
/// reading its directory); the others can come after some files are in place.
#[derive(Debug, Error)]
pub enum PresetError {
    /// The archive on disk is not the one the signed manifest names.
    #[error("the settings preset does not match the signed manifest (SHA-256 {actual}, expected {expected})")]
    Digest {
        /// The digest the manifest names.
        expected: Sha256Digest,
        /// The digest of the file on disk.
        actual: Sha256Digest,
    },

    /// The archive could not be opened or read.
    #[error("could not read the settings preset {}: {source}", path.display())]
    Zip {
        /// The archive.
        path: PathBuf,
        /// What the `zip` crate found wrong.
        #[source]
        source: zip::result::ZipError,
    },

    /// An entry that breaks one of the rules in the
    /// [module documentation](self).
    #[error("{entry:?} in the settings preset is not allowed: {reason}")]
    Refused {
        /// The entry's name.
        entry: String,
        /// Which rule it breaks.
        reason: &'static str,
    },

    /// More than [`MAX_ENTRIES`] entries.
    #[error("the settings preset has {count} entries; at most {max} are allowed")]
    TooManyEntries {
        /// How many the archive has.
        count: usize,
        /// The cap.
        max: usize,
    },

    /// More than [`MAX_TOTAL_BYTES`] unpacked.
    #[error("the settings preset unpacks to more than {max} bytes")]
    TooLarge {
        /// The cap.
        max: u64,
    },

    /// An entry whose data is not as long as its header says.
    #[error("{entry:?} in the settings preset does not hold the size it declares")]
    SizeMismatch {
        /// The entry's name.
        entry: String,
    },

    /// A filesystem step failed.
    #[error("{action} {}: {source}", path.display())]
    Io {
        /// The step that failed.
        action: &'static str,
        /// The file it failed on.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },

    /// The preset has no such settings file ([`reset_file`]).
    #[error("the settings preset has no {file}")]
    Missing {
        /// The file, relative to the game folder.
        file: String,
    },

    /// This PC's values could not be written into [`GAME_INI`]
    /// ([`tune::pc_edits`]).
    #[error("could not write this PC's settings: {0}")]
    Tune(#[from] TuneError),
    /// The settings file in use is a link or junction: nothing is read
    /// through it, backed up or replaced.
    #[error("{file} in the game's System folder is a link to a file somewhere else, so nothing was changed. Put the file itself there in place of the link, then click Restore PG's {file} again.")]
    Linked {
        /// The settings file's name.
        file: String,
    },
    /// The settings file in use was made or changed while Restore ran: it
    /// is left as it is.
    #[error("{file} changed while Restore ran, so it was left as it is. Click Restore PG's {file} again.")]
    Changed {
        /// The settings file's name.
        file: String,
    },
    /// The settings backup taken first failed or found too little disk
    /// space: nothing was changed. The sentence says why.
    #[error("{0}")]
    Backup(String),
}

/// Whether `path` is a link or junction, looked at without following it.
fn is_link(path: &Path) -> Result<bool, PresetError> {
    super::links::kind(path)
        .map(|kind| kind == super::links::Kind::Link)
        .map_err(io_error("read", path))
}

/// What [`apply`] did, by `/`-separated paths relative to the tree's root,
/// spelled as on disk, in archive order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Files written.
    pub written: Vec<String>,
    /// Files the tree already had, left as they were.
    pub skipped: Vec<String>,
}

/// The caps [`apply`] enforces; smaller in tests.
#[derive(Debug, Clone, Copy)]
struct Limits {
    entries: usize,
    bytes: u64,
}

const LIMITS: Limits = Limits {
    entries: MAX_ENTRIES,
    bytes: MAX_TOTAL_BYTES,
};

/// One checked entry, to write.
#[derive(Debug)]
struct Planned {
    index: usize,
    name: String,
    folder: usize,
    file: String,
    size: u64,
}

/// Write the preset at `archive` into the tree at `tree`, as described in the
/// [module documentation](self). `sha256` is the digest the signed manifest
/// names; the file is hashed again here, so what was verified after the
/// download is what is unpacked.
///
/// # Errors
///
/// [`PresetError::Digest`] for another file, [`PresetError::Zip`] for one
/// that is not a readable zip, [`PresetError::Refused`],
/// [`PresetError::TooManyEntries`] and [`PresetError::TooLarge`] for an
/// archive that breaks a rule, all before anything is written;
/// [`PresetError::SizeMismatch`] and [`PresetError::Io`] while writing.
pub fn apply(archive: &Path, sha256: &Sha256Digest, tree: &Path) -> Result<Applied, PresetError> {
    apply_with(archive, sha256, tree, LIMITS)
}

/// Write the preset into the complete, not yet switched in tree at `staging`
/// (see [`super::switch::staging_dir`]), write this PC's values `pc` into
/// [`GAME_INI`] when the preset wrote it ([`tune::pc_edits`]), and record the
/// preset's digest in the tree's [`BuildRecord::preset`]. Returns the record
/// as saved and what was written.
///
/// On any error the tree's record is removed, so the tree no longer counts as
/// complete and can never be switched in; the next install builds a new one.
///
/// # Errors
///
/// Every error of [`apply`], [`PresetError::Tune`] when this PC's values
/// can't be written, and [`PresetError::Io`] when the tree's record can't be
/// read or written.
pub fn apply_to_staged(
    staging: &Path,
    archive: &Path,
    sha256: &Sha256Digest,
    pc: &PcSettings,
) -> Result<(BuildRecord, Applied), PresetError> {
    let result = apply_to_staged_inner(staging, archive, sha256, pc);
    if result.is_err() {
        if let Err(e) = fs::remove_file(staging.join(RECORD_FILE)) {
            if e.kind() != io::ErrorKind::NotFound {
                tracing::warn!(
                    "could not remove the record of {} after a failed preset: {e}",
                    staging.display()
                );
            }
        }
    }
    result
}

fn apply_to_staged_inner(
    staging: &Path,
    archive: &Path,
    sha256: &Sha256Digest,
    pc: &PcSettings,
) -> Result<(BuildRecord, Applied), PresetError> {
    let mut record = BuildRecord::load(staging).map_err(io_error("read build record", staging))?;
    let applied = apply(archive, sha256, staging)?;
    tracing::info!(
        "settings preset written into {}: {} files, {} already there and left alone",
        staging.display(),
        applied.written.len(),
        applied.skipped.len()
    );
    let game_ini = applied
        .written
        .iter()
        .find(|path| path.eq_ignore_ascii_case(GAME_INI));
    if let Some(game_ini) = game_ini {
        write_pc_settings(&on_disk(staging, game_ini), pc)?;
    }
    // What was placed, by its final bytes: a file of the preset still
    // exactly so is the launcher's, not something the player made.
    let mut buffer = vec![0u8; 64 * 1024];
    record.placed = applied
        .written
        .iter()
        .map(|relative| {
            let path = on_disk(staging, relative);
            super::tree::hash_file(&path, &mut buffer, &mut |_| {})
                .map(|hash| (relative.clone(), hash))
                .map_err(io_error("hash a settings file", &path))
        })
        .collect::<Result<_, _>>()?;
    record.preset = Some(*sha256);
    record
        .save(staging)
        .map_err(io_error("write build record", staging))?;
    Ok((record, applied))
}

/// Write `pc` into the `UnrealTournament.ini` at `ini` (just written from the
/// preset into a tree being built or the scratch copy, never the game in
/// use) through [`tune::apply_in_build`].
fn write_pc_settings(ini: &Path, pc: &PcSettings) -> Result<(), PresetError> {
    let system = ini.parent().unwrap_or(Path::new("."));
    tune::apply_in_build(system, &tune::pc_edits(pc))?;
    Ok(())
}

/// One of the three settings files a player can put back to PG's settings
/// with [`reset_file`]. There is deliberately no "all of them".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsFile {
    /// `System/InstaGibPlus.ini`.
    InstaGibPlus,
    /// `System/UnrealTournament.ini` ([`GAME_INI`]).
    UnrealTournament,
    /// `System/User.ini`.
    User,
}

impl SettingsFile {
    /// Every settings file, in the order the tab lists them.
    pub const ALL: [Self; 3] = [Self::InstaGibPlus, Self::UnrealTournament, Self::User];

    /// Its file name in `System`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::InstaGibPlus => "InstaGibPlus.ini",
            Self::UnrealTournament => "UnrealTournament.ini",
            Self::User => "User.ini",
        }
    }

    /// The settings file named `name` (exactly as [`Self::name`] spells it).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }
}

/// What [`commit_reset`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reset {
    /// The settings backup taken first; `None` when the player wanted none.
    pub backup: Option<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// Packages of the preset the game did not have and now has, as
    /// `/`-separated paths relative to the game folder (`Textures/X.utx`).
    pub placed: Vec<String>,
    /// File names of packages of the preset the game already has with other
    /// bytes: the player's own file was kept, PG's was not placed.
    pub kept: Vec<String>,
}

/// The preset unpacked and checked for one settings file, waiting in a
/// scratch folder beside the game for [`commit_reset`]. Dropped, the scratch
/// folder is deleted.
pub struct PreparedReset {
    scratch: tempfile::TempDir,
    file: SettingsFile,
    /// The settings file in the scratch folder.
    source: PathBuf,
    /// What [`apply`] wrote there.
    written: Vec<String>,
}

/// The first half of putting the one settings file `file` of the game at
/// `tree` back to the preset's, with nothing in the game changed: the
/// preset at `archive` (checked against `sha256` and every rule of
/// [`apply`]) is unpacked into a scratch folder of the launcher's beside the
/// tree (the install root, refused when it is a link), and this PC's values
/// `pc` are written into [`GAME_INI`] there ([`tune::pc_edits`]), so the
/// file is produced the way a first install writes it.
///
/// # Errors
///
/// Every error of [`apply`], [`PresetError::Tune`], and
/// [`PresetError::Missing`] when the preset has no such file.
pub fn prepare_reset(
    archive: &Path,
    sha256: &Sha256Digest,
    tree: &Path,
    file: SettingsFile,
    pc: &PcSettings,
) -> Result<PreparedReset, PresetError> {
    let scratch_parent = tree.parent().unwrap_or(tree);
    super::links::plain_folder(scratch_parent).map_err(io_error("use folder", scratch_parent))?;
    let scratch = tempfile::Builder::new()
        .prefix(".preset-reset")
        .tempdir_in(scratch_parent)
        .map_err(io_error("create scratch folder", scratch_parent))?;
    // The scratch folder and the root, looked at right before each write
    // into the scratch folder: never through a link.
    let still = || {
        super::links::plain_below(scratch_parent, scratch.path())
            .map_err(io_error("use folder", scratch.path()))
    };
    still()?;
    let applied = apply(archive, sha256, scratch.path())?;
    let relative = format!("System/{}", file.name());
    let Some(written) = applied
        .written
        .iter()
        .find(|path| path.eq_ignore_ascii_case(&relative))
    else {
        return Err(PresetError::Missing { file: relative });
    };
    let source = on_disk(scratch.path(), written);
    if file == SettingsFile::UnrealTournament {
        still()?;
        write_pc_settings(&source, pc)?;
    }
    Ok(PreparedReset {
        file,
        source,
        written: applied.written,
        scratch,
    })
}

/// The second half, inside the boundary: replace the settings file of the
/// game in use with the one [`prepare_reset`] made.
///
/// Every package (`Textures/*.utx`, `Sounds/*.uax`) of the preset the game
/// lacks is placed first, the way [`apply`] places it, so the new file never
/// names a package that is missing. A package of that name already there is
/// never replaced: with the same bytes it is left alone, with other bytes it
/// is reported in [`Reset::kept`]. Packages the preset no longer has stay.
///
/// First, when the player wants one, a settings backup is taken
/// ([`super::backup::capture`], reason restore_pg): complete before anything
/// else is written, and refused with nothing written when the disk has too
/// little room for it. Then the packages, then the new file is staged
/// complete beside its place, and whether the game has the file is looked
/// at again. When it has (found under any spelling), the new file replaces
/// it in one step only while it still holds the bytes backed up (without a
/// backup: the bytes read right before), compared again right before every
/// try ([`commit::replace_if`]). When the game has no such file, the new one
/// is placed only where nothing is, never over a file that showed up
/// meanwhile ([`commit::place_new`]).
///
/// Every package placed and the settings file, once in, are noted in the
/// game's record as placed by the launcher with the bytes put there
/// ([`BuildRecord::note_placed`]), so a copy still exactly so stays with its
/// build; a backup and a package left as it was are never noted.
///
/// `writing` is asked once, with the backup taken first (`None`: none),
/// right before the settings file is placed or replaced; when it fails, the
/// settings file is left as it is and its sentence is the error
/// ([`PresetError::Backup`]).
///
/// # Errors
///
/// [`PresetError::Io`] while writing, [`PresetError::Changed`] when the
/// settings file changed, showed up or went while Restore ran (it is left
/// as it is). A failure while placing a package leaves the settings file
/// as it was.
pub fn commit_reset(
    inside: &Closed<'_>,
    prepared: &PreparedReset,
    backup: Option<&super::backup::Plan<'_>>,
    writing: &mut dyn FnMut(Option<&str>) -> Result<(), String>,
) -> Result<Reset, PresetError> {
    commit_reset_with(
        inside,
        prepared,
        backup,
        &mut || {},
        writing,
        &mut |from, to| fs::rename(from, to),
    )
}

/// [`commit_reset`] with `between` run right after it looked at whether the
/// game has the file, before the file is placed, and each try of the rename
/// over the file made by `rename`.
fn commit_reset_with(
    inside: &Closed<'_>,
    prepared: &PreparedReset,
    backup: Option<&super::backup::Plan<'_>>,
    between: &mut dyn FnMut(),
    writing: &mut dyn FnMut(Option<&str>) -> Result<(), String>,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<Reset, PresetError> {
    let tree = inside.game();
    let file = prepared.file;
    let existing = |system: &Folder| {
        system
            .files
            .contains(&file.name().to_ascii_lowercase())
            .then(|| spelled_in(&system.path, file.name()))
            .transpose()
    };
    let linked = |current: &Option<PathBuf>| -> Result<(), PresetError> {
        match current {
            Some(current) if is_link(current)? => Err(PresetError::Linked {
                file: file.name().to_string(),
            }),
            _ => Ok(()),
        }
    };
    // A link in its place is refused before anything is read or placed.
    linked(&existing(&Folder::open(&tree, 0)?)?)?;
    let taken = match backup {
        Some(plan) => Some(
            super::backup::capture(
                inside,
                super::backup::Reason::RestorePg {
                    file: file.name().to_string(),
                },
                plan,
                &[],
            )
            .map_err(|e| PresetError::Backup(e.to_string()))?,
        ),
        None => None,
    };
    let (backup, pruned, notes) = match &taken {
        Some(t) => (Some(t.id.clone()), t.pruned.clone(), t.notes.clone()),
        None => (None, Vec::new(), Vec::new()),
    };
    let (placed, kept) = place_packages(inside, prepared.scratch.path(), &prepared.written)?;
    let system = Folder::open(&tree, 0)?;
    let tmp = copy_to_temp(&prepared.source, &system.path)?;
    // What goes in, for the note once it is in.
    let hash = placed_hash(&prepared.source);
    // Looked at again now: the packages take a moment.
    let existing = existing(&system)?;
    linked(&existing)?;
    between();
    let changed = || PresetError::Changed {
        file: file.name().to_string(),
    };
    let note = |at: &Path| {
        let name = at.file_name().map_or_else(
            || file.name().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        if let Some(hash) = hash {
            BuildRecord::note_placed(inside, &[(format!("System/{name}"), hash)]);
        }
    };
    let Some(current) = existing else {
        // Backed up as there: it went meanwhile.
        if taken.as_ref().is_some_and(|t| t.held.bytes(file).is_some()) {
            return Err(changed());
        }
        let target = system.path.join(file.name());
        let dest = inside
            .file_at(&target)
            .map_err(io_error("place file", &target))?;
        writing(backup.as_deref()).map_err(PresetError::Backup)?;
        return match commit::place_new(inside, tmp, &dest) {
            Ok(()) => {
                note(&target);
                Ok(Reset {
                    backup,
                    pruned,
                    notes,
                    placed,
                    kept,
                })
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(changed()),
            Err(e) => Err(io_error("place file", &target)(e)),
        };
    };
    let dest = inside
        .file_at(&current)
        .map_err(io_error("place file", &current))?;
    // What the backup holds is what is replaced, at every try; without a
    // backup, what the file holds right now.
    let expected = match &taken {
        Some(t) => t.held.bytes(file).ok_or_else(changed)?.to_vec(),
        None => {
            if is_link(&current)? {
                return Err(PresetError::Linked {
                    file: file.name().to_string(),
                });
            }
            fs::read(&current).map_err(io_error("read", &current))?
        }
    };
    writing(backup.as_deref()).map_err(PresetError::Backup)?;
    match commit::replace_if_with(inside, tmp, &dest, Some(expected.as_slice()), rename) {
        Ok(()) => {}
        Err(e) if commit::is_changed(&e) => return Err(changed()),
        Err(e) => return Err(io_error("place file", &current)(e)),
    }
    note(&current);
    Ok(Reset {
        backup,
        pruned,
        notes,
        placed,
        kept,
    })
}

/// The size and digest of the file at `path`, for a note of what the
/// launcher placed; `None`, logged, when it can't be read: the file is then
/// not noted, and only ever set aside, never lost.
fn placed_hash(path: &Path) -> Option<super::record::FileHash> {
    let mut buffer = vec![0u8; 64 * 1024];
    super::tree::hash_file(path, &mut buffer, &mut |_| {})
        .map_err(|e| tracing::warn!(path = %path.display(), error = %e, "couldn't hash a file to note it"))
        .ok()
}

/// Copy every package among `written` (paths [`apply`] wrote into `scratch`)
/// that the game in use lacks into it, each through a temporary file moved
/// into place without replacing anything ([`commit::place_new`]). Returns
/// the packages placed (relative paths) and the file names of those the
/// game has with other bytes. Every package placed is noted in the game's
/// record with the bytes put there, also when a later one fails; one that
/// was there already is not.
fn place_packages(
    inside: &Closed<'_>,
    scratch: &Path,
    written: &[String],
) -> Result<(Vec<String>, Vec<String>), PresetError> {
    let mut notes = Vec::new();
    let got = place_packages_noting(inside, scratch, written, &mut notes);
    BuildRecord::note_placed(inside, &notes);
    got
}

/// [`place_packages`], each package placed added to `notes` with the size
/// and digest of its bytes.
fn place_packages_noting(
    inside: &Closed<'_>,
    scratch: &Path,
    written: &[String],
    notes: &mut Vec<(String, super::record::FileHash)>,
) -> Result<(Vec<String>, Vec<String>), PresetError> {
    let tree = inside.game();
    let tree = tree.as_path();
    let mut placed = Vec::new();
    let mut kept = Vec::new();
    let mut folders: HashMap<usize, Folder> = HashMap::new();
    for relative in written {
        let Some((folder_name, name)) = relative.split_once('/') else {
            continue;
        };
        let Some(index) = FOLDERS
            .iter()
            .position(|(f, _)| f.eq_ignore_ascii_case(folder_name))
            .filter(|&i| i != 0)
        else {
            continue;
        };
        let folder = match folders.entry(index) {
            std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(Folder::open(tree, index)?),
        };
        let source = on_disk(scratch, relative);
        let key = name.to_ascii_lowercase();
        if !folder.files.contains(&key) {
            let target = folder.path.join(name);
            let dest = inside
                .file_at(&target)
                .map_err(io_error("place file", &target))?;
            let tmp = copy_to_temp(&source, &folder.path)?;
            let hash = placed_hash(&source);
            match commit::place_new(inside, tmp, &dest) {
                Ok(()) => {
                    let at = format!("{}/{name}", folder.name);
                    notes.extend(hash.map(|h| (at.clone(), h)));
                    placed.push(at);
                    folder.files.insert(key);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    folder.files.insert(key);
                }
                Err(e) => return Err(io_error("place file", &target)(e)),
            }
        }
        let current = spelled_in(&folder.path, name)?;
        // A link there is the player's: kept, never read through.
        if is_link(&current)? || !same_bytes(&current, &source)? {
            kept.push(
                current
                    .file_name()
                    .map_or_else(|| name.to_owned(), |n| n.to_string_lossy().into_owned()),
            );
        }
    }
    Ok((placed, kept))
}

/// Whether the files at `a` and `b` hold the same bytes.
fn same_bytes(a: &Path, b: &Path) -> Result<bool, PresetError> {
    let len = |p: &Path| {
        fs::metadata(p)
            .map(|m| m.len())
            .map_err(io_error("read", p))
    };
    if len(a)? != len(b)? {
        return Ok(false);
    }
    let digest = |p: &Path| -> Result<[u8; 32], PresetError> {
        let mut file = File::open(p).map_err(io_error("open", p))?;
        let mut hasher = Sha256::new();
        io::copy(&mut file, &mut hasher).map_err(io_error("read", p))?;
        Ok(hasher.finalize().into())
    };
    Ok(digest(a)? == digest(b)?)
}

/// Copy `source` into a temporary file in `dir`, flushed to disk and closed.
fn copy_to_temp(source: &Path, dir: &Path) -> Result<TempPath, PresetError> {
    let mut tmp = NamedTempFile::new_in(dir).map_err(io_error("create temporary file", dir))?;
    let mut from = File::open(source).map_err(io_error("open", source))?;
    io::copy(&mut from, &mut tmp).map_err(io_error("write temporary file", tmp.path()))?;
    let path = tmp.path().to_path_buf();
    commit::finish(tmp).map_err(io_error("write temporary file", &path))
}

/// The path of the file `name` in `dir` as spelled on disk; it is known to
/// be there under some spelling.
fn spelled_in(dir: &Path, name: &str) -> Result<PathBuf, PresetError> {
    for entry in fs::read_dir(dir).map_err(io_error("read folder", dir))? {
        let entry = entry.map_err(io_error("read folder", dir))?;
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
        {
            return Ok(entry.path());
        }
    }
    Err(io_error("find", &dir.join(name))(
        io::ErrorKind::NotFound.into(),
    ))
}

fn apply_with(
    archive: &Path,
    sha256: &Sha256Digest,
    tree: &Path,
    limits: Limits,
) -> Result<Applied, PresetError> {
    // Checked and read through one handle ([`super::verified`]).
    let file = super::verified::open(archive, sha256)
        .map_err(io_error("open settings preset", archive))?
        .map_err(|actual| PresetError::Digest {
            expected: *sha256,
            actual,
        })?;
    let zip_error = |source| PresetError::Zip {
        path: archive.to_path_buf(),
        source,
    };
    let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;
    let planned = check(&mut zip, tree, limits).map_err(|e| match e {
        Checked::Zip(source) => zip_error(source),
        Checked::Preset(e) => e,
    })?;

    let mut applied = Applied::default();
    let mut folders: HashMap<usize, Folder> = HashMap::new();
    for p in planned {
        let folder = match folders.entry(p.folder) {
            std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(Folder::open(tree, p.folder)?),
        };
        let relative = format!("{}/{}", folder.name, p.file);
        let key = p.file.to_ascii_lowercase();
        if folder.files.contains(&key) {
            applied.skipped.push(relative);
            continue;
        }
        let target = folder.path.join(&p.file);
        let entry = zip.by_index(p.index).map_err(zip_error)?;
        let tmp = write_temp(entry, &p, &folder.path)?;
        match commit::persist_new(tmp, &target) {
            Ok(()) => applied.written.push(relative),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => applied.skipped.push(relative),
            Err(e) => return Err(io_error("place file", &target)(e)),
        }
        folder.files.insert(key);
    }
    Ok(applied)
}

/// A failure of [`check`]: the zip itself, or a rule.
enum Checked {
    Zip(zip::result::ZipError),
    Preset(PresetError),
}

impl From<PresetError> for Checked {
    fn from(e: PresetError) -> Self {
        Self::Preset(e)
    }
}

/// Check every entry against the rules, before anything is written.
fn check<R: Read + io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    tree: &Path,
    limits: Limits,
) -> Result<Vec<Planned>, Checked> {
    if zip.len() > limits.entries {
        return Err(PresetError::TooManyEntries {
            count: zip.len(),
            max: limits.entries,
        }
        .into());
    }
    let mut planned = Vec::with_capacity(zip.len());
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(Checked::Zip)?;
        let name = entry.name().map_err(Checked::Zip)?.to_string();
        let refuse = |reason| PresetError::Refused {
            entry: name.clone(),
            reason,
        };
        if entry.is_dir() {
            return Err(refuse("folders are not allowed, only files").into());
        }
        let (folder, file) = classify(&name).map_err(refuse)?;
        if joined_is_within(tree, &name).is_none() {
            return Err(refuse("the path leads out of the game folder").into());
        }
        if !matches!(
            entry.compression(),
            CompressionMethod::Deflated | CompressionMethod::Stored
        ) {
            return Err(refuse("only Deflate compression is supported").into());
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(refuse("the archive has this path twice").into());
        }
        total = total.saturating_add(entry.size());
        if total > limits.bytes {
            return Err(PresetError::TooLarge { max: limits.bytes }.into());
        }
        planned.push(Planned {
            index,
            folder,
            file: file.to_owned(),
            size: entry.size(),
            name,
        });
    }
    Ok(planned)
}

/// The folder (index into [`FOLDERS`]) and file name of the entry `name`, or
/// the rule it breaks.
fn classify(name: &str) -> Result<(usize, &str), &'static str> {
    if name.contains('\\') {
        return Err("only / may separate folders");
    }
    if !is_safe_entry(name) {
        return Err("the path leads out of the game folder or has characters a file name can't");
    }
    let mut parts = name.split('/');
    let (Some(folder), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err("files must sit directly in System, Textures or Sounds");
    };
    let Some(index) = FOLDERS
        .iter()
        .position(|(f, _)| f.eq_ignore_ascii_case(folder))
    else {
        return Err("files must sit directly in System, Textures or Sounds");
    };
    let Some((stem, extension)) = file.split_once('.') else {
        return Err("the file name has no extension");
    };
    if !extension.eq_ignore_ascii_case(FOLDERS[index].1) {
        return Err("System takes only .ini files, Textures only .utx, Sounds only .uax");
    }
    let plain = !stem.is_empty()
        && file.len() <= MAX_NAME_LEN
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !plain {
        return Err("a file name may hold only letters, digits, _ and - before its extension");
    }
    if is_device_name(stem) {
        return Err("the file name is reserved by Windows");
    }
    Ok((index, file))
}

/// Whether `stem` is a Windows device name: `CON`, `PRN`, `AUX`, `NUL`,
/// `CONIN$`, `CONOUT$`, or `COM`/`LPT` with one digit, the superscript digits
/// `¹`, `²` and `³` included (Windows reserves those too).
pub(super) fn is_device_name(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    if DEVICE_NAMES.contains(&lower.as_str()) {
        return true;
    }
    let Some(number) = lower
        .strip_prefix("com")
        .or_else(|| lower.strip_prefix("lpt"))
    else {
        return false;
    };
    let mut chars = number.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some(c), None) if c.is_ascii_digit() || matches!(c, '¹' | '²' | '³')
    )
}

/// One of [`FOLDERS`] in the tree, with the files it already holds.
struct Folder {
    /// Its name as spelled on disk.
    name: String,
    path: PathBuf,
    /// Lower-cased names of the files in it.
    files: HashSet<String>,
}

impl Folder {
    /// The folder [`FOLDERS`]`[index]` of `tree`, under any spelling it has
    /// there, created when missing.
    fn open(tree: &Path, index: usize) -> Result<Self, PresetError> {
        let wanted = FOLDERS[index].0;
        let entries = fs::read_dir(tree).map_err(io_error("read folder", tree))?;
        let mut found = None;
        for entry in entries {
            let entry = entry.map_err(io_error("read folder", tree))?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.eq_ignore_ascii_case(wanted) {
                found = Some((name, entry.path()));
                break;
            }
        }
        let (name, path) = match found {
            Some((name, path)) => (name, path),
            None => {
                let path = tree.join(wanted);
                fs::create_dir(&path).map_err(io_error("create folder", &path))?;
                (wanted.to_owned(), path)
            }
        };
        // A link or junction (or a file) of that name is not written through.
        super::links::plain_folder(&path).map_err(io_error("use folder", &path))?;
        let mut files = HashSet::new();
        for entry in fs::read_dir(&path).map_err(io_error("read folder", &path))? {
            let entry = entry.map_err(io_error("read folder", &path))?;
            files.insert(entry.file_name().to_string_lossy().to_ascii_lowercase());
        }
        Ok(Self { name, path, files })
    }
}

/// Unpack `entry` into a temporary file in `dir`, flushed to disk and closed.
fn write_temp(mut entry: impl Read, p: &Planned, dir: &Path) -> Result<TempPath, PresetError> {
    let mut tmp = NamedTempFile::new_in(dir).map_err(io_error("create temporary file", dir))?;
    // One byte past the declared size shows an entry that holds more.
    let copied = io::copy(&mut (&mut entry).take(p.size.saturating_add(1)), &mut tmp)
        .map_err(io_error("unpack settings file", tmp.path()))?;
    if copied != p.size {
        return Err(PresetError::SizeMismatch {
            entry: p.name.clone(),
        });
    }
    let path = tmp.path().to_path_buf();
    commit::finish(tmp).map_err(io_error("write temporary file", &path))
}

/// SHA-256 of the file at `path`, as the signed manifest names it.
#[cfg(test)]
fn hash_file(path: &Path) -> Result<Sha256Digest, PresetError> {
    let mut file = File::open(path).map_err(io_error("open settings preset", path))?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(io_error("read settings preset", path))?;
    Ok(Sha256Digest::from_bytes(hasher.finalize().into()))
}

/// The `/`-separated `relative` as a path under `root`.
fn on_disk(root: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(root.to_path_buf(), |p, c| p.join(c))
}

/// Map an `io::Error` to [`PresetError::Io`] for `action` on `path`.
fn io_error<'a>(
    action: &'static str,
    path: &'a Path,
) -> impl FnOnce(io::Error) -> PresetError + 'a {
    move |source| PresetError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ut99::switch::{game_dir, staging_dir, switch, SwitchError};
    use ncp_manifest::ut99::Arch;
    use std::io::Write;
    use std::time::Duration;
    use tempfile::TempDir;

    const UT_INI: &[u8] = b"[WinDrv.WindowsClient]\r\n; Fullscreen resolution.\r\nFullscreenViewportX=1920\r\nFullscreenViewportY=1080\r\nFullscreenColorBits=32\r\n\r\n[SDLDrv.SDLClient]\r\nFullscreenViewportX=1920\r\nFullscreenViewportY=1080\r\n";

    /// A zip of `entries` (name, bytes), Deflate, written to `dir`, with its
    /// digest.
    fn preset_zip(dir: &Path, entries: &[(&str, &[u8])]) -> (PathBuf, Sha256Digest) {
        let path = dir.join("preset.zip");
        let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated);
        for (name, bytes) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();
        let sha = hash_file(&path).unwrap();
        (path, sha)
    }

    fn standard_entries() -> Vec<(&'static str, &'static [u8])> {
        vec![
            ("System/UnrealTournament.ini", UT_INI),
            ("System/User.ini", b"[Engine.Input]\r\nW=MoveForward\r\n"),
            ("System/InstaGibPlus.ini", b"[ClientSettings]\r\n"),
            ("Textures/PGCross.utx", b"utx bytes"),
            ("Sounds/PGHit.uax", b"uax bytes"),
        ]
    }

    /// A temp dir holding an archive folder and an empty tree.
    fn setup() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let tree = dir.path().join("tree");
        fs::create_dir(&tree).unwrap();
        (dir, tree)
    }

    fn files_under(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for entry in fs::read_dir(root).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if entry.file_type().unwrap().is_dir() {
                out.extend(
                    files_under(&entry.path())
                        .into_iter()
                        .map(|f| format!("{name}/{f}")),
                );
            } else {
                out.push(name);
            }
        }
        out.sort();
        out
    }

    #[test]
    fn writes_every_file_byte_for_byte_into_an_empty_tree() {
        let (dir, tree) = setup();
        let (zip, sha) = preset_zip(dir.path(), &standard_entries());
        let applied = apply(&zip, &sha, &tree).unwrap();
        assert!(applied.skipped.is_empty());
        let names: Vec<&str> = standard_entries().iter().map(|(n, _)| *n).collect();
        assert_eq!(applied.written, names);
        for (name, bytes) in standard_entries() {
            assert_eq!(fs::read(on_disk(&tree, name)).unwrap(), bytes, "{name}");
        }
        // No temporary file is left behind.
        let mut expected: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        expected.sort();
        assert_eq!(files_under(&tree), expected);
    }

    #[test]
    fn existing_file_is_skipped_not_replaced_even_in_another_case() {
        let (dir, tree) = setup();
        fs::create_dir(tree.join("SYSTEM")).unwrap();
        fs::write(tree.join("SYSTEM/user.ini"), b"the player's own").unwrap();
        let (zip, sha) = preset_zip(dir.path(), &standard_entries());
        let applied = apply(&zip, &sha, &tree).unwrap();
        assert_eq!(applied.skipped, ["SYSTEM/User.ini"]);
        assert!(applied
            .written
            .contains(&"SYSTEM/UnrealTournament.ini".to_string()));
        assert_eq!(
            fs::read(tree.join("SYSTEM/user.ini")).unwrap(),
            b"the player's own"
        );
        // One folder and one `User.ini`, each in the player's spelling, read
        // from the directory so any file system tests the same thing.
        assert_eq!(spellings(&tree, "system"), ["SYSTEM"]);
        assert_eq!(spellings(&tree.join("SYSTEM"), "user.ini"), ["user.ini"]);
    }

    /// The names in `dir` equal to `name` with ASCII case ignored, as the
    /// directory spells them.
    fn spellings(dir: &Path, name: &str) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.eq_ignore_ascii_case(name))
            .collect()
    }

    /// Each archive is refused as a whole, and the tree stays empty.
    fn assert_refused(entries: &[(&str, &[u8])], limits: Limits) -> PresetError {
        let (dir, tree) = setup();
        let mut all = standard_entries();
        all.extend_from_slice(entries);
        let (zip, sha) = preset_zip(dir.path(), &all);
        let err = apply_with(&zip, &sha, &tree, limits).unwrap_err();
        assert!(
            files_under(&tree).is_empty(),
            "wrote before refusing: {err}"
        );
        assert_eq!(fs::read_dir(&tree).unwrap().count(), 0);
        err
    }

    #[test]
    fn entries_outside_the_rules_fail_the_whole_apply() {
        for bad in [
            "Maps/CTF-Face.unr",
            "System/Core.dll",
            "Textures/x.ini",
            "Sounds/x.utx",
            "System/sub/User.ini",
            "User.ini",
            "/System/User.ini",
            "../System/User.ini",
            "System/../User.ini",
            "C:/System/User.ini",
            "System\\User.ini",
            "System/User.ini.bak",
            "System/.ini",
            "System/Us er.ini",
            "System/CON.ini",
            "Sounds/lpt1.uax",
            "System/User.ini.exe",
        ] {
            let err = assert_refused(&[(bad, b"x")], LIMITS);
            assert!(
                matches!(&err, PresetError::Refused { entry, .. } if entry == bad),
                "{bad}: {err:?}"
            );
        }
    }

    #[test]
    fn a_folder_entry_or_a_name_twice_is_refused() {
        let (dir, tree) = setup();
        let path = dir.path().join("dirs.zip");
        let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
        w.add_directory("System/", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.finish().unwrap();
        let sha = hash_file(&path).unwrap();
        let err = apply(&path, &sha, &tree).unwrap_err();
        assert!(matches!(err, PresetError::Refused { .. }), "{err:?}");

        let err = assert_refused(&[("system/user.ini", b"again")], LIMITS);
        assert!(
            matches!(&err, PresetError::Refused { entry, .. } if entry == "system/user.ini"),
            "{err:?}"
        );
    }

    #[test]
    fn too_many_entries_or_bytes_fail_the_whole_apply() {
        let err = assert_refused(
            &[],
            Limits {
                entries: 4,
                bytes: MAX_TOTAL_BYTES,
            },
        );
        assert!(
            matches!(err, PresetError::TooManyEntries { count: 5, max: 4 }),
            "{err:?}"
        );
        let err = assert_refused(
            &[],
            Limits {
                entries: MAX_ENTRIES,
                bytes: 100,
            },
        );
        assert!(matches!(err, PresetError::TooLarge { max: 100 }), "{err:?}");
    }

    #[test]
    fn another_digest_fails_before_anything_is_written() {
        let (dir, tree) = setup();
        let (zip, _) = preset_zip(dir.path(), &standard_entries());
        let err = apply(&zip, &Sha256Digest::from_bytes([1; 32]), &tree).unwrap_err();
        assert!(matches!(err, PresetError::Digest { .. }), "{err:?}");
        assert_eq!(fs::read_dir(&tree).unwrap().count(), 0);
    }

    /// A PC with a `width` x `height` desktop at 60 Hz.
    fn pc(width: u32, height: u32) -> PcSettings {
        PcSettings {
            display: Some(crate::ut99::pc::Display {
                width,
                height,
                current_hz: 60,
                max_hz: 60,
            }),
        }
    }

    #[test]
    fn a_pc_value_the_preset_has_no_section_for_leaves_the_tree_unpublished() {
        let (dir, _) = setup();
        let root = dir.path().join("root");
        let staging = staged(&root);
        // A preset whose game ini has no window section to write the
        // resolution into.
        let mut entries = standard_entries();
        entries[0].1 = b"[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n";
        let (zip, sha) = preset_zip(dir.path(), &entries);
        let err = apply_to_staged(&staging, &zip, &sha, &pc(2560, 1440)).unwrap_err();
        assert!(
            matches!(err, PresetError::Tune(TuneError::MissingSection { .. })),
            "{err:?}"
        );
        assert!(!staging.join(RECORD_FILE).exists());
        assert!(crate::ut99::boundary::testing::guarded(&root, switch).is_err());
    }

    /// A complete staged tree in `root` with a record owning one program.
    fn staged(root: &Path) -> PathBuf {
        let staging = staging_dir(root);
        fs::create_dir_all(staging.join("System")).unwrap();
        fs::write(staging.join("System/UnrealTournament.exe"), b"exe").unwrap();
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([7; 32]),
            files: ["System/UnrealTournament.exe".to_string()].into(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&staging)
        .unwrap();
        staging
    }

    #[test]
    fn staged_tree_gets_the_preset_the_resolution_and_the_digest_in_its_record() {
        let (dir, _) = setup();
        let root = dir.path().join("root");
        let staging = staged(&root);
        let (zip, sha) = preset_zip(dir.path(), &standard_entries());
        let (record, applied) = apply_to_staged(&staging, &zip, &sha, &pc(3440, 1440)).unwrap();
        assert_eq!(record.preset, Some(sha));
        assert_eq!(BuildRecord::load(&staging).unwrap(), record);
        // The preset's files are the player's, not the build's.
        assert_eq!(record.files.len(), 1);
        assert_eq!(applied.written.len(), 5);
        let ini = fs::read_to_string(staging.join("System/UnrealTournament.ini")).unwrap();
        assert!(ini.contains("FullscreenViewportX=3440\r\nFullscreenViewportY=1440\r\n"));
        assert!(!ini.contains("1920"));
        // Each placed file is recorded by its final bytes, the resolution
        // edit included.
        assert_eq!(record.placed.len(), applied.written.len());
        for relative in &applied.written {
            assert!(
                record.placed_as_is(&staging, relative).unwrap(),
                "{relative}"
            );
        }
        crate::ut99::boundary::testing::guarded(&root, switch).unwrap();
        assert!(game_dir(&root).join("System/User.ini").is_file());
    }

    #[test]
    fn without_a_resolution_the_preset_value_stays() {
        let (dir, _) = setup();
        let root = dir.path().join("root");
        let staging = staged(&root);
        let (zip, sha) = preset_zip(dir.path(), &standard_entries());
        apply_to_staged(&staging, &zip, &sha, &PcSettings::default()).unwrap();
        assert_eq!(
            fs::read(staging.join("System/UnrealTournament.ini")).unwrap(),
            UT_INI
        );
    }

    #[test]
    fn a_failed_apply_leaves_the_staged_tree_unpublished() {
        for bad in [
            vec![("System/Core.dll", b"x".as_slice())],
            vec![("System/User.ini", b"x".as_slice())],
        ] {
            let (dir, _) = setup();
            let root = dir.path().join("root");
            let staging = staged(&root);
            let (zip, sha) = preset_zip(dir.path(), &bad);
            // The second case is a good archive under the wrong digest.
            let sha = if bad[0].0 == "System/User.ini" {
                Sha256Digest::from_bytes([2; 32])
            } else {
                sha
            };
            apply_to_staged(&staging, &zip, &sha, &PcSettings::default()).unwrap_err();
            assert!(!staging.join(RECORD_FILE).exists());
            assert!(!staging.join("System/User.ini").exists());
            let err = crate::ut99::boundary::testing::guarded(&root, switch).unwrap_err();
            assert!(matches!(err, SwitchError::Incoming { .. }), "{err:?}");
            assert!(!game_dir(&root).exists());
        }
    }

    /// The real preset as `just launcher-preset-build` writes it. Run with
    /// `UT99_PRESET_DIR=/tmp/pg-preset cargo test -p ncp-host real_preset --
    /// --ignored`.
    #[test]
    #[ignore = "needs a preset built by FragMath's just launcher-preset-build"]
    fn real_preset_lands_byte_identical() {
        let source = PathBuf::from(
            std::env::var("UT99_PRESET_DIR").unwrap_or_else(|_| "/tmp/pg-preset".to_string()),
        );
        let names = ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"];
        let files: Vec<(String, Vec<u8>)> = names
            .iter()
            .map(|n| (format!("System/{n}"), fs::read(source.join(n)).unwrap()))
            .collect();
        let entries: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        let (dir, tree) = setup();
        let (zip, sha) = preset_zip(dir.path(), &entries);
        let applied = apply(&zip, &sha, &tree).unwrap();
        assert!(applied.skipped.is_empty());
        for (name, bytes) in &files {
            assert_eq!(&fs::read(on_disk(&tree, name)).unwrap(), bytes, "{name}");
        }

        // This PC's values change exactly their value lines, nothing else:
        // both resolutions and the rate of every offered renderer that has
        // one (Glide's `RefreshRate=60Hz` and `OutputRate` stay).
        let ini = on_disk(&tree, GAME_INI);
        let pc = PcSettings {
            display: Some(crate::ut99::pc::Display {
                width: 2560,
                height: 1440,
                current_hz: 60,
                max_hz: 144,
            }),
        };
        write_pc_settings(&ini, &pc).unwrap();
        let before = String::from_utf8(files[0].1.clone()).unwrap();
        let after = fs::read_to_string(&ini).unwrap();
        let changed: Vec<(&str, &str)> = before
            .split("\r\n")
            .zip(after.split("\r\n"))
            .filter(|(b, a)| b != a)
            .collect();
        assert_eq!(before.len() + 4 * 2, after.len());
        assert_eq!(
            changed,
            [
                ("FullscreenViewportX=1920", "FullscreenViewportX=2560"),
                ("FullscreenViewportY=1080", "FullscreenViewportY=1440"),
                ("FullscreenViewportX=1920", "FullscreenViewportX=2560"),
                ("FullscreenViewportY=1080", "FullscreenViewportY=1440"),
                ("RefreshRate=0", "RefreshRate=144"),
                ("RefreshRate=0", "RefreshRate=144"),
                ("RefreshRate=0", "RefreshRate=144"),
                ("RefreshRate=0", "RefreshRate=144"),
            ]
        );
    }

    // ---- reset_file ----

    const STAMP: &str = "20261217-153000";

    /// An installed game at `<dir>/root/game` (with the launcher's record)
    /// with the player's own three settings files, and the standard
    /// preset. Returns (game, zip, digest).
    fn installed_game(dir: &Path) -> (PathBuf, PathBuf, Sha256Digest) {
        let game = dir.join("root").join("game");
        fs::create_dir_all(game.join("System")).unwrap();
        recorded(&game);
        for name in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
            fs::write(game.join("System").join(name), format!("mine:{name}")).unwrap();
        }
        let (zip, sha) = preset_zip(dir, &standard_entries());
        (game, zip, sha)
    }

    /// [`prepare_reset`], then [`commit_reset`] inside a test guard of the
    /// root above `tree`.
    fn reset_file(
        archive: &Path,
        sha256: &Sha256Digest,
        tree: &Path,
        file: SettingsFile,
        pc: &PcSettings,
        backup: bool,
    ) -> Result<Reset, PresetError> {
        let prepared = prepare_reset(archive, sha256, tree, file, pc)?;
        let plan = plan();
        crate::ut99::boundary::testing::guarded(tree.parent().unwrap(), |g| {
            commit_reset(g, &prepared, backup.then_some(&plan), &mut |_| Ok(()))
        })
    }

    fn unknown_space(_: &Path) -> Option<u64> {
        None
    }

    fn default_limit() -> usize {
        crate::ut99::state::DEFAULT_BACKUPS_KEPT as usize
    }

    /// A backup named [`STAMP`], the free space not looked at.
    fn plan() -> super::super::backup::Plan<'static> {
        super::super::backup::Plan {
            now: chrono::DateTime::from_timestamp(1_766_000_000, 0).unwrap(),
            stamp: STAMP,
            limit: &default_limit,
            free: &unknown_space,
            keys: None,
        }
    }

    /// The bytes of `name` in the backup [`STAMP`] of the install above `game`.
    fn backed_up(game: &Path, name: &str) -> String {
        fs::read_to_string(
            game.parent()
                .unwrap()
                .join("backups")
                .join(STAMP)
                .join("System")
                .join(name),
        )
        .unwrap()
    }

    fn mine(game: &Path, name: &str) -> String {
        fs::read_to_string(game.join("System").join(name)).unwrap()
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// `User.ini` is a link to a file outside the install, which can't be
    /// read (a read through the link would fail with another error):
    /// Restore stops at the link before reading it. Nothing is placed or
    /// backed up, and the link and the outside file stay as they were.
    #[cfg(unix)]
    #[test]
    fn reset_refuses_a_settings_file_that_is_a_link_before_reading_it() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let outside = dir.path().join("private-User.ini");
        fs::write(&outside, "private settings").unwrap();
        let at = game.join("System/User.ini");
        fs::remove_file(&at).unwrap();
        std::os::unix::fs::symlink(&outside, &at).unwrap();
        set_mode(&outside, 0o000);
        let err =
            reset_file(&zip, &sha, &game, SettingsFile::User, &pc(2560, 1440), true).unwrap_err();
        set_mode(&outside, 0o644);
        assert_eq!(
            err.to_string(),
            "User.ini in the game's System folder is a link to a file somewhere else, so nothing \
             was changed. Put the file itself there in place of the link, then click Restore \
             PG's User.ini again."
        );
        assert_eq!(fs::read_link(&at).unwrap(), outside);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "private settings");
        let system: Vec<String> = fs::read_dir(game.join("System"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("backup"))
            .collect();
        assert!(system.is_empty(), "no dated copy: {system:?}");
        assert!(
            !game.join("Textures/PGCross.utx").exists(),
            "nothing placed"
        );
    }

    /// A package of the preset's name that is a link in the game is the
    /// player's: it is kept and not read through (its target can't be read).
    #[cfg(unix)]
    #[test]
    fn reset_keeps_a_linked_package_without_reading_it() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let outside = dir.path().join("crosshairs.utx");
        fs::write(&outside, b"utx bytes").unwrap();
        fs::create_dir_all(game.join("Textures")).unwrap();
        let at = game.join("Textures/PGCross.utx");
        std::os::unix::fs::symlink(&outside, &at).unwrap();
        set_mode(&outside, 0o000);
        let reset = reset_file(&zip, &sha, &game, SettingsFile::User, &pc(2560, 1440), true);
        set_mode(&outside, 0o644);
        let reset = reset.unwrap();
        assert_eq!(reset.kept, ["PGCross.utx"]);
        assert_eq!(fs::read_link(&at).unwrap(), outside);
    }

    /// The caller is asked once, with the backup taken first, right before
    /// the settings file is replaced or placed: a refusal leaves the file
    /// byte for byte as it was (or absent).
    #[test]
    fn restore_asks_right_before_the_settings_file_and_a_refusal_changes_nothing() {
        for absent in [false, true] {
            let (dir, _) = setup();
            let (game, zip, sha) = installed_game(dir.path());
            let user = game.join("System/User.ini");
            if absent {
                fs::remove_file(&user).unwrap();
            }
            let before = fs::read(&user).ok();
            let prepared =
                prepare_reset(&zip, &sha, &game, SettingsFile::User, &pc(2560, 1440)).unwrap();
            let plan = plan();
            let mut asked = Vec::new();
            let err = crate::ut99::boundary::testing::guarded(game.parent().unwrap(), |g| {
                commit_reset(g, &prepared, Some(&plan), &mut |backup| {
                    asked.push((backup.map(str::to_string), fs::read(&user).ok()));
                    Err("not noted".to_string())
                })
            })
            .unwrap_err();
            assert!(
                matches!(&err, PresetError::Backup(m) if m == "not noted"),
                "{err}"
            );
            assert_eq!(fs::read(&user).ok(), before, "{absent}");
            assert_eq!(asked.len(), 1);
            assert!(asked[0].0.is_some(), "the backup's id");
            assert_eq!(asked[0].1, before, "asked before the write");
            let mut system = files_under(&game.join("System"));
            system.retain(|n| !n.ends_with(".ini"));
            assert!(system.is_empty(), "no staged file left: {system:?}");

            let mut asked = 0;
            crate::ut99::boundary::testing::guarded(game.parent().unwrap(), |g| {
                commit_reset(g, &prepared, None, &mut |backup| {
                    asked += 1;
                    assert_eq!(backup, None);
                    Ok(())
                })
            })
            .unwrap();
            assert_eq!(asked, 1);
            assert_eq!(fs::read(&user).unwrap(), standard_entries()[1].1);
        }
    }

    #[test]
    fn a_settings_file_made_while_restore_runs_is_left_as_it_is() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let user = game.join("System/User.ini");
        fs::remove_file(&user).unwrap();
        let prepared =
            prepare_reset(&zip, &sha, &game, SettingsFile::User, &pc(2560, 1440)).unwrap();
        // The file shows up after Restore found none, before it is placed.
        let err = crate::ut99::boundary::testing::guarded(game.parent().unwrap(), |g| {
            commit_reset_with(
                g,
                &prepared,
                Some(&plan()),
                &mut || fs::write(&user, "theirs").unwrap(),
                &mut |_| Ok(()),
                &mut |from, to| fs::rename(from, to),
            )
        })
        .unwrap_err();
        assert!(matches!(err, PresetError::Changed { .. }), "{err}");
        assert_eq!(fs::read_to_string(&user).unwrap(), "theirs");

        // With no file showing up, the new one is placed.
        fs::remove_file(&user).unwrap();
        let reset = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &pc(2560, 1440),
            false,
        )
        .unwrap();
        assert_eq!(reset.backup, None);
        assert_eq!(fs::read(&user).unwrap(), standard_entries()[1].1);
    }

    /// Restore of `User.ini` whose first try of the rename over it finds
    /// it locked; `meanwhile` runs while it is (an editor saving it, or not).
    fn reset_user_locked_once(
        game: &Path,
        zip: &Path,
        sha: &Sha256Digest,
        meanwhile: &dyn Fn(&Path),
    ) -> Result<Reset, PresetError> {
        let prepared = prepare_reset(zip, sha, game, SettingsFile::User, &pc(2560, 1440)).unwrap();
        let mut tries = 0;
        crate::ut99::boundary::testing::guarded(game.parent().unwrap(), |g| {
            commit_reset_with(
                g,
                &prepared,
                Some(&plan()),
                &mut || {},
                &mut |_| Ok(()),
                &mut |from, to| {
                    tries += 1;
                    if tries == 1 {
                        meanwhile(to);
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    fs::rename(from, to)
                },
            )
        })
    }

    #[test]
    fn an_edit_saved_while_a_locked_restore_waits_is_never_written_over() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let user = game.join("System/User.ini");
        let err = reset_user_locked_once(&game, &zip, &sha, &|at| {
            fs::write(at, "saved meanwhile").unwrap();
        })
        .unwrap_err();
        assert!(matches!(err, PresetError::Changed { .. }), "{err}");
        assert!(err.to_string().contains("User.ini"), "{err}");
        assert_eq!(fs::read_to_string(&user).unwrap(), "saved meanwhile");
        // The backup made before is there, and no temporary file is left.
        assert_eq!(backed_up(&game, "User.ini"), "mine:User.ini");
        let mut system = files_under(&game.join("System"));
        system.retain(|n| !n.ends_with(".ini"));
        assert!(system.is_empty(), "{system:?}");
    }

    #[test]
    fn a_locked_restore_over_an_unchanged_file_goes_in_on_a_retry() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let reset = reset_user_locked_once(&game, &zip, &sha, &|_| {}).unwrap();
        assert_eq!(
            fs::read(game.join("System/User.ini")).unwrap(),
            standard_entries()[1].1
        );
        assert_eq!(reset.backup.as_deref(), Some(STAMP));
        assert_eq!(backed_up(&game, "User.ini"), "mine:User.ini");
    }

    /// The launcher's record in `game`, as a build makes it.
    fn recorded(game: &Path) {
        BuildRecord {
            tag: "v469f-rc7".into(),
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
        .save(game)
        .unwrap();
    }

    /// What Restore placed stays with its build until it is edited: the
    /// settings file made at this PC's resolution, and the packages placed;
    /// never a package of the player's left as it was.
    #[test]
    fn what_restore_placed_is_noted_as_the_launchers_until_it_is_edited() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        recorded(&game);
        fs::create_dir(game.join("Textures")).unwrap();
        fs::write(game.join("Textures/PGCross.utx"), b"my own crosshairs").unwrap();
        let reset = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::UnrealTournament,
            &pc(2560, 1440),
            true,
        )
        .unwrap();
        assert_eq!(reset.kept, ["PGCross.utx"]);
        assert_eq!(reset.placed, ["Sounds/PGHit.uax"]);
        let ini = "System/UnrealTournament.ini";
        assert!(mine(&game, "UnrealTournament.ini").contains("2560"));
        let record = BuildRecord::load(&game).unwrap();
        let placed = |relative: &str| record.placed_as_is(&game, relative).unwrap();
        assert!(placed(ini));
        assert!(placed("Sounds/PGHit.uax"));
        assert!(!placed("Textures/PGCross.utx"));
        // Edited afterwards, it is the player's.
        fs::write(game.join(ini), "edited").unwrap();
        assert!(!placed(ini));
    }

    /// A settings file Restore makes where the game had none is noted too.
    #[test]
    fn a_settings_file_restore_makes_is_noted_as_the_launchers() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        recorded(&game);
        fs::remove_file(game.join("System/User.ini")).unwrap();
        let reset = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &pc(2560, 1440),
            false,
        )
        .unwrap();
        assert_eq!(reset.backup, None);
        let record = BuildRecord::load(&game).unwrap();
        assert!(record.placed_as_is(&game, "System/User.ini").unwrap());
    }

    #[test]
    fn reset_places_missing_packages_and_replaces_that_file_after_a_backup() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let reset =
            reset_file(&zip, &sha, &game, SettingsFile::User, &pc(2560, 1440), true).unwrap();
        assert_eq!(reset.backup.as_deref(), Some(STAMP));
        assert_eq!(backed_up(&game, "User.ini"), "mine:User.ini");
        assert_eq!(
            backed_up(&game, "InstaGibPlus.ini"),
            "mine:InstaGibPlus.ini"
        );
        assert_eq!(
            fs::read(game.join("System/User.ini")).unwrap(),
            standard_entries()[1].1
        );
        assert_eq!(reset.placed, ["Textures/PGCross.utx", "Sounds/PGHit.uax"]);
        assert!(reset.kept.is_empty());
        assert_eq!(
            fs::read(game.join("Textures/PGCross.utx")).unwrap(),
            b"utx bytes"
        );
        assert_eq!(
            fs::read(game.join("Sounds/PGHit.uax")).unwrap(),
            b"uax bytes"
        );
        assert_eq!(
            mine(&game, "UnrealTournament.ini"),
            "mine:UnrealTournament.ini"
        );
        assert_eq!(mine(&game, "InstaGibPlus.ini"), "mine:InstaGibPlus.ini");
        // Nothing else appeared: no temporary file, nothing in the game
        // folder but the files placed, and the scratch folder beside the
        // tree is gone (the backups are beside it).
        assert_eq!(
            files_under(&game),
            [
                "Sounds/PGHit.uax",
                "System/InstaGibPlus.ini",
                "System/UnrealTournament.ini",
                "System/User.ini",
                "Textures/PGCross.utx",
                "launcher-build.json",
                "launcher-placed.json"
            ]
        );
        assert_eq!(fs::read_dir(game.parent().unwrap()).unwrap().count(), 2);
    }

    #[test]
    fn a_package_already_there_with_the_same_bytes_is_not_written() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        fs::create_dir(game.join("textures")).unwrap();
        let pack = game.join("textures/pgcross.UTX");
        fs::write(&pack, b"utx bytes").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        File::options()
            .write(true)
            .open(&pack)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let reset = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            true,
        )
        .unwrap();
        assert_eq!(reset.placed, ["Sounds/PGHit.uax"]);
        assert!(reset.kept.is_empty());
        assert_eq!(fs::metadata(&pack).unwrap().modified().unwrap(), old);
        assert_eq!(files_under(&game.join("textures")), ["pgcross.UTX"]);
        // The folder keeps its own spelling and no second one appeared.
        assert_eq!(spellings(&game, "textures"), ["textures"]);
    }

    #[test]
    fn a_package_of_the_same_name_with_other_bytes_is_kept_and_reported() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        fs::create_dir(game.join("Textures")).unwrap();
        fs::write(game.join("Textures/PGCross.utx"), b"my own crosshairs").unwrap();
        let reset = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            true,
        )
        .unwrap();
        assert_eq!(reset.kept, ["PGCross.utx"]);
        assert_eq!(reset.placed, ["Sounds/PGHit.uax"]);
        assert_eq!(
            fs::read(game.join("Textures/PGCross.utx")).unwrap(),
            b"my own crosshairs"
        );
        assert_eq!(
            fs::read(game.join("System/User.ini")).unwrap(),
            standard_entries()[1].1
        );
    }

    #[test]
    fn resetting_the_game_ini_places_missing_packages_too() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        // A package an older preset carried stays.
        fs::create_dir(game.join("Textures")).unwrap();
        fs::write(game.join("Textures/OldCross.utx"), b"old").unwrap();
        let reset = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::UnrealTournament,
            &PcSettings::default(),
            true,
        )
        .unwrap();
        assert_eq!(reset.placed, ["Textures/PGCross.utx", "Sounds/PGHit.uax"]);
        assert_eq!(
            fs::read(game.join("Textures/PGCross.utx")).unwrap(),
            b"utx bytes"
        );
        assert_eq!(
            fs::read(game.join("Textures/OldCross.utx")).unwrap(),
            b"old"
        );
        assert!(reset.backup.is_some());
    }

    #[test]
    fn a_package_that_cannot_be_placed_leaves_the_settings_file_alone() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        // A file where the Textures folder should be.
        fs::write(game.join("Textures"), b"in the way").unwrap();
        let err = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            true,
        )
        .unwrap_err();
        assert!(matches!(err, PresetError::Io { .. }), "{err:?}");
        assert_eq!(mine(&game, "User.ini"), "mine:User.ini");
        assert_eq!(
            files_under(&game),
            [
                "System/InstaGibPlus.ini",
                "System/UnrealTournament.ini",
                "System/User.ini",
                "Textures",
                "launcher-build.json"
            ]
        );
        // Only the backup taken first is beside the game.
        assert_eq!(fs::read_dir(game.parent().unwrap()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_placed_through_a_linked_folder() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), game.join("Textures")).unwrap();
        let err = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            true,
        )
        .unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        assert_eq!(mine(&game, "User.ini"), "mine:User.ini");
    }

    #[test]
    fn a_second_reset_in_the_same_second_gets_its_own_backup() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::InstaGibPlus,
            &PcSettings::default(),
            true,
        )
        .unwrap();
        fs::write(game.join("System/InstaGibPlus.ini"), "changed again").unwrap();
        let second = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::InstaGibPlus,
            &PcSettings::default(),
            true,
        )
        .unwrap()
        .backup
        .unwrap();
        assert_eq!(second, format!("{STAMP}-2"));
        let base = game.parent().unwrap().join("backups");
        assert_eq!(
            fs::read_to_string(base.join(&second).join("System/InstaGibPlus.ini")).unwrap(),
            "changed again"
        );
        assert_eq!(
            backed_up(&game, "InstaGibPlus.ini"),
            "mine:InstaGibPlus.ini"
        );
    }

    #[test]
    fn resetting_the_game_ini_writes_this_machines_resolution_as_an_install_does() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::UnrealTournament,
            &pc(3440, 1440),
            true,
        )
        .unwrap();
        let ini = fs::read_to_string(game.join("System/UnrealTournament.ini")).unwrap();
        assert!(ini.contains("FullscreenViewportX=3440\r\nFullscreenViewportY=1440\r\n"));
        assert!(!ini.contains("1920"));
        assert_eq!(mine(&game, "User.ini"), "mine:User.ini");
    }

    #[test]
    fn a_preset_that_does_not_verify_changes_nothing() {
        let (dir, _) = setup();
        let (game, zip, _) = installed_game(dir.path());
        let before = files_under(&game);
        let err = reset_file(
            &zip,
            &Sha256Digest::from_bytes([1; 32]),
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            true,
        )
        .unwrap_err();
        assert!(matches!(err, PresetError::Digest { .. }), "{err:?}");
        let (bad, bad_sha) = preset_zip(dir.path(), &[("System/Core.dll", b"x")]);
        let err = reset_file(
            &bad,
            &bad_sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            true,
        )
        .unwrap_err();
        assert!(matches!(err, PresetError::Refused { .. }), "{err:?}");
        let (lacking, lacking_sha) =
            preset_zip(dir.path(), &[("System/InstaGibPlus.ini", b"[x]\r\n")]);
        let err = reset_file(
            &lacking,
            &lacking_sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            true,
        )
        .unwrap_err();
        assert!(matches!(err, PresetError::Missing { .. }), "{err:?}");
        assert_eq!(files_under(&game), before);
        assert_eq!(mine(&game, "User.ini"), "mine:User.ini");
        assert_eq!(fs::read_dir(game.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn a_missing_file_is_written_without_a_backup() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        fs::remove_file(game.join("System/User.ini")).unwrap();
        let reset = reset_file(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
            false,
        )
        .unwrap();
        assert_eq!(reset.backup, None);
        assert_eq!(
            fs::read(game.join("System/User.ini")).unwrap(),
            standard_entries()[1].1
        );
        assert_eq!(files_under(&game).len(), 7);
    }

    /// Too little free space for the backup asked for: nothing is placed,
    /// replaced or backed up.
    #[test]
    fn too_little_space_for_the_backup_refuses_before_anything_is_written() {
        let (dir, _) = setup();
        let (game, zip, sha) = installed_game(dir.path());
        let root = game.parent().unwrap().to_path_buf();
        let before = files_under(&root);
        let prepared = prepare_reset(
            &zip,
            &sha,
            &game,
            SettingsFile::User,
            &PcSettings::default(),
        )
        .unwrap();
        let tight = |_: &Path| Some(512 * 1024);
        let plan = super::super::backup::Plan {
            now: chrono::Utc::now(),
            stamp: STAMP,
            limit: &default_limit,
            free: &tight,
            keys: None,
        };
        let err = crate::ut99::boundary::testing::guarded(&root, |g| {
            commit_reset(g, &prepared, Some(&plan), &mut |_| Ok(()))
        })
        .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("There isn't enough free disk space for a settings backup"),
            "{err}"
        );
        drop(prepared);
        assert_eq!(files_under(&root), before);
        assert_eq!(mine(&game, "User.ini"), "mine:User.ini");
    }

    #[test]
    fn settings_file_names_round_trip() {
        for file in SettingsFile::ALL {
            assert_eq!(SettingsFile::from_name(file.name()), Some(file));
        }
        assert_eq!(SettingsFile::from_name("Core.dll"), None);
        assert_eq!(SettingsFile::from_name("user.ini"), None);
    }
}
