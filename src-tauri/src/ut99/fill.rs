//! PG's values for the settings new in a build that the player's settings
//! files were carried into, by an update to another tag or architecture or
//! by Restore previous build ([`ncp_host::ut99::backup::fill_new`]).
//!
//! The fill is owed durably: [`owe`] writes it into the UT99 state right
//! before the switch, with the setting names recorded for the build left
//! ([`state::recorded_keys`]) and the settings files carried, so a launcher
//! stopped between the switch and the fill adds them later, and no backup
//! is needed for it. The fill owed before stays in the record until the
//! switch is seen done: a switch that fails or is undone leaves it owed.
//! [`settle_held`] applies it once the build switched to is the one in use
//! and PG's list for that build is at hand, with the game closed; it runs
//! right after the switch and every time the required settings are kept
//! (the tab's status and settings checks). Only the files still owed it
//! are written: an exact Restore that replaced or removed a file takes that
//! file out ([`retire`]); a step that edits only some settings in a file
//! (an import, Use PG's value for all) leaves it owed. It is cleared once
//! applied, or when it can never apply: the install is on another build (a
//! switch rolled back), no file is still owed it (none was carried: a clean
//! tree's files stay its own), no setting names were recorded for the build
//! left, or PG publishes no list for the build in use. A fill that could not
//! be written stays owed.
//! The switch itself never waits for or depends on it.
//!
//! The tab is told once what was added, or why nothing was
//! ([`take_notice`]); the settings added by a fill that stopped part-way
//! are told with the ones a later try adds.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ncp_host::ut99::backup::{self, Build};
use ncp_host::ut99::boundary::{self, Ownership, Refused};
use ncp_host::ut99::check::Index;
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::state::{FillStep, OwedFill};
#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;

use super::install::{installed_root_with, CallerHolds, InstallSlot};
use super::state;

/// PG's settings list for a build, as far as this session knows.
pub(super) enum List {
    /// The verified list.
    Held(Arc<Index>),
    /// Not read yet this session: the fill waits.
    Unknown,
    /// The newest manifest names none for the build.
    Unpublished,
}

/// The list this session holds for the build `tag`, without the network.
pub(super) fn session_list(tag: &str) -> List {
    match super::check::session_index(tag) {
        Some((_, index)) => List::Held(index),
        None => List::Unknown,
    }
}

/// Why no setting got PG's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "snake_case")]
pub enum FillNotAdded {
    /// No setting names were recorded for the build left: they keep the
    /// game's own defaults.
    NoRecord,
    /// PG publishes no settings list for the build in use.
    Unpublished,
    /// The files could not be written now; the launcher tries again.
    NotWritten,
}

/// What the tab says once about the settings new in the build in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99Filled {
    /// The step that carried the settings files.
    pub step: FillStep,
    /// The keys that got PG's value, one per setting.
    pub added: Vec<String>,
    /// Why none did; `None` when they were added or none was missing.
    pub not_added: Option<FillNotAdded>,
}

/// What the tab has not shown yet, each with the install root it is about.
static NOTICE: Mutex<Vec<(PathBuf, Ut99Filled)>> = Mutex::new(Vec::new());

/// The notice the tab has not shown yet about the game in `game`, the one
/// installed now; it is then shown. One about another root stays.
pub(super) fn take_notice(game: Option<&Path>) -> Option<Ut99Filled> {
    let root = game.and_then(Path::parent)?;
    let mut notices = NOTICE.lock().unwrap_or_else(PoisonError::into_inner);
    let at = notices.iter().position(|(about, _)| about == root)?;
    Some(notices.remove(at).1)
}

/// Keep `filled` for the tab, in place of an earlier one about `root`.
fn notify(root: &Path, filled: Ut99Filled) {
    let mut notices = NOTICE.lock().unwrap_or_else(PoisonError::into_inner);
    notices.retain(|(about, _)| about != root);
    notices.push((root.to_path_buf(), filled));
}

/// Right before a switch of the install at `root` from `from` (the tree in
/// use; `None` when nothing is carried: a first install or a clean
/// reinstall) to `to` by `step`: owe the fill when the builds differ, and
/// leave an owed fill as it is for a rebuild of the same build. Going back
/// from a clean tree carries none of its settings files, so nothing is owed
/// to them. The fill owed for the tree in use stays in the record as its
/// prior until the switch is seen done. Never fails: what stops it is only
/// logged.
pub(super) fn owe(
    state_file: &Path,
    root: &Path,
    step: FillStep,
    from: Option<&BuildRecord>,
    to: Build,
) {
    if from.is_some_and(|from| Build::of(from) == to) {
        return;
    }
    let in_use = match from {
        Some(from) => Some(Build::of(from)),
        None => ncp_host::ut99::owner::installed(root)
            .ok()
            .map(|record| Build::of(&record)),
    };
    let carried = from.filter(|from| !(step == FillStep::RestorePrevious && from.clean_install));
    let from_keys = carried.and_then(|from| state::recorded_keys(state_file, &from.tag));
    let owed = OwedFill {
        root: root.to_path_buf(),
        step,
        from: in_use.clone().unwrap_or_else(|| to.clone()),
        to,
        from_keys,
        files: carried.is_none().then(BTreeSet::new),
        prior: None,
    };
    let noted = state::update(state_file, |s| {
        let prior = s
            .owed_fill
            .take()
            .and_then(|before| owed_for(*before, root, in_use.as_ref()));
        s.owed_fill = Some(Box::new(OwedFill {
            prior: prior.map(Box::new),
            ..owed
        }));
    });
    if let Err(e) = noted {
        tracing::warn!(error = %e, "the settings owed after the switch couldn't be noted");
    }
}

/// Of `owed` and its prior, the one owed to the build `in_use` at `root`,
/// without a prior of its own.
fn owed_for(owed: OwedFill, root: &Path, in_use: Option<&Build>) -> Option<OwedFill> {
    let applies = |o: &OwedFill| o.root == root && Some(&o.to) == in_use;
    if applies(&owed) {
        Some(OwedFill {
            prior: None,
            ..owed
        })
    } else {
        owed.prior
            .map(|prior| OwedFill {
                prior: None,
                ..*prior
            })
            .filter(applies)
    }
}

/// Every settings file, by name.
fn every_file() -> BTreeSet<String> {
    backup::ORDER.iter().map(|f| f.name().to_string()).collect()
}

/// An exact Restore at `root` replaced or removed the settings files named
/// `files` (`User.ini`, …): they hold what the backup held, so the fill
/// owed is no longer owed to them; to the other files it still is. Safe to
/// call again, and when nothing is owed. Never fails: what stops it is only
/// logged.
pub(super) fn retire(state_file: &Path, root: &Path, files: &[&str]) {
    let owed_here = |o: &OwedFill| o.root == root;
    let any = state::read(state_file)
        .ok()
        .and_then(|s| s.owed_fill)
        .is_some_and(|o| owed_here(&o) || o.prior.as_deref().is_some_and(owed_here));
    if !any || files.is_empty() {
        return;
    }
    let narrow = |o: &mut OwedFill| {
        if owed_here(o) {
            let mut left = o.files.take().unwrap_or_else(every_file);
            for file in files {
                left.remove(*file);
            }
            o.files = Some(left);
        }
    };
    let retired = state::update(state_file, |s| {
        if let Some(owed) = s.owed_fill.as_deref_mut() {
            narrow(owed);
            if let Some(prior) = owed.prior.as_deref_mut() {
                narrow(prior);
            }
        }
    });
    if let Err(e) = retired {
        tracing::warn!(error = %e, "the settings owed after the switch couldn't be updated after a restore");
    }
}

/// Settle the owed fill, if any, with the install slot held: `list_for`
/// gives PG's list for a build tag, `game_running` whether the game runs in
/// a root. See the module docs. Never fails: what stops it is only logged.
pub(super) fn settle_held(
    state_file: &Path,
    list_for: impl Fn(&str) -> List,
    game_running: impl Fn(&Path) -> bool,
) {
    if state::read(state_file)
        .ok()
        .and_then(|s| s.owed_fill)
        .is_none()
    {
        return;
    }
    // Put in order first: a switch stopped part-way is finished or undone,
    // and a settings step left under way is settled, which may retire what
    // is owed to the files it put back. What is owed is read after that.
    let (root, record) = match installed_root_with(state_file, &game_running) {
        Ok(found) => found,
        Err(e) => {
            tracing::info!(error = %e, "settings owed after the switch: not settled now");
            return;
        }
    };
    let Some(noted) = state::read(state_file).ok().and_then(|s| s.owed_fill) else {
        return;
    };
    // The switch done: its fill. Not done: the one owed before it.
    let Some(owed) = owed_for((*noted).clone(), &root, Some(&Build::of(&record))) else {
        tracing::info!(to = %noted.to.tag, "settings owed after the switch: another build is in use; none owed");
        return clear(state_file, &noted, None);
    };
    if owed != *noted {
        let adopted = state::update(state_file, |s| {
            if s.owed_fill.as_deref() == Some(&*noted) {
                s.owed_fill = Some(Box::new(owed.clone()));
            }
        });
        if let Err(e) = adopted {
            tracing::warn!(error = %e, "settings owed after the switch: not settled now");
            return;
        }
    }
    let only = owed.files.clone().unwrap_or_else(every_file);
    if only.is_empty() {
        tracing::info!(to = %owed.to.tag, "settings owed after the switch: no file carried is still owed them");
        return clear(state_file, &owed, None);
    }
    let Some(old) = &owed.from_keys else {
        return clear(
            state_file,
            &owed,
            Some(not_added(&owed, FillNotAdded::NoRecord)),
        );
    };
    let index = match list_for(&owed.to.tag) {
        List::Held(index) => index,
        List::Unknown => return,
        List::Unpublished => {
            return clear(
                state_file,
                &owed,
                Some(not_added(&owed, FillNotAdded::Unpublished)),
            )
        }
    };
    let probe = |_: &Path| game_running(&root);
    let filled = boundary::with_closed_owned_game(
        &root,
        &CallerHolds,
        &probe,
        Ownership::Installed,
        |inside| backup::fill_new(inside, &index, old, &only),
    );
    match filled {
        Ok(Ok(added)) => {
            let added = with_earlier(&root, owed.step, added);
            tracing::info!(to = %owed.to.tag, added = added.len(), "settings owed after the switch: added");
            let notice = (!added.is_empty()).then_some(Ut99Filled {
                step: owed.step,
                added,
                not_added: None,
            });
            clear(state_file, &owed, notice);
        }
        Ok(Err(stopped)) => {
            tracing::warn!(error = %stopped, "settings owed after the switch: not written; tried again later");
            notify(
                &root,
                Ut99Filled {
                    added: with_earlier(&root, owed.step, stopped.added),
                    ..not_added(&owed, FillNotAdded::NotWritten)
                },
            );
        }
        Err(Refused::GameRunning) => {
            tracing::info!(
                "settings owed after the switch: the game is running; tried again later"
            );
        }
        Err(e @ Refused::NotOurs(_)) => {
            tracing::warn!(error = %e, "settings owed after the switch: not settled");
        }
    }
}

/// `added` after the settings an earlier try of the fill by `step` at
/// `root` added before it stopped, while the tab has not shown them yet;
/// each once.
fn with_earlier(root: &Path, step: FillStep, added: Vec<String>) -> Vec<String> {
    let mut notices = NOTICE.lock().unwrap_or_else(PoisonError::into_inner);
    let earlier = notices
        .iter()
        .position(|(about, n)| {
            about == root && n.step == step && n.not_added == Some(FillNotAdded::NotWritten)
        })
        .map(|at| notices.remove(at).1.added)
        .unwrap_or_default();
    earlier
        .into_iter()
        .chain(added)
        .fold(Vec::new(), |mut all, key| {
            if !all.contains(&key) {
                all.push(key);
            }
            all
        })
}

/// [`settle_held`] when no install, update or Play holds the install slot.
pub(super) fn settle_now(state_file: &Path, list_for: impl Fn(&str) -> List) {
    if state::read(state_file)
        .ok()
        .and_then(|s| s.owed_fill)
        .is_none()
    {
        return;
    }
    match InstallSlot::claim() {
        Ok(_slot) => settle_held(state_file, list_for, super::process::game_running_in),
        Err(_) => {
            tracing::info!("settings owed after the switch: an install, update or Play is running")
        }
    }
}

fn not_added(owed: &OwedFill, why: FillNotAdded) -> Ut99Filled {
    Ut99Filled {
        step: owed.step,
        added: Vec::new(),
        not_added: Some(why),
    }
}

/// Clear `owed` (only while it is still the one owed) and tell the tab
/// `notice`.
fn clear(state_file: &Path, owed: &OwedFill, notice: Option<Ut99Filled>) {
    let cleared = state::update(state_file, |s| {
        if s.owed_fill.as_deref() == Some(owed) {
            s.owed_fill = None;
        }
    });
    if let Err(e) = cleared {
        tracing::warn!(error = %e, "settings owed after the switch couldn't be cleared");
    }
    if let Some(notice) = notice {
        notify(&owed.root, notice);
    }
}

#[cfg(test)]
mod tests;
