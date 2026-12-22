//! Saving the settings of the launcher's own install into one `.zip` file,
//! which [`super::unpack`] turns back into a folder the import reads.
//!
//! The zip holds, at the paths a UT99 folder has:
//!
//! - `System/User.ini`, `System/UnrealTournament.ini` and
//!   `System/InstaGibPlus.ini`, whichever the install has: each a copy with
//!   every line [`policy::is_left_out_of_export`] names taken out (saved
//!   passwords, the server admin name and e-mail, and any value that may
//!   carry a password, such as a key bind that logs in as admin), every
//!   other byte as it is (encoding and line ends included);
//! - the crosshair and hit sound packs those settings name, found the way
//!   the import finds them ([`plan::pack_files`]): `Textures/<name>.utx`,
//!   `Sounds/<name>.uax`. Packs the install has but no setting names stay
//!   out, as do code packages (`.u`), maps and every other file. A pack of
//!   PG's that a setting names goes in too: the import compares a pack the
//!   other side has with this install's own of that name. A pack larger
//!   than the import copies is left out and named in [`Exported::left_out`];
//! - [`MARKER`] at the top: the format version, the launcher's version, the
//!   build, the time, and for each renderer the build its files in the
//!   install are, or that it is one the table doesn't know
//!   ([`look::install_builds`]), so the import can read the
//!   picture settings without the renderer's binary. It tags the layout
//!   only; it proves nothing about where a zip came from.
//!
//! What an export may hold ([`LIMITS`]) is checked while it is collected,
//! before anything is written, with the same rules [`super::unpack`]
//! checks: an export the launcher writes is one it can import.
//!
//! The game folder is only read: each name is looked at without following
//! it, and a link is refused with the sentence every reader gives
//! ([`read_game_file`]). Nothing is written into the install's folder: a
//! name inside it is refused. The zip is written to a temporary file beside
//! the chosen name and moved over it only once it is complete; a file of
//! that name is replaced, which the save dialog asked the player about.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use ncp_manifest::ut99::Arch;
use serde::Serialize;
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use super::look;
use super::package::MAX_PACK_BYTES;
use super::plan;
use super::policy;
use super::read::{self, find_in, MAX_FILE_BYTES};
use crate::ut99::check::{self, Checked, Client, Flag, PlayerFiles, Scope};
use crate::ut99::force;
use crate::ut99::ini::{read_game_file, IniDoc};
use crate::ut99::links;
use crate::ut99::owner;
use crate::ut99::preset::SettingsFile;
use crate::ut99::switch::game_dir;
use crate::ut99::tune::{self, GameSettings};

/// The file at the top of an export that says what it is.
pub const MARKER: &str = "pg-ut99-settings.json";

/// The layout of an export this launcher writes and reads.
pub const FORMAT: u32 = 1;

/// How much an export may hold. The export checks it while collecting, the
/// unpack before it writes anything ([`Tally`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Entries, the marker included.
    pub entries: usize,
    /// Bytes of all entries together, unpacked.
    pub total: u64,
    /// Bytes of one settings file (what the import reads).
    pub settings: u64,
    /// Bytes of one pack (what the import copies).
    pub pack: u64,
    /// Bytes of the marker.
    pub marker: u64,
}

/// The limits of an export: the marker, three settings files and one pack
/// for each of the 20 crosshairs, 32 crosshair layers and 16 hit sounds fit
/// with room to spare.
pub const LIMITS: Limits = Limits {
    entries: 100,
    total: 128 * 1024 * 1024,
    settings: MAX_FILE_BYTES,
    pack: MAX_PACK_BYTES,
    marker: 64 * 1024,
};

/// What an entry of an export is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    /// [`MARKER`].
    Marker,
    /// One of the three settings files.
    Settings,
    /// A crosshair or hit sound pack.
    Pack,
}

impl EntryKind {
    /// The most bytes an entry of this kind may have.
    pub(crate) const fn max(self, limits: &Limits) -> u64 {
        match self {
            Self::Marker => limits.marker,
            Self::Settings => limits.settings,
            Self::Pack => limits.pack,
        }
    }
}

/// Which limit an export broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Over {
    /// One entry is larger than its kind may be.
    Entry,
    /// More entries than [`Limits::entries`].
    Count,
    /// More bytes in all than [`Limits::total`].
    Total,
}

/// The entries of an export counted against [`Limits`], one by one.
#[derive(Debug, Clone)]
pub(crate) struct Tally {
    limits: Limits,
    entries: usize,
    total: u64,
}

impl Tally {
    pub(crate) const fn new(limits: Limits) -> Self {
        Self {
            limits,
            entries: 0,
            total: 0,
        }
    }

    /// Count one more entry of `kind` and `size` bytes.
    pub(crate) fn add(&mut self, kind: EntryKind, size: u64) -> Result<(), Over> {
        if size > kind.max(&self.limits) {
            return Err(Over::Entry);
        }
        self.entries += 1;
        if self.entries > self.limits.entries {
            return Err(Over::Count);
        }
        self.total = self.total.saturating_add(size);
        if self.total > self.limits.total {
            return Err(Over::Total);
        }
        Ok(())
    }
}

/// What [`MARKER`] holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Marker {
    /// [`FORMAT`].
    pub format: u32,
    /// The launcher's version.
    pub launcher: String,
    /// OldUnreal's release tag of the install's build.
    pub build: String,
    /// Its architecture.
    pub arch: Arch,
    /// When the export was made.
    pub exported_at: DateTime<Utc>,
    /// For each renderer the install has a file of, by renderer package
    /// (`D3D11Drv`): ACE's name of its build when the import's table knows
    /// it, else `look::UNKNOWN_WINDOWS` or `look::UNKNOWN_LINUX`
    /// ([`look::install_builds`]).
    pub renderers: BTreeMap<String, String>,
}

/// Why nothing was exported. Each message is the sentence the tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExportError {
    /// The install is not one the launcher can prove it made.
    #[error("{0}")]
    NotOurs(String),
    /// The chosen name is inside the install's folder.
    #[error("Save the file outside the folder UT99 is installed in.")]
    InInstall,
    /// The chosen name is a folder.
    #[error("There's a folder with that name. Choose another name.")]
    IsFolder,
    /// The install has none of the three settings files.
    #[error("This install has no settings files to export.")]
    Nothing,
    /// More crosshair and hit sound files than an export can hold.
    #[error("Your settings use more crosshair and hit sound files than one export can hold (100 files in all), so nothing was saved.")]
    TooMany,
    /// The crosshair and hit sound files are larger than an export can hold.
    #[error("Your crosshair and hit sound files are larger than one export can hold (128 MB in all), so nothing was saved.")]
    TooLarge,
    /// A file of the install can't be read or is refused; the sentence
    /// names it.
    #[error("{0}")]
    Read(String),
    /// The zip could not be written.
    #[error("Couldn't save the file: {0}.")]
    Write(String),
    /// The settings list names no settings to check, so the settings
    /// can't be checked.
    #[error("PG's settings list doesn't name any settings to check yet, so your settings can't be checked or exported.")]
    NoCheck,
    /// A settings file the game always has is missing, so the settings
    /// can't be checked.
    #[error("This install has no {0}, so your settings can't be checked or exported. Start the game once and close it, so the game writes it, then click Export to ZIP again.")]
    Missing(&'static str),
    /// The settings don't pass PG's settings check; the sentence names what
    /// failed and what to do ([`passes`]).
    #[error("{0}")]
    NotPg(String),
}

/// What an export is checked against: the settings PG checks (the settings
/// list of the installed build) and the window section the game reads.
#[derive(Debug, Clone, Copy)]
pub struct Gate<'a> {
    /// The settings PG checks.
    pub checked: &'a [Checked],
    /// Which window and input section the game reads.
    pub client: Client,
}

/// How many settings a refusal names before "and N more".
const NAMED: usize = 3;

/// Whether `files` pass PG's settings check: no flag of the tab's Settings
/// check, compared for every renderer the tab offers and not only the one
/// in use ([`check::check_in`] with [`Scope::Offered`]: the zip carries
/// every renderer's section and its receiver may switch renderer), and
/// every forced setting at its value ([`force::fixes`] empty). What can't be
/// told doesn't pass: `UnrealTournament.ini` and `User.ini` must be there,
/// and a setting either check covers that the file lacks must have a value
/// known to be read without it ([`unknown`]). Compares only; writes nothing
/// and fixes nothing.
///
/// # Errors
///
/// [`ExportError::NoCheck`] when `gate` names no settings to check,
/// [`ExportError::Missing`] for a missing settings file the game always
/// has, [`ExportError::NotPg`] naming what failed or can't be told and what
/// to do.
pub fn passes(files: &PlayerFiles, gate: Gate<'_>) -> Result<(), ExportError> {
    if gate.checked.is_empty() {
        return Err(ExportError::NoCheck);
    }
    for (file, doc) in [
        (SettingsFile::UnrealTournament, &files.game),
        (SettingsFile::User, &files.user),
    ] {
        if doc.is_none() {
            return Err(ExportError::Missing(file.name()));
        }
    }
    let flags = check::check_in(gate.checked, files, gate.client, Scope::Offered);
    let fixes = force::fixes(files);
    if flags.is_empty() && fixes.is_empty() {
        let unknown = unknown(files, gate);
        if unknown.is_empty() {
            return Ok(());
        }
        return Err(ExportError::NotPg(unknown_sentence(&unknown)));
    }
    let active = files
        .game
        .as_ref()
        .map(GameSettings::read)
        .and_then(|s| s.offered_renderer().map(|r| r.id));
    let mut names: Vec<String> = Vec::new();
    let mut add = |name: String| {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    };
    let (mut in_use, mut not_in_use, mut renderer) = (false, false, false);
    for flag in &flags {
        match flag {
            Flag::Differs { section, key, .. } | Flag::NotSet { section, key, .. } => {
                let other = tune::renderer(section)
                    .is_some_and(|r| !active.is_some_and(|a| a.eq_ignore_ascii_case(r.id)));
                if other {
                    not_in_use = true;
                } else {
                    in_use = true;
                }
                add(label(section, key));
            }
            Flag::Renderer { .. } => {
                renderer = true;
                add("the renderer".into());
            }
        }
    }
    for fix in &fixes {
        add(label(&fix.section, fix.rule.key));
    }
    let listed = if names.len() > NAMED {
        format!(
            "{}, and {} more",
            names[..NAMED].join(", "),
            names.len() - NAMED
        )
    } else {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        super::dest::names(&refs)
    };
    let n = names.len();
    let mut text = format!(
        "Your settings don't pass PG's settings check, so they can't be exported ({n} setting{}: {listed}).",
        if n == 1 { "" } else { "s" }
    );
    if in_use {
        text.push_str(" Click Use PG's value in the Settings check.");
    }
    if not_in_use {
        text.push_str(" For a renderer you don't play with, choose it in Video & audio, click Use PG's value in the Settings check, then choose your renderer again.");
    }
    if renderer {
        text.push_str(" Choose a renderer in Video & audio.");
    }
    if !fixes.is_empty() {
        text.push_str(" With the game closed, click Check for updates: it sets the settings the launcher keeps at PG's value.");
    }
    text.push_str(" Then click Export to ZIP again.");
    Err(ExportError::NotPg(text))
}

/// The settings `files` lack whose value without the key isn't known, by
/// the name a refusal gives them: a checked one without a `game_default`
/// for this build ([`check::unknown_in`]). A setting the launcher keeps at
/// PG's value is never one of them. Where its rule adds the key
/// ([`force::Rule::add_to`]) the launcher writes it. Elsewhere a section
/// without the key complies: `MaxLogTextureSize` is read by Direct3D 9
/// only, ICBIND has no `LODBias` setting (its samplers always use a bias
/// of 0: `ICBINDx11Drv/Src/UnICBINDDx11Drv.cpp:3047`, `:3102`), and every
/// renderer that reads `LODBias` starts it at 0 in its own code (469f
/// sources: `D3D9.cpp` and `OpenGL.cpp`
/// `SC_AddFloatConfigParam(…LODBias…, 0.0f)`, `UD3D11RenderDevice.cpp`,
/// `UVulkanRenderDevice.cpp` and `XOpenGL.cpp` `LODBias = 0`), which keeps
/// the "at most 0" rule. PG's own files lack those lines.
fn unknown(files: &PlayerFiles, gate: Gate<'_>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for c in check::unknown_in(gate.checked, files, gate.client, Scope::Offered) {
        let name = label(&c.section, &c.key);
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// The refusal for the settings of [`unknown`].
fn unknown_sentence(names: &[String]) -> String {
    let n = names.len();
    let listed = if n > NAMED {
        format!("{}, and {} more", names[..NAMED].join(", "), n - NAMED)
    } else {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        super::dest::names(&refs)
    };
    let (are, them) = if n == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    format!(
        "Your settings can't be fully checked, so they can't be exported: {n} setting{} PG checks {are} missing from your files, and PG's settings list doesn't say what the game uses without {them} ({listed}). Restore PG settings under Advanced options puts PG's file back with {them}; your settings are saved as a backup first. Then click Export to ZIP again.",
        if n == 1 { "" } else { "s" }
    )
}

/// A setting as a refusal names it: the key, after the renderer's name for
/// a renderer's section ("Direct3D 9: SwapInterval").
fn label(section: &str, key: &str) -> String {
    match tune::renderer(section) {
        Some(r) => format!("{}: {key}", r.label.trim_end_matches(" (default)")),
        None => key.to_string(),
    }
}

/// [`passes`] for the files of the install at `root` as they are now, read
/// only: for the tab to say so before it asks where to save. The export
/// itself checks again on the files it reads ([`export`]).
///
/// # Errors
///
/// As [`passes`]; [`ExportError::NotOurs`] or [`ExportError::Read`] when
/// the install or its files can't be read.
pub fn ready(root: &Path, gate: Gate<'_>) -> Result<(), ExportError> {
    owner::installed(root).map_err(|e| ExportError::NotOurs(e.to_string()))?;
    let game = game_dir(root);
    let read_error = |e: io::Error| ExportError::Read(e.to_string());
    let system = find_in(&game, "System")
        .map_err(read_error)?
        .unwrap_or_else(|| game.join("System"));
    links::plain_below(&game, &system).map_err(read_error)?;
    let files = PlayerFiles::load(&system).map_err(read_error)?;
    if let Some(file) = files.damaged().first() {
        return Err(damaged(file.name()));
    }
    passes(&files, gate)
}

/// The refusal for a settings file whose text doesn't decode.
fn damaged(name: &str) -> ExportError {
    ExportError::Read(format!(
        "This install's {name} is damaged. Restore PG's settings for it first."
    ))
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    /// The zip's files, by their paths in it, in order.
    pub files: Vec<String>,
    /// How many lines were left out of the settings files (saved passwords,
    /// the server admin name and e-mail, values that may carry a password).
    pub secrets: usize,
    /// How many of them are key binds or aliases (`[Engine.Input]`) left out
    /// for what their value holds.
    pub binds: usize,
    /// Packs the settings name that were left out because they are larger
    /// than the import copies, by their paths in the game folder.
    pub left_out: Vec<String>,
}

/// One file of the zip: its path in it and its bytes.
type ZipEntry = (String, Vec<u8>);

/// What [`collect`] found.
struct Collected {
    entries: Vec<ZipEntry>,
    secrets: usize,
    binds: usize,
    left_out: Vec<String>,
}

/// Export the settings of the install at `root` to the file `dest` (see the
/// module docs). `launcher` is the launcher's version, `now` the time. The
/// settings files read for the zip must pass PG's settings check ([`passes`]
/// against `gate`), checked on exactly what goes into the zip, before
/// anything is written.
///
/// # Errors
///
/// [`ExportError`]; nothing is written at `dest` for any of them.
pub fn export(
    root: &Path,
    dest: &Path,
    launcher: &str,
    now: DateTime<Utc>,
    gate: Gate<'_>,
) -> Result<Exported, ExportError> {
    export_with(root, dest, (launcher, now), gate, LIMITS)
}

/// [`export`] within `limits`.
pub(crate) fn export_with(
    root: &Path,
    dest: &Path,
    (launcher, now): (&str, DateTime<Utc>),
    gate: Gate<'_>,
    limits: Limits,
) -> Result<Exported, ExportError> {
    let record = owner::installed(root).map_err(|e| ExportError::NotOurs(e.to_string()))?;
    check_dest(root, dest)?;
    let game = game_dir(root);
    let marker = Marker {
        format: FORMAT,
        launcher: launcher.to_string(),
        build: record.tag,
        arch: record.arch,
        exported_at: now,
        renderers: look::install_builds(&game).into_iter().collect(),
    };
    let json = serde_json::to_vec_pretty(&marker).map_err(|e| ExportError::Write(e.to_string()))?;
    let mut tally = Tally::new(limits);
    tally
        .add(EntryKind::Marker, json.len() as u64)
        .map_err(too_big)?;
    let mut collected = collect(&game, &mut tally, gate)?;
    collected.entries.insert(0, (MARKER.to_string(), json));
    let entries = collected.entries;
    place(dest, |file| write_zip(file, &entries)).map_err(|e| ExportError::Write(e.to_string()))?;
    Ok(Exported {
        files: entries.into_iter().map(|(name, _)| name).collect(),
        secrets: collected.secrets,
        binds: collected.binds,
        left_out: collected.left_out,
    })
}

/// Refuse a `dest` inside the install's folder `root`, or one that is a
/// folder.
fn check_dest(root: &Path, dest: &Path) -> Result<(), ExportError> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| ExportError::Write("choose a folder to save it in".into()))?;
    let parent = fs::canonicalize(parent).map_err(|e| ExportError::Write(e.to_string()))?;
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if parent.starts_with(&root) {
        return Err(ExportError::InInstall);
    }
    match links::kind(dest) {
        Ok(links::Kind::Folder) => Err(ExportError::IsFolder),
        Ok(_) => Ok(()),
        Err(e) => Err(ExportError::Write(e.to_string())),
    }
}

/// The refusal for an export over its limits.
const fn too_big(over: Over) -> ExportError {
    match over {
        Over::Count => ExportError::TooMany,
        Over::Entry | Over::Total => ExportError::TooLarge,
    }
}

/// The settings files (saved passwords and personal data out) and the packs
/// they name, from the game folder `game`, each counted in `tally`. The
/// settings files as they go into the zip must pass `gate`.
fn collect(game: &Path, tally: &mut Tally, gate: Gate<'_>) -> Result<Collected, ExportError> {
    let read_error = |e: io::Error| ExportError::Read(e.to_string());
    let system = find_in(game, "System")
        .map_err(read_error)?
        .unwrap_or_else(|| game.join("System"));
    links::plain_below(game, &system).map_err(read_error)?;
    let mut entries = Vec::new();
    let mut docs: Vec<(SettingsFile, IniDoc)> = Vec::new();
    let mut secrets = 0;
    let mut binds = 0;
    for file in SettingsFile::ALL {
        let name = file.name();
        let Some(path) = find_in(&system, name).map_err(read_error)? else {
            continue;
        };
        let bytes = read_game_file(&path).map_err(read_error)?;
        let too_large = || {
            ExportError::Read(format!(
                "This install's {name} is larger than 1 MB, so it can't be exported."
            ))
        };
        let mut doc = IniDoc::parse(&bytes);
        if doc.is_undecodable() {
            return Err(damaged(name));
        }
        let removed = doc.remove_where(|section, key, value| {
            let out = policy::is_left_out_of_export(section, key, value);
            if out
                && section.trim_ascii().eq_ignore_ascii_case(policy::INPUT)
                && !policy::is_left_out_of_export(section, key, "")
            {
                binds += 1;
            }
            out
        });
        secrets += removed;
        let out = if removed == 0 { bytes } else { doc.to_bytes() };
        tally
            .add(EntryKind::Settings, out.len() as u64)
            .map_err(|over| match over {
                Over::Entry => too_large(),
                other => too_big(other),
            })?;
        entries.push((format!("System/{name}"), out));
        docs.push((file, doc));
    }
    if docs.is_empty() {
        return Err(ExportError::Nothing);
    }
    let doc_of = |file: SettingsFile| {
        docs.iter()
            .find(|(f, _)| *f == file)
            .map(|(_, doc)| doc.clone())
    };
    passes(
        &PlayerFiles {
            game: doc_of(SettingsFile::UnrealTournament),
            user: doc_of(SettingsFile::User),
            instagibplus: doc_of(SettingsFile::InstaGibPlus),
        },
        gate,
    )?;
    let value_of = |key: &policy::Key| {
        docs.iter()
            .find(|(f, _)| *f == key.file)
            .and_then(|(_, doc)| read::get(doc, key.section, &key.key))
    };
    let mut left_out = Vec::new();
    for path in plan::pack_files(game, value_of) {
        let (Some(dir), Some(name)) = (
            path.parent(),
            path.file_name().map(|n| n.to_string_lossy().into_owned()),
        ) else {
            continue;
        };
        let folder = if dir
            .file_name()
            .is_some_and(|f| f.eq_ignore_ascii_case("Textures"))
        {
            "Textures"
        } else {
            "Sounds"
        };
        links::plain_below(game, dir).map_err(read_error)?;
        let relative = format!("{folder}/{name}");
        // The import never copies a larger pack: it stays out, named.
        let max = EntryKind::Pack.max(&tally.limits);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.len() > max) {
            left_out.push(relative);
            continue;
        }
        let bytes = read_game_file(&path).map_err(read_error)?;
        match tally.add(EntryKind::Pack, bytes.len() as u64) {
            Ok(()) => entries.push((relative, bytes)),
            Err(Over::Entry) => left_out.push(relative),
            Err(over) => return Err(too_big(over)),
        }
    }
    Ok(Collected {
        entries,
        secrets,
        binds,
        left_out,
    })
}

/// Write `entries` as a zip into `file`.
fn write_zip(file: &mut fs::File, entries: &[ZipEntry]) -> io::Result<()> {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);
    let mut zip = zip::ZipWriter::new(file);
    for (name, bytes) in entries {
        zip.start_file(name.as_str(), options)
            .map_err(io::Error::other)?;
        zip.write_all(bytes)?;
    }
    zip.finish().map_err(io::Error::other)?;
    Ok(())
}

/// Write a file at `dest` through `write`: into a temporary file in the same
/// folder, flushed, then moved over `dest`. When `write` or the move fails,
/// the temporary file is removed and `dest` is as it was.
pub(crate) fn place(
    dest: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let dir: PathBuf = dest
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut tmp = tempfile::Builder::new()
        .prefix(".pg-export-")
        .suffix(".part")
        .tempfile_in(&dir)?;
    write(tmp.as_file_mut())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}
