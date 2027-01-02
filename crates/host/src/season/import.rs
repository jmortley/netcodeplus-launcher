//! Settings from UT4 4.15, taken over because the player asked for it.
//!
//! [`super::play::import_settings`] gives a new profile the files it lacks and
//! never replaces one. This is the other way: the player picks categories, is
//! shown what each of them changes, and says yes once. Two are whole files. The
//! other three are values in the game's binary profile ([`super::merge`]), which
//! only goes into the one the season's game has written itself.
//!
//! [`look`] only reads. [`apply`] reads everything again and stops when it isn't
//! what the player was shown. Then it copies what it is going to replace, writes
//! every new file beside its place and reads it back, and only then puts one
//! after the other in place. If one of those steps fails, the ones before it are
//! taken back.
//!
//! Everything that is written is below the season's own profile folder. What is
//! in the files goes nowhere else: [`Preview`] has names from fixed lists and
//! counts, and no error quotes anything.

use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tempfile::{NamedTempFile, TempPath};

use super::merge::Pair;
pub use super::merge::{Findings, Skipped, Why};
use super::play::profile_folders;
use super::profile::{Profile, CLASSIC, MAX_BYTES, SEASON};
use crate::fs_util::retrying;
use crate::vault::{hold, make_and_hold, open_to_read, sync_folder};

/// Where the copies of replaced files go, in the profile's folder and outside
/// what the game looks at.
const BACKUPS: &str = "Backups";

/// What can be taken over, each on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// NetcodePlus' settings, the whole file.
    Mod,
    /// Where the parts of the HUD are, the whole file.
    Hud,
    /// The shared crosshair and the ones of the weapons.
    Crosshairs,
    /// The keys and mouse buttons of the actions both games have.
    Keybinds,
    /// Sensitivity, inversion, smoothing and acceleration.
    Mouse,
}

impl Category {
    /// In the order the page shows them.
    pub const ALL: [Self; 5] = [
        Self::Mod,
        Self::Hud,
        Self::Crosshairs,
        Self::Keybinds,
        Self::Mouse,
    ];

    fn file(self) -> usize {
        match self {
            Self::Mod => 0,
            Self::Hud => 1,
            Self::Crosshairs | Self::Keybinds | Self::Mouse => PROFILE,
        }
    }
}

/// The three files below `Saved`: the folder, the name in UT4 4.15, and the
/// name in the season's game.
const FILES: [(&str, &str, &str); 3] = [
    ("Config", "Mod.ini", "Mod.ini"),
    ("NetcodePlus", "HUDLayout.json", "HUDLayout.json"),
    ("", "user_profile_2.local", "user_profile_2.4.27.local"),
];
/// The last of [`FILES`], which is never copied as a whole.
const PROFILE: usize = 2;

/// Why a category can't be taken over now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// It isn't known where UT4 4.15 keeps its settings.
    NoClassic,
    /// UT4 4.15 has no such file.
    Missing,
    /// Its file can't be read, or isn't a file.
    Unreadable,
    /// Its file is empty or far too large.
    Size,
    /// Its profile is not of the kind this launcher knows, or is damaged.
    Unsupported,
    /// There are values in it that are none.
    Invalid,
    /// There is nothing in it that the season's game has as well.
    Nothing,
    /// The season's game has no profile yet.
    LaunchFirst,
    /// The season's profile is not of the kind this launcher knows.
    TargetUnsupported,
    /// The season's file can't be read, or is a link to somewhere else.
    TargetUnsafe,
    /// The season's file is write-protected.
    TargetReadOnly,
    /// Both games keep their settings in the same place.
    SameFolder,
}

/// Whether a category can be taken over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// It would change something.
    Available,
    /// It is the same already.
    Unchanged,
    /// It can't be.
    Unavailable,
}

/// One category, as the player is shown it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Look {
    /// Which one.
    pub category: Category,
    /// Whether it can be taken over.
    pub state: State,
    /// Why not.
    pub reason: Option<Reason>,
    /// For a whole file: whether there is one already, which would be replaced.
    pub replaces: bool,
    /// For a part of the profile: what changes and what doesn't.
    #[serde(flatten)]
    pub findings: Findings,
}

/// A file as it was found: its digest, nothing, or why it can't be used.
type Seen = Result<Option<[u8; 32]>, Reason>;

/// What taking things over would do, and what that was concluded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// All five categories, in their order.
    pub looks: Vec<Look>,
    classic: Option<PathBuf>,
    profile: PathBuf,
    seen: [(Seen, Seen); 3],
}

/// What became of a category the player picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It was taken over, and read back.
    Imported,
    /// It was the same already, so nothing was written.
    Unchanged,
    /// It was not taken over. The file is as it was.
    Kept,
    /// It was not taken over. Another program wrote to the file after that
    /// had begun, and what it wrote stays. The copy has what was there before.
    Changed,
    /// It could not be put back. The copy has what was there.
    Broken,
}

/// What went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// The copies could not be made.
    Backup,
    /// A new file could not be written or put in its place.
    Write,
}

/// How it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Every category the player picked.
    pub outcomes: Vec<(Category, Outcome)>,
    /// Where the copies of the replaced files are, if any were.
    pub backup: Option<PathBuf>,
    /// Why it isn't all done.
    pub problem: Option<Problem>,
}

/// Something is not as the player was shown it. Nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stale;

/// The steps of [`apply`] in which something can go wrong. Tests get to see
/// each of them coming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Backup,
    Stage,
    Commit,
    /// The file is about to be looked at and exchanged, once for every try.
    Exchange,
    Check,
    Restore,
    /// A file was put back and is about to be read.
    Recheck,
}

pub(super) type Probe<'a> = &'a mut dyn FnMut(Step, &Path) -> io::Result<()>;

/// One of [`FILES`] in both games.
struct Found {
    classic: Result<Vec<u8>, Reason>,
    season: Result<Option<Vec<u8>>, Reason>,
}

/// Everything there is to see.
struct Scene {
    files: [Found; 3],
    /// Both profiles, if both can be used.
    pair: Result<Pair, Reason>,
}

/// Look what can be taken over from `classic`, UT4 4.15's `Saved` folder, into
/// the season's `profile`. Writes nothing and makes no folder.
#[must_use]
pub fn look(classic: Option<&Path>, profile: &Path) -> Preview {
    Scene::read(classic, profile).preview(classic, profile)
}

impl Scene {
    fn read(classic: Option<&Path>, profile: &Path) -> Self {
        let saved = profile.join("Saved");
        let apart = match classic {
            None => Err(Reason::NoClassic),
            Some(classic) if overlap(classic, &saved) => Err(Reason::SameFolder),
            Some(classic) => Ok(classic),
        };
        let files = FILES.map(|(folder, from, to)| Found {
            classic: apart.and_then(|classic| read_classic(&classic.join(folder).join(from))),
            season: read_season(profile, &saved.join(folder), to),
        });
        let pair = files[PROFILE].pair();
        Self { files, pair }
    }

    fn look(&self, category: Category) -> Look {
        let file = &self.files[category.file()];
        let (mut replaces, mut findings) = (false, Findings::default());
        let changes = if category.file() == PROFILE {
            match &self.pair {
                Ok(pair) => pair.look(category).map(|found| {
                    findings = found;
                    !findings.changes.is_empty()
                }),
                Err(reason) => Err(*reason),
            }
        } else {
            file.whole().map(|(new, old)| {
                replaces = old.is_some();
                old != Some(new)
            })
        };
        Look {
            category,
            state: match changes {
                Ok(true) => State::Available,
                Ok(false) => State::Unchanged,
                Err(_) => State::Unavailable,
            },
            reason: changes.err(),
            replaces,
            findings,
        }
    }

    fn preview(&self, classic: Option<&Path>, profile: &Path) -> Preview {
        let digest = |bytes: &Vec<u8>| -> [u8; 32] { Sha256::digest(bytes).into() };
        Preview {
            looks: Category::ALL.map(|one| self.look(one)).into(),
            classic: classic.map(Path::to_path_buf),
            profile: profile.to_path_buf(),
            seen: [0, 1, PROFILE].map(|at| {
                let Found { classic, season } = &self.files[at];
                (
                    classic
                        .as_ref()
                        .map(|one| Some(digest(one)))
                        .map_err(|e| *e),
                    season
                        .as_ref()
                        .map(|one| one.as_ref().map(digest))
                        .map_err(|e| *e),
                )
            }),
        }
    }
}

impl Found {
    /// The new bytes and the ones they would replace.
    fn whole(&self) -> Result<(&[u8], Option<&[u8]>), Reason> {
        let classic = self.classic.as_ref().map_err(|reason| *reason)?;
        let season = self.season.as_ref().map_err(|reason| *reason)?;
        Ok((classic, season.as_deref()))
    }

    fn pair(&self) -> Result<Pair, Reason> {
        let (classic, season) = match (self.classic.as_ref(), self.season.as_ref()) {
            (Err(reason), _) | (_, Err(reason)) => return Err(*reason),
            (Ok(_), Ok(None)) => return Err(Reason::LaunchFirst),
            (Ok(_), Ok(Some(season))) if season.is_empty() => {
                return Err(Reason::TargetUnsupported)
            }
            (Ok(classic), Ok(Some(season))) => (classic, season),
        };
        let classic = Profile::read(classic, CLASSIC).map_err(|_| Reason::Unsupported)?;
        let season = Profile::read(season, SEASON).map_err(|_| Reason::TargetUnsupported)?;
        Pair::new(classic, season)
    }
}

/// Whether one of the two folders is the other one or in it, by whatever names.
fn overlap(one: &Path, other: &Path) -> bool {
    let real = |path: &Path| {
        let mut rest = Vec::new();
        let mut there = path;
        loop {
            if let Ok(real) = fs::canonicalize(there) {
                return rest.iter().rev().fold(real, |path, name| path.join(name));
            }
            match (there.parent(), there.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name);
                    there = parent;
                }
                _ => return path.to_path_buf(),
            }
        }
    };
    let (one, other) = (real(one), real(other));
    one.starts_with(&other) || other.starts_with(&one)
}

/// One of UT4 4.15's files. Read like any program would, so that Windows
/// fetches one that OneDrive has moved out.
fn read_classic(path: &Path) -> Result<Vec<u8>, Reason> {
    let meta = fs::symlink_metadata(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Reason::Missing,
        _ => Reason::Unreadable,
    })?;
    if !meta.is_file() {
        return Err(Reason::Unreadable);
    }
    let limit = MAX_BYTES as u64;
    if !(1..=limit).contains(&meta.len()) {
        return Err(Reason::Size);
    }
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|file| file.take(limit + 1).read_to_end(&mut bytes));
    match read {
        Ok(len) if len as u64 == meta.len() => Ok(bytes),
        _ => Err(Reason::Unreadable),
    }
}

/// One of the season's files, `None` when there is none. No folder on the way
/// to it may be a link, nor the file, and it may have no second name.
pub(super) fn read_season(
    profile: &Path,
    dir: &Path,
    name: &str,
) -> Result<Option<Vec<u8>>, Reason> {
    let saved = profile.join("Saved");
    let profiles = profile.parent().ok_or(Reason::TargetUnsafe)?;
    let mut held = Vec::new();
    for folder in [profiles, profile, &saved, dir] {
        if is_gone(folder)? {
            return Ok(None);
        }
        held.push(hold(folder).map_err(|_| Reason::TargetUnsafe)?);
    }
    let path = dir.join(name);
    if is_gone(&path)? {
        return Ok(None);
    }
    let bytes = read_own(&path).map_err(|_| Reason::TargetUnsafe)?;
    let meta = fs::symlink_metadata(&path).map_err(|_| Reason::TargetUnsafe)?;
    // Most likely somebody's own doing, to keep it as it is.
    if meta.permissions().readonly() {
        return Err(Reason::TargetReadOnly);
    }
    Ok(Some(bytes))
}

fn is_gone(path: &Path) -> Result<bool, Reason> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(_) => Err(Reason::TargetUnsafe),
    }
}

/// A plain file of the season's, whole.
fn read_own(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_to_read(path).map_err(|_| io::ErrorKind::PermissionDenied)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

/// A file that is about to be written.
pub(super) struct Change {
    /// The caller's number for it.
    pub file: usize,
    pub path: PathBuf,
    pub old: Option<Vec<u8>>,
    pub new: Vec<u8>,
}

/// Take `chosen` over, if everything about them is as the player was shown it
/// in `shown`.
///
/// The caller sees to it that neither game runs and that nothing else works on
/// the installation or its profile meanwhile.
///
/// # Errors
///
/// [`Stale`] when something has changed since, or one of them can't be taken
/// over. Whatever goes wrong later is in the [`Report`].
pub fn apply(
    classic: Option<&Path>,
    profile: &Path,
    shown: &Preview,
    chosen: &[Category],
) -> Result<Report, Stale> {
    apply_with(classic, profile, shown, chosen, &mut |_, _| Ok(()))
}

pub(super) fn apply_with(
    classic: Option<&Path>,
    profile: &Path,
    shown: &Preview,
    chosen: &[Category],
    probe: Probe<'_>,
) -> Result<Report, Stale> {
    let scene = Scene::read(classic, profile);
    let now = scene.preview(classic, profile);
    let chosen: Vec<Category> = Category::ALL
        .into_iter()
        .filter(|one| chosen.contains(one))
        .collect();
    let as_shown = |one: &Category| {
        let same = |preview: &Preview| {
            let look = preview.looks.iter().find(|look| look.category == *one);
            (look.cloned(), preview.seen[one.file()])
        };
        same(&now) == same(shown) && scene.look(*one).state != State::Unavailable
    };
    if chosen.is_empty()
        || (&now.classic, &now.profile) != (&shown.classic, &shown.profile)
        || !chosen.iter().all(as_shown)
    {
        return Err(Stale);
    }
    let picked: Vec<Category> = chosen
        .iter()
        .copied()
        .filter(|one| scene.look(*one).state == State::Available)
        .collect();
    let changes = scene.changes(profile, &picked).ok_or(Stale)?;

    let (not_back, backup, problem) = match write(profile, &changes, probe) {
        Ok(backup) => (Vec::new(), backup, None),
        Err(failed) => (failed.not_back, failed.backup, Some(failed.problem)),
    };
    let outcomes = chosen
        .iter()
        .map(|one| {
            let outcome = if !picked.contains(one) {
                Outcome::Unchanged
            } else if problem.is_none() {
                Outcome::Imported
            } else {
                let mut others = not_back.iter().filter(|(file, _)| *file == one.file());
                others.next().map_or(Outcome::Kept, |(_, why)| *why)
            };
            (*one, outcome)
        })
        .collect();
    Ok(Report {
        outcomes,
        backup,
        problem,
    })
}

impl Scene {
    /// The new files for `picked`. The profile is written once for all of its
    /// categories.
    fn changes(&self, profile: &Path, picked: &[Category]) -> Option<Vec<Change>> {
        let mut changes = Vec::new();
        for (at, (folder, _, name)) in FILES.into_iter().enumerate() {
            let own: Vec<Category> = picked
                .iter()
                .copied()
                .filter(|one| one.file() == at)
                .collect();
            if own.is_empty() {
                continue;
            }
            let new = if at == PROFILE {
                self.pair.as_ref().ok()?.merged(&own).ok()?
            } else {
                self.files[at].classic.as_ref().ok()?.clone()
            };
            changes.push(Change {
                file: at,
                path: profile.join("Saved").join(folder).join(name),
                old: self.files[at].season.as_ref().ok()?.clone(),
                new,
            });
        }
        Some(changes)
    }
}

pub(super) struct Failed {
    problem: Problem,
    backup: Option<PathBuf>,
    /// The files that aren't what they were before, with what became of them.
    not_back: Vec<(usize, Outcome)>,
}

/// Write all of `changes` or none. What another program writes to one of the
/// files meanwhile is never written over. Returns where the copies are.
pub(super) fn write(
    profile: &Path,
    changes: &[Change],
    probe: Probe<'_>,
) -> Result<Option<PathBuf>, Failed> {
    let failed = |problem, backup| Failed {
        problem,
        backup,
        not_back: Vec::new(),
    };
    let mut held = Vec::new();
    let saved = profile.join("Saved");
    for change in changes {
        let dir = change.path.parent().unwrap_or(&saved);
        let folders = profile_folders(profile, &saved, dir);
        held.push(folders.map_err(|_| failed(Problem::Write, None))?);
    }
    let backup = back_up(profile, changes, probe).map_err(|_| failed(Problem::Backup, None))?;

    let mut staged = Vec::new();
    for change in changes {
        let new = probe(Step::Stage, &change.path).and_then(|()| stage(&change.path, &change.new));
        staged.push(new.map_err(|_| failed(Problem::Write, backup.clone()))?);
    }
    for (at, (change, new)) in changes.iter().zip(staged).enumerate() {
        if let Err(why) = place(change, new, probe) {
            let done = &changes[..at + usize::from(why == NotPlaced::Wrong)];
            let back = done.iter().rev();
            let mut not_back: Vec<_> = back
                .filter_map(|change| Some((change.file, take_back(change, probe).err()?)))
                .collect();
            if why == NotPlaced::Changed {
                not_back.push((change.file, Outcome::Changed));
            }
            return Err(Failed {
                not_back,
                ..failed(Problem::Write, backup)
            });
        }
    }
    Ok(backup)
}

/// Why a file isn't the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotPlaced {
    /// It couldn't be exchanged, and is as it was.
    Failed,
    /// Another program wrote to it before that.
    Changed,
    /// It was exchanged, and isn't what it should be.
    Wrong,
}

/// Put one file in its place and read it there.
fn place(change: &Change, new: TempPath, probe: Probe<'_>) -> Result<(), NotPlaced> {
    probe(Step::Commit, &change.path).map_err(|_| NotPlaced::Failed)?;
    // Somebody may have written to it since. That would not be in the copy.
    let old = change.old.as_deref();
    match exchange(&change.path, old, Some(new), probe) {
        Ok(true) => {}
        Ok(false) => return Err(NotPlaced::Changed),
        Err(_) => return Err(NotPlaced::Failed),
    }
    probe(Step::Check, &change.path).map_err(|_| NotPlaced::Wrong)?;
    is_as(&change.path, Some(&change.new))
        .then_some(())
        .ok_or(NotPlaced::Wrong)
}

/// Make `new` the file at `path`, or none, if the one there is exactly `known`
/// now. `false`: it isn't, and stays. A program that has the file open may be
/// about to write to it, so after every wait for one that is looked at again.
fn exchange(
    path: &Path,
    known: Option<&[u8]>,
    new: Option<TempPath>,
    probe: Probe<'_>,
) -> io::Result<bool> {
    let mut new = new;
    let done = retrying(|| {
        probe(Step::Exchange, path)?;
        if !holds(path, known)? {
            return Ok(false);
        }
        match (&new, known) {
            (Some(staged), Some(_)) => fs::rename(staged, path)?,
            (Some(_), None) => {
                let staged = new.take().ok_or(io::ErrorKind::NotFound)?;
                staged.persist_noclobber(path).map_err(|e| {
                    // For the next try.
                    new = Some(e.path);
                    e.error
                })?;
            }
            (None, Some(_)) => fs::remove_file(path)?,
            (None, None) => {}
        }
        Ok(true)
    })?;
    if let Some(folder) = path.parent().filter(|_| done) {
        sync_folder(folder);
    }
    Ok(done)
}

/// Whether the file at `path` has exactly these bytes, or isn't there. An error
/// is one that can't be read, which a program that writes to it is a reason
/// for.
fn holds(path: &Path, bytes: Option<&[u8]>) -> io::Result<bool> {
    let gone = is_gone(path).map_err(|_| io::ErrorKind::PermissionDenied)?;
    match bytes {
        Some(bytes) if !gone => Ok(read_own(path)? == bytes),
        _ => Ok(gone == bytes.is_none()),
    }
}

fn is_as(path: &Path, bytes: Option<&[u8]>) -> bool {
    holds(path, bytes).unwrap_or(false)
}

/// Make a file what it was before, if nobody else wrote to it since it was
/// placed. The error says what it is now.
fn take_back(change: &Change, probe: Probe<'_>) -> Result<(), Outcome> {
    let broken = |_| Outcome::Broken;
    probe(Step::Restore, &change.path).map_err(broken)?;
    let old = change.old.as_deref();
    let staged = old.map(|old| stage(&change.path, old)).transpose();
    let staged = staged.map_err(broken)?;
    exchange(&change.path, Some(&change.new), staged, probe).map_err(broken)?;
    probe(Step::Recheck, &change.path).map_err(broken)?;
    // Otherwise it is theirs, written before the exchange or after it.
    let back = holds(&change.path, old).map_err(broken)?;
    back.then_some(()).ok_or(Outcome::Changed)
}

/// Write `bytes` beside `path` and read them back.
fn stage(path: &Path, bytes: &[u8]) -> io::Result<TempPath> {
    let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = NamedTempFile::new_in(folder)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    let staged = file.into_temp_path();
    if fs::read(&staged)? != bytes {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(staged)
}

/// Copy the files that `changes` replace into a new folder, each under the name
/// it has in the profile. `None` when none is replaced. After an error there is
/// no such folder.
fn back_up(profile: &Path, changes: &[Change], probe: Probe<'_>) -> io::Result<Option<PathBuf>> {
    if changes.iter().all(|change| change.old.is_none()) {
        return Ok(None);
    }
    let own = |folder: &Path| make_and_hold(folder).map_err(|_| io::ErrorKind::PermissionDenied);
    let all = profile.join(BACKUPS);
    let _held = own(&all)?;
    let folder = new_folder(&all, &stamp(SystemTime::now()))?;
    let copied = (|| {
        let mut held = vec![own(&folder)?];
        for change in changes {
            let Some(old) = &change.old else { continue };
            probe(Step::Backup, &change.path)?;
            let inside = change.path.strip_prefix(profile);
            let inside = inside.map_err(|_| io::ErrorKind::InvalidInput)?;
            let mut dir = folder.clone();
            for part in inside.parent().into_iter().flatten() {
                dir.push(part);
                held.push(own(&dir)?);
            }
            let copy = folder.join(inside);
            let staged = stage(&copy, old)?;
            staged.persist_noclobber(&copy).map_err(|e| e.error)?;
            sync_folder(&dir);
            if !is_as(&copy, Some(old)) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    })();
    match copied {
        Ok(()) => Ok(Some(folder)),
        Err(e) => {
            // Made a moment ago, and only half of what it says it is.
            let _ = fs::remove_dir_all(&folder);
            Err(e)
        }
    }
}

/// A folder in `all` that wasn't there before, called `name` or nearly so.
fn new_folder(all: &Path, name: &str) -> io::Result<PathBuf> {
    for n in 1..100 {
        let folder = all.join(if n == 1 {
            name.to_string()
        } else {
            format!("{name}-{n}")
        });
        match fs::create_dir(&folder) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made.map(|()| folder),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// The time `at` as the name of a folder, in UTC: `2026-09-01_181500Z`.
fn stamp(at: SystemTime) -> String {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (days, secs) = (secs / 86_400, secs % 86_400);
    // Years that start in March, in the 400 years after which the calendar
    // repeats itself. Leap days are then the last day of their year.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}_{:02}{:02}{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_time_is_a_folder_name() {
        for (secs, expected) in [
            (0, "1970-01-01_000000Z"),
            (951_782_399, "2000-02-28_235959Z"),
            (951_782_400, "2000-02-29_000000Z"),
            (951_868_800, "2000-03-01_000000Z"),
            (1_735_689_599, "2024-12-31_235959Z"),
            (1_798_756_245, "2026-12-31_223045Z"),
            (4_107_542_400, "2100-03-01_000000Z"),
        ] {
            let at = UNIX_EPOCH + Duration::from_secs(secs);
            assert_eq!(stamp(at), expected);
        }
    }
}
