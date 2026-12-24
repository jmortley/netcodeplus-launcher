//! Unreal Tournament 2004 support for the UT2004 tab. Built only with the
//! `ut2004` feature.
//!
//! Unlike UT99, whose folder the launcher builds and owns, UT2004 is adopted
//! where the player already has it (Steam, GOG, a disc install). So every
//! change here is small and undoable: settings files are backed up before a
//! value is written, and a patch keeps each file it replaces.
//!
//! - [`detect`]: finding installs.
//! - [`state`]: what the tab remembers between runs.
//! - [`settings`]: comparing, applying and importing ini values.
//! - [`mouse`]: the mouse sensitivity, field of view and speeds.
//! - [`backup`]: copies of the two settings files, and putting one back.
//! - [`patch`]: laying a game patch over an install, and undoing it.
//! - [`content`]: maps and packages.
//! - [`query`]: asking a server who is on it.
//! - [`browser`]: reading the public server list.
//! - [`connect`]: the argument that joins a server.

pub mod backup;
pub mod browser;
pub mod connect;
pub mod content;
pub mod detect;
pub mod mouse;
pub mod patch;
pub mod query;
pub mod settings;
pub mod state;

/// The folder in the install where the launcher keeps the files it replaced.
pub const KEPT_FOLDER: &str = "LauncherBackup";
