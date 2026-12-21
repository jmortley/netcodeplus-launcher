//! Building a game tree from the CD image and a patch archive.
//!
//! [`stage`] fills an empty staging directory with a complete game, in the
//! order OldUnreal's own Windows installer uses (`Windows/Installer/install.php`
//! in <https://github.com/OldUnreal/FullGameInstallers>, installer v1.12, read
//! on 2026-12-15; line numbers below refer to that file):
//!
//! 1. The game's folders are copied off the GOTY CD image, less the files the
//!    installer leaves out (`install.php:328` unpacks the image with
//!    `7z x -aoa -o.. -x@skip.txt`): the stock `System/UnrealTournament.ini`
//!    and `System/User.ini` and the translated `System/*.?t` files
//!    (`skip.txt:31-32`, `skip.txt:35-44`). The patch brings its own `.int`
//!    files and `Default.ini`/`DefUser.ini`, from which the game makes the two
//!    `.ini` files on first start. Of the image's root files and other
//!    folders (setup programs, DirectX, GameSpy, `NetGamesUSA.com`) none is
//!    copied; only [`IMAGE_DIRS`] are.
//! 2. The patch archive is unpacked over it, replacing any file of the same
//!    name (`install.php:340`, `7z x -aoa`, "overwrite all"). Names are
//!    matched without regard to ASCII case, as Windows does, so a patch file
//!    respelled from the image's (`System/Botpack.u` over `System/BotPack.u`)
//!    replaces it instead of sitting beside it.
//! 3. The compressed maps (the image ships the stock maps as `Maps/*.unr.uz`)
//!    are decompressed with the patched `System/UCC.exe`, run in `System`.
//!    The first attempt is one wildcard run,
//!    `UCC.exe decompress ..\Maps\*.uz -nohomedir`, following the
//!    installer's first pass (`install.php:346`, `uz.exe decompress
//!    "..\Maps\*.uz"`). The 469f `UCC.exe` handles the wildcard and
//!    decompresses all 81 stock maps in that one run; the 469e `UCC.exe`
//!    does not (it fails with `Could not open ..\Maps\*.uz` and writes
//!    nothing). So when the wildcard run fails, or leaves a map without its
//!    output, UCC is started once per map still lacking one,
//!    `UCC.exe decompress ..\Maps\<name>.unr.uz -nohomedir`, as the
//!    installer's per-map loop does (`install.php:345-369`). UCC writes each
//!    `<name>.unr` into `System`, from where it is moved into `Maps`, and the
//!    `.uz` is then deleted. Only a run that ends successfully counts: what a
//!    failed run wrote may be cut short (a full disk), so a failed wildcard
//!    run's outputs are deleted and every map is run on its own, and a map
//!    whose own run failed stops the build, whatever it wrote. A `.uz` whose
//!    map the patch already ships decompressed is never run per map and is
//!    just deleted (`install.php:354-358`), and any output UCC wrote for it
//!    is removed from `System`.
//! 4. Last, the tree must hold the game program ([`GAME_EXE`]); then every
//!    file in it is hashed from its final bytes, and the [`BuildRecord`]
//!    listing every file with its size and SHA-256 is written, which is what
//!    marks the tree complete.
//!
//! UCC writes files of its own while it runs (`System/UnrealTournament.ini`,
//! `System/User.ini`, `System/UCC.log`, possibly a `Cache` folder). Before
//! the record is written, every file and new empty folder that appeared
//! since the first UCC run, other than the decompressed maps, is deleted.
//! Were they recorded, the player's own `User.ini` and
//! `UnrealTournament.ini` would count as launcher-owned and be left behind
//! on the next build switch, losing all settings and binds on every update.
//!
//! What the Windows installer does beyond that and this module does not: it
//! unpacks Bonus Pack 4 (`install.php:335`), copies `DM-Cybrosis][` to
//! `DOM-Cybrosis][` (`install.php:374-376`, a Bonus Pack 4 map) and writes
//! its own `UnrealTournament.ini` and `User.ini` (`install.php:380-383`).

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use thiserror::Error;
use zip::CompressionMethod;

use super::commit;
use super::iso::{IsoError, IsoImage};
use super::record::{is_launcher_marker, BuildRecord, RECORD_FILE};
use super::state::BuildOptions;
use super::verified;
use crate::zip_safety::{is_safe_entry, joined_is_within};

/// The image's top-level folders that make up the game.
pub const IMAGE_DIRS: [&str; 7] = [
    "Maps", "Music", "Sounds", "Textures", "System", "Help", "Web",
];

/// The game program, relative to a built tree. Both architectures put it in
/// `System` (the 64-bit archive replaces the 32-bit files there).
pub const GAME_EXE: &str = "System/UnrealTournament.exe";

/// SHA-256 of the one CD image a tree is built from: the UT GOTY CD
/// (`UT_GOTY_CD1.iso`, 649 633 792 bytes). The image never changes, so its
/// digest is fixed here and the signed manifest only names where to download
/// it. An install refuses an image with any other digest before downloading
/// it, so nothing of another image is ever extracted ([`image_approved`]).
/// The patch archive is not listed here: it is named by the manifest alone.
pub const APPROVED_IMAGE: &str = "e184984ca88f001c5ddd52035d76cd64e266e26c74975161b5ed72366c74704f";

/// Whether `digest` is [`APPROVED_IMAGE`].
#[must_use]
pub fn image_approved(digest: &Sha256Digest) -> bool {
    Sha256Digest::from_hex(APPROVED_IMAGE).is_ok_and(|approved| approved == *digest)
}

/// Files directly in the image's `System` that are not copied
/// (`skip.txt:31-32`), lower case.
const SKIPPED_SYSTEM_FILES: [&str; 2] = ["unrealtournament.ini", "user.ini"];

/// Extensions of the translated files directly in the image's `System`, which
/// are not copied (`skip.txt:35-44`).
const SKIPPED_SYSTEM_EXTENSIONS: [&str; 10] = [
    "ctt", "det", "elt", "est", "frt", "int", "itt", "nlt", "ptt", "rut",
];

/// How often progress is reported within a phase, matching
/// [`crate::extract`].
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Why a tree could not be built. Whatever was written before the error is
/// left in the staging directory, without a record, for the caller to remove.
#[derive(Debug, Error)]
pub enum StageError {
    /// The staging directory already holds something.
    #[error("staging directory {} is not empty", path.display())]
    NotEmpty {
        /// The staging directory.
        path: PathBuf,
    },

    /// The image or the patch archive no longer has the digest it was
    /// downloaded with.
    #[error("{} no longer matches the signed manifest", path.display())]
    Changed {
        /// The file.
        path: PathBuf,
    },

    /// Reading the CD image failed.
    #[error("CD image: {0}")]
    Image(#[from] IsoError),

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

    /// The patch archive could not be opened or read.
    #[error("could not read the patch archive {}: {source}", path.display())]
    Zip {
        /// The archive.
        path: PathBuf,
        /// What the `zip` crate found wrong.
        #[source]
        source: zip::result::ZipError,
    },

    /// A patch entry name that would escape the tree (absolute, `..`,
    /// drive or UNC prefix, reserved characters). Nothing is unpacked.
    #[error("unsafe path in the patch archive: {0:?}")]
    UnsafeEntry(String),

    /// A patch entry compressed with something other than Deflate or Store.
    /// Nothing is unpacked.
    #[error("{entry:?} in the patch archive uses {method}; only Deflate and Store are supported")]
    UnsupportedCompression {
        /// The entry's name.
        entry: String,
        /// Its compression method.
        method: String,
    },

    /// A patch entry that is a file where the tree has a directory of that
    /// name, or the reverse.
    #[error("{entry:?} in the patch archive clashes with {existing:?} in the tree")]
    Clash {
        /// The entry's name.
        entry: String,
        /// The path already in the tree.
        existing: String,
    },

    /// The tree has compressed maps but no `System/UCC.exe` to decompress
    /// them with.
    #[error("the tree has no System/UCC.exe to decompress the maps with")]
    MissingUcc,

    /// The tree lacks a file every game needs: the patch did not bring it.
    #[error("the built tree has no {0}")]
    Incomplete(&'static str),

    /// Running `UCC.exe decompress` on a map failed.
    #[error("UCC.exe decompress {map}: {source}")]
    Decompress {
        /// The compressed file, relative to the tree's root.
        map: String,
        /// What the runner reported.
        #[source]
        source: io::Error,
    },
}

/// The step [`stage`] is in, for progress reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagePhase {
    /// Copying the game's folders off the CD image; progress in bytes.
    CopyImage,
    /// Unpacking the patch archive over them; progress in bytes.
    UnpackPatch,
    /// Decompressing the maps; progress in files.
    DecompressMaps,
    /// Reading every file of the finished tree for its digest; progress in
    /// bytes.
    HashFiles,
}

/// The patch archive a tree is built from, and what its record says about it.
#[derive(Debug, Clone, Copy)]
pub struct PatchArchive<'a> {
    /// The downloaded zip, checked against `sha256` again through the handle
    /// it is unpacked from.
    pub path: &'a Path,
    /// OldUnreal's release tag of the patch (e.g. `"v469f-rc7"`).
    pub tag: &'a str,
    /// Architecture of the archive.
    pub arch: Arch,
    /// SHA-256 of the archive.
    pub sha256: Sha256Digest,
    /// The boxes that selected this archive.
    pub options: BuildOptions,
}

/// Runs `UCC.exe` for [`stage`].
///
/// Implemented for [`ProcessRunner`], which starts the real program, and for
/// any `FnMut(&Path, &[OsString], &Path) -> io::Result<()>`, so tests can
/// stand in for it.
pub trait UccRunner {
    /// Run `program` with `args` in the working directory `cwd` and wait for
    /// it.
    ///
    /// # Errors
    ///
    /// Any error starting the program, or an error describing how it failed
    /// when it exits unsuccessfully.
    fn run(&mut self, program: &Path, args: &[OsString], cwd: &Path) -> io::Result<()>;
}

impl<F> UccRunner for F
where
    F: FnMut(&Path, &[OsString], &Path) -> io::Result<()>,
{
    fn run(&mut self, program: &Path, args: &[OsString], cwd: &Path) -> io::Result<()> {
        self(program, args, cwd)
    }
}

/// Starts the program as a child process and waits for it, with no console
/// window on Windows. Its input is empty and its output is kept only to
/// report a failure.
#[derive(Debug, Clone, Default)]
pub struct ProcessRunner {
    prefix: Vec<OsString>,
}

impl ProcessRunner {
    /// A runner that starts the program directly.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A runner that starts `prefix` with the program and its arguments
    /// appended, e.g. `["wine"]` to run `UCC.exe` off Windows.
    #[must_use]
    pub fn with_prefix<I, S>(prefix: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        Self {
            prefix: prefix.into_iter().map(Into::into).collect(),
        }
    }
}

impl UccRunner for ProcessRunner {
    fn run(&mut self, program: &Path, args: &[OsString], cwd: &Path) -> io::Result<()> {
        let mut command = match self.prefix.split_first() {
            Some((first, rest)) => {
                let mut command = Command::new(first);
                command.args(rest).arg(program);
                command
            }
            None => Command::new(program),
        };
        command.args(args).current_dir(cwd).stdin(Stdio::null());
        #[cfg(windows)]
        hide_console(&mut command);

        let output = command.output()?;
        if output.status.success() {
            return Ok(());
        }
        let last_line = [&output.stdout, &output.stderr]
            .into_iter()
            .flat_map(|bytes| {
                String::from_utf8_lossy(bytes)
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .last();
        let said = last_line.map_or_else(String::new, |line| format!(": {line}"));
        Err(io::Error::other(format!(
            "{} exited with {}{said}",
            program.display(),
            output.status
        )))
    }
}

/// Keep a console program from opening a console window.
#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    /// `CREATE_NO_WINDOW` from the Win32 process creation flags.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

/// Build a complete game tree in `dest` from the CD image at `image` and the
/// patch archive `patch`, as described in the [module documentation](self),
/// and return the record written into it.
///
/// `dest` must be empty or not exist yet. `runner` runs `UCC.exe` to
/// decompress the maps: once with a wildcard (469f), then once per map the
/// wildcard left without output, or for every map when the wildcard run
/// failed (469e cannot take the wildcard). Unlike the Windows installer,
/// which keeps the `.uz` of a map that produced no output
/// (`install.php:365-368`) and carries on, a map without output after its
/// own run, or whose own run failed, is an error here: a half-decompressed
/// map set is not a game worth recording.
///
/// `on_progress(phase, done, total)` is called at the start and end of each
/// phase and, throttled, while it runs.
///
/// The image (`image_sha256`) and the patch archive are each checked
/// against their digest through the handle that is then read
/// ([`super::verified`]), so a file put under their name after an earlier
/// check is never built from.
///
/// # Errors
///
/// [`StageError::NotEmpty`] if `dest` holds anything,
/// [`StageError::Changed`] if the image or the archive does not have its
/// digest, [`StageError::Image`] if the image cannot be read,
/// [`StageError::Zip`], [`StageError::UnsafeEntry`] and
/// [`StageError::UnsupportedCompression`] for a patch archive that cannot be
/// unpacked (the last two before anything is unpacked),
/// [`StageError::Clash`] for a patch file where the tree has a directory or
/// the reverse, [`StageError::MissingUcc`] and [`StageError::Decompress`] if
/// the maps cannot be decompressed, [`StageError::Incomplete`] when the tree
/// lacks [`GAME_EXE`], and [`StageError::Io`] for any filesystem failure. On
/// error no record is written.
pub fn stage(
    image: &Path,
    image_sha256: &Sha256Digest,
    patch: &PatchArchive<'_>,
    dest: &Path,
    runner: &mut impl UccRunner,
    mut on_progress: impl FnMut(StagePhase, u64, u64),
) -> Result<BuildRecord, StageError> {
    ensure_empty(dest)?;

    let image_file = verified::open(image, image_sha256)
        .map_err(io_error("check CD image", image))?
        .map_err(|_| StageError::Changed {
            path: image.to_path_buf(),
        })?;
    let mut iso = IsoImage::from_file(image_file, image)?;
    iso.extract(&IMAGE_DIRS, dest, |done, total| {
        on_progress(StagePhase::CopyImage, done, total);
    })?;
    let mut tree = Tree::scan(dest)?;
    tree.remove_skipped()?;

    unpack_patch(&mut tree, patch, &mut on_progress)?;
    let before = walk(dest)?;
    let decompressed = decompress_maps(&mut tree, runner, &mut on_progress)?;
    remove_byproducts(dest, &before, &decompressed)?;

    let files: BTreeSet<String> = list_files(dest)?
        .into_iter()
        .filter(|path| !path.eq_ignore_ascii_case(RECORD_FILE))
        .collect();
    if !files.iter().any(|path| path.eq_ignore_ascii_case(GAME_EXE)) {
        return Err(StageError::Incomplete(GAME_EXE));
    }
    // Taken from the bytes as they are now, after the patch overwrote image
    // files and UCC rewrote the maps, so each digest is the file's final one.
    // The launcher's own markers (the staging sentinel holds a fresh nonce on
    // every build) are in `files` but not hashed: they are not the game's.
    let game_files: BTreeSet<String> = files
        .iter()
        .filter(|path| !is_launcher_marker(path))
        .cloned()
        .collect();
    let hashes = super::tree::hash_files(dest, &game_files, |done, total| {
        on_progress(StagePhase::HashFiles, done, total);
    })
    .map_err(io_error("read the built tree", dest))?;
    let record = BuildRecord {
        tag: patch.tag.to_owned(),
        arch: patch.arch,
        sha256: patch.sha256,
        files,
        hashes,
        options: Some(patch.options),
        preset: None,
        clean_install: false,
        settings_from: None,
        placed: Default::default(),
    };
    record
        .save(dest)
        .map_err(io_error("write build record", dest))?;
    Ok(record)
}

/// Create `dest` if it does not exist, or refuse it if it holds anything but
/// the launcher's own sentinel, which the switch writes into it first
/// ([`super::switch::begin_staging`]).
fn ensure_empty(dest: &Path) -> Result<(), StageError> {
    match fs::read_dir(dest) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(io_error("read staging directory", dest))?;
                if entry.file_name() != super::switch::SENTINEL {
                    return Err(StageError::NotEmpty {
                        path: dest.to_path_buf(),
                    });
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dest).map_err(io_error("create staging directory", dest))
        }
        Err(e) => Err(io_error("read staging directory", dest)(e)),
    }
}

/// Unpack every entry of the patch archive `patch` over `tree`, read through
/// the handle its digest is checked on. Every name and compression method is
/// checked before anything is written.
///
/// What it writes is bounded by the archive's own listing: the archive is
/// the signed one (digest checked on the handle read), every entry lands
/// inside the tree ([`is_safe_entry`], [`joined_is_within`]), and the `zip`
/// reader fails an entry as soon as it unpacks past the uncompressed size
/// the archive lists for it, so the sum of those sizes (`total`) is the most
/// that can be written.
fn unpack_patch(
    tree: &mut Tree,
    patch: &PatchArchive<'_>,
    on_progress: &mut impl FnMut(StagePhase, u64, u64),
) -> Result<(), StageError> {
    let archive_path = patch.path;
    let zip_error = |source| StageError::Zip {
        path: archive_path.to_path_buf(),
        source,
    };
    let file = verified::open(archive_path, &patch.sha256)
        .map_err(io_error("open patch archive", archive_path))?
        .map_err(|_| StageError::Changed {
            path: archive_path.to_path_buf(),
        })?;
    let mut archive = zip::ZipArchive::new(file).map_err(zip_error)?;

    let mut total = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?;
        if !is_safe_entry(&name) || joined_is_within(&tree.root, &name).is_none() {
            return Err(StageError::UnsafeEntry(name.to_string()));
        }
        let method = entry.compression();
        if !matches!(
            method,
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
            return Err(StageError::UnsupportedCompression {
                entry: name.to_string(),
                method: format!("{method:?}"),
            });
        }
        total = total.saturating_add(entry.size());
    }

    let mut written = 0u64;
    let mut last = Instant::now();
    on_progress(StagePhase::UnpackPatch, 0, total);
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?.to_string();
        let components: Vec<&str> = name.split(['/', '\\']).filter(|c| !c.is_empty()).collect();
        if entry.is_dir() || name.ends_with(['/', '\\']) {
            tree.dir(&components, &name)?;
            continue;
        }
        let path = tree.file(&components, &name)?;
        let mut out = File::create(&path).map_err(io_error("create file", &path))?;
        written += io::copy(&mut entry, &mut out).map_err(io_error("unpack patch file", &path))?;
        if last.elapsed() >= PROGRESS_INTERVAL {
            on_progress(StagePhase::UnpackPatch, written, total);
            last = Instant::now();
        }
    }
    on_progress(StagePhase::UnpackPatch, written, total);
    Ok(())
}

/// Decompress every `Maps/*.uz` file in `tree` with `System/UCC.exe`: one
/// wildcard run (enough for 469f), then one run per map still lacking its
/// output (469e), as described in the [module documentation](self). Returns
/// the decompressed maps now in `Maps`.
fn decompress_maps(
    tree: &mut Tree,
    runner: &mut impl UccRunner,
    on_progress: &mut impl FnMut(StagePhase, u64, u64),
) -> Result<BTreeSet<String>, StageError> {
    let mut compressed: Vec<String> = tree
        .entries
        .values()
        .filter(|known| {
            !known.is_dir
                && has_extension(&known.path, ".uz")
                && known.path.split_once('/').is_some_and(|(dir, name)| {
                    dir.eq_ignore_ascii_case("Maps") && !name.contains('/')
                })
        })
        .map(|known| known.path.clone())
        .collect();
    compressed.sort();
    let total = compressed.len() as u64;
    on_progress(StagePhase::DecompressMaps, 0, total);
    if compressed.is_empty() {
        return Ok(BTreeSet::new());
    }

    let ucc = tree
        .find("System/UCC.exe")
        .filter(|known| !known.is_dir)
        .map(|known| tree.on_disk(&known.path))
        .ok_or(StageError::MissingUcc)?;
    let system = ucc.parent().unwrap_or(&tree.root).to_path_buf();

    // Each map with its output name, its target in `Maps`, and whether the
    // patch already shipped that target, decided before UCC runs.
    let maps: Vec<(String, String, String, bool)> = compressed
        .into_iter()
        .map(|uz| {
            let (dir, name) = uz.rsplit_once('/').unwrap_or(("", &uz));
            let output = name[..name.len() - ".uz".len()].to_owned();
            let target = join(dir, &output);
            let shipped = tree.find(&target).is_some();
            (uz, output, target, shipped)
        })
        .collect();

    let args = [
        OsString::from("decompress"),
        OsString::from("..\\Maps\\*.uz"),
        OsString::from("-nohomedir"),
    ];
    // 469e rejects the wildcard, so its error is not fatal: every map is
    // then run on its own below. What a failed run left may be cut short,
    // so none of it is kept.
    if runner.run(&ucc, &args, &system).is_err() {
        for (_, output, _, _) in &maps {
            remove_output(&system.join(output))?;
        }
    }

    let missing: Vec<usize> = maps
        .iter()
        .enumerate()
        .filter(|(_, (_, output, _, shipped))| !shipped && !system.join(output).is_file())
        .map(|(index, _)| index)
        .collect();
    let mut failures: Vec<Option<io::Error>> = maps.iter().map(|_| None).collect();
    let mut decompressed = BTreeSet::new();
    let fallback_total = missing.len() as u64;
    for (done, &index) in missing.iter().enumerate() {
        let uz = &maps[index].0;
        let name = uz.rsplit_once('/').map_or(uz.as_str(), |(_, name)| name);
        let args = [
            OsString::from("decompress"),
            OsString::from(format!("..\\Maps\\{name}")),
            OsString::from("-nohomedir"),
        ];
        failures[index] = runner.run(&ucc, &args, &system).err();
        // A run that failed counts as having written nothing.
        if failures[index].is_some() {
            remove_output(&system.join(&maps[index].1))?;
        }
        let done = done as u64 + 1;
        on_progress(
            StagePhase::DecompressMaps,
            total - fallback_total + done,
            total,
        );
    }

    for ((uz, output, target, shipped), failure) in maps.into_iter().zip(failures) {
        let produced = system.join(&output);
        if shipped {
            if produced.is_file() {
                fs::remove_file(&produced).map_err(io_error("remove surplus map", &produced))?;
            }
        } else if produced.is_file() {
            let target_path = tree.on_disk(&target);
            commit::rename(&produced, &target_path)
                .map_err(io_error("move decompressed map", &produced))?;
            tree.insert(&target, false);
            decompressed.insert(target);
        } else {
            return Err(StageError::Decompress {
                map: uz,
                source: failure.unwrap_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("no System/{output} was written"),
                    )
                }),
            });
        }
        let uz_path = tree.on_disk(&uz);
        fs::remove_file(&uz_path).map_err(io_error("remove compressed map", &uz_path))?;
        tree.entries.remove(&uz.to_ascii_lowercase());
    }
    on_progress(StagePhase::DecompressMaps, total, total);
    Ok(decompressed)
}

/// Delete what UCC wrote at `output`, when anything is there.
fn remove_output(output: &Path) -> Result<(), StageError> {
    match fs::remove_file(output) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(io_error("remove the output of a failed UCC run", output)(e))
        }
        _ => Ok(()),
    }
}

/// Delete what UCC left in the tree besides the `decompressed` maps: every
/// file not in `before` (the walk taken before the first run) and every
/// directory not in `before` that is then empty.
fn remove_byproducts(
    root: &Path,
    before: &[(String, bool)],
    decompressed: &BTreeSet<String>,
) -> Result<(), StageError> {
    let before: BTreeSet<&str> = before.iter().map(|(path, _)| path.as_str()).collect();
    let mut new_dirs = Vec::new();
    for (path, is_dir) in walk(root)? {
        if before.contains(path.as_str()) || decompressed.contains(&path) {
            continue;
        }
        let on_disk = root.join(&path);
        if is_dir {
            new_dirs.push(on_disk);
        } else {
            fs::remove_file(&on_disk).map_err(io_error("remove UCC by-product", &on_disk))?;
        }
    }
    // Deepest first, so a directory's emptied children are gone before it.
    new_dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in new_dirs {
        let empty = fs::read_dir(&dir)
            .map_err(io_error("read directory", &dir))?
            .next()
            .is_none();
        if empty {
            fs::remove_dir(&dir).map_err(io_error("remove UCC by-product", &dir))?;
        }
    }
    Ok(())
}

/// Whether the `/`-separated `path` ends in `extension` (with its dot),
/// ignoring ASCII case.
fn has_extension(path: &str, extension: &str) -> bool {
    path.len() > extension.len()
        && path.as_bytes()[path.len() - extension.len()..]
            .eq_ignore_ascii_case(extension.as_bytes())
}

/// `dir` and `name` joined with `/`, or `name` when `dir` is the root.
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// A path in the tree as it is spelled on disk.
#[derive(Debug)]
struct Known {
    /// Relative to the root, `/`-separated.
    path: String,
    is_dir: bool,
}

/// Every file and directory in the tree being built, by lower-cased relative
/// path, so a path can be found the way Windows finds it.
#[derive(Debug)]
struct Tree {
    root: PathBuf,
    entries: HashMap<String, Known>,
}

impl Tree {
    /// Index everything under `root`.
    fn scan(root: &Path) -> Result<Self, StageError> {
        let mut tree = Self {
            root: root.to_path_buf(),
            entries: HashMap::new(),
        };
        for (path, is_dir) in walk(root)? {
            tree.insert(&path, is_dir);
        }
        Ok(tree)
    }

    fn insert(&mut self, path: &str, is_dir: bool) {
        self.entries.insert(
            path.to_ascii_lowercase(),
            Known {
                path: path.to_owned(),
                is_dir,
            },
        );
    }

    /// The entry at the `/`-separated `path`, ignoring ASCII case.
    fn find(&self, path: &str) -> Option<&Known> {
        self.entries.get(&path.to_ascii_lowercase())
    }

    /// `path` as a filesystem path under the root.
    fn on_disk(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.root.clone(), |out, c| out.join(c))
    }

    /// Delete the image files the installer does not copy: see
    /// [`SKIPPED_SYSTEM_FILES`] and [`SKIPPED_SYSTEM_EXTENSIONS`].
    fn remove_skipped(&mut self) -> Result<(), StageError> {
        let skipped: Vec<String> = self
            .entries
            .iter()
            .filter(|(key, known)| !known.is_dir && is_skipped(key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in skipped {
            if let Some(known) = self.entries.remove(&key) {
                let path = self.on_disk(&known.path);
                fs::remove_file(&path).map_err(io_error("remove skipped image file", &path))?;
            }
        }
        Ok(())
    }

    /// Make sure the directory `components` exists, reusing directories
    /// already there under any spelling, and return its path as spelled on
    /// disk (`/`-separated, empty for the root). `entry` is the archive name,
    /// for errors.
    fn dir(&mut self, components: &[&str], entry: &str) -> Result<String, StageError> {
        let mut path = String::new();
        for component in components {
            let wanted = join(&path, component);
            match self.find(&wanted) {
                Some(known) if known.is_dir => path.clone_from(&known.path),
                Some(known) => {
                    return Err(StageError::Clash {
                        entry: entry.to_owned(),
                        existing: known.path.clone(),
                    })
                }
                None => {
                    let on_disk = self.on_disk(&wanted);
                    fs::create_dir(&on_disk).map_err(io_error("create directory", &on_disk))?;
                    self.insert(&wanted, true);
                    path = wanted;
                }
            }
        }
        Ok(path)
    }

    /// Make room for the file `components`: create its directory, delete any
    /// file of that name under another spelling, and return where to write
    /// it, spelled as the archive spells its name. `entry` is the archive
    /// name, for errors.
    fn file(&mut self, components: &[&str], entry: &str) -> Result<PathBuf, StageError> {
        let Some((name, parents)) = components.split_last() else {
            return Err(StageError::UnsafeEntry(entry.to_owned()));
        };
        let dir = self.dir(parents, entry)?;
        let path = join(&dir, name);
        if let Some(known) = self.find(&path) {
            if known.is_dir {
                return Err(StageError::Clash {
                    entry: entry.to_owned(),
                    existing: known.path.clone(),
                });
            }
            let old = self.on_disk(&known.path);
            fs::remove_file(&old).map_err(io_error("replace file", &old))?;
        }
        self.insert(&path, false);
        Ok(self.on_disk(&path))
    }
}

/// Whether the lower-cased tree path `key` is an image file the installer
/// does not copy.
fn is_skipped(key: &str) -> bool {
    let Some(name) = key.strip_prefix("system/").filter(|n| !n.contains('/')) else {
        return false;
    };
    SKIPPED_SYSTEM_FILES.contains(&name)
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| SKIPPED_SYSTEM_EXTENSIONS.contains(&ext))
}

/// Every file under `root`, `/`-separated and relative to it, sorted.
fn list_files(root: &Path) -> Result<BTreeSet<String>, StageError> {
    Ok(walk(root)?
        .into_iter()
        .filter(|(_, is_dir)| !is_dir)
        .map(|(path, _)| path)
        .collect())
}

/// Every file and directory under `root`, `/`-separated and relative to it,
/// each with whether it is a directory.
fn walk(root: &Path) -> Result<Vec<(String, bool)>, StageError> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, relative)) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(io_error("read directory", &dir))?;
        for entry in entries {
            let entry = entry.map_err(io_error("read directory", &dir))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(io_error("read file type", &path))?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return Err(io_error("read file name", &path)(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the name is not valid UTF-8",
                )));
            };
            let child = join(&relative, &name);
            found.push((child.clone(), file_type.is_dir()));
            if file_type.is_dir() {
                stack.push((path, child));
            }
        }
    }
    Ok(found)
}

/// Map an `io::Error` to [`StageError::Io`] for `action` on `path`.
fn io_error<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> StageError + 'a {
    move |source| StageError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Write;
    use tempfile::TempDir;

    // The image builder below is a copy of the one in `iso.rs`'s tests.

    /// Length of a logical block.
    const BLOCK_LEN: usize = 2048;
    /// Record flag: the record is a directory.
    const FLAG_DIRECTORY: u8 = 0x02;

    /// A file or directory in a synthetic image, with its real-case name.
    enum Node {
        File(String, Vec<u8>),
        Dir(String, Vec<Node>),
    }

    fn file(name: &str, data: &[u8]) -> Node {
        Node::File(name.to_owned(), data.to_vec())
    }

    fn dir(name: &str, children: Vec<Node>) -> Node {
        Node::Dir(name.to_owned(), children)
    }

    /// A directory record with both halves of its both-endian fields filled.
    fn record(name: &[u8], extent: u32, size: u32, flags: u8) -> Vec<u8> {
        let len = 33 + name.len() + (name.len() + 1) % 2;
        let mut r = vec![0u8; len];
        r[0] = u8::try_from(len).unwrap();
        r[2..6].copy_from_slice(&extent.to_le_bytes());
        r[6..10].copy_from_slice(&extent.to_be_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[14..18].copy_from_slice(&size.to_be_bytes());
        r[25] = flags;
        r[28..30].copy_from_slice(&1u16.to_le_bytes());
        r[30..32].copy_from_slice(&1u16.to_be_bytes());
        r[32] = u8::try_from(name.len()).unwrap();
        r[33..33 + name.len()].copy_from_slice(name);
        r
    }

    /// A record name as the primary (upper case) or Joliet (UCS-2) tree
    /// writes it, with a `;1` version on files.
    fn encode_name(name: &str, joliet: bool, is_file: bool) -> Vec<u8> {
        let mut name = if joliet {
            name.to_owned()
        } else {
            name.to_ascii_uppercase()
        };
        if is_file {
            name.push_str(";1");
        }
        if joliet {
            name.encode_utf16().flat_map(u16::to_be_bytes).collect()
        } else {
            name.into_bytes()
        }
    }

    /// Builds an image block by block.
    struct Builder {
        image: Vec<u8>,
    }

    impl Builder {
        fn alloc(&mut self, blocks: usize) -> u32 {
            let at = self.image.len() / BLOCK_LEN;
            self.image.resize(self.image.len() + blocks * BLOCK_LEN, 0);
            u32::try_from(at).unwrap()
        }

        /// Lay out the directory holding `nodes` and everything under it,
        /// packing its records so none crosses a block. Returns its extent
        /// and size.
        fn directory(&mut self, nodes: &[Node], parent: Option<u32>, joliet: bool) -> (u32, u32) {
            let names: Vec<Vec<u8>> = nodes
                .iter()
                .map(|node| match node {
                    Node::File(name, _) => encode_name(name, joliet, true),
                    Node::Dir(name, _) => encode_name(name, joliet, false),
                })
                .collect();
            let lens = [&[0u8][..], &[1u8][..]]
                .into_iter()
                .chain(names.iter().map(Vec::as_slice))
                .map(|name| record(name, 0, 0, 0).len());
            let mut blocks = 1;
            let mut used = 0;
            for len in lens {
                if used + len > BLOCK_LEN {
                    blocks += 1;
                    used = 0;
                }
                used += len;
            }
            let extent = self.alloc(blocks);
            let size = u32::try_from(blocks * BLOCK_LEN).unwrap();
            let parent = parent.unwrap_or(extent);

            let mut records = vec![
                record(&[0], extent, size, FLAG_DIRECTORY),
                record(&[1], parent, BLOCK_LEN as u32, FLAG_DIRECTORY),
            ];
            for (node, name) in nodes.iter().zip(&names) {
                records.push(match node {
                    Node::File(_, data) => {
                        let at = self.alloc(data.len().div_ceil(BLOCK_LEN));
                        let start = at as usize * BLOCK_LEN;
                        self.image[start..start + data.len()].copy_from_slice(data);
                        record(name, at, u32::try_from(data.len()).unwrap(), 0)
                    }
                    Node::Dir(_, children) => {
                        let (at, len) = self.directory(children, Some(extent), joliet);
                        record(name, at, len, FLAG_DIRECTORY)
                    }
                });
            }

            let mut pos = extent as usize * BLOCK_LEN;
            let mut block_end = pos + BLOCK_LEN;
            for r in records {
                if pos + r.len() > block_end {
                    pos = block_end;
                    block_end += BLOCK_LEN;
                }
                self.image[pos..pos + r.len()].copy_from_slice(&r);
                pos += r.len();
            }
            (extent, size)
        }
    }

    /// A volume descriptor of `kind` whose root directory is `root`, in an
    /// image of `blocks` blocks.
    fn descriptor(
        kind: u8,
        root: Option<(u32, u32)>,
        escape: Option<&[u8]>,
        blocks: u32,
    ) -> Vec<u8> {
        let mut d = vec![0u8; BLOCK_LEN];
        d[0] = kind;
        d[1..6].copy_from_slice(b"CD001");
        d[6] = 1;
        if let Some(escape) = escape {
            d[88..88 + escape.len()].copy_from_slice(escape);
        }
        if let Some((extent, size)) = root {
            d[80..84].copy_from_slice(&blocks.to_le_bytes());
            d[84..88].copy_from_slice(&blocks.to_be_bytes());
            for at in [120, 124] {
                d[at..at + 2].copy_from_slice(&1u16.to_le_bytes());
                d[at + 2..at + 4].copy_from_slice(&1u16.to_be_bytes());
            }
            d[128..130].copy_from_slice(&2048u16.to_le_bytes());
            d[130..132].copy_from_slice(&2048u16.to_be_bytes());
            d[156..190].copy_from_slice(&record(&[0], extent, size, FLAG_DIRECTORY));
        }
        d
    }

    /// An image of `tree` with a primary descriptor and a Joliet descriptor
    /// over a second copy of the tree.
    fn build_image(tree: &[Node]) -> Vec<u8> {
        let mut b = Builder {
            image: vec![0u8; 20 * BLOCK_LEN],
        };
        let primary = b.directory(tree, None, false);
        let joliet = b.directory(tree, None, true);
        let blocks = u32::try_from(b.image.len() / BLOCK_LEN).unwrap();
        let descriptors = [
            descriptor(1, Some(primary), None, blocks),
            descriptor(2, Some(joliet), Some(b"%/E"), blocks),
            descriptor(255, None, None, blocks),
        ];
        for (i, d) in descriptors.iter().enumerate() {
            let at = (16 + i) * BLOCK_LEN;
            b.image[at..at + BLOCK_LEN].copy_from_slice(d);
        }
        b.image
    }

    /// A small GOTY CD: the game's folders, a skipped folder and root files,
    /// stock `.ini` and translation files, and two compressed maps.
    fn sample_image() -> Vec<u8> {
        build_image(&[
            dir(
                "Maps",
                vec![
                    file("CTF-Face.unr.uz", b"face"),
                    file("DM-Deck16][.unr.uz", b"deck"),
                ],
            ),
            dir("Music", vec![file("Foregone.umx", b"music")]),
            dir("Sounds", vec![file("Announcer.uax", b"sounds")]),
            dir("Textures", vec![file("Palettes.utx", b"palettes")]),
            dir(
                "System",
                vec![
                    file("BotPack.u", b"image botpack"),
                    file("Core.u", b"image core"),
                    file("Core.int", b"image core int"),
                    file("Core.frt", b"image core frt"),
                    file("UnrealTournament.ini", b"image ini"),
                    file("User.ini", b"image user"),
                ],
            ),
            dir("Help", vec![file("ReadMe.txt", b"read me")]),
            dir("Web", vec![dir("inc", vec![file("header.inc", b"web")])]),
            dir("DirectX7", vec![file("DXSETUP.exe", b"MZ")]),
            file("Setup.exe", b"MZ"),
        ])
    }

    /// Entries of a patch zip: a name and its bytes, or a directory when the
    /// name ends in `/`.
    fn sample_patch() -> Vec<(&'static str, &'static [u8])> {
        vec![
            ("System/", b""),
            ("System/Botpack.u", b"patch botpack"),
            ("System/UCC.exe", b"MZ ucc"),
            ("System/UnrealTournament.exe", b"MZ game"),
            ("System/Core.int", b"patch core int"),
            ("System/Default.ini", b"defaults"),
            ("SystemLocalized/fr/Core.frt", b"patch core frt"),
            ("textures/LadrStatic.utx", b"patch texture"),
            ("Web/inc/footer.inc", b"patch web"),
            ("LICENSE.md", b"license"),
        ]
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(File::create(path).unwrap());
        for (i, (name, data)) in entries.iter().enumerate() {
            let method = if i % 2 == 0 {
                CompressionMethod::Deflated
            } else {
                CompressionMethod::Stored
            };
            let opts = zip::write::SimpleFileOptions::default().compression_method(method);
            if name.ends_with('/') {
                w.add_directory(*name, opts).unwrap();
            } else {
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
        }
        w.finish().unwrap();
    }

    /// The inputs of one staging run in a temporary directory.
    struct Fixture {
        tmp: TempDir,
        image: PathBuf,
        patch: PathBuf,
        dest: PathBuf,
    }

    impl Fixture {
        fn new(entries: &[(&str, &[u8])]) -> Self {
            let tmp = TempDir::new().unwrap();
            let image = tmp.path().join("UT_GOTY_CD1.iso");
            fs::write(&image, sample_image()).unwrap();
            let patch = tmp.path().join("patch.zip");
            write_zip(&patch, entries);
            let dest = tmp.path().join("stage");
            Self {
                tmp,
                image,
                patch,
                dest,
            }
        }

        fn archive(&self) -> PatchArchive<'_> {
            PatchArchive {
                path: &self.patch,
                tag: "v469f-rc7",
                arch: Arch::WindowsAmd64,
                sha256: digest_of(&self.patch),
                options: BuildOptions::default(),
            }
        }

        fn image_sha256(&self) -> Sha256Digest {
            digest_of(&self.image)
        }

        fn stage(&self, runner: &mut impl UccRunner) -> Result<BuildRecord, StageError> {
            stage(
                &self.image,
                &self.image_sha256(),
                &self.archive(),
                &self.dest,
                runner,
                |_, _, _| {},
            )
        }

        fn read(&self, path: &str) -> Vec<u8> {
            fs::read(self.dest.join(path)).unwrap()
        }
    }

    /// SHA-256 of the file at `path`, as the signed manifest would name it.
    fn digest_of(path: &Path) -> Sha256Digest {
        use sha2::{Digest, Sha256};
        Sha256Digest::from_bytes(Sha256::digest(fs::read(path).unwrap()).into())
    }

    /// Stands in for `UCC.exe decompress ..\Maps\*.uz`: checks it is asked
    /// that way, then writes `System/<name>.unr` for every `Maps/*.uz`, into
    /// the working directory, where the real one writes it.
    fn fake_ucc(program: &Path, args: &[OsString], cwd: &Path) -> io::Result<()> {
        fake_ucc_skipping(program, args, cwd, "")
    }

    /// [`fake_ucc`] that writes nothing for the map named `skip`.
    fn fake_ucc_skipping(
        program: &Path,
        args: &[OsString],
        cwd: &Path,
        skip: &str,
    ) -> io::Result<()> {
        assert_eq!(program, cwd.join("UCC.exe"));
        assert!(program.is_file());
        assert_eq!(args, ["decompress", "..\\Maps\\*.uz", "-nohomedir"]);
        for entry in fs::read_dir(cwd.parent().unwrap().join("Maps"))? {
            let path = entry?.path();
            let name = path.file_name().unwrap().to_str().unwrap();
            let Some(output) = name.strip_suffix(".uz") else {
                continue;
            };
            if output == skip {
                continue;
            }
            let mut data = b"decompressed ".to_vec();
            data.extend_from_slice(&fs::read(&path)?);
            fs::write(cwd.join(output), data)?;
        }
        write_byproducts(cwd)
    }

    /// Writes what the real UCC creates of its own on every run.
    fn write_byproducts(system: &Path) -> io::Result<()> {
        for name in ["UnrealTournament.ini", "User.ini", "UCC.log"] {
            fs::write(system.join(name), b"by-product")?;
        }
        let cache = system.parent().unwrap().join("Cache");
        fs::create_dir_all(&cache)?;
        fs::write(cache.join("junk.tmp"), b"by-product")
    }

    /// Stands in for `UCC.exe decompress ..\Maps\<name>.uz` on one map:
    /// writes `System/<name>` for it, as the real one does.
    fn fake_ucc_one_map(program: &Path, args: &[OsString], cwd: &Path) -> io::Result<()> {
        assert_eq!(program, cwd.join("UCC.exe"));
        assert_eq!(args.len(), 3);
        assert_eq!(args[0], "decompress");
        assert_eq!(args[2], "-nohomedir");
        let name = args[1]
            .to_str()
            .unwrap()
            .strip_prefix("..\\Maps\\")
            .unwrap();
        assert!(!name.contains('*'), "{name}");
        let mut data = b"decompressed ".to_vec();
        data.extend_from_slice(&fs::read(cwd.parent().unwrap().join("Maps").join(name))?);
        fs::write(cwd.join(name.strip_suffix(".uz").unwrap()), data)?;
        write_byproducts(cwd)
    }

    /// Whether `args` is the wildcard call.
    fn is_wildcard(args: &[OsString]) -> bool {
        args.get(1).is_some_and(|arg| arg == "..\\Maps\\*.uz")
    }

    /// The names stored in `dir` that equal `name` ignoring ASCII case, as
    /// spelled on disk.
    fn names_like(dir: &Path, name: &str) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|found| found.eq_ignore_ascii_case(name))
            .collect()
    }

    #[test]
    fn only_the_goty_cd_image_is_approved() {
        let goty = Sha256Digest::from_hex(APPROVED_IMAGE).unwrap();
        assert!(image_approved(&goty));
        assert!(!image_approved(&Sha256Digest::from_bytes([7; 32])));
        // A different image with the same leading bytes is still refused.
        let mut near = *goty.as_bytes();
        near[31] ^= 1;
        assert!(!image_approved(&Sha256Digest::from_bytes(near)));
    }

    #[test]
    fn finished_tree_holds_image_and_patch_files_and_decompressed_maps() {
        let fx = Fixture::new(&sample_patch());
        fx.stage(&mut fake_ucc).unwrap();

        // From the image.
        assert_eq!(fx.read("Music/Foregone.umx"), b"music");
        assert_eq!(fx.read("Textures/Palettes.utx"), b"palettes");
        assert_eq!(fx.read("Help/ReadMe.txt"), b"read me");
        assert_eq!(fx.read("System/Core.u"), b"image core");
        assert_eq!(fx.read("Web/inc/header.inc"), b"web");
        // From the patch, outside `System` too, into the image's folders
        // whatever the archive's spelling of them.
        assert_eq!(fx.read("System/Core.int"), b"patch core int");
        assert_eq!(fx.read("SystemLocalized/fr/Core.frt"), b"patch core frt");
        assert_eq!(fx.read("Textures/LadrStatic.utx"), b"patch texture");
        // One such folder, spelled as the image spells it. Compared by the
        // names stored on disk: a case-insensitive file system would find a
        // `textures` path either way.
        assert_eq!(names_like(&fx.dest, "textures"), ["Textures"]);
        assert_eq!(fx.read("Web/inc/footer.inc"), b"patch web");
        assert_eq!(fx.read("LICENSE.md"), b"license");
        // Maps decompressed into `Maps`, nothing left behind.
        assert_eq!(fx.read("Maps/CTF-Face.unr"), b"decompressed face");
        assert_eq!(fx.read("Maps/DM-Deck16][.unr"), b"decompressed deck");
        let files = list_files(&fx.dest).unwrap();
        assert!(!files.iter().any(|f| f.ends_with(".uz")), "{files:?}");
        assert!(!fx.dest.join("System/CTF-Face.unr").exists());
    }

    #[test]
    fn skipped_image_files_are_absent() {
        let fx = Fixture::new(&sample_patch());
        fx.stage(&mut fake_ucc).unwrap();

        for skipped in [
            "System/UnrealTournament.ini",
            "System/User.ini",
            "System/Core.frt",
            "Setup.exe",
            "DirectX7",
        ] {
            assert!(!fx.dest.join(skipped).exists(), "{skipped} was copied");
        }
    }

    #[test]
    fn patch_file_replaces_image_file_spelled_differently() {
        let fx = Fixture::new(&sample_patch());
        fx.stage(&mut fake_ucc).unwrap();

        let botpacks: Vec<String> = list_files(&fx.dest)
            .unwrap()
            .into_iter()
            .filter(|f| f.eq_ignore_ascii_case("System/Botpack.u"))
            .collect();
        assert_eq!(botpacks, ["System/Botpack.u"]);
        assert_eq!(fx.read("System/Botpack.u"), b"patch botpack");
    }

    #[test]
    fn record_hashes_every_file_from_its_final_bytes() {
        let fx = Fixture::new(&sample_patch());
        let record = fx.stage(&mut fake_ucc).unwrap();

        let keys: BTreeSet<String> = record.hashes.keys().cloned().collect();
        assert_eq!(keys, record.files);
        let of = |bytes: &[u8]| {
            use sha2::{Digest, Sha256};
            super::super::record::FileHash {
                size_bytes: bytes.len() as u64,
                sha256: Sha256Digest::from_bytes(Sha256::digest(bytes).into()),
            }
        };
        // The patch's copy replaced the image's: its digest is the patch's.
        assert_eq!(record.hashes["System/Botpack.u"], of(b"patch botpack"));
        // A map UCC wrote: the decompressed bytes, not the `.uz`.
        assert_eq!(record.hashes["Maps/CTF-Face.unr"], of(b"decompressed face"));
        // An image file the patch left alone.
        assert_eq!(record.hashes["System/Core.u"], of(b"image core"));
        assert_eq!(BuildRecord::load(&fx.dest).unwrap().hashes, record.hashes);
    }

    /// Every build is staged into a folder holding the switch's sentinel,
    /// with a nonce of its own: two builds of the same inputs still record
    /// the same hashes, and a list made from one accepts the other.
    #[test]
    fn two_builds_with_their_own_sentinels_record_the_same_hashes() {
        use super::super::switch::SENTINEL;
        use super::super::tree::{compare, verify_list, ListedBuild};
        use sha2::{Digest, Sha256};

        let fx = Fixture::new(&sample_patch());
        fs::create_dir_all(&fx.dest).unwrap();
        fs::write(fx.dest.join(SENTINEL), b"first nonce").unwrap();
        let first = fx.stage(&mut fake_ucc).unwrap();
        let other = fx.tmp.path().join("stage2");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join(SENTINEL), b"another, longer nonce").unwrap();
        let second = stage(
            &fx.image,
            &fx.image_sha256(),
            &fx.archive(),
            &other,
            &mut fake_ucc,
            |_, _, _| {},
        )
        .unwrap();

        assert!(first.files.contains(SENTINEL) && second.files.contains(SENTINEL));
        assert!(!first.hashes.contains_key(SENTINEL));
        assert_eq!(first.hashes, second.hashes);

        let doc = |hashes: &std::collections::BTreeMap<String, super::super::record::FileHash>| {
            let files: Vec<serde_json::Value> = hashes
                .iter()
                .map(|(path, h)| {
                    serde_json::json!({ "path": path, "size_bytes": h.size_bytes, "sha256": h.sha256.to_string() })
                })
                .collect();
            serde_json::to_vec(&serde_json::json!({
                "schema": 1,
                "tag": first.tag,
                "arch": "windows_amd64",
                "patch_sha256": first.sha256.to_string(),
                "image_sha256": APPROVED_IMAGE,
                "files": files,
            }))
            .unwrap()
        };
        let descriptor = |bytes: &[u8]| ncp_manifest::ut99::Artifact {
            url: "https://launcher.test/tree.json".into(),
            sha256: Sha256Digest::from_bytes(Sha256::digest(bytes).into()),
            size_bytes: bytes.len() as u64,
        };
        let build = ListedBuild {
            tag: &first.tag,
            arch: first.arch,
            patch_sha256: first.sha256,
        };
        let bytes = doc(&first.hashes);
        let list = verify_list(&descriptor(&bytes), &bytes, &build).unwrap();
        assert!(compare(&second.hashes, &list).is_empty());

        // A list naming the sentinel is not a list of the game's files.
        let mut with_sentinel = first.hashes.clone();
        with_sentinel.insert(
            SENTINEL.to_string(),
            super::super::record::FileHash {
                size_bytes: 11,
                sha256: Sha256Digest::from_bytes([1; 32]),
            },
        );
        let bytes = doc(&with_sentinel);
        assert!(verify_list(&descriptor(&bytes), &bytes, &build).is_err());
    }

    #[test]
    fn record_lists_exactly_the_files_on_disk() {
        let fx = Fixture::new(&sample_patch());
        let record = fx.stage(&mut fake_ucc).unwrap();

        let mut on_disk = list_files(&fx.dest).unwrap();
        assert!(on_disk.remove(RECORD_FILE));
        assert_eq!(record.files, on_disk);
        assert_eq!(BuildRecord::load(&fx.dest).unwrap(), record);
        assert_eq!(record.tag, "v469f-rc7");
        assert_eq!(record.arch, Arch::WindowsAmd64);
        assert_eq!(record.sha256, digest_of(&fx.patch));
    }

    #[test]
    fn files_ucc_creates_of_its_own_are_not_kept_or_recorded() {
        let fx = Fixture::new(&sample_patch());
        let record = fx.stage(&mut fake_ucc).unwrap();

        for byproduct in [
            "System/UnrealTournament.ini",
            "System/User.ini",
            "System/UCC.log",
            "Cache/junk.tmp",
        ] {
            assert!(!fx.dest.join(byproduct).exists(), "{byproduct} was kept");
            assert!(
                !record.files.contains(byproduct),
                "{byproduct} was recorded"
            );
        }
        assert!(!fx.dest.join("Cache").exists());
        assert_eq!(fx.read("System/Default.ini"), b"defaults");
        assert!(record.files.contains("System/Default.ini"));
        let mut on_disk = list_files(&fx.dest).unwrap();
        assert!(on_disk.remove(RECORD_FILE));
        assert_eq!(record.files, on_disk);
    }

    #[test]
    fn map_the_patch_ships_decompressed_keeps_the_patch_bytes_only() {
        let mut entries = sample_patch();
        entries.push(("Maps/CTF-Face.unr", b"patch face"));
        let fx = Fixture::new(&entries);
        let calls = RefCell::new(0);
        fx.stage(&mut |program: &Path, args: &[OsString], cwd: &Path| {
            *calls.borrow_mut() += 1;
            fake_ucc(program, args, cwd)
        })
        .unwrap();

        assert_eq!(calls.into_inner(), 1);
        let faces: Vec<String> = list_files(&fx.dest)
            .unwrap()
            .into_iter()
            .filter(|f| f.contains("CTF-Face"))
            .collect();
        assert_eq!(faces, ["Maps/CTF-Face.unr"]);
        assert_eq!(fx.read("Maps/CTF-Face.unr"), b"patch face");
        assert_eq!(fx.read("Maps/DM-Deck16][.unr"), b"decompressed deck");
        assert!(!fx.dest.join("System/CTF-Face.unr").exists());
    }

    #[test]
    fn no_compressed_maps_means_no_runner_call() {
        let mut entries = sample_patch();
        entries.push(("Maps/CTF-Face.unr", b"patch face"));
        let fx = Fixture::new(&entries);
        let image = build_image(&[
            dir("Maps", vec![file("DM-Plain.unr", b"plain")]),
            dir("System", vec![file("Core.u", b"image core")]),
        ]);
        fs::write(&fx.image, image).unwrap();

        fx.stage(
            &mut |_: &Path, _: &[OsString], _: &Path| -> io::Result<()> {
                panic!("the runner was called")
            },
        )
        .unwrap();
        assert_eq!(fx.read("Maps/DM-Plain.unr"), b"plain");
    }

    #[test]
    fn map_without_output_after_its_own_run_fails_and_leaves_no_record() {
        let fx = Fixture::new(&sample_patch());
        let err = fx
            .stage(&mut |program: &Path, args: &[OsString], cwd: &Path| {
                if is_wildcard(args) {
                    fake_ucc_skipping(program, args, cwd, "DM-Deck16][.unr")
                } else {
                    Ok(())
                }
            })
            .unwrap_err();

        assert!(
            matches!(&err, StageError::Decompress { map, .. } if map == "Maps/DM-Deck16][.unr.uz"),
            "{err}"
        );
        assert!(!fx.dest.join(RECORD_FILE).exists());
    }

    #[test]
    fn runner_failing_every_call_names_the_first_map_and_leaves_no_record() {
        let fx = Fixture::new(&sample_patch());
        let err = fx
            .stage(&mut |_: &Path, _: &[OsString], _: &Path| Err(io::Error::other("ucc crashed")))
            .unwrap_err();

        let StageError::Decompress { map, source } = &err else {
            panic!("{err}");
        };
        assert_eq!(map, "Maps/CTF-Face.unr.uz");
        assert_eq!(source.to_string(), "ucc crashed");
        assert!(!fx.dest.join(RECORD_FILE).exists());
    }

    #[test]
    fn what_a_failed_wildcard_run_wrote_is_dropped_and_every_map_runs_again() {
        let fx = Fixture::new(&sample_patch());
        let mut per_map: Vec<Vec<OsString>> = Vec::new();
        fx.stage(&mut |program: &Path, args: &[OsString], cwd: &Path| {
            if is_wildcard(args) {
                // Both outputs written, cut short, then the run fails.
                fs::write(cwd.join("CTF-Face.unr"), b"cut")?;
                fs::write(cwd.join("DM-Deck16][.unr"), b"cut")?;
                Err(io::Error::other("disk full"))
            } else {
                per_map.push(args.to_vec());
                fake_ucc_one_map(program, args, cwd)
            }
        })
        .unwrap();

        assert_eq!(per_map.len(), 2);
        assert_eq!(fx.read("Maps/CTF-Face.unr"), b"decompressed face");
        assert_eq!(fx.read("Maps/DM-Deck16][.unr"), b"decompressed deck");
    }

    #[test]
    fn a_map_whose_own_run_failed_stops_the_build_whatever_it_wrote() {
        let fx = Fixture::new(&sample_patch());
        let err = fx
            .stage(&mut |_: &Path, args: &[OsString], cwd: &Path| {
                if is_wildcard(args) {
                    return Err(io::Error::other("Could not open ..\\Maps\\*.uz"));
                }
                let name = args[1].to_str().unwrap();
                let output = name.strip_prefix("..\\Maps\\").unwrap();
                fs::write(cwd.join(output.strip_suffix(".uz").unwrap()), b"cut")?;
                Err(io::Error::other("disk full"))
            })
            .unwrap_err();

        let StageError::Decompress { map, source } = &err else {
            panic!("{err}");
        };
        assert_eq!(map, "Maps/CTF-Face.unr.uz");
        assert_eq!(source.to_string(), "disk full");
        assert!(!fx.dest.join("Maps/CTF-Face.unr").exists());
        assert!(!fx.dest.join("System/CTF-Face.unr").exists());
        assert!(!fx.dest.join(RECORD_FILE).exists());
    }

    #[test]
    fn a_tree_without_the_game_program_is_not_recorded() {
        let entries: Vec<_> = sample_patch()
            .into_iter()
            .filter(|(name, _)| *name != GAME_EXE)
            .collect();
        let fx = Fixture::new(&entries);
        let err = fx.stage(&mut fake_ucc).unwrap_err();
        assert!(matches!(err, StageError::Incomplete(GAME_EXE)), "{err}");
        assert!(!fx.dest.join(RECORD_FILE).exists());
    }

    #[test]
    fn an_image_or_patch_without_its_digest_is_not_built_from() {
        let fx = Fixture::new(&sample_patch());
        let other = Sha256Digest::from_bytes([7; 32]);
        let err = stage(
            &fx.image,
            &other,
            &fx.archive(),
            &fx.dest,
            &mut fake_ucc,
            |_, _, _| {},
        )
        .unwrap_err();
        assert!(
            matches!(&err, StageError::Changed { path } if *path == fx.image),
            "{err}"
        );
        assert!(list_files(&fx.dest).unwrap().is_empty());

        let patch = PatchArchive {
            sha256: other,
            ..fx.archive()
        };
        let err = stage(
            &fx.image,
            &fx.image_sha256(),
            &patch,
            &fx.dest.with_extension("2"),
            &mut fake_ucc,
            |_, _, _| {},
        )
        .unwrap_err();
        assert!(
            matches!(&err, StageError::Changed { path } if *path == fx.patch),
            "{err}"
        );
        assert!(!fx.dest.with_extension("2").join("System/UCC.exe").exists());
    }

    #[test]
    fn failed_wildcard_falls_back_to_one_run_per_map() {
        let fx = Fixture::new(&sample_patch());
        let mut calls: Vec<Vec<OsString>> = Vec::new();
        let mut progress = Vec::new();
        stage(
            &fx.image,
            &fx.image_sha256(),
            &fx.archive(),
            &fx.dest,
            &mut |program: &Path, args: &[OsString], cwd: &Path| {
                calls.push(args.to_vec());
                if is_wildcard(args) {
                    Err(io::Error::other("Could not open ..\\Maps\\*.uz"))
                } else {
                    fake_ucc_one_map(program, args, cwd)
                }
            },
            |phase, done, total| {
                if phase == StagePhase::DecompressMaps {
                    progress.push((done, total));
                }
            },
        )
        .unwrap();

        assert_eq!(
            calls,
            [
                vec!["decompress", "..\\Maps\\*.uz", "-nohomedir"],
                vec!["decompress", "..\\Maps\\CTF-Face.unr.uz", "-nohomedir"],
                vec!["decompress", "..\\Maps\\DM-Deck16][.unr.uz", "-nohomedir"],
            ]
        );
        assert_eq!(progress.first(), Some(&(0, 2)));
        assert!(progress.contains(&(1, 2)));
        assert_eq!(progress.last(), Some(&(2, 2)));
        assert_eq!(fx.read("Maps/CTF-Face.unr"), b"decompressed face");
        assert_eq!(fx.read("Maps/DM-Deck16][.unr"), b"decompressed deck");
        assert!(!fx.dest.join("Maps/CTF-Face.unr.uz").exists());
        assert!(fx.dest.join(RECORD_FILE).exists());
    }

    #[test]
    fn wildcard_skipping_a_map_reruns_only_that_map() {
        let fx = Fixture::new(&sample_patch());
        let mut per_map: Vec<Vec<OsString>> = Vec::new();
        fx.stage(&mut |program: &Path, args: &[OsString], cwd: &Path| {
            if is_wildcard(args) {
                fake_ucc_skipping(program, args, cwd, "DM-Deck16][.unr")
            } else {
                per_map.push(args.to_vec());
                fake_ucc_one_map(program, args, cwd)
            }
        })
        .unwrap();

        assert_eq!(
            per_map,
            [vec![
                "decompress",
                "..\\Maps\\DM-Deck16][.unr.uz",
                "-nohomedir"
            ]]
        );
        assert_eq!(fx.read("Maps/DM-Deck16][.unr"), b"decompressed deck");
    }

    #[test]
    fn map_the_patch_ships_decompressed_is_not_run_in_the_fallback() {
        let mut entries = sample_patch();
        entries.push(("Maps/CTF-Face.unr", b"patch face"));
        let fx = Fixture::new(&entries);
        let mut per_map: Vec<Vec<OsString>> = Vec::new();
        fx.stage(&mut |program: &Path, args: &[OsString], cwd: &Path| {
            if is_wildcard(args) {
                Err(io::Error::other("Could not open ..\\Maps\\*.uz"))
            } else {
                per_map.push(args.to_vec());
                fake_ucc_one_map(program, args, cwd)
            }
        })
        .unwrap();

        assert_eq!(
            per_map,
            [vec![
                "decompress",
                "..\\Maps\\DM-Deck16][.unr.uz",
                "-nohomedir"
            ]]
        );
        assert_eq!(fx.read("Maps/CTF-Face.unr"), b"patch face");
        assert!(!fx.dest.join("Maps/CTF-Face.unr.uz").exists());
    }

    #[test]
    fn non_empty_staging_directory_is_refused() {
        let fx = Fixture::new(&sample_patch());
        fs::create_dir(&fx.dest).unwrap();
        fs::write(fx.dest.join("leftover.txt"), b"x").unwrap();

        let err = fx.stage(&mut fake_ucc).unwrap_err();
        assert!(matches!(err, StageError::NotEmpty { .. }), "{err}");
        assert_eq!(fs::read_dir(&fx.dest).unwrap().count(), 1);
    }

    #[test]
    fn zip_entry_escaping_the_tree_is_refused_before_unpacking() {
        let mut entries = sample_patch();
        entries.push(("../escaped.txt", b"evil"));
        let fx = Fixture::new(&entries);

        let err = fx.stage(&mut fake_ucc).unwrap_err();
        assert!(
            matches!(&err, StageError::UnsafeEntry(name) if name == "../escaped.txt"),
            "{err}"
        );
        assert!(!fx.tmp.path().join("escaped.txt").exists());
        assert!(!fx.dest.join("System/UCC.exe").exists());
        assert!(!fx.dest.join(RECORD_FILE).exists());
    }

    /// An entry whose compressed data unpacks to more than the archive lists
    /// for it stops at the listed size: unpacking writes at most what the
    /// listing adds up to.
    #[test]
    fn a_patch_entry_unpacking_past_its_listed_size_is_refused() {
        const LISTED: u32 = 1000;
        let big = vec![0u8; 1 << 20];
        let mut entries: Vec<(&str, &[u8])> = vec![("Big.dat", &big)];
        entries.extend(sample_patch());
        let fx = Fixture::new(&entries);
        // Rewrite the entry's uncompressed size in its local header (offset
        // 22) and its central directory record (offset 24).
        let mut zip = fs::read(&fx.patch).unwrap();
        let at = |zip: &[u8], signature: &[u8; 4], name_at: usize| {
            zip.windows(4)
                .enumerate()
                .find(|&(i, w)| {
                    w == signature
                        && zip
                            .get(i + name_at..)
                            .is_some_and(|rest| rest.starts_with(b"Big.dat"))
                })
                .unwrap()
                .0
        };
        let local = at(&zip, b"PK\x03\x04", 30);
        zip[local + 22..local + 26].copy_from_slice(&LISTED.to_le_bytes());
        let central = at(&zip, b"PK\x01\x02", 46);
        zip[central + 24..central + 28].copy_from_slice(&LISTED.to_le_bytes());
        fs::write(&fx.patch, &zip).unwrap();

        let err = fx.stage(&mut fake_ucc).unwrap_err();
        assert!(
            matches!(
                &err,
                StageError::Io {
                    action: "unpack patch file",
                    ..
                }
            ),
            "{err}"
        );
        let written = fs::metadata(fx.dest.join("Big.dat")).unwrap().len();
        assert!(written <= u64::from(LISTED), "{written}");
        assert!(!fx.dest.join(RECORD_FILE).exists());
    }

    #[test]
    fn progress_runs_through_the_phases_in_order_and_ends_complete() {
        let fx = Fixture::new(&sample_patch());
        let mut calls = Vec::new();
        stage(
            &fx.image,
            &fx.image_sha256(),
            &fx.archive(),
            &fx.dest,
            &mut fake_ucc,
            |phase, done, total| calls.push((phase, done, total)),
        )
        .unwrap();

        let mut phases: Vec<StagePhase> = calls.iter().map(|c| c.0).collect();
        phases.dedup();
        assert_eq!(
            phases,
            [
                StagePhase::CopyImage,
                StagePhase::UnpackPatch,
                StagePhase::DecompressMaps,
                StagePhase::HashFiles
            ]
        );
        for phase in phases {
            let (_, done, total) = *calls.iter().rfind(|c| c.0 == phase).unwrap();
            assert_eq!(done, total, "{phase:?}");
        }
        assert!(calls.contains(&(StagePhase::DecompressMaps, 2, 2)));
        assert_eq!(calls.last().map(|c| c.0), Some(StagePhase::HashFiles));
    }

    #[test]
    #[ignore = "needs the UT GOTY CD image and a Windows patch zip; set UT99_ISO and UT99_PATCH_ZIP"]
    fn stages_the_real_image_and_patch() {
        let var = |name| {
            PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set")))
        };
        let image = var("UT99_ISO");
        let patch_zip = var("UT99_PATCH_ZIP");
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("stage");
        let patch = PatchArchive {
            path: &patch_zip,
            tag: "v469f-rc7",
            arch: Arch::WindowsAmd64,
            sha256: digest_of(&patch_zip),
            options: BuildOptions::default(),
        };

        let started = Instant::now();
        let mut calls = Vec::new();
        let record = stage(
            &image,
            &digest_of(&image),
            &patch,
            &dest,
            // Records the call and, starting nothing, stands in for UCC's
            // output so staging can finish.
            &mut |program: &Path, args: &[OsString], cwd: &Path| {
                calls.push((program.to_path_buf(), args.to_vec(), cwd.to_path_buf()));
                fake_ucc(program, args, cwd)
            },
            |_, _, _| {},
        )
        .unwrap();
        let elapsed = started.elapsed();

        let mut archive = zip::ZipArchive::new(File::open(&patch_zip).unwrap()).unwrap();
        for name in ["System/UnrealTournament.exe", "System/UCC.exe"] {
            let mut from_patch = Vec::new();
            io::copy(&mut archive.by_name(name).unwrap(), &mut from_patch).unwrap();
            assert_eq!(fs::read(dest.join(name)).unwrap(), from_patch, "{name}");
        }

        // The image holds 83 maps: 81 compressed and two (`CTF-HallOfGiants`,
        // `CTF-Orbital`) shipped as plain `.unr`. One run handles all 81.
        assert_eq!(calls.len(), 1);
        let (program, args, cwd) = &calls[0];
        assert_eq!(program, &dest.join("System").join("UCC.exe"));
        assert_eq!(cwd, &dest.join("System"));
        assert_eq!(args, &["decompress", "..\\Maps\\*.uz", "-nohomedir"]);
        let uz = record.files.iter().filter(|f| f.ends_with(".uz")).count();
        assert_eq!(uz, 0);
        let maps = record
            .files
            .iter()
            .filter(|f| f.starts_with("Maps/") && f.ends_with(".unr"))
            .count();
        assert_eq!(maps, 83);
        let in_system = record
            .files
            .iter()
            .filter(|f| f.starts_with("System/") && f.ends_with(".unr"))
            .count();
        assert_eq!(in_system, 0);

        let mut on_disk = list_files(&dest).unwrap();
        assert!(on_disk.remove(RECORD_FILE));
        assert_eq!(record.files.len(), on_disk.len());
        assert_eq!(record.files, on_disk);
        assert!(!record.owns("System/User.ini"));
        assert!(!record.owns("System/UnrealTournament.ini"));
        assert!(!record.files.contains("System/User.ini"));
        assert!(!record.files.contains("System/UnrealTournament.ini"));

        let bytes: u64 = on_disk
            .iter()
            .map(|f| fs::metadata(dest.join(f)).unwrap().len())
            .sum();
        eprintln!(
            "staged {} files, {bytes} bytes, in {:.1?}",
            on_disk.len(),
            elapsed
        );
    }
}
