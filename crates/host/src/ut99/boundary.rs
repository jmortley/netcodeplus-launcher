//! The one way into the live game folder.
//!
//! Every change to a file of the game in use (`<root>/game`) and every move
//! of a whole tree happens inside [`with_closed_owned_game`] (or
//! [`Door::enter`], the same thing with its arguments kept for later). At
//! the moment it is entered, it checks, with nothing in between:
//!
//! 1. that the install root is the launcher's ([`super::owner`]), in the
//!    flavour the operation needs ([`Ownership`]); this also refuses a root
//!    or a tree of it that is a link or junction;
//! 2. that the launcher's copy of the game is not running from the root
//!    ([`GameProbe`]).
//!
//! Then it runs the caller's closure with a [`Closed`] guard. Every function
//! that changes the live game folder takes `&Closed`, so code that forgets
//! the boundary does not compile. The guard is a borrow that can't leave the
//! closure: it can't be returned, stored, sent to another thread or held
//! across an `.await`, because the closure is synchronous and `Closed` is
//! neither `Send` nor `Sync`. Downloads, unpacking and hashing therefore
//! happen before the boundary; inside it only the commit runs.
//!
//! The install slot is borrowed for the call ([`SlotHeld`]): no other
//! install, update, settings change or Play of the launcher runs meanwhile.
//! The slot and the process probe live in the app; this crate only names
//! them as traits.

use std::fmt;
use std::io;
use std::marker::PhantomData;
use std::path::{Component, Path, PathBuf};

use super::links;
use super::owner::{self, NotOurs, Owned};
use super::record::BuildRecord;
use super::switch::game_dir;

/// Held by the caller for as long as it borrows it: the app's install slot,
/// which keeps every other install, update, settings change and Play of the
/// launcher out. Implemented by the app's slot (and by tests' stand-ins).
pub trait SlotHeld {}

/// Whether the launcher's copy of the game runs from an install root. The
/// app's process check implements it; so does any `Fn(&Path) -> bool`.
pub trait GameProbe {
    /// Whether the game runs from inside `root` now.
    fn running_in(&self, root: &Path) -> bool;
}

impl<F: Fn(&Path) -> bool> GameProbe for F {
    fn running_in(&self, root: &Path) -> bool {
        self(root)
    }
}

/// Which proof that the root is the launcher's an operation needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    /// A game the launcher built is in use ([`owner::installed`]): every
    /// change to a file of the game in use.
    Installed,
    /// The root is the launcher's in any state that has trees to move
    /// ([`owner::check`]: installed, a switch to finish, or prepared for a
    /// fresh install): moving whole trees. A root only prepared has never
    /// held a game of ours, so the game is not looked for there: a running
    /// copy whose program path can't be read counts as ours everywhere
    /// else, and would stop every first install.
    Root,
}

/// Why the boundary was not entered. Nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The launcher's copy of the game runs from the root.
    GameRunning,
    /// The root (or a tree in it) is not one the launcher can prove it made,
    /// or is a link or junction.
    NotOurs(NotOurs),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GameRunning => f.write_str("Unreal Tournament is running"),
            Self::NotOurs(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Refused {}

/// The way into the live game folder of one install root, with what proves
/// the right to enter it. Built where the slot is held and the root known;
/// [`Door::enter`] does the checks each time it is entered.
pub struct Door<'a> {
    /// Tests of this crate: a door whose checks always pass.
    #[cfg(test)]
    unchecked: bool,
    root: &'a Path,
    slot: &'a dyn SlotHeld,
    probe: &'a dyn GameProbe,
    ownership: Ownership,
}

impl<'a> Door<'a> {
    /// The door of `root`, with the install slot `slot` held and `probe`
    /// asked whether the game runs.
    #[must_use]
    pub fn new(
        root: &'a Path,
        slot: &'a dyn SlotHeld,
        probe: &'a dyn GameProbe,
        ownership: Ownership,
    ) -> Self {
        Self {
            #[cfg(test)]
            unchecked: false,
            root,
            slot,
            probe,
            ownership,
        }
    }

    /// The install root.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.root
    }

    /// [`with_closed_owned_game`] with this door's root, slot, probe and
    /// ownership.
    ///
    /// # Errors
    ///
    /// [`Refused`]: nothing ran and nothing was changed.
    pub fn enter<T>(&self, work: impl FnOnce(&Closed<'_>) -> T) -> Result<T, Refused> {
        let owned = self.check()?;
        let guard = Closed {
            door: self,
            owned,
            _local: PhantomData,
            _brand: PhantomData,
        };
        Ok(work(&guard))
    }

    /// Ownership first, then the game: the checks of [`Self::enter`].
    fn check(&self) -> Result<Owned, Refused> {
        let _held = self.slot;
        #[cfg(test)]
        if self.unchecked {
            return Ok(Owned::Prepared);
        }
        let owned = match self.ownership {
            Ownership::Installed => owner::installed(self.root).map(Owned::Installed),
            Ownership::Root => owner::check(self.root).and_then(|owned| match owned {
                Owned::Absent => Err(NotOurs {
                    path: self.root.to_path_buf(),
                    reason: "it isn't there".to_string(),
                }),
                other => Ok(other),
            }),
        }
        .map_err(Refused::NotOurs)?;
        if owned != Owned::Prepared && self.probe.running_in(self.root) {
            return Err(Refused::GameRunning);
        }
        Ok(owned)
    }
}

/// Run `work` inside the boundary of the install at `root`: right now the
/// root is the launcher's in the `ownership` flavour, no tree of it is a
/// link or junction, and `probe` says the game is not running from it. The
/// install slot `slot` is borrowed for the whole call.
///
/// `work` gets a [`Closed`] guard, which every function that changes the live
/// game folder takes. It can't leave `work`:
///
/// ```
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// struct Slot;
/// impl SlotHeld for Slot {}
/// let probe = |_: &Path| false;
/// let root = std::env::temp_dir().join("ncp-boundary-doc-absent");
/// let entered = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |guard| {
///     guard.root().to_path_buf()
/// });
/// assert!(entered.is_err()); // no game of the launcher's there
/// ```
///
/// Returned:
///
/// ```compile_fail
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// struct Slot;
/// impl SlotHeld for Slot {}
/// let probe = |_: &Path| false;
/// let _ = with_closed_owned_game(Path::new("/x"), &Slot, &probe, Ownership::Installed, |guard| guard);
/// ```
///
/// Stored outside:
///
/// ```compile_fail
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// struct Slot;
/// impl SlotHeld for Slot {}
/// let probe = |_: &Path| false;
/// let mut kept = None;
/// let _ = with_closed_owned_game(Path::new("/x"), &Slot, &probe, Ownership::Installed, |guard| {
///     kept = Some(guard);
/// });
/// ```
///
/// Sent to another thread:
///
/// ```compile_fail
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// struct Slot;
/// impl SlotHeld for Slot {}
/// let probe = |_: &Path| false;
/// let _ = with_closed_owned_game(Path::new("/x"), &Slot, &probe, Ownership::Installed, |guard| {
///     std::thread::scope(|s| {
///         s.spawn(|| guard.root().to_path_buf());
///     });
/// });
/// ```
///
/// Held across an `.await` (a future that borrows it can't leave either):
///
/// ```compile_fail
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// struct Slot;
/// impl SlotHeld for Slot {}
/// async fn later() {}
/// let probe = |_: &Path| false;
/// let _ = with_closed_owned_game(Path::new("/x"), &Slot, &probe, Ownership::Installed, |guard| async move {
///     later().await;
///     guard.root().to_path_buf()
/// });
/// ```
///
/// Made without the checks:
///
/// ```compile_fail
/// use ncp_host::ut99::boundary::Closed;
/// let _ = Closed { door: todo!(), owned: todo!(), _local: std::marker::PhantomData };
/// ```
///
/// This is not an operating-system lock: the player can start the game by
/// hand in the instant after the check, and nothing here can see that. The
/// checks are as late as the code can make them, right before the change,
/// with no download, unpacking or hashing after them.
///
/// # Errors
///
/// [`Refused`]: nothing ran and nothing was changed.
pub fn with_closed_owned_game<T>(
    root: &Path,
    slot: &dyn SlotHeld,
    probe: &dyn GameProbe,
    ownership: Ownership,
    work: impl FnOnce(&Closed<'_>) -> T,
) -> Result<T, Refused> {
    Door::new(root, slot, probe, ownership).enter(work)
}

/// Proof that the boundary was entered: the root was the launcher's, no tree
/// of it a link, and the game closed, when the closure that holds it began.
/// Only [`Door::enter`] makes one, and it never leaves that closure.
///
/// Its lifetime is invariant, so it also brands every [`Dest`] the guard
/// makes: inside the closure each entry's lifetime is its own, and a place
/// made by one guard can't be handed to a commit with another (for example
/// the guard of a second install entered inside the first):
///
/// ```compile_fail,E0521
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// use ncp_host::ut99::commit;
/// struct Slot;
/// impl SlotHeld for Slot {}
/// let probe = |_: &Path| false;
/// let tmp = tempfile::NamedTempFile::new().unwrap().into_temp_path();
/// let _ = with_closed_owned_game(Path::new("/a"), &Slot, &probe, Ownership::Installed, |a| {
///     let dest = a.file("System/User.ini").unwrap();
///     with_closed_owned_game(Path::new("/b"), &Slot, &probe, Ownership::Installed, |b| {
///         commit::replace_atomic(b, tmp, &dest)
///     })
/// });
/// ```
///
/// The same with the guard that made it compiles:
///
/// ```
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// use ncp_host::ut99::commit;
/// struct Slot;
/// impl SlotHeld for Slot {}
/// let probe = |_: &Path| false;
/// let tmp = tempfile::NamedTempFile::new().unwrap().into_temp_path();
/// let _ = with_closed_owned_game(Path::new("/a"), &Slot, &probe, Ownership::Installed, |a| {
///     let dest = a.file("System/User.ini").unwrap();
///     commit::replace_atomic(a, tmp, &dest)
/// });
/// ```
pub struct Closed<'a> {
    door: &'a Door<'a>,
    owned: Owned,
    /// Neither `Send` nor `Sync`: the guard stays on the thread that entered.
    _local: PhantomData<*const ()>,
    /// Invariant in `'a`: the brand of the [`Dest`]s this guard makes.
    _brand: PhantomData<fn(&'a ()) -> &'a ()>,
}

/// A place inside the install root of one guard, made only by that guard
/// ([`Closed::file`], [`Closed::folder`], [`Closed::in_root`]) from a
/// relative path checked by name and looked at on disk right then: every
/// folder on the way is a plain folder (no link or junction). It carries the
/// guard's brand, so it can't be used with another guard, and like the guard
/// it can't leave the boundary's closure. The commit primitives
/// ([`super::commit`]) take one instead of a path.
#[derive(Debug)]
pub struct Dest<'a> {
    path: PathBuf,
    /// The brand of the guard that made it.
    _brand: PhantomData<fn(&'a ()) -> &'a ()>,
    /// Not `Send` or `Sync`, like the guard.
    _local: PhantomData<*const ()>,
}

impl Dest<'_> {
    /// Where it is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where it is, for a commit primitive that hands it on.
    pub(crate) fn into_path(self) -> PathBuf {
        self.path
    }
}

/// Refuse `relative` unless it is a relative, `/`-separated path of plain
/// names, looked at by name only, before anything on disk: no empty name
/// (so no leading, doubled or trailing `/`), no `.` or `..`, no drive or
/// root, no character Windows does not allow in a name (`\` and `:`
/// included), no name ending in a dot or a space (Windows drops them, so the
/// name on disk would be another), no device name (`CON`, `NUL`, `COM1`, …).
/// Done before any folder is looked at: [`links::plain_below`] stops at the
/// first folder not there yet, so `missing/../outside` would otherwise never
/// have its `..` seen.
fn plain_relative(relative: &str) -> io::Result<()> {
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{relative:?} is not a place inside the install: {why}"),
        ))
    };
    if relative.is_empty() {
        return refuse("it is empty");
    }
    for name in relative.split('/') {
        if name.is_empty() {
            return refuse("a name is empty");
        }
        if name == "." || name == ".." {
            return refuse("it leads out of its folder");
        }
        if name
            .chars()
            .any(|c| c.is_control() || "<>:\"\\|?*".contains(c))
        {
            return refuse("a name has characters Windows does not allow");
        }
        if name.ends_with(['.', ' ']) {
            return refuse("a name ends with a dot or a space");
        }
        let stem = name.split('.').next().unwrap_or(name);
        if super::preset::is_device_name(stem.trim_end()) {
            return refuse("a name is reserved by Windows");
        }
    }
    Ok(())
}

impl<'a> Closed<'a> {
    /// The install root.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.door.root
    }

    /// The game in use, `<root>/game`.
    #[must_use]
    pub fn game(&self) -> PathBuf {
        game_dir(self.door.root)
    }

    /// The record of the game in use, when one was proved at the entry.
    #[must_use]
    pub fn record(&self) -> Option<&BuildRecord> {
        match &self.owned {
            Owned::Installed(record) => Some(record),
            Owned::Absent | Owned::Switching | Owned::Prepared => None,
        }
    }

    /// Ask the checks of the entry again, for a commit that follows a long
    /// step inside the boundary (a whole tree walked or deleted).
    ///
    /// # Errors
    ///
    /// [`Refused`] when one of them no longer holds.
    pub fn recheck(&self) -> Result<(), Refused> {
        self.door.check().map(drop)
    }

    /// The file `relative` (`/`-separated) of the game in use. Refused when
    /// the path is not plain names ([`plain_relative`], checked first), or
    /// when a folder on the way to it is a link or junction or a file,
    /// looked at now ([`links::plain_below`]). Neither it nor its folders
    /// need exist yet.
    ///
    /// # Errors
    ///
    /// A path that is not plain names, absolute or with `..` included; the
    /// first folder on the way that is a link or a file, or can't be looked
    /// at.
    pub fn file(&self, relative: &str) -> io::Result<Dest<'a>> {
        self.place(&self.game(), relative, false)
    }

    /// The folder `relative` (`/`-separated) of the game in use: as
    /// [`Self::file`], and the folder itself must not be a link or a file
    /// either.
    ///
    /// # Errors
    ///
    /// As [`Self::file`].
    pub fn folder(&self, relative: &str) -> io::Result<Dest<'a>> {
        self.place(&self.game(), relative, true)
    }

    /// The file `relative` (`/`-separated) of the install root itself, for
    /// the launcher's folders beside the game (the kept folder): as
    /// [`Self::file`], from the root.
    ///
    /// # Errors
    ///
    /// As [`Self::file`].
    pub fn in_root(&self, relative: &str) -> io::Result<Dest<'a>> {
        self.place(self.door.root, relative, false)
    }

    /// The file at `path`, which must be inside the game in use of this
    /// guard: [`Self::file`] with its path from there. For code that found
    /// the file by walking the game folder; a path anywhere else is refused.
    ///
    /// # Errors
    ///
    /// `path` not inside this guard's game; as [`Self::file`].
    pub(crate) fn file_at(&self, path: &Path) -> io::Result<Dest<'a>> {
        self.at(path, false)
    }

    /// The folder at `path`, which must be inside the game in use of this
    /// guard: [`Self::folder`] with its path from there.
    ///
    /// # Errors
    ///
    /// `path` not inside this guard's game; as [`Self::folder`].
    pub(crate) fn folder_at(&self, path: &Path) -> io::Result<Dest<'a>> {
        self.at(path, true)
    }

    /// [`Self::file_at`] or, when `folder`, [`Self::folder_at`].
    fn at(&self, path: &Path, folder: bool) -> io::Result<Dest<'a>> {
        let game = self.game();
        let relative = path.strip_prefix(&game).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not inside {}", path.display(), game.display()),
            )
        })?;
        let names = relative
            .components()
            .map(|c| match c {
                Component::Normal(name) => name.to_str().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{} is not a name the launcher writes", path.display()),
                    )
                }),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} leads out of {}", path.display(), game.display()),
                )),
            })
            .collect::<io::Result<Vec<&str>>>()?;
        self.place(&game, &names.join("/"), folder)
    }

    /// `relative` below `base` (the game or the root of this guard), checked
    /// by name first and then on disk: its folders, and itself when
    /// `folder`.
    fn place(&self, base: &Path, relative: &str, folder: bool) -> io::Result<Dest<'a>> {
        plain_relative(relative)?;
        let path = relative
            .split('/')
            .fold(base.to_path_buf(), |p, c| p.join(c));
        let last_folder = if folder {
            path.as_path()
        } else {
            path.parent().unwrap_or(base)
        };
        links::plain_below(base, last_folder)?;
        Ok(Dest {
            path,
            _brand: PhantomData,
            _local: PhantomData,
        })
    }
}

/// Tests of this crate get a guard for a folder without the checks.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// The slot of tests.
    pub(crate) struct Slot;
    impl SlotHeld for Slot {}

    /// A probe that never sees the game.
    pub(crate) fn closed(_: &Path) -> bool {
        false
    }

    /// The `System` folder of a game at `<temporary root>/game/System`, for
    /// tests of the writers that take the guard ([`guarded_system`]).
    pub(crate) struct System {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl System {
        /// A new, empty one.
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = game_dir(dir.path()).join("System");
            std::fs::create_dir_all(&path).unwrap();
            Self { _dir: dir, path }
        }

        /// The folder.
        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    /// [`guarded`] for the root of the game whose `System` folder is
    /// `system` (`<root>/game/System`).
    pub(crate) fn guarded_system<T>(system: &Path, work: impl FnOnce(&Closed<'_>) -> T) -> T {
        guarded(system.parent().and_then(Path::parent).unwrap(), work)
    }

    /// Run `work` with a guard for `root`, no check made.
    pub(crate) fn guarded<T>(root: &Path, work: impl FnOnce(&Closed<'_>) -> T) -> T {
        let door = Door {
            unchecked: true,
            ..Door::new(root, &Slot, &closed, Ownership::Installed)
        };
        let owned = owner::installed(root).map_or(Owned::Prepared, Owned::Installed);
        work(&Closed {
            door: &door,
            owned,
            _local: PhantomData,
            _brand: PhantomData,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::fs;

    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    use super::testing::Slot;
    use super::*;
    use crate::ut99::switch::staging_dir;

    fn record() -> BuildRecord {
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([3; 32]),
            files: BTreeSet::new(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
    }

    fn installed(dir: &tempfile::TempDir) -> PathBuf {
        let root = dir.path().join("UnrealTournament99");
        fs::create_dir_all(game_dir(&root).join("System")).unwrap();
        record().save(&game_dir(&root)).unwrap();
        root
    }

    #[test]
    fn an_installed_closed_game_is_entered_with_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let root = installed(&dir);
        let probe = |_: &Path| false;
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |g| {
            assert_eq!(g.game(), game_dir(&root));
            g.record().map(|r| r.tag.clone())
        });
        assert_eq!(got, Ok(Some("v469f-rc7".to_string())));
    }

    #[test]
    fn a_running_game_is_refused_and_nothing_runs() {
        let dir = tempfile::tempdir().unwrap();
        let root = installed(&dir);
        let asked = Cell::new(None);
        let probe = |r: &Path| {
            asked.set(Some(r.to_path_buf()));
            true
        };
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |_| {
            panic!("entered while the game runs")
        });
        assert_eq!(got.unwrap_err(), Refused::GameRunning);
        assert_eq!(asked.take(), Some(root));
    }

    #[test]
    fn a_root_not_ours_is_refused_before_the_game_is_looked_for() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("UnrealTournament99");
        fs::create_dir_all(game_dir(&root).join("System")).unwrap();
        let probe = |_: &Path| panic!("looked for the game");
        for ownership in [Ownership::Installed, Ownership::Root] {
            let got = with_closed_owned_game(&root, &Slot, &probe, ownership, |_| ());
            assert!(matches!(got, Err(Refused::NotOurs(_))), "{got:?}");
        }
        let got = with_closed_owned_game(
            &dir.path().join("absent"),
            &Slot,
            &probe,
            Ownership::Root,
            |_| (),
        );
        assert!(matches!(got, Err(Refused::NotOurs(_))), "{got:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_game_folder_that_is_a_link_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = installed(&dir);
        let root = dir.path().join("Linked");
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(game_dir(&elsewhere), game_dir(&root)).unwrap();
        let probe = |_: &Path| false;
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |_| ());
        assert!(matches!(got, Err(Refused::NotOurs(_))), "{got:?}");
    }

    #[test]
    fn a_prepared_root_is_entered_without_looking_for_the_game() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("UnrealTournament99");
        fs::create_dir_all(root.join(owner::DOWNLOADS)).unwrap();
        fs::write(owner::marker_path(&root), b"").unwrap();
        fs::create_dir_all(staging_dir(&root)).unwrap();
        let probe = |_: &Path| true;
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Root, |g| {
            g.record().is_none()
        });
        assert_eq!(got, Ok(true));
        // Not enough for a change to the game in use.
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |_| ());
        assert!(matches!(got, Err(Refused::NotOurs(_))), "{got:?}");
    }

    #[test]
    fn recheck_sees_a_game_started_after_the_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = installed(&dir);
        let running = Cell::new(false);
        let probe = |_: &Path| running.get();
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |g| {
            assert_eq!(g.recheck(), Ok(()));
            running.set(true);
            g.recheck()
        });
        assert_eq!(got, Ok(Err(Refused::GameRunning)));
    }

    #[test]
    fn the_test_guard_carries_the_record_when_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = installed(&dir);
        assert!(!testing::closed(&root));
        let tag = testing::guarded(&root, |g| g.record().map(|r| r.tag.clone()));
        assert_eq!(tag.as_deref(), Some("v469f-rc7"));
        assert!(testing::guarded(dir.path(), |g| g.record().is_none()));
    }

    #[test]
    fn the_door_checks_again_at_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = installed(&dir);
        let running = Cell::new(false);
        let probe = |_: &Path| running.get();
        let door = Door::new(&root, &Slot, &probe, Ownership::Installed);
        assert_eq!(door.enter(|_| 1), Ok(1));
        running.set(true);
        assert_eq!(door.enter(|_| 2), Err(Refused::GameRunning));
    }

    #[test]
    fn a_place_is_given_only_when_no_link_is_on_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let root = installed(&dir);
        let probe = |_: &Path| false;
        with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |g| {
            let game = game_dir(&root);
            assert_eq!(g.folder("System").unwrap().path(), game.join("System"));
            assert_eq!(g.folder("Demos").unwrap().path(), game.join("Demos"));
            assert_eq!(
                g.file("System/User.ini").unwrap().path(),
                game.join("System").join("User.ini")
            );
            assert_eq!(
                g.in_root("kept/v469f-1/Maps/CTF-Face.unr").unwrap().path(),
                root.join("kept/v469f-1/Maps/CTF-Face.unr")
            );
            assert_eq!(
                g.file_at(&game.join("Maps").join("CTF-Face.unr"))
                    .unwrap()
                    .path(),
                game.join("Maps").join("CTF-Face.unr")
            );
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(dir.path(), game.join("Maps")).unwrap();
                assert!(g.folder("Maps").is_err());
                assert!(g.folder("Maps/Sub").is_err());
                assert!(g.file("Maps/CTF-Face.unr").is_err());
                assert!(g.file_at(&game.join("Maps").join("CTF-Face.unr")).is_err());
                std::os::unix::fs::symlink(dir.path(), root.join("kept")).unwrap();
                assert!(g.in_root("kept/v469f-1/x.unr").is_err());
            }
        })
        .unwrap();
    }

    #[test]
    fn a_place_that_is_not_plain_names_is_refused_before_the_disk_is_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let root = installed(&dir);
        let probe = |_: &Path| false;
        with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |g| {
            let bad = [
                "",
                "/etc/passwd",
                "../outside",
                "System/../../outside",
                // `links::plain_below` stops at the first folder not there,
                // so these would never have their `..` looked at on disk.
                "missing/../outside",
                "missing/../../outside",
                "System/missing/../../outside",
                "System/./User.ini",
                "System//User.ini",
                "System/",
                "C:/Windows/win.ini",
                "System\\User.ini",
                "System/User.ini.",
                "System/User.ini ",
                "System/CON",
                "System/nul.ini",
                "System/a\u{1}b.ini",
            ];
            for relative in bad {
                assert!(g.file(relative).is_err(), "file {relative:?}");
                assert!(g.folder(relative).is_err(), "folder {relative:?}");
                assert!(g.in_root(relative).is_err(), "in_root {relative:?}");
            }
            // A path into another install is not this guard's.
            let other = dir.path().join("Other").join("game").join("System");
            assert!(g.file_at(&other.join("User.ini")).is_err());
            assert!(g.file_at(&root.join("kept").join("x.ini")).is_err());
        })
        .unwrap();
        // Nothing was made by the refusals.
        assert!(!game_dir(&root).join("missing").exists());
        assert!(!dir.path().join("outside").exists());
    }
}
