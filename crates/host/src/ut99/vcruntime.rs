//! Microsoft's Visual C++ runtime, which the 64-bit UT99 build needs.
//!
//! OldUnreal's 64-bit Windows build (469f) links against the Visual C++
//! runtime DLLs and its patch archive does not ship them; the 32-bit build
//! needs none of them. Without them the game only shows a Windows DLL error,
//! so the tab checks for them and puts them in place.
//!
//! The check reads the files, not only their names ([`check`]):
//!
//! - Under Wine or Proton the system folder always holds Wine's own built-in
//!   stand-ins with those names. The game then loads Wine's `msvcp140.dll`,
//!   and the ACE anticheat kicks the player (`Import Address Mismatch` on
//!   `Core.dll`). Installing system-wide does not help there; Microsoft's
//!   three files next to the game do, because Windows (and Wine) look in the
//!   program's folder first. They come from a zip the launcher was built to
//!   trust ([`APPROVED_RUNTIME_FILES`], [`stage_files`], [`commit_files`]).
//! - On real Windows a Microsoft runtime older than the patch needs
//!   ([`APPROVED_INSTALLERS`]) brings it up to date.
//!
//! Files next to the game come first: when the game's `System` folder holds
//! all three and they are good, nothing else matters ([`remedy`]).
//!
//! The runtime is needed before the game is ever started, too: building the
//! 64-bit tree runs the patch's `System/UCC.exe` to unpack the maps, and that
//! program and its `Core.dll` import the same DLLs. [`needed_before_build`]
//! says when Microsoft's installer has to run before that build.

use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ncp_manifest::Sha256Digest;
use tempfile::{NamedTempFile, TempPath};
use thiserror::Error;

use super::boundary::Closed;
use super::commit::{self, SetFile};
use crate::zip_safety::{is_safe_entry, joined_is_within};

/// SHA-256 of every Microsoft installer this launcher is willing to run.
///
/// The installer asks Windows for administrator rights. The UT99 manifest
/// says where to download it, but the manifest's key must not be able to name
/// some other program for that: only a file with a digest listed here is run,
/// so a new runtime version needs a new launcher.
///
/// - `VC_redist.x64.exe` 14.44.35211 (Visual C++ 2015-2022, x64).
pub const APPROVED_INSTALLERS: [&str; 1] =
    ["cc0ff0eb1dc3f5188ae6300faef32bf5beeba4bdd6e8e445a9184072096b713b"];

/// SHA-256 of every zip of runtime files this launcher is willing to unpack
/// next to the game.
///
/// Same rule as [`APPROVED_INSTALLERS`]: the game loads these DLLs, so the
/// manifest only says where to download the zip; what may be loaded is fixed
/// here, and a new runtime version needs a new launcher.
///
/// - `vc-runtime-14.44.35211-amd64.zip`: [`DLLS`] exactly as the approved
///   `VC_redist.x64.exe` 14.44.35211 installs them (its amd64 files, byte for
///   byte), sorted, deflated, fixed timestamps (FragMath's
///   `just launcher-runtime-publish`).
pub const APPROVED_RUNTIME_FILES: [&str; 1] =
    ["211682a3ed6aa1dab9ab796475edd4341983020d6012f963fe99cfb574a5dfe0"];

/// Whether `digest` is one of [`APPROVED_INSTALLERS`].
#[must_use]
pub fn approved(digest: &Sha256Digest) -> bool {
    listed(&APPROVED_INSTALLERS, digest)
}

/// Whether `digest` is one of [`APPROVED_RUNTIME_FILES`].
#[must_use]
pub fn approved_runtime_files(digest: &Sha256Digest) -> bool {
    listed(&APPROVED_RUNTIME_FILES, digest)
}

fn listed(list: &[&str], digest: &Sha256Digest) -> bool {
    list.iter()
        .any(|hex| Sha256Digest::from_hex(hex).is_ok_and(|d| d == *digest))
}

/// The runtime DLLs the 64-bit build imports, spelled as Microsoft ships
/// them. Looked up without regard to ASCII case, as Windows does.
pub const DLLS: [&str; 3] = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

/// The oldest runtime version (major, minor) the game can use.
///
/// RC7's `Core.dll`, `Engine.dll` and `UnrealTournament.exe` carry PE linker
/// version 14.44, and Microsoft requires a runtime at least as new as the
/// toolset a program was built with. To be checked again at every patch.
pub const MIN_VERSION: (u16, u16) = (14, 44);

/// Where Wine writes [`WINE_MARKER`] into each of its built-in DLLs: the
/// spare bytes of the DOS header, just before the DOS stub.
const WINE_MARKER_OFFSET: usize = 0x40;

/// The text Wine's built-in DLLs carry at [`WINE_MARKER_OFFSET`].
const WINE_MARKER: &[u8] = b"Wine builtin DLL";

/// `dwSignature` of a `VS_FIXEDFILEINFO` block (0xFEEF04BD, little-endian).
const FIXED_FILE_INFO: [u8; 4] = [0xBD, 0x04, 0xEF, 0xFE];

/// Largest file a runtime zip entry may unpack to. The three DLLs are 50 KB
/// to 600 KB.
const MAX_DLL_BYTES: u64 = 8 * 1024 * 1024;

/// What one runtime DLL in a folder is good for, best first, so the worst of
/// several is their [`Ord::max`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RuntimeState {
    /// A runtime at least [`MIN_VERSION`].
    Ok,
    /// Older than [`MIN_VERSION`], or its version can't be read.
    TooOld,
    /// Not there.
    Missing,
    /// One of Wine's built-in stand-ins. Worst: it means the system folder
    /// can't be fixed by an installer, only by files next to the game.
    WineBuiltin,
}

/// The three [`DLLS`] in one folder, in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderCheck(pub [RuntimeState; 3]);

impl FolderCheck {
    /// The worst of the three.
    #[must_use]
    pub fn state(&self) -> RuntimeState {
        self.0.into_iter().max().unwrap_or(RuntimeState::Missing)
    }

    /// Whether any of the three is there but not good.
    fn has_bad_file(&self) -> bool {
        self.0
            .iter()
            .any(|s| !matches!(s, RuntimeState::Ok | RuntimeState::Missing))
    }
}

/// Classify each of [`DLLS`] in `dir`. An absent folder holds none of them.
/// A name that is a link or junction is not read through: it is no usable
/// runtime file.
#[must_use]
pub fn check(dir: &Path) -> FolderCheck {
    FolderCheck(DLLS.map(|dll| match find(dir, dll) {
        None => RuntimeState::Missing,
        Some(path) => match super::links::kind(&path) {
            // A file that can't be read has no version that can be read.
            Ok(super::links::Kind::File) => {
                fs::read(path).map_or(RuntimeState::TooOld, |bytes| classify(&bytes))
            }
            _ => RuntimeState::TooOld,
        },
    }))
}

/// What one DLL's bytes are: Wine's stand-in (tested first: it reports a
/// version higher than Microsoft's), or a runtime of the version its
/// `VS_FIXEDFILEINFO` block names.
#[must_use]
pub fn classify(bytes: &[u8]) -> RuntimeState {
    if bytes.get(WINE_MARKER_OFFSET..WINE_MARKER_OFFSET + WINE_MARKER.len()) == Some(WINE_MARKER) {
        return RuntimeState::WineBuiltin;
    }
    match file_version(bytes) {
        Some(version) if version >= MIN_VERSION => RuntimeState::Ok,
        _ => RuntimeState::TooOld,
    }
}

/// The (major, minor) file version from the first `VS_FIXEDFILEINFO` block in
/// `bytes`: `dwFileVersionMS` 8 bytes after its signature.
fn file_version(bytes: &[u8]) -> Option<(u16, u16)> {
    let at = bytes
        .windows(FIXED_FILE_INFO.len())
        .position(|w| w == FIXED_FILE_INFO)?;
    let ms = bytes.get(at + 8..at + 12)?;
    let ms = u32::from_le_bytes([ms[0], ms[1], ms[2], ms[3]]);
    Some((
        u16::try_from(ms >> 16).ok()?,
        u16::try_from(ms & 0xFFFF).ok()?,
    ))
}

/// The file `name` in `dir`, spelled any way.
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    let exact = dir.join(name);
    if exact.is_file() {
        return Some(exact);
    }
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .map(|e| e.path())
        .filter(|p| p.is_file())
}

/// What the 64-bit build needs done before it can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remedy {
    /// Nothing: the runtime it will load is good.
    Nothing,
    /// Run Microsoft's installer ([`APPROVED_INSTALLERS`]): the system folder
    /// lacks the runtime or holds an old one.
    Installer,
    /// Put Microsoft's files next to the game ([`stage_files`], [`commit_files`]): the system
    /// folder holds Wine's stand-ins, or the game's folder holds a bad copy
    /// that would be loaded before the system folder's.
    GameFiles,
}

/// What to do, given the game's `System` folder and the system folder
/// (`None` where there is none to check, off Windows).
///
/// Three good files next to the game satisfy it whatever the system folder
/// holds. A bad file next to the game (Wine's, or an old one) is loaded
/// before the system folder's, so only replacing it helps. Otherwise the
/// system folder decides.
#[must_use]
pub fn remedy(game_system: FolderCheck, system: Option<RuntimeState>) -> Remedy {
    if game_system.state() == RuntimeState::Ok {
        return Remedy::Nothing;
    }
    if game_system.has_bad_file() {
        return Remedy::GameFiles;
    }
    match system {
        None | Some(RuntimeState::Ok) => Remedy::Nothing,
        Some(RuntimeState::WineBuiltin) => Remedy::GameFiles,
        Some(RuntimeState::Missing | RuntimeState::TooOld) => Remedy::Installer,
    }
}

/// Whether Microsoft's installer must run before a 64-bit tree is built, with
/// `system` the worst of [`DLLS`] in the system folder (`None` where there is
/// none to check, off Windows).
///
/// A tree being built has none of [`DLLS`] in its `System` folder (the patch
/// does not carry them), and the build runs that folder's `UCC.exe`, which
/// imports `VCRUNTIME140.dll` and `VCRUNTIME140_1.dll` (its `Core.dll` also
/// `MSVCP140.dll`). So the system folder decides, as [`remedy`] decides for
/// a tree without the files: a missing or old runtime needs the installer
/// first. Wine's stand-ins are enough for `UCC.exe`, which only unpacks maps;
/// the game's own files are put next to it after the build ([`stage_files`]).
#[must_use]
pub fn needed_before_build(system: Option<RuntimeState>) -> bool {
    remedy(FolderCheck([RuntimeState::Missing; 3]), system) == Remedy::Installer
}

/// The folder the 64-bit runtime is installed into: `%SystemRoot%\System32`
/// on Windows. The launcher is a 64-bit program, so Windows shows it the real
/// 64-bit folder there. `None` elsewhere, or when the variable is not set.
#[must_use]
pub fn system_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Why the runtime files could not be put next to the game. Nothing is
/// written for any error but [`Self::Io`] and [`Self::NotUndone`] while
/// moving the files into place.
#[derive(Debug, Error)]
pub enum RuntimeFilesError {
    /// The zip's digest is not one of [`APPROVED_RUNTIME_FILES`]; it was not
    /// opened.
    #[error(
        "this launcher doesn't know the Visual C++ runtime files on offer — update the launcher"
    )]
    Unapproved,

    /// The file on disk is not the one with the expected digest.
    #[error("the Visual C++ runtime files don't match the signed manifest (SHA-256 {actual}, expected {expected})")]
    Digest {
        /// The digest the manifest names.
        expected: Sha256Digest,
        /// The digest of the file on disk.
        actual: Sha256Digest,
    },

    /// The zip could not be opened or read.
    #[error("could not read the Visual C++ runtime files {}: {source}", path.display())]
    Zip {
        /// The zip.
        path: PathBuf,
        /// What the `zip` crate found wrong.
        #[source]
        source: zip::result::ZipError,
    },

    /// One of [`DLLS`] is not in the zip, or is in it twice, or is too large
    /// or not as long as it declares.
    #[error("{entry} in the Visual C++ runtime files is not usable: {reason}")]
    Entry {
        /// The DLL.
        entry: &'static str,
        /// What is wrong.
        reason: &'static str,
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

    /// A move failed and the undo could not put every file back: `new_left`
    /// new copies are still at their names, and `left` old copies are not
    /// back (name, where it is).
    #[error(
        "place file {}: {source}. These runtime files could not be put back as they were: {}",
        system.display(),
        not_undone(left, new_left)
    )]
    NotUndone {
        /// The game's `System` folder.
        system: PathBuf,
        /// The move that failed.
        #[source]
        source: io::Error,
        /// Old copies not back under their own name: (name, where).
        left: Vec<(PathBuf, PathBuf)>,
        /// New copies still at these names.
        new_left: Vec<PathBuf>,
    },
}

/// Microsoft's runtime DLLs unpacked and checked into temporary files of the
/// game's `System` folder, waiting for [`commit_files`]. Dropped, the
/// temporary files are deleted.
pub struct StagedRuntime {
    system: PathBuf,
    /// Each file's staged bytes and the path they replace.
    files: Vec<(TempPath, PathBuf)>,
}

/// The first half of putting Microsoft's runtime DLLs from the zip at
/// `archive` into the game's `System` folder `system`, which changes nothing
/// the game uses: all three are unpacked into temporary files there.
///
/// Refused before the zip is even read when `sha256` is not one of
/// [`APPROVED_RUNTIME_FILES`]; then the file is hashed again through the
/// handle it is unpacked from ([`super::verified`]), so what was verified is
/// what is unpacked. Only the three names of [`DLLS`] are taken from the
/// zip, as top-level files; any other entry is never written. A zip lacking
/// one leaves nothing behind. A `system` that is missing, a link or a
/// junction is refused.
///
/// # Errors
///
/// [`RuntimeFilesError::Unapproved`], [`RuntimeFilesError::Digest`],
/// [`RuntimeFilesError::Zip`], [`RuntimeFilesError::Entry`] and
/// [`RuntimeFilesError::Io`]; nothing the game uses changed.
pub fn stage_files(
    archive: &Path,
    sha256: &Sha256Digest,
    system: &Path,
) -> Result<StagedRuntime, RuntimeFilesError> {
    stage_files_with(archive, sha256, system, &APPROVED_RUNTIME_FILES)
}

/// The second half, inside the boundary: the three DLLs replace the copies
/// there as one set ([`commit::replace_set`]): each copy there is moved
/// aside beside itself until all three new ones are in, and every one is
/// put back when any move fails, so the game never has a mix of old and new
/// files. The old copies are deleted once the set is in.
///
/// # Errors
///
/// [`RuntimeFilesError::Io`]: `System` became a link, or a move failed and
/// the old set is back. [`RuntimeFilesError::NotUndone`]: a move failed and
/// the undo could not put every file back; it names each one.
pub fn commit_files(inside: &Closed<'_>, staged: StagedRuntime) -> Result<(), RuntimeFilesError> {
    // The names as they go in, for the game's record afterwards.
    let names: Vec<String> = staged
        .files
        .iter()
        .filter_map(|(_, target)| target.file_name())
        .map(|name| format!("System/{}", name.to_string_lossy()))
        .collect();
    // Each place made by the guard, `System` looked at again right before
    // the moves.
    let set = staged
        .files
        .into_iter()
        .map(|(tmp, target)| {
            inside
                .file_at(&target)
                .map(|dest| SetFile { tmp, dest })
                .map_err(io_error("use folder", &staged.system))
        })
        .collect::<Result<Vec<_>, _>>()?;
    commit::replace_set(inside, set).map_err(|e| set_error(&staged.system, e))?;
    // Noted by the bytes that went in: a copy still exactly so is the
    // launcher's, not something the player made.
    super::record::BuildRecord::note_placed_now(inside, &names);
    Ok(())
}

/// The error of a set of runtime files that did not go in: every file the
/// undo could not put back is named in it.
fn set_error(system: &Path, e: commit::SetNotPlaced) -> RuntimeFilesError {
    if e.left.is_empty() && e.new_left.is_empty() {
        return RuntimeFilesError::Io {
            action: "place file",
            path: system.to_path_buf(),
            source: e.error,
        };
    }
    for (name, at) in &e.left {
        tracing::warn!(file = %name.display(), at = %at.display(), "a runtime file could not go back");
    }
    for name in &e.new_left {
        tracing::warn!(file = %name.display(), "a new runtime file could not be taken out again");
    }
    RuntimeFilesError::NotUndone {
        system: system.to_path_buf(),
        source: e.error,
        left: e.left,
        new_left: e.new_left,
    }
}

/// Each file [`RuntimeFilesError::NotUndone`] names, in one sentence part:
/// whether its new copy is still in place and where its old copy is.
fn not_undone(left: &[(PathBuf, PathBuf)], new_left: &[PathBuf]) -> String {
    let name = |p: &Path| {
        p.file_name().map_or_else(
            || p.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let mut parts: Vec<String> = new_left
        .iter()
        .map(|new| match left.iter().find(|(n, _)| n == new) {
            Some((_, old)) => format!(
                "{} is the new copy, and the old one is at {}",
                name(new),
                old.display()
            ),
            None => format!(
                "{} is the new copy, and there was no copy before",
                name(new)
            ),
        })
        .collect();
    parts.extend(
        left.iter()
            .filter(|(n, _)| !new_left.contains(n))
            .map(|(n, old)| {
                format!(
                    "{} is missing, and the old one is at {}",
                    name(n),
                    old.display()
                )
            }),
    );
    parts.join("; ")
}

fn stage_files_with(
    archive: &Path,
    sha256: &Sha256Digest,
    system: &Path,
    approved_list: &[&str],
) -> Result<StagedRuntime, RuntimeFilesError> {
    if !listed(approved_list, sha256) {
        return Err(RuntimeFilesError::Unapproved);
    }
    let file = super::verified::open(archive, sha256)
        .map_err(io_error("open runtime files", archive))?
        .map_err(|actual| RuntimeFilesError::Digest {
            expected: *sha256,
            actual,
        })?;
    let zip_error = |source| RuntimeFilesError::Zip {
        path: archive.to_path_buf(),
        source,
    };
    let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;

    // (entry index, declared size) of each of DLLS.
    let mut found: [Option<(usize, u64)>; 3] = [None; 3];
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?;
        if entry.is_dir() || !is_safe_entry(&name) {
            continue;
        }
        let Some(k) = DLLS.iter().position(|d| d.eq_ignore_ascii_case(&name)) else {
            continue;
        };
        if found[k].is_some() {
            return Err(RuntimeFilesError::Entry {
                entry: DLLS[k],
                reason: "the zip has it twice",
            });
        }
        if entry.size() > MAX_DLL_BYTES {
            return Err(RuntimeFilesError::Entry {
                entry: DLLS[k],
                reason: "it is larger than any runtime DLL",
            });
        }
        found[k] = Some((index, entry.size()));
    }
    let mut planned = Vec::with_capacity(DLLS.len());
    for (dll, slot) in DLLS.iter().zip(found) {
        let Some(slot) = slot else {
            return Err(RuntimeFilesError::Entry {
                entry: dll,
                reason: "the zip doesn't have it",
            });
        };
        planned.push((*dll, slot));
    }

    // A `System` that is a link or junction is never written through, and
    // one that is missing is not made here: every build has it. The files
    // go only into the game in use, a tree switched in after its signed
    // file list (with files in `System`) was checked; Verify & Repair
    // rebuilds a tree with files missing before it places them. A missing
    // `System` is a damaged install, and making it here would put three
    // DLLs into a game that can't start.
    if !super::links::plain_folder(system).map_err(io_error("use folder", system))? {
        return Err(io_error("use folder", system)(
            io::ErrorKind::NotFound.into(),
        ));
    }
    let mut files = Vec::with_capacity(planned.len());
    for (dll, (index, size)) in planned {
        // An existing copy spelled another way is the one replaced.
        let target = match find(system, dll) {
            Some(existing) => existing,
            None => joined_is_within(system, dll).ok_or(RuntimeFilesError::Entry {
                entry: dll,
                reason: "its name leads out of the game folder",
            })?,
        };
        let entry = zip.by_index(index).map_err(zip_error)?;
        files.push((write_temp(entry, dll, size, system)?, target));
    }
    Ok(StagedRuntime {
        system: system.to_path_buf(),
        files,
    })
}

/// Unpack `entry` (declared `size` bytes) into a temporary file in `dir`,
/// flushed to disk and closed.
fn write_temp(
    mut entry: impl Read,
    dll: &'static str,
    size: u64,
    dir: &Path,
) -> Result<TempPath, RuntimeFilesError> {
    let mut tmp = NamedTempFile::new_in(dir).map_err(io_error("create temporary file", dir))?;
    // One byte past the declared size shows an entry that holds more.
    let copied = io::copy(&mut (&mut entry).take(size.saturating_add(1)), &mut tmp)
        .map_err(io_error("unpack runtime file", tmp.path()))?;
    if copied != size {
        return Err(RuntimeFilesError::Entry {
            entry: dll,
            reason: "it doesn't hold the size it declares",
        });
    }
    let path = tmp.path().to_path_buf();
    commit::finish(tmp).map_err(io_error("write temporary file", &path))
}

fn io_error<'a>(
    action: &'static str,
    path: &'a Path,
) -> impl FnOnce(io::Error) -> RuntimeFilesError + 'a {
    move |source| RuntimeFilesError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

/// Why the runtime installer did not install the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcError {
    /// The player said no to the Windows permission prompt.
    Declined,
    /// The installer failed with this exit code (`None`: it had none).
    Failed(Option<i32>),
    /// The installer said it succeeded, but the runtime still isn't there.
    StillMissing,
}

impl fmt::Display for VcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declined => f.write_str(
                "the Visual C++ runtime wasn't installed: Windows asked for permission and it was declined",
            ),
            Self::Failed(Some(code)) => write!(
                f,
                "the Visual C++ runtime installer failed with code {code}"
            ),
            Self::Failed(None) => {
                f.write_str("the Visual C++ runtime installer stopped without an exit code")
            }
            Self::StillMissing => f.write_str(
                "the Visual C++ runtime installer finished, but the runtime still isn't on this PC",
            ),
        }
    }
}

impl std::error::Error for VcError {}

/// What the installer's exit code means.
///
/// # Errors
///
/// [`VcError::Declined`] for 1602 (the permission prompt was declined),
/// [`VcError::Failed`] for any code other than 0, 3010 (installed, a restart
/// is wanted) and 1638 (a newer runtime is already installed).
pub fn outcome(exit_code: Option<i32>) -> Result<(), VcError> {
    match exit_code {
        Some(0 | 3010 | 1638) => Ok(()),
        Some(1602) => Err(VcError::Declined),
        other => Err(VcError::Failed(other)),
    }
}

/// Where the runtime stands after its installer exited and the system
/// folder was looked at again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// The installer put it in and the system folder has it now.
    Ready,
    /// The installer found a runtime as new or newer already there.
    AlreadyThere,
    /// The installer put it in, and Windows has to restart before it is used.
    RestartNeeded,
}

/// What the installer's `exit_code` did, judged by the system folder as it
/// is now (`system_now`, the worst of [`DLLS`] there; `None` where there is
/// none to check): an accepted exit code alone is not proof the runtime is
/// there.
///
/// # Errors
///
/// As [`outcome`]; [`VcError::StillMissing`] when the installer said it
/// succeeded without asking for a restart and the system folder still lacks
/// a usable runtime.
pub fn after_install(
    exit_code: Option<i32>,
    system_now: Option<RuntimeState>,
) -> Result<Installed, VcError> {
    outcome(exit_code)?;
    let ready = !needed_before_build(system_now);
    match (ready, exit_code) {
        (true, Some(1638)) => Ok(Installed::AlreadyThere),
        (true, _) => Ok(Installed::Ready),
        (false, Some(3010)) => Ok(Installed::RestartNeeded),
        (false, _) => Err(VcError::StillMissing),
    }
}

/// Fixture DLL bytes for tests: a few hundred bytes with a DOS header,
/// optionally Wine's marker, and a `VS_FIXEDFILEINFO` block.
#[cfg(test)]
pub(crate) mod fixture {
    use super::{FIXED_FILE_INFO, WINE_MARKER, WINE_MARKER_OFFSET};

    /// A DLL whose file version is `major.minor.35211.0`, with Wine's marker
    /// when `wine`.
    #[must_use]
    pub fn dll(major: u16, minor: u16, wine: bool) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x180];
        bytes[..2].copy_from_slice(b"MZ");
        if wine {
            bytes[WINE_MARKER_OFFSET..WINE_MARKER_OFFSET + WINE_MARKER.len()]
                .copy_from_slice(WINE_MARKER);
        }
        let at = 0x120;
        bytes[at..at + 4].copy_from_slice(&FIXED_FILE_INFO);
        // dwStrucVersion, then dwFileVersionMS and dwFileVersionLS.
        bytes[at + 4..at + 8].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        let ms = (u32::from(major) << 16) | u32::from(minor);
        bytes[at + 8..at + 12].copy_from_slice(&ms.to_le_bytes());
        bytes[at + 12..at + 16].copy_from_slice(&(35211u32 << 16).to_le_bytes());
        bytes
    }

    /// A Microsoft-like DLL at 14.44.
    #[must_use]
    pub fn good() -> Vec<u8> {
        dll(14, 44, false)
    }

    /// Wine's stand-in: the marker, and version 14.51.
    #[must_use]
    pub fn wine() -> Vec<u8> {
        dll(14, 51, true)
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{dll, good, wine};
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;

    use std::fs::File;
    use RuntimeState::{Missing, TooOld, WineBuiltin};

    /// SHA-256 of the file at `path`, as the signed manifest names it.
    fn hash_file(path: &Path) -> Result<Sha256Digest, RuntimeFilesError> {
        use sha2::{Digest, Sha256};
        let mut file = File::open(path).map_err(io_error("open runtime files", path))?;
        let mut hasher = Sha256::new();
        io::copy(&mut file, &mut hasher).map_err(io_error("read runtime files", path))?;
        Ok(Sha256Digest::from_bytes(hasher.finalize().into()))
    }

    #[test]
    fn only_listed_installers_are_approved() {
        let listed = Sha256Digest::from_hex(APPROVED_INSTALLERS[0]).unwrap();
        assert!(approved(&listed));
        assert!(!approved(&Sha256Digest::from_bytes([7; 32])));
        let files = Sha256Digest::from_hex(APPROVED_RUNTIME_FILES[0]).unwrap();
        assert!(approved_runtime_files(&files));
        // The two lists are not interchangeable.
        assert!(!approved_runtime_files(&listed));
        assert!(!approved(&files));
    }

    /// A folder holding [`DLLS`] with these contents (`None`: absent).
    fn folder(contents: [Option<Vec<u8>>; 3]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (dll, bytes) in DLLS.iter().zip(contents) {
            if let Some(bytes) = bytes {
                fs::write(dir.path().join(dll), bytes).unwrap();
            }
        }
        dir
    }

    fn all_good() -> TempDir {
        folder([Some(good()), Some(good()), Some(good())])
    }

    #[test]
    fn three_microsoft_files_at_the_minimum_are_ok() {
        assert_eq!(check(all_good().path()).state(), RuntimeState::Ok);
        let newer = folder([
            Some(dll(14, 50, false)),
            Some(good()),
            Some(dll(15, 0, false)),
        ]);
        assert_eq!(check(newer.path()).state(), RuntimeState::Ok);
    }

    #[test]
    fn names_are_matched_without_regard_to_case() {
        let dir = TempDir::new().unwrap();
        for dll in ["MSVCP140.dll", "VCRUNTIME140.dll", "VCRUNTIME140_1.DLL"] {
            fs::write(dir.path().join(dll), good()).unwrap();
        }
        assert_eq!(check(dir.path()).state(), RuntimeState::Ok);
    }

    #[test]
    fn one_absent_is_missing() {
        for absent in 0..3 {
            let mut contents = [Some(good()), Some(good()), Some(good())];
            contents[absent] = None;
            assert_eq!(check(folder(contents).path()).state(), Missing, "{absent}");
        }
        let dir = TempDir::new().unwrap();
        assert_eq!(check(&dir.path().join("System32")).state(), Missing);
    }

    #[test]
    fn wine_stand_in_is_told_apart_although_its_version_is_higher() {
        let dir = folder([Some(wine()), Some(good()), Some(good())]);
        assert_eq!(
            check(dir.path()).0,
            [WineBuiltin, RuntimeState::Ok, RuntimeState::Ok]
        );
        assert_eq!(check(dir.path()).state(), WineBuiltin);
        // Wine's set beats a missing file: an installer wouldn't help there.
        let mixed = folder([Some(wine()), None, Some(dll(14, 29, false))]);
        assert_eq!(check(mixed.path()).state(), WineBuiltin);
    }

    #[test]
    fn older_runtime_or_unreadable_version_is_too_old() {
        let old = folder([Some(good()), Some(dll(14, 29, false)), Some(good())]);
        assert_eq!(check(old.path()).state(), TooOld);
        assert_eq!(classify(&dll(13, 99, false)), TooOld);
        // A signature with no version after it, and no signature at all.
        let mut cut = good();
        cut.truncate(0x120 + 10);
        assert_eq!(classify(&cut), TooOld);
        let mut none = good();
        none[0x120] = 0;
        assert_eq!(classify(&none), TooOld);
        let unreadable = folder([Some(good()), Some(none), Some(good())]);
        assert_eq!(check(unreadable.path()).state(), TooOld);
    }

    /// A runtime file that is a link to a good one somewhere else is not
    /// read through: it is not a usable runtime file.
    #[cfg(unix)]
    #[test]
    fn a_linked_runtime_file_is_not_read_and_not_usable() {
        let elsewhere = TempDir::new().unwrap();
        let target = elsewhere.path().join("vcruntime140.dll");
        fs::write(&target, good()).unwrap();
        let dir = folder([Some(good()), None, Some(good())]);
        std::os::unix::fs::symlink(&target, dir.path().join("vcruntime140.dll")).unwrap();
        let found = check(dir.path());
        assert_eq!(found.0, [RuntimeState::Ok, TooOld, RuntimeState::Ok]);
        assert_eq!(remedy(found, Some(RuntimeState::Ok)), Remedy::GameFiles);
    }

    #[test]
    fn empty_or_short_files_do_not_panic() {
        for len in [0, 1, 2, 3, 0x40, 0x45, 0x4F, 0x50] {
            assert_eq!(classify(&good()[..len]), TooOld, "{len}");
        }
        let mut marker_only = good();
        marker_only.truncate(0x50);
        marker_only[0x40..0x50].copy_from_slice(WINE_MARKER);
        assert_eq!(classify(&marker_only), WineBuiltin);
        let mut sig_at_end = vec![0u8; 8];
        sig_at_end.extend_from_slice(&FIXED_FILE_INFO);
        assert_eq!(classify(&sig_at_end), TooOld);
    }

    #[test]
    fn good_files_next_to_the_game_need_nothing_whatever_system32_holds() {
        let game = check(all_good().path());
        let system32 = folder([Some(wine()), Some(wine()), Some(wine())]);
        assert_eq!(
            remedy(game, Some(check(system32.path()).state())),
            Remedy::Nothing
        );
        for system in [None, Some(Missing), Some(TooOld), Some(WineBuiltin)] {
            assert_eq!(remedy(game, system), Remedy::Nothing);
        }
    }

    #[test]
    fn remedy_without_good_files_next_to_the_game() {
        let none = FolderCheck([Missing; 3]);
        assert_eq!(remedy(none, Some(RuntimeState::Ok)), Remedy::Nothing);
        assert_eq!(remedy(none, None), Remedy::Nothing);
        assert_eq!(remedy(none, Some(WineBuiltin)), Remedy::GameFiles);
        assert_eq!(remedy(none, Some(Missing)), Remedy::Installer);
        assert_eq!(remedy(none, Some(TooOld)), Remedy::Installer);
        // A bad copy next to the game is loaded first, so it must be replaced.
        let stale = FolderCheck([RuntimeState::Ok, TooOld, Missing]);
        assert_eq!(remedy(stale, Some(RuntimeState::Ok)), Remedy::GameFiles);
        let copied_wine = FolderCheck([WineBuiltin, Missing, Missing]);
        assert_eq!(remedy(copied_wine, None), Remedy::GameFiles);
    }

    #[test]
    fn installer_runs_before_the_build_only_without_a_usable_system_runtime() {
        assert!(needed_before_build(Some(Missing)));
        assert!(needed_before_build(Some(TooOld)));
        assert!(!needed_before_build(Some(RuntimeState::Ok)));
        // Wine's stand-ins run the build's UCC.exe; no installer under Wine.
        assert!(!needed_before_build(Some(WineBuiltin)));
        // No system folder to check: off Windows.
        assert!(!needed_before_build(None));
    }

    // ---- the runtime-files zip ----

    /// A zip of `entries` written to `dir`, with its digest as a hex string.
    fn runtime_zip(dir: &Path, entries: &[(&str, &[u8])]) -> (PathBuf, Sha256Digest) {
        let path = dir.join("runtime.zip");
        let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();
        let sha = hash_file(&path).unwrap();
        (path, sha)
    }

    fn standard(bytes: &[u8]) -> Vec<(&'static str, &[u8])> {
        DLLS.iter().map(|d| (*d, bytes)).collect()
    }

    /// [`stage_files_with`], then [`commit_files`] inside a test guard.
    fn place_files_with(
        archive: &Path,
        sha: &Sha256Digest,
        system: &Path,
        approved: &[&str],
    ) -> Result<(), RuntimeFilesError> {
        let staged = stage_files_with(archive, sha, system, approved)?;
        // `system` is `<root>/game/System`.
        let root = system.parent().and_then(Path::parent).unwrap();
        crate::ut99::boundary::testing::guarded(root, |g| commit_files(g, staged))
    }

    /// [`place_files_with`] with the approved digests.
    fn place_files(
        archive: &Path,
        sha: &Sha256Digest,
        system: &Path,
    ) -> Result<(), RuntimeFilesError> {
        place_files_with(archive, sha, system, &APPROVED_RUNTIME_FILES)
    }

    /// Place with `sha` as the only approved digest.
    fn place(archive: &Path, sha: &Sha256Digest, system: &Path) -> Result<(), RuntimeFilesError> {
        let hex = sha.to_string();
        place_files_with(archive, sha, system, &[hex.as_str()])
    }

    /// The runtime files placed are noted in the game's record by the bytes
    /// that went in; one the player replaced afterwards no longer matches.
    #[test]
    fn placed_runtime_files_are_noted_in_the_games_record() {
        let dir = TempDir::new().unwrap();
        let game = dir.path().join("game");
        let system = game.join("System");
        fs::create_dir_all(&system).unwrap();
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
        .save(&game)
        .unwrap();
        let (zip, sha) = runtime_zip(dir.path(), &standard(&good()));
        place(&zip, &sha, &system).unwrap();
        let record = crate::ut99::record::BuildRecord::load(&game).unwrap();
        for dll in DLLS {
            assert!(
                record
                    .placed_as_is(&game, &format!("System/{dll}"))
                    .unwrap(),
                "{dll}"
            );
        }
        fs::write(system.join(DLLS[0]), b"another copy").unwrap();
        assert!(!record
            .placed_as_is(&game, &format!("System/{}", DLLS[0]))
            .unwrap());
    }

    /// A move of the set failing leaves the copies there as they were, and
    /// no temporary file.
    #[test]
    fn a_failed_move_leaves_the_old_runtime_files_whole() {
        let dir = TempDir::new().unwrap();
        let system = dir.path().join("game").join("System");
        fs::create_dir_all(&system).unwrap();
        for dll in DLLS {
            fs::write(system.join(dll), wine()).unwrap();
        }
        let (zip, sha) = runtime_zip(dir.path(), &standard(&good()));
        let hex = sha.to_string();
        let staged = stage_files_with(&zip, &sha, &system, &[hex.as_str()]).unwrap();
        // The third DLL's own move fails, as on a locked file.
        let mut step = |k: usize, from: &Path, to: &Path| {
            if k == 6 {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                crate::ut99::no_replace::move_to_free_name(from, to)
            }
        };
        let err = commit::replace_set_with(staged.files, &mut step).unwrap_err();
        assert!(err.left.is_empty(), "{:?}", err.left);
        assert_eq!(names_in(&system), DLLS);
        for dll in DLLS {
            assert_eq!(fs::read(system.join(dll)).unwrap(), wine(), "{dll}");
        }
    }

    /// New files the undo can't take out again are named in the error the
    /// tab shows, whether the game had a copy before or not, and so is
    /// where each old copy is.
    #[test]
    fn runtime_files_the_undo_cannot_put_back_are_named_in_the_error() {
        let dir = TempDir::new().unwrap();
        let system = dir.path().join("game").join("System");
        fs::create_dir_all(&system).unwrap();
        // No msvcp140.dll before; the other two are there.
        for dll in &DLLS[1..] {
            fs::write(system.join(dll), wine()).unwrap();
        }
        let (zip, sha) = runtime_zip(dir.path(), &standard(&good()));
        let hex = sha.to_string();
        let staged = stage_files_with(&zip, &sha, &system, &[hex.as_str()]).unwrap();
        let [first, second, third] = DLLS.map(|d| system.join(d));
        let mut second_out = 0;
        let mut step = |_: usize, from: &Path, to: &Path| {
            let aside = |p: &Path| p.to_string_lossy().contains(commit::SET_ASIDE_MARK);
            if to == third && !aside(from) {
                return Err(io::Error::other("disk full"));
            }
            if from == first && aside(to) {
                return Err(io::Error::other("held"));
            }
            if from == second && aside(to) {
                second_out += 1;
                // The first such move sets the old copy aside.
                if second_out > 1 {
                    return Err(io::Error::other("held"));
                }
            }
            crate::ut99::no_replace::move_to_free_name(from, to)
        };
        let err = commit::replace_set_with(staged.files, &mut step).unwrap_err();
        let old_second = err.left[0].1.clone();
        let message = set_error(&system, err).to_string();
        assert!(
            message.contains("msvcp140.dll is the new copy, and there was no copy before"),
            "{message}"
        );
        assert!(
            message.contains(&format!(
                "vcruntime140.dll is the new copy, and the old one is at {}",
                old_second.display()
            )),
            "{message}"
        );
        assert_eq!(fs::read(&old_second).unwrap(), wine());
        assert_eq!(fs::read(&first).unwrap(), good());
        assert_eq!(fs::read(&third).unwrap(), wine());
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Repair or Update puts the runtime files back: a `System` folder that
    /// is a link to another place is not written through.
    #[cfg(unix)]
    #[test]
    fn a_system_folder_linked_elsewhere_gets_no_runtime_files() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let game = dir.path().join("game");
        fs::create_dir(&game).unwrap();
        let system = game.join("System");
        symlink(&outside, &system).unwrap();
        let (zip, sha) = runtime_zip(dir.path(), &standard(&good()));
        let err = place(&zip, &sha, &system).unwrap_err();
        assert!(err.to_string().contains("link or junction"), "{err}");
        assert!(names_in(&outside).is_empty(), "nothing written outside");
    }

    #[test]
    fn approved_zip_replaces_wine_stand_ins_with_microsofts_files() {
        let dir = TempDir::new().unwrap();
        let system = dir.path().join("game").join("System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("MSVCP140.dll"), wine()).unwrap();
        fs::write(system.join("Core.dll"), b"core").unwrap();
        let (zip, sha) = runtime_zip(dir.path(), &standard(&good()));
        place(&zip, &sha, &system).unwrap();
        assert_eq!(check(&system).state(), RuntimeState::Ok);
        // Exactly one copy is left, nothing else is touched and no temporary
        // file stays. Where names are case-sensitive the existing copy keeps
        // its own spelling; Windows keeps whichever spelling the replacing
        // move used, and the game finds the file either way.
        let names = names_in(&system);
        if cfg!(windows) {
            let lower: Vec<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
            assert_eq!(
                lower,
                [
                    "core.dll",
                    "msvcp140.dll",
                    "vcruntime140.dll",
                    "vcruntime140_1.dll"
                ]
            );
        } else {
            assert_eq!(
                names,
                [
                    "Core.dll",
                    "MSVCP140.dll",
                    "vcruntime140.dll",
                    "vcruntime140_1.dll"
                ]
            );
        }
        assert_eq!(fs::read(system.join("MSVCP140.dll")).unwrap(), good());
        assert_eq!(fs::read(system.join("Core.dll")).unwrap(), b"core");
    }

    #[test]
    fn unapproved_digest_is_refused_before_the_zip_is_read() {
        let dir = TempDir::new().unwrap();
        let system = dir.path().join("game").join("System");
        let (zip, sha) = runtime_zip(dir.path(), &standard(&good()));
        let err = place_files_with(&zip, &sha, &system, &APPROVED_RUNTIME_FILES).unwrap_err();
        assert!(matches!(err, RuntimeFilesError::Unapproved), "{err:?}");
        assert!(!system.exists());
        // Refused even when the file is not there at all: it is never opened.
        let err = place_files(&dir.path().join("absent.zip"), &sha, &system).unwrap_err();
        assert!(matches!(err, RuntimeFilesError::Unapproved), "{err:?}");
        // An approved digest that is not the file's is refused too.
        let other = Sha256Digest::from_hex(APPROVED_RUNTIME_FILES[0]).unwrap();
        let err = place_files(&zip, &other, &system).unwrap_err();
        assert!(matches!(err, RuntimeFilesError::Digest { .. }), "{err:?}");
        assert!(!system.exists());
    }

    #[test]
    fn extra_and_path_traversing_entries_are_never_written() {
        let dir = TempDir::new().unwrap();
        let game = dir.path().join("game");
        let system = game.join("System");
        fs::create_dir_all(&system).unwrap();
        let bytes = good();
        let mut entries = standard(&bytes);
        let evil = b"evil".as_slice();
        entries.extend([
            ("../evil.dll", evil),
            ("../../msvcp140.dll", evil),
            ("sub/vcruntime140.dll", evil),
            ("Core.dll", evil),
            ("UnrealTournament.ini", evil),
        ]);
        let (zip, sha) = runtime_zip(dir.path(), &entries);
        place(&zip, &sha, &system).unwrap();
        assert_eq!(names_in(&system), DLLS);
        for dll in DLLS {
            assert_eq!(fs::read(system.join(dll)).unwrap(), good());
        }
        assert_eq!(names_in(&game), ["System"]);
        assert!(!dir.path().join("evil.dll").exists());
        assert!(!dir.path().join("msvcp140.dll").exists());
    }

    #[test]
    fn a_zip_missing_one_name_writes_nothing() {
        for absent in DLLS {
            let dir = TempDir::new().unwrap();
            let system = dir.path().join("game").join("System");
            fs::create_dir_all(&system).unwrap();
            fs::write(system.join("vcruntime140.dll"), wine()).unwrap();
            let bytes = good();
            let entries: Vec<(&str, &[u8])> = DLLS
                .iter()
                .filter(|d| **d != absent)
                .map(|d| (*d, bytes.as_slice()))
                .collect();
            let (zip, sha) = runtime_zip(dir.path(), &entries);
            let err = place(&zip, &sha, &system).unwrap_err();
            assert!(
                matches!(err, RuntimeFilesError::Entry { entry, .. } if entry == absent),
                "{absent}: {err:?}"
            );
            assert_eq!(names_in(&system), ["vcruntime140.dll"], "{absent}");
            assert_eq!(fs::read(system.join("vcruntime140.dll")).unwrap(), wine());
        }
    }

    #[test]
    fn a_name_twice_is_refused() {
        let dir = TempDir::new().unwrap();
        let system = dir.path().join("game").join("System");
        let bytes = good();
        let mut entries = standard(&bytes);
        entries.push(("MSVCP140.DLL", bytes.as_slice()));
        let (zip, sha) = runtime_zip(dir.path(), &entries);
        let err = place(&zip, &sha, &system).unwrap_err();
        assert!(matches!(err, RuntimeFilesError::Entry { .. }), "{err:?}");
        assert!(!system.exists());
    }

    /// The real zip as `just launcher-runtime-publish` writes it. Run with
    /// `UT99_RUNTIME_ZIP=<dir>/vc-runtime-14.44.35211-amd64.zip
    /// cargo test -p ncp-host real_runtime -- --ignored`.
    #[test]
    #[ignore = "needs the zip built by FragMath's just launcher-runtime-publish"]
    fn real_runtime_zip_is_approved_and_ok() {
        let zip = PathBuf::from(std::env::var("UT99_RUNTIME_ZIP").unwrap());
        let sha = hash_file(&zip).unwrap();
        let dir = TempDir::new().unwrap();
        let system = dir.path().join("game").join("System");
        fs::create_dir_all(&system).unwrap();
        place_files(&zip, &sha, &system).unwrap();
        assert_eq!(check(&system).state(), RuntimeState::Ok);
    }

    #[test]
    fn installer_exit_codes() {
        assert_eq!(outcome(Some(0)), Ok(()));
        assert_eq!(outcome(Some(3010)), Ok(()));
        assert_eq!(outcome(Some(1638)), Ok(()));
        assert_eq!(outcome(Some(1602)), Err(VcError::Declined));
        assert_eq!(outcome(Some(1603)), Err(VcError::Failed(Some(1603))));
        assert_eq!(outcome(None), Err(VcError::Failed(None)));
        assert!(VcError::Failed(Some(1603)).to_string().contains("1603"));
    }

    /// An accepted exit code is judged by the system folder looked at again.
    #[test]
    fn after_the_installer_the_system_folder_decides() {
        let ok = Some(RuntimeState::Ok);
        let gone = Some(RuntimeState::Missing);
        let old = Some(RuntimeState::TooOld);
        assert_eq!(after_install(Some(0), ok), Ok(Installed::Ready));
        assert_eq!(after_install(Some(3010), ok), Ok(Installed::Ready));
        assert_eq!(after_install(Some(1638), ok), Ok(Installed::AlreadyThere));
        assert_eq!(
            after_install(Some(3010), gone),
            Ok(Installed::RestartNeeded)
        );
        assert_eq!(after_install(Some(3010), old), Ok(Installed::RestartNeeded));
        assert_eq!(after_install(Some(0), gone), Err(VcError::StillMissing));
        assert_eq!(after_install(Some(1638), old), Err(VcError::StillMissing));
        assert_eq!(after_install(Some(1602), ok), Err(VcError::Declined));
    }
}
