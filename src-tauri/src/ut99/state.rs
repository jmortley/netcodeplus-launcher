//! Where the UT99 tab keeps what it remembers ([`ncp_host::ut99::state`]),
//! and the one lock every UT99 read and write of it takes.
//!
//! The file is the tab's own, next to the launcher's `state.json`, which the
//! UT4 code owns: the UT4 code never reads or writes the tab's file, and the
//! tab never reads or writes `state.json`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ncp_host::ut99::backup::Keys;
use ncp_host::ut99::check::Index;
use ncp_host::ut99::state::STATE_FILE;
use ncp_host::Ut99State;
use tauri::AppHandle;

use crate::commands::state_path;

/// Serialises every UT99 read-modify-write of the tab's state file: take the
/// lock, read the file, change it, write it, with no await in between. The
/// lock guards no data, so a panic while it was held left nothing
/// half-updated; the file itself is replaced atomically.
static STATE_LOCK: Mutex<()> = Mutex::new(());

/// Path of the tab's state file, next to the launcher's.
pub(crate) fn path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(state_path(app)?.with_file_name(STATE_FILE))
}

/// Read the state from the tab's file at `path`; no file is a fresh state.
fn load(path: &Path) -> Result<Ut99State, String> {
    ncp_host::ut99::state::read(path).map_err(|e| e.to_string())
}

/// The tab's state, read from its file at `path` under [`STATE_LOCK`].
pub(crate) fn read(path: &Path) -> Result<Ut99State, String> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    load(path)
}

/// How many settings backups are kept, read from the tab's file at `path`
/// under [`STATE_LOCK`] right when a retention pass asks. A file that can't
/// be read deletes no backup.
pub(crate) fn backups_limit(path: &Path) -> usize {
    read(path).map_or_else(
        |e| {
            tracing::warn!(error = %e, "the number of backups to keep can't be read; none deleted");
            usize::MAX
        },
        |s| s.backups_limit(),
    )
}

/// Change the tab's state at `path`: lock, read, apply `change`, write, with
/// no await in between. Writes only when `change` succeeds and changed
/// something. Returns what `change` returned and the state after it.
pub(crate) fn try_update<T>(
    path: &Path,
    change: impl FnOnce(&mut Ut99State) -> Result<T, String>,
) -> Result<(T, Ut99State), String> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut state = load(path)?;
    let before = state.clone();
    let out = change(&mut state)?;
    if state != before {
        #[cfg(test)]
        refuse_in_test(path, &before, &state)?;
        ncp_host::ut99::state::write(path, &state).map_err(|e| e.to_string())?;
    }
    Ok((out, state))
}

/// Tests: a write of the state file at a path is refused while its rule
/// says so for the state before and after it.
#[cfg(test)]
type RefuseRule = fn(&Ut99State, &Ut99State) -> bool;

/// Tests: the rules of [`refuse_writes`], by state file.
#[cfg(test)]
static REFUSED: Mutex<Vec<(PathBuf, RefuseRule)>> = Mutex::new(Vec::new());

/// Tests: refuse every write of the state file `path` for which `rule`
/// holds, as a full disk would; `None` lifts it.
#[cfg(test)]
pub(crate) fn refuse_writes(path: &Path, rule: Option<RefuseRule>) {
    let mut refused = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    refused.retain(|(p, _)| p != path);
    if let Some(rule) = rule {
        refused.push((path.to_path_buf(), rule));
    }
}

#[cfg(test)]
fn refuse_in_test(path: &Path, before: &Ut99State, after: &Ut99State) -> Result<(), String> {
    let refused = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    if refused
        .iter()
        .any(|(p, rule)| p == path && rule(before, after))
    {
        return Err("the state file couldn't be written (test)".into());
    }
    Ok(())
}

/// [`try_update`] with a change that can't fail.
pub(crate) fn update(
    path: &Path,
    change: impl FnOnce(&mut Ut99State),
) -> Result<Ut99State, String> {
    try_update(path, |s| {
        change(s);
        Ok(())
    })
    .map(|((), state)| state)
}

/// The setting-names file beside the tab's state file at `path`.
fn key_sets_path(path: &Path) -> PathBuf {
    path.with_file_name(ncp_host::ut99::state::KEY_SETS_FILE)
}

/// The setting names of PG's list recorded for the build `tag`, beside the
/// state file at `path`, under [`STATE_LOCK`]; `None` when none is
/// recorded or the file can't be read.
pub(crate) fn recorded_keys(path: &Path, tag: &str) -> Option<Keys> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    match ncp_host::ut99::state::read_key_sets(&key_sets_path(path)) {
        Ok(sets) => sets.of(tag).cloned(),
        Err(e) => {
            tracing::warn!(error = %e, "the recorded setting names can't be read");
            None
        }
    }
}

/// Record the setting names of `index`, PG's list just verified for the
/// build `tag`, beside the state file at `path`, under [`STATE_LOCK`].
/// Never fails: what stops it is only logged.
pub(crate) fn remember_keys(path: &Path, tag: &str, index: &Index) {
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let file = key_sets_path(path);
    let written = ncp_host::ut99::state::read_key_sets(&file)
        .or_else(|e| {
            tracing::warn!(error = %e, "the recorded setting names can't be read; written anew");
            Ok::<_, ncp_host::StateError>(ncp_host::ut99::state::KeySets::default())
        })
        .and_then(|mut sets| {
            if sets.remember(tag, Keys::of(index)) {
                ncp_host::ut99::state::write_key_sets(&file, &sets)?;
            }
            Ok(())
        });
    if let Err(e) = written {
        tracing::warn!(error = %e, "the setting names of PG's list couldn't be recorded");
    }
}
