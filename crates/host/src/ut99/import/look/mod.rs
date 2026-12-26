//! The picture look of the old install: brightness and colours, lighting
//! style, anti-aliasing, texture filtering and bloom, read from the
//! renderer the old install was set to use and written into all six
//! renderer sections here, so the game looks nearly the same whichever
//! renderer the player picks. The renderer the player uses here does not
//! change.
//!
//! The old renderer's settings are read with the formulas of its build,
//! which is known from its binary: the MD5 and size of
//! `<package>.dll`/`.so` next to the settings files, looked up in
//! [`builds::BUILDS`] (made from ACE's file list). The binary is only
//! hashed; nothing of it is run or copied. Each unit is one row of the
//! import list, written with the rest of the import and undone with it.
//!
//! An export file carries no binary. Its marker names the build of each
//! renderer instead, as the export identified it in the launcher's install
//! ([`install_builds`]); only a name of the same table counts, or the
//! value saying the build was one the table didn't know ([`recorded`]).
//!
//! A renderer file the table doesn't know is read with the latest audited
//! formulas ([`model::Profile::latest_audited`]), and the list says so.

pub mod builds;
pub mod lod;
mod md5;
pub mod model;
mod source;
pub mod tone;
pub mod write;

#[cfg(test)]
mod tests;

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use self::builds::Build;
use self::model::{Inputs, Look, Platform, Profile, Renderer, Unit};
use self::tone::D3d9Gamma;
use self::write::{Out, Set};
use super::plan::{Entry, Row, Target};
use super::policy::{Group, Key};
use super::read::{find_in, hex, OldFile, OldFolder, Source};
use crate::ut99::check::{same, Index};
use crate::ut99::ini::IniDoc;
use crate::ut99::preset::SettingsFile;
use crate::ut99::tune;

/// The largest renderer binary hashed (the biggest known is about 5 MB).
const MAX_BINARY_BYTES: u64 = 32 * 1024 * 1024;

/// Why the look is not brought over. Each sentence is what the tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// The old install used a renderer this launcher doesn't offer.
    OldRenderer,
    /// The renderer's file is not in the folder.
    NoBinary,
    /// Its file is not a build the launcher knows.
    Unknown,
    /// Files of different builds, and the settings' folder doesn't say
    /// which one they belong to.
    Ambiguous,
}

impl Skip {
    /// What the tab says, for settings read as `from`.
    #[must_use]
    pub const fn sentence(&self, from: Source) -> &'static str {
        match (self, from) {
            (Self::OldRenderer, Source::Folder) => "We can't bring the picture settings over from this install: it uses an older renderer this launcher doesn't offer.",
            (Self::OldRenderer, Source::Export) => "We can't bring the picture settings over from this file: it uses an older renderer this launcher doesn't offer.",
            (Self::NoBinary, Source::Folder) => "We can't bring the picture settings over from this install: the folder you picked has its settings but not its renderer.",
            (Self::NoBinary, Source::Export) => "We can't bring the picture settings over from this file: it doesn't say which known renderer build its settings belong to.",
            (Self::Unknown, Source::Folder) => "We can't bring the picture settings over from this install: its renderer isn't one we know.",
            (Self::Unknown, Source::Export) => "We can't bring the picture settings over from this file: its renderer isn't one we know.",
            (Self::Ambiguous, _) => "We can't tell which game build these settings belong to, so the picture settings stay as they are.",
        }
    }
}

/// How the build the settings are read with was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matched {
    /// A build of the table: ACE's name of it (the first match).
    Known(&'static str),
    /// The renderer's file is no build the table knows: read with the
    /// latest audited formulas ([`Profile::latest_audited`]). Never named as
    /// a build.
    Assumed,
}

/// The old install's renderer as identified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The renderer.
    pub renderer: Renderer,
    /// Its formulas.
    pub profile: Profile,
    /// The system it is built for.
    pub platform: Platform,
    /// How the build was found.
    pub matched: Matched,
}

/// What [`prepare`] made of the old folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// The look, or why there is none; `None` when the old folder has no
    /// `UnrealTournament.ini`, or one that names no renderer.
    pub outcome: Option<Result<Look, Skip>>,
    /// The build, when known or assumed.
    pub found: Option<Found>,
    /// What the list depends on beyond the settings files: the active
    /// renderer, the size and MD5 of every file of it looked at, and
    /// whether its build was known (which) or assumed.
    pub token: String,
}

/// One file of the active renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Candidate {
    /// A build of the table.
    Known(Build),
    /// Read, but no build the table knows; built for this system (by its
    /// extension).
    Unknown(Platform),
    /// There, but not a regular file of at most [`MAX_BINARY_BYTES`] inside
    /// the folder it may come from, or not readable.
    Unusable,
}

/// The build the settings of a renderer are read with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Identified {
    /// A build of the table.
    Known(Build),
    /// No build the table knows, for this system.
    Assumed(Platform),
}

impl Identified {
    /// The formulas and system to read `renderer`'s settings with. An
    /// assumed build is read as the build installed in `game` reads them
    /// ([`installed`]); when that one isn't known either, with the latest
    /// audited formulas ([`Profile::latest_audited`]).
    fn reading(self, renderer: Renderer, game: &Path, table: &[Build]) -> (Profile, Platform) {
        match self {
            Self::Known(b) => (b.profile, b.platform),
            Self::Assumed(platform) => match installed(game, renderer, table) {
                Ok(Self::Known(here)) => (here.profile, platform),
                Ok(Self::Assumed(_)) | Err(_) => (Profile::latest_audited(renderer), platform),
            },
        }
    }

    /// What an export's marker records for it ([`recorded`] reads it back).
    const fn marker(self) -> &'static str {
        match self {
            Self::Known(b) => b.ident,
            Self::Assumed(Platform::Windows) => UNKNOWN_WINDOWS,
            Self::Assumed(Platform::Linux) => UNKNOWN_LINUX,
        }
    }
}

/// What an export's marker records for a renderer whose file is no build
/// the table knows, by the system the file is built for. Never an ACE name
/// (those start `UT v`), so a launcher that doesn't know these values finds
/// no build for them, as for any name it doesn't know.
pub const UNKNOWN_WINDOWS: &str = "unknown build (Windows)";
/// See [`UNKNOWN_WINDOWS`].
pub const UNKNOWN_LINUX: &str = "unknown build (Linux)";

/// `path` resolved, or as given.
fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The bytes of the file at `path` when it is a regular file of at most
/// [`MAX_BINARY_BYTES`] whose real path is inside `inside`. Anything else is
/// refused before it is opened (a pipe would block the open) and again
/// through the handle.
fn read_binary(path: &Path, inside: &Path) -> Option<Vec<u8>> {
    let real = fs::canonicalize(path).ok()?;
    if !real.starts_with(inside) || !fs::metadata(&real).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let file = fs::File::open(&real).ok()?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BINARY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_BINARY_BYTES).then_some(bytes)
}

/// The files `<package>.dll` and `<package>.so` in `dir`, each hashed and
/// looked up in `table`, or [`Candidate::Unusable`] (see [`read_binary`]);
/// `token` gets a line for each.
fn candidates(
    dir: &Path,
    renderer: Renderer,
    inside: &Path,
    table: &[Build],
    token: &mut String,
) -> Vec<Candidate> {
    let mut found = Vec::new();
    for ext in ["dll", "so"] {
        let name = format!("{}.{ext}", renderer.package());
        let Ok(Some(path)) = find_in(dir, &name) else {
            continue;
        };
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(bytes) = read_binary(&path, inside) else {
            token.push_str(&format!("{}|{file_name}|unusable\n", dir.display()));
            found.push(Candidate::Unusable);
            continue;
        };
        let md5 = md5::hex(&bytes);
        let size = bytes.len() as u64;
        token.push_str(&format!("{}|{file_name}|{size}|{md5}\n", dir.display()));
        let build = table.iter().find(|b| {
            b.renderer == renderer
                && b.size == size
                && b.md5 == md5
                && b.file.eq_ignore_ascii_case(&file_name)
        });
        let platform = if ext == "so" {
            Platform::Linux
        } else {
            Platform::Windows
        };
        found.push(build.map_or(Candidate::Unknown(platform), |b| Candidate::Known(*b)));
    }
    found
}

/// The one build of `found` to read with: [`Skip::Unknown`] when any file
/// is unusable, [`Skip::Ambiguous`] when the known ones use different
/// formulas. With `strict`, a file the table doesn't know beside a known
/// one is [`Skip::Ambiguous`] too: the settings may belong to the unknown
/// build, whose formulas can't be told. When none is known, the build is
/// assumed ([`Identified::Assumed`]) if every file is for the same system,
/// else [`Skip::Ambiguous`].
fn one_profile(found: &[Candidate], strict: bool) -> Result<Identified, Skip> {
    if found.contains(&Candidate::Unusable) {
        return Err(Skip::Unknown);
    }
    let known: Vec<Build> = found
        .iter()
        .filter_map(|c| match c {
            Candidate::Known(b) => Some(*b),
            Candidate::Unknown(_) | Candidate::Unusable => None,
        })
        .collect();
    let unknown: Vec<Platform> = found
        .iter()
        .filter_map(|c| match c {
            Candidate::Unknown(p) => Some(*p),
            Candidate::Known(_) | Candidate::Unusable => None,
        })
        .collect();
    let Some(first) = known.first().copied() else {
        let platform = *unknown.first().ok_or(Skip::Unknown)?;
        return if unknown.iter().all(|p| *p == platform) {
            Ok(Identified::Assumed(platform))
        } else {
            Err(Skip::Ambiguous)
        };
    };
    if strict && !unknown.is_empty() {
        return Err(Skip::Ambiguous);
    }
    if known.iter().all(|b| b.profile == first.profile) {
        Ok(Identified::Known(first))
    } else {
        Err(Skip::Ambiguous)
    }
}

/// Identify the build of `renderer` for the settings of `old`.
///
/// - The files next to the settings files decide; one that is there but
///   can't be read refuses the look, one the table doesn't know is assumed
///   to be the latest audited build.
/// - Only when there is none there, the `System` and `System64` folders of
///   the UT99 folder: all their known files must use the same formulas
///   (files there the table doesn't know are passed over, and decide only
///   when none is known).
/// - Only when there is none in either and `old` is an export file, the
///   build its marker names ([`recorded`]).
///
/// Nothing outside the folder the player picked is read: a link that leads
/// out of it counts as a file that can't be read.
fn identify(
    old: &OldFolder,
    renderer: Renderer,
    (table, game): (&[Build], &Path),
    token: &mut String,
) -> Result<Identified, Skip> {
    match identify_in(
        (&old.system, &old.root, &old.boundary),
        renderer,
        table,
        token,
    ) {
        Err(Skip::NoBinary) if old.from == Source::Export => {
            recorded(&old.renderers, renderer, (table, game), token)
        }
        found => found,
    }
}

/// [`identify`] from the files of a game folder: `system` holds the
/// settings files, `root` is the UT99 folder, nothing outside `boundary`
/// is read. [`Skip::NoBinary`] when the renderer has no file there.
fn identify_in(
    (system, root, boundary): (&Path, &Path, &Path),
    renderer: Renderer,
    table: &[Build],
    token: &mut String,
) -> Result<Identified, Skip> {
    let beside = candidates(system, renderer, boundary, table, token);
    if !beside.is_empty() {
        return one_profile(&beside, true);
    }
    let system = resolved(system);
    let mut others = Vec::new();
    for name in ["System", "System64"] {
        let Ok(Some(dir)) = find_in(root, name) else {
            continue;
        };
        let real = resolved(&dir);
        if !real.is_dir() || !real.starts_with(boundary) || real == system {
            continue;
        }
        others.extend(candidates(&dir, renderer, boundary, table, token));
    }
    if others.is_empty() {
        return Err(Skip::NoBinary);
    }
    one_profile(&others, false)
}

/// The build an export file's marker names for `renderer` in `named`
/// (renderer package, the build's label): a build of `table` for that
/// renderer is known. Any other label that isn't empty is a build this
/// launcher doesn't know, assumed ([`Identified::Assumed`]): read as the
/// build installed here reads it ([`Identified::reading`]). Its system is
/// the one [`UNKNOWN_WINDOWS`] or [`UNKNOWN_LINUX`] states; for any other
/// label, the system of the game installed here ([`installed_platform`]).
/// No entry for the renderer, or an empty or blank label, is
/// [`Skip::NoBinary`].
///
/// The marker is not authenticated: a wrong label can only make the
/// launcher read that file's picture settings with the formulas of another
/// known build or those of the build installed here. The player sees every
/// value in the list before Import, a unit writing a setting PG checks or
/// requires stays out ([`list`]), and nothing else follows from the label:
/// no file is read, copied or loaded because of it and no path is made
/// from it.
fn recorded(
    named: &[(String, String)],
    renderer: Renderer,
    (table, game): (&[Build], &Path),
    token: &mut String,
) -> Result<Identified, Skip> {
    let ident = named
        .iter()
        .find(|(package, _)| package.eq_ignore_ascii_case(renderer.package()))
        .map(|(_, ident)| ident.as_str());
    token.push_str(&format!(
        "marker|{}|{}\n",
        renderer.package(),
        ident.unwrap_or_default()
    ));
    match ident {
        None => Err(Skip::NoBinary),
        Some(label) if label.trim().is_empty() => Err(Skip::NoBinary),
        Some(UNKNOWN_WINDOWS) => Ok(Identified::Assumed(Platform::Windows)),
        Some(UNKNOWN_LINUX) => Ok(Identified::Assumed(Platform::Linux)),
        Some(ident) => Ok(table
            .iter()
            .find(|b| b.renderer == renderer && b.ident == ident)
            .map_or_else(
                || Identified::Assumed(installed_platform(game, renderer, table)),
                |b| Identified::Known(*b),
            )),
    }
}

/// The system of the game installed in `game`: that of its file of
/// `renderer`, else of the first renderer it has a file of, else Windows
/// (the system the import assumes elsewhere when none is known).
fn installed_platform(game: &Path, renderer: Renderer, table: &[Build]) -> Platform {
    std::iter::once(renderer)
        .chain(Renderer::ALL)
        .find_map(|r| match installed(game, r, table) {
            Ok(Identified::Known(b)) => Some(b.platform),
            Ok(Identified::Assumed(p)) => Some(p),
            Err(_) => None,
        })
        .unwrap_or(Platform::Windows)
}

/// For each renderer, the build its files in the launcher's game folder
/// `game` are, found as for a picked folder ([`identify`]), as (renderer
/// package, ACE's name of the build); a file the table doesn't know as
/// [`UNKNOWN_WINDOWS`] or [`UNKNOWN_LINUX`], never a known build's name.
/// What an export's marker records. Reads the game folder only.
#[must_use]
pub fn install_builds(game: &Path) -> Vec<(String, String)> {
    #[cfg(test)]
    if let Some(table) = TEST_BUILDS.with_borrow(Clone::clone) {
        return install_builds_with(game, &table);
    }
    install_builds_with(game, builds::BUILDS)
}

fn install_builds_with(game: &Path, table: &[Build]) -> Vec<(String, String)> {
    Renderer::ALL
        .iter()
        .filter_map(|r| {
            installed(game, *r, table)
                .ok()
                .map(|b| (r.package().to_string(), b.marker().to_string()))
        })
        .collect()
}

/// The build of `renderer` in the launcher's game folder `game`, found as
/// for a picked folder ([`identify_in`]).
fn installed(game: &Path, renderer: Renderer, table: &[Build]) -> Result<Identified, Skip> {
    let system = find_in(game, "System")
        .ok()
        .flatten()
        .unwrap_or_else(|| game.join("System"));
    let boundary = resolved(game);
    identify_in(
        (&system, game, &boundary),
        renderer,
        table,
        &mut String::new(),
    )
}

/// Read the look of `old` (see the module docs), with the builds of
/// `table`; `game` is the launcher's game folder, whose build of the
/// renderer reads an old file of a build the table doesn't know.
#[must_use]
pub fn prepare(old: &OldFolder, table: &[Build], game: &Path) -> Prepared {
    let Some(file) = old.file(SettingsFile::UnrealTournament) else {
        return Prepared {
            outcome: None,
            found: None,
            token: String::new(),
        };
    };
    let mut token = String::new();
    let renderer = match source::active(file) {
        None => {
            return Prepared {
                outcome: None,
                found: None,
                token,
            }
        }
        Some(Err(device)) => {
            token.push_str(&device);
            Err(Skip::OldRenderer)
        }
        Some(Ok(r)) => Ok(r),
    };
    let found = renderer.and_then(|r| {
        token.push_str(r.section());
        token.push('\n');
        identify(old, r, (table, game), &mut token).map(|b| {
            let (profile, platform) = b.reading(r, game, table);
            let matched = match b {
                Identified::Known(build) => Matched::Known(build.ident),
                Identified::Assumed(_) => Matched::Assumed,
            };
            // Known and assumed read differently: a list made one way
            // can't be imported the other way.
            token.push_str(&format!("read|{matched:?}|{profile:?}|{platform:?}\n"));
            Found {
                renderer: r,
                profile,
                platform,
                matched,
            }
        })
    });
    match found {
        Ok(found) => Prepared {
            outcome: Some(Ok(match old.from {
                Source::Folder => source::read,
                Source::Export => source::read_export,
            }(
                file, found.renderer, found.profile, found.platform
            ))),
            found: Some(found),
            token,
        },
        Err(skip) => Prepared {
            outcome: Some(Err(skip)),
            found: None,
            token,
        },
    }
}

#[cfg(test)]
thread_local! {
    /// A table a test puts in place of [`builds::BUILDS`].
    pub(crate) static TEST_BUILDS: std::cell::RefCell<Option<Vec<Build>>> =
        const { std::cell::RefCell::new(None) };
}

/// [`prepare`] with the builds the import knows ([`builds::BUILDS`]).
#[must_use]
pub fn prepare_known(old: &OldFolder, game: &Path) -> Prepared {
    #[cfg(test)]
    if let Some(table) = TEST_BUILDS.with_borrow(Clone::clone) {
        return prepare(old, &table, game);
    }
    prepare(old, builds::BUILDS, game)
}

/// The ids of the look's rows.
pub const TONE: &str = "look:tone";
/// Lighting style.
pub const LIGHT: &str = "look:light";
/// Anti-aliasing.
pub const AA: &str = "look:aa";
/// Texture filtering.
pub const FILTER: &str = "look:filter";
/// Bloom.
pub const BLOOM: &str = "look:bloom";

/// The look's units with their ids and labels; `Absent` units are left
/// out. `d3d9` is how Direct3D 9 draws its gamma in this install.
#[must_use]
pub fn units(look: &Look, d3d9: D3d9Gamma) -> Vec<(&'static str, &'static str, Unit<Out>)> {
    fn map<T: Copy>(u: &Unit<T>, f: impl Fn(T) -> Out) -> Unit<Out> {
        match u {
            Unit::Read(v) => Unit::Read(f(*v)),
            Unit::Absent => Unit::Absent,
            Unit::Unreadable => Unit::Unreadable,
        }
    }
    vec![
        (
            TONE,
            "Brightness and colours",
            map(&look.tone, |t| write::tone(&t, d3d9)),
        ),
        (LIGHT, "Lighting style", map(&look.light, write::light)),
        (AA, "Anti-aliasing", map(&look.aa, write::aa)),
        (
            FILTER,
            "Texture filtering",
            map(&look.filter, write::filter),
        ),
        (BLOOM, "Bloom", map(&look.bloom, write::bloom)),
    ]
}

/// How Direct3D 9 draws its gamma in this install, from its section as it
/// is now. The shader counts whenever it can be used: `UseFragmentProgram`
/// on and `UseShaderGamma` not `Never`. `Non-fullscreen` counts too,
/// because the game switches between fullscreen and a window while it
/// runs. A value the game would not take counts as the shader, so the
/// darkest shades are never folded. The player's own choice is only read,
/// never changed.
fn d3d9_gamma(target: &Target) -> D3d9Gamma {
    let get = |key: &str| {
        target
            .get(&Key {
                file: SettingsFile::UnrealTournament,
                section: Renderer::D3d9.section(),
                key: key.to_string(),
            })
            .map(|v| v.trim().to_ascii_lowercase())
    };
    let fragment = get("UseFragmentProgram")
        .is_some_and(|v| !matches!(v.as_str(), "false" | "no" | "off" | "0"));
    let never = get("UseShaderGamma").is_none_or(|v| matches!(v.as_str(), "never" | "0"));
    if fragment && !never {
        D3d9Gamma::Shader
    } else {
        D3d9Gamma::Ramp
    }
}

/// The look's part of the list.
#[derive(Debug, Clone, Default)]
pub struct Listed {
    /// Its rows, for [`Group::Picture`].
    pub rows: Vec<Row>,
    /// The line under the group.
    pub note: Option<String>,
    /// "Kept as it is" lines.
    pub kept: Vec<String>,
    /// The line naming the export file's settings passed over.
    pub skipped: Option<String>,
    /// The line saying the settings were read as the latest audited build's
    /// ([`Matched::Assumed`]), when a unit of the look is listed.
    pub assumed: Option<String>,
}

/// The rows of `prepared` against this install's `target`. A folder (the
/// way over from an old install) is listed as it always was; an export file
/// carries only what differs, and the renderer it was played with.
#[must_use]
pub fn list(prepared: &Prepared, old: &OldFolder, target: &Target, index: &Index) -> Listed {
    match old.from {
        Source::Folder => list_folder(prepared, old, target, index),
        Source::Export => list_export(prepared, old, target, index),
    }
}

/// [`list`] for a folder, the way over from an old install: every unit the
/// old look has, carried into every renderer. A unit is left out whole when
/// any value it writes is one PG checks or requires, one a built-in rule
/// holds, or one the look never writes.
fn list_folder(prepared: &Prepared, old: &OldFolder, target: &Target, index: &Index) -> Listed {
    let mut listed = Listed::default();
    let look = match &prepared.outcome {
        None => return listed,
        Some(Err(skip)) => {
            listed.kept.push(skip.sentence(old.from).to_string());
            if let Some(renderer) = add_lod(&mut listed, old, target, false) {
                listed.note = (!listed.rows.is_empty()).then(|| folder_note(renderer, old));
            }
            return listed;
        }
        Some(Ok(look)) => look,
    };
    let marked = |section: &str, key: &str| {
        let is = |f: SettingsFile, s: &str, k: &str| {
            f == SettingsFile::UnrealTournament
                && s.eq_ignore_ascii_case(section)
                && k.eq_ignore_ascii_case(key)
        };
        index.checked.iter().any(|c| is(c.file, &c.section, &c.key))
            || index.forced.iter().any(|c| is(c.file, &c.section, &c.key))
            || crate::ut99::force::governs(SettingsFile::UnrealTournament, section, key)
            || !write::allowed(section, key)
    };
    for (id, label, unit) in units(look, d3d9_gamma(target)) {
        let out = match unit {
            Unit::Absent => continue,
            Unit::Unreadable => {
                listed.kept.push(format!(
                    "{label} stays as it is here: the launcher can't read it from {}.",
                    old.from.picked()
                ));
                continue;
            }
            Unit::Read(out) => out,
        };
        if out.sets.iter().any(|s| marked(s.section, s.key)) {
            listed.kept.push(format!(
                "{label} stays as it is here: PG keeps one of its settings fixed."
            ));
            continue;
        }
        let entries: Vec<Entry> = out
            .sets
            .iter()
            .filter_map(|s| {
                let now = target.get(&Key {
                    file: SettingsFile::UnrealTournament,
                    section: s.section,
                    key: s.key.to_string(),
                });
                (!now.as_deref().is_some_and(|n| same(n, &s.value))).then(|| Entry {
                    file: SettingsFile::UnrealTournament.name().to_string(),
                    section: s.section.to_string(),
                    key: s.key.to_string(),
                    now,
                    old: own_value(old, look, s.section, s.key),
                    yours: s.value.clone(),
                })
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        listed.rows.push(Row {
            id: id.to_string(),
            group: Group::Picture,
            label: label.to_string(),
            unit: true,
            entries,
            ticked: true,
            note: None,
            packs: Vec::new(),
            left_out: Vec::new(),
            lines: out.line().into_iter().collect(),
            question: None,
        });
    }
    listed.assumed = assumed_line(prepared, look, !listed.rows.is_empty());
    // A build the table doesn't know may have settings this install's
    // doesn't: named as for an export file. A known build lists as before.
    if prepared
        .found
        .as_ref()
        .is_some_and(|f| f.matched == Matched::Assumed)
    {
        listed.skipped = skipped_line(&passed_over(look, old, index), old.from);
    }
    add_lod(&mut listed, old, target, false);
    if !listed.rows.is_empty() {
        listed.note = Some(folder_note(look.renderer, old));
    }
    listed
}

/// The line for settings read as the latest audited build's, when the build
/// was assumed and `listed` (a unit of the look is on the list).
fn assumed_line(prepared: &Prepared, look: &Look, listed: bool) -> Option<String> {
    let assumed = prepared
        .found
        .as_ref()
        .is_some_and(|f| f.matched == Matched::Assumed);
    (assumed && listed).then(|| {
        format!(
            "The launcher doesn't know this version of {}, so it read these settings the way your game here does. Check the picture in the game after importing.",
            look.renderer.name()
        )
    })
}

/// The line under the Picture group of a folder.
fn folder_note(renderer: Renderer, old: &OldFolder) -> String {
    format!(
        "These come from the {} settings in {} and are set for every renderer here. The renderer you play with stays the same.",
        renderer.name(),
        old.from.picked()
    )
}

/// The texture sharpness row ([`lod::list`]) and its "Kept as it is" line,
/// when `old` was played with a renderer the launcher offers (which one,
/// returned): a plain number needs none of the formulas of its build.
fn add_lod(
    listed: &mut Listed,
    old: &OldFolder,
    target: &Target,
    export: bool,
) -> Option<Renderer> {
    let renderer = source::active(old.file(SettingsFile::UnrealTournament)?)?.ok()?;
    let lod = lod::list(old, renderer, target, export);
    listed.rows.extend(lod.row);
    listed.kept.extend(lod.kept);
    Some(renderer)
}

/// The line under the Picture group of an export file, whose rows come
/// after `switched` renderer rows.
fn export_note(
    listed: &Listed,
    renderer: Renderer,
    old: &OldFolder,
    switched: bool,
) -> Option<String> {
    (listed.rows.len() > usize::from(switched)).then(|| {
        let stays = if switched {
            ""
        } else {
            " The renderer you play with stays the same."
        };
        format!(
            "These come from the {} settings in {} and are set for every renderer here.{stays}",
            renderer.name(),
            old.from.picked()
        )
    })
}

/// [`list`] for an export file.
///
/// - First the renderer row ([`switch`]); the picture rows are worked out
///   against this install as it is with that switch made.
/// - A picture unit is left out whole when this install already has the
///   file's settings for it in every renderer ([`unchanged`]: nothing to
///   carry over), or when any value it writes is one PG checks or requires,
///   one a built-in rule holds, or one the look never writes.
fn list_export(prepared: &Prepared, old: &OldFolder, target: &Target, index: &Index) -> Listed {
    let mut listed = Listed::default();
    let switched = switch(old, target);
    let target = switched.as_ref().map_or(target, |(_, t)| t);
    listed
        .rows
        .extend(switched.iter().map(|(row, _)| row.clone()));
    let look = match &prepared.outcome {
        None => return listed,
        Some(Err(skip)) => {
            listed.kept.push(skip.sentence(old.from).to_string());
            if let Some(renderer) = add_lod(&mut listed, old, target, true) {
                listed.note = export_note(&listed, renderer, old, switched.is_some());
            }
            return listed;
        }
        Some(Ok(look)) => look,
    };
    let here = OldFile {
        file: SettingsFile::UnrealTournament,
        doc: target.file(SettingsFile::UnrealTournament).doc.clone(),
        single_byte: false,
    };
    let platform = prepared
        .found
        .as_ref()
        .map_or(Platform::Windows, |f| f.platform);
    let pairs = both_looks(look, old, &here, (platform, &target.game));
    let marked = |section: &str, key: &str| {
        let is = |f: SettingsFile, s: &str, k: &str| {
            f == SettingsFile::UnrealTournament
                && s.eq_ignore_ascii_case(section)
                && k.eq_ignore_ascii_case(key)
        };
        index.checked.iter().any(|c| is(c.file, &c.section, &c.key))
            || index.forced.iter().any(|c| is(c.file, &c.section, &c.key))
            || crate::ut99::force::governs(SettingsFile::UnrealTournament, section, key)
            || !write::allowed(section, key)
    };
    for (id, label, unit) in units(look, d3d9_gamma(target)) {
        if unchanged(id, &pairs) {
            continue;
        }
        let out = match unit {
            Unit::Absent => continue,
            Unit::Unreadable => {
                listed.kept.push(format!(
                    "{label} stays as it is here: the launcher can't read it from {}.",
                    old.from.picked()
                ));
                continue;
            }
            Unit::Read(out) => out,
        };
        if out.sets.iter().any(|s| marked(s.section, s.key)) {
            listed.kept.push(format!(
                "{label} stays as it is here: PG keeps one of its settings fixed."
            ));
            continue;
        }
        let entries: Vec<Entry> = out
            .sets
            .iter()
            .filter_map(|s| {
                let now = target.get(&Key {
                    file: SettingsFile::UnrealTournament,
                    section: s.section,
                    key: s.key.to_string(),
                });
                let changes = match now.as_deref() {
                    Some(n) => !same(n, &s.value),
                    None => !default_already(&here, &out, s),
                };
                changes.then(|| Entry {
                    file: SettingsFile::UnrealTournament.name().to_string(),
                    section: s.section.to_string(),
                    key: s.key.to_string(),
                    now,
                    old: own_value(old, look, s.section, s.key),
                    yours: s.value.clone(),
                })
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        listed.rows.push(Row {
            id: id.to_string(),
            group: Group::Picture,
            label: label.to_string(),
            unit: true,
            entries,
            ticked: true,
            note: None,
            packs: Vec::new(),
            left_out: Vec::new(),
            lines: out.line().into_iter().collect(),
            question: None,
        });
    }
    listed.assumed = assumed_line(
        prepared,
        look,
        listed.rows.len() > usize::from(switched.is_some()),
    );
    listed.skipped = skipped_line(&passed_over(look, old, index), old.from);
    add_lod(&mut listed, old, target, true);
    listed.note = export_note(&listed, look.renderer, old, switched.is_some());
    listed
}

/// Keys in a renderer's section that are the game's own data about the
/// renderer (its name and flags in the renderer list), not settings: they
/// are never named as passed over.
const RENDERER_DATA: [&str; 2] = ["DescFlags", "Description"];

/// The keys of the old active renderer's section passed over: those this
/// build's settings don't have, and those whose value can't be read where
/// the look doesn't use it. The renderer's own data is left out, and so is
/// a key the look's formulas read: its value is converted, not passed over.
fn passed_over(look: &Look, old: &OldFolder, index: &Index) -> Vec<String> {
    let section = look.renderer.section();
    let unknown = old
        .file(SettingsFile::UnrealTournament)
        .into_iter()
        .flat_map(|f| f.doc.entries(section).map(|(k, _)| k.trim().to_string()))
        .filter(|key| !RENDERER_DATA.iter().any(|k| k.eq_ignore_ascii_case(key)))
        .filter(|key| !look.used.contains(&key.to_ascii_lowercase()))
        .filter(|key| {
            !index.known.iter().any(|k| {
                k.file == SettingsFile::UnrealTournament
                    && k.section.eq_ignore_ascii_case(section)
                    && k.key.eq_ignore_ascii_case(key)
            })
        });
    let mut keys: Vec<String> = Vec::new();
    for key in unknown.chain(look.skipped.iter().map(|k| (*k).to_string())) {
        if !keys.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
            keys.push(key);
        }
    }
    keys
}

/// The most keys [`skipped_line`] names.
const NAMED: usize = 8;

/// What the list says about `keys` passed over, if any.
fn skipped_line(keys: &[String], from: Source) -> Option<String> {
    let (first, rest) = keys.split_at(keys.len().min(NAMED));
    let names = match rest.len() {
        0 => first.join(", "),
        n => format!("{} and {n} more", first.join(", ")),
    };
    match keys.len() {
        0 => None,
        1 => Some(format!(
            "1 setting in {} was skipped because it doesn't matter for the renderers here: {names}.",
            from.picked()
        )),
        n => Some(format!(
            "{n} settings in {} were skipped because they don't matter for the renderers here: {names}.",
            from.picked()
        )),
    }
}

/// The id of the renderer row.
pub const RENDERER: &str = "look:renderer";

/// The renderer row, with this install as it is with the switch made (in
/// memory), when the old install played with a renderer the tab's Renderer
/// list offers and this install starts with another one. It writes what the
/// list writes for that choice ([`tune::renderer_edits`], applied as
/// [`tune::edit_doc`] does); `None` where the list would refuse it.
fn switch(old: &OldFolder, target: &Target) -> Option<(Row, Target)> {
    let device = |doc: &IniDoc| super::read::get(doc, "Engine.Engine", "GameRenderDevice");
    let file = old.file(SettingsFile::UnrealTournament)?;
    let wanted = tune::renderer(&device(&file.doc)?)?;
    let doc = &target.file(SettingsFile::UnrealTournament).doc;
    if device(doc).and_then(|d| tune::renderer(&d)) == Some(wanted) {
        return None;
    }
    let edits = tune::renderer_edits(wanted.id)?;
    let mut after = target.clone();
    let file_after = after
        .files
        .iter_mut()
        .find(|f| f.file == SettingsFile::UnrealTournament)?;
    tune::edit_doc(&mut file_after.doc, &edits).ok()?;
    let entries = edits
        .iter()
        .map(|e| Entry {
            file: SettingsFile::UnrealTournament.name().to_string(),
            section: e.section.to_string(),
            key: e.key.to_string(),
            now: target.get(&Key {
                file: SettingsFile::UnrealTournament,
                section: e.section,
                key: e.key.to_string(),
            }),
            old: file.get(e.section, e.key),
            yours: e.value.clone(),
        })
        .collect();
    let picked = old.from.picked();
    let row = Row {
        id: RENDERER.to_string(),
        group: Group::Picture,
        label: "Renderer".to_string(),
        unit: false,
        entries,
        ticked: true,
        note: None,
        packs: Vec::new(),
        left_out: Vec::new(),
        lines: vec![format!(
            "{}{} was played with {}.",
            picked[..1].to_ascii_uppercase(),
            &picked[1..],
            wanted.name()
        )],
        question: None,
    };
    Some((row, after))
}

/// The look of `renderer` in this install's `UnrealTournament.ini`, read
/// with the formulas the look writes for (469f RC7) and the Windows client.
fn here_look(here: &OldFile, renderer: Renderer) -> Look {
    source::read_export(here, renderer, Profile::Rc7, Platform::Windows)
}

/// The builds the import knows ([`builds::BUILDS`]).
fn known_builds<T>(f: impl FnOnce(&[Build]) -> T) -> T {
    #[cfg(test)]
    if let Some(table) = TEST_BUILDS.with_borrow(Clone::clone) {
        return f(&table);
    }
    f(builds::BUILDS)
}

/// The file's look and this install's ([`here_look`]) in every renderer the
/// launcher offers, with, per unit, whether both were read from the same
/// inputs ([`same_inputs`]). The file's active renderer is `look`; another
/// one is read with the build the file's marker names for it, else with the
/// formulas the look writes for (469f RC7: the build an export file is made
/// from), on `platform`, the active renderer's.
fn both_looks(
    look: &Look,
    old: &OldFolder,
    here: &OldFile,
    (platform, game): (Platform, &Path),
) -> Vec<(Look, Look, SameInputs)> {
    let Some(file) = old.file(SettingsFile::UnrealTournament) else {
        return Vec::new();
    };
    known_builds(|table| {
        Renderer::ALL
            .iter()
            .map(|&r| {
                let theirs = if r == look.renderer {
                    look.clone()
                } else {
                    let (profile, platform) =
                        recorded(&old.renderers, r, (table, game), &mut String::new())
                            .map_or((Profile::Rc7, platform), |b| b.reading(r, game, table));
                    source::read_export(file, r, profile, platform)
                };
                let mine = here_look(here, r);
                let same = |unit: fn(&Inputs) -> &[(String, String)]| {
                    same_inputs(&file.doc, &here.doc, &theirs, &mine, unit)
                };
                let same = SameInputs {
                    tone: same(|i| i.tone.as_slice()),
                    light: same(|i| i.light.as_slice()),
                    aa: same(|i| i.aa.as_slice()),
                    filter: same(|i| i.filter.as_slice()),
                    bloom: same(|i| i.bloom.as_slice()),
                };
                (theirs, mine, same)
            })
            .collect()
    })
}

/// Per unit of a renderer, whether the file and this install read it from
/// the same inputs ([`same_inputs`]).
#[derive(Debug, Clone, Copy)]
struct SameInputs {
    tone: bool,
    light: bool,
    aa: bool,
    filter: bool,
    bloom: bool,
}

/// Whether one unit (`unit` picks its inputs) of the looks `theirs` (from
/// `theirs_doc`) and `mine` (from `mine_doc`) was read with the same
/// formulas from the same values: the same profile and client section, and
/// the same value at every setting either reading looked at for it. A line
/// that unit doesn't read (another unit's, or one no formula reads) does
/// not count. A unit neither can read then reads the same way in both,
/// whatever it is.
fn same_inputs(
    theirs_doc: &IniDoc,
    mine_doc: &IniDoc,
    theirs: &Look,
    mine: &Look,
    unit: fn(&Inputs) -> &[(String, String)],
) -> bool {
    let value = |doc: &IniDoc, (section, key): &(String, String)| {
        super::read::get(doc, section, key).map(|v| v.trim().to_string())
    };
    theirs.profile == mine.profile
        && theirs.client.eq_ignore_ascii_case(&mine.client)
        && unit(&theirs.inputs)
            .iter()
            .chain(unit(&mine.inputs))
            .all(|at| value(theirs_doc, at) == value(mine_doc, at))
}

/// Whether the unit `id` reads the same in the file and in this install in
/// every renderer of `pairs` ([`both_looks`]): this install already has
/// that picture, so there is nothing to carry over. A unit neither side can
/// read counts as the same only where both were read from the same inputs.
fn unchanged(id: &str, pairs: &[(Look, Look, SameInputs)]) -> bool {
    fn same_unit<T: PartialEq>(theirs: &Unit<T>, mine: &Unit<T>, inputs: bool) -> bool {
        match (theirs, mine) {
            (Unit::Read(a), Unit::Read(b)) => a == b,
            (Unit::Absent, Unit::Absent) => true,
            (Unit::Unreadable, Unit::Unreadable) => inputs,
            _ => false,
        }
    }
    let agree = |(theirs, mine, same): &(Look, Look, SameInputs)| match id {
        TONE => same_unit(&theirs.tone, &mine.tone, same.tone),
        LIGHT => same_unit(&theirs.light, &mine.light, same.light),
        AA => same_unit(&theirs.aa, &mine.aa, same.aa),
        FILTER => same_unit(&theirs.filter, &mine.filter, same.filter),
        BLOOM => same_unit(&theirs.bloom, &mine.bloom, same.bloom),
        _ => false,
    };
    !pairs.is_empty() && pairs.iter().all(agree)
}

/// Whether `set`'s key, which this install doesn't have, reads the same left
/// out as written, with every other value of `out` written: the renderer's
/// default is that value. Every unit must read in both.
fn default_already(here: &OldFile, out: &Out, set: &Set) -> bool {
    let Some(renderer) = Renderer::from_section(set.section) else {
        return false;
    };
    let mut with = here.clone();
    if out
        .sets
        .iter()
        .any(|s| with.doc.set(s.section, s.key, &s.value).is_err())
    {
        return false;
    }
    let mut without = with.clone();
    without.doc.remove(set.section, set.key);
    let written = here_look(&with, renderer);
    let unreadable = matches!(written.tone, Unit::Unreadable)
        || matches!(written.light, Unit::Unreadable)
        || matches!(written.aa, Unit::Unreadable)
        || matches!(written.filter, Unit::Unreadable)
        || matches!(written.bloom, Unit::Unreadable);
    let without = here_look(&without, renderer);
    !unreadable
        && written.tone == without.tone
        && written.light == without.light
        && written.aa == without.aa
        && written.filter == without.filter
        && written.bloom == without.bloom
}

/// The old folder's own value for a picture setting: only the old active
/// renderer's section, and the client `Brightness` the look was read from.
fn own_value(old: &OldFolder, look: &Look, section: &str, key: &str) -> Option<String> {
    let file = old.file(SettingsFile::UnrealTournament)?;
    if write::CLIENTS
        .iter()
        .any(|c| c.eq_ignore_ascii_case(section))
    {
        return file.get(&look.client, "Brightness");
    }
    if look.renderer.section().eq_ignore_ascii_case(section) {
        return file.get(section, key);
    }
    None
}

/// The digest Import is sent back: the settings files' digest, joined with
/// the look's `token` when there is one.
#[must_use]
pub fn digest(files: &str, token: &str) -> String {
    if token.is_empty() {
        return files.to_string();
    }
    let mut h = Sha256::new();
    h.update(files.as_bytes());
    h.update(b"\0look\0");
    h.update(token.as_bytes());
    hex(&h.finalize())
}
