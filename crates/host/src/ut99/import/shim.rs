//! The import's entry points as the tests call them: the root and whether
//! the game is closed, turned into the boundary's door.

use std::path::Path;

use chrono::{DateTime, Utc};

use super::apply::{Applied, Request, Steps};
use super::plan::Context;
use super::ImportError;
use crate::ut99::boundary::testing::Slot;
use crate::ut99::boundary::{Door, Ownership};

/// `f` with the door of `root`, the game closed while `game_closed` says so.
fn with_door<T>(root: &Path, game_closed: &dyn Fn() -> bool, f: impl FnOnce(&Door<'_>) -> T) -> T {
    let probe = |_: &Path| !game_closed();
    f(&Door::new(root, &Slot, &probe, Ownership::Installed))
}

pub(crate) fn apply(
    root: &Path,
    request: Request<'_>,
    ctx: &Context<'_>,
    stamp: &str,
    now: DateTime<Utc>,
    game_closed: &dyn Fn() -> bool,
) -> Result<Applied, ImportError> {
    with_door(root, game_closed, |d| {
        let plan = plan(stamp, now);
        super::apply::apply(d, request, ctx, Some(&plan))
    })
}

pub(crate) fn apply_with(
    root: &Path,
    request: Request<'_>,
    ctx: &Context<'_>,
    (stamp, now): (&str, DateTime<Utc>),
    game_closed: &dyn Fn() -> bool,
    steps: &mut Steps<'_>,
) -> Result<Applied, ImportError> {
    with_door(root, game_closed, |d| {
        let plan = plan(stamp, now);
        super::apply::apply_with(d, request, ctx, Some(&plan), steps)
    })
}

/// A backup at `now` named `stamp`, the free space not looked at.
pub(crate) fn plan(stamp: &str, now: DateTime<Utc>) -> crate::ut99::backup::Plan<'_> {
    crate::ut99::backup::Plan {
        now,
        stamp,
        limit: &limit,
        free: &unknown,
        keys: None,
    }
}

fn unknown(_: &Path) -> Option<u64> {
    None
}

/// The default number of backups kept.
fn limit() -> usize {
    crate::ut99::state::DEFAULT_BACKUPS_KEPT as usize
}

/// Put the backup `id` of `root` back, after a new backup named `stamp`
/// when there is one, the game closed while `game_closed` says so.
pub(crate) fn restore(
    root: &Path,
    id: &str,
    stamp: Option<&str>,
    game_closed: &dyn Fn() -> bool,
) -> Result<crate::ut99::backup::Restored, crate::ut99::backup::BackupError> {
    with_door(root, game_closed, |d| {
        d.enter(|inside| {
            let plan = stamp.map(|s| plan(s, Utc::now()));
            crate::ut99::backup::restore(inside, id, Utc::now(), &limit, plan.as_ref())
        })
        .map_err(|e| crate::ut99::backup::BackupError::Io(format!("{e:?}")))?
    })
}

/// [`restore`] without a new backup, `step` asked right before each write.
pub(crate) fn restore_stepping(
    root: &Path,
    id: &str,
    step: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<crate::ut99::backup::Restored, crate::ut99::backup::BackupError> {
    with_door(root, &|| true, |d| {
        d.enter(|inside| {
            crate::ut99::backup::restore_with(inside, id, Utc::now(), &limit, None, step)
        })
        .map_err(|e| crate::ut99::backup::BackupError::Io(format!("{e:?}")))?
    })
}

/// [`apply`] with a backup asked for and too little free space for it.
pub(crate) fn apply_short_of_space(
    root: &Path,
    request: Request<'_>,
    ctx: &Context<'_>,
) -> Result<Applied, ImportError> {
    let tight = |_: &Path| Some(512 * 1024);
    let plan = crate::ut99::backup::Plan {
        now: Utc::now(),
        stamp: "20261218-150000",
        limit: &limit,
        free: &tight,
        keys: None,
    };
    with_door(root, &|| true, |d| {
        super::apply::apply(d, request, ctx, Some(&plan))
    })
}
