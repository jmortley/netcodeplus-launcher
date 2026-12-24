//! What the UT2004 tab remembers between runs, in a file of its own next to
//! the launcher's `state.json`.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::error::{Result, StateError};

/// Name of the state file.
pub const STATE_FILE: &str = "ut2004.json";

/// The tab's state. Which presets and patches are in place is read from the
/// install itself, never remembered here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ut2004State {
    /// The install folder in use.
    pub install_path: Option<String>,
    /// Offer the testing patch.
    pub testing_channel: bool,
    /// Start the game at high priority.
    pub high_priority: bool,
    /// The replay floor of the signed UT2004 manifest.
    pub highest_manifest_sequence: u64,
    /// The player's TAMPro launcher token. It can only queue its owner.
    pub tampro_token: Option<String>,
}

/// Read the state at `path`; no file is a fresh state.
///
/// # Errors
///
/// Any I/O error but a missing file, and a file that is not valid JSON.
pub fn read(path: &Path) -> Result<Ut2004State> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Ut2004State::default()),
        Err(e) => Err(StateError::Io(e)),
    }
}

/// Write `state` to `path` atomically.
///
/// # Errors
///
/// A path without a folder, or any I/O error.
pub fn write(path: &Path, state: &Ut2004State) -> Result<()> {
    write_json(path, &serde_json::to_vec_pretty(state)?)
}

/// Write `json` to `path` through a temporary file in the same folder.
pub(super) fn write_json(path: &Path, json: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| StateError::NoParentDir(path.to_path_buf()))?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(json)?;
    crate::ut99::commit::persist_over(crate::ut99::commit::finish(tmp)?, path)?;
    Ok(())
}
