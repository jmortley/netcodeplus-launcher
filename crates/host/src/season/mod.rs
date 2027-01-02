//! The private season's game on this PC: where it is put, how it gets out of
//! its package, whether it is still right, and how it is started.
//!
//! Apart from classic UT4 in every way: another folder, other settings, and
//! none of the launcher's plugin, pak or launch code.
//!
//! - [`platform`]: which of the two packages this PC can use, and the places
//!   the system gives a program.
//! - [`site`]: the folder the player chose and what the launcher makes in it.
//!   One installation is active; an update or a repair is put beside it and
//!   takes its place in one step.
//! - [`patch`]: the few small files a release may have besides its package, put
//!   into an installation that is there.
//! - [`unpack`]: from the package to files, and from files back to whether they
//!   are right. Nothing but the signed list decides what is written.
//! - [`play`]: the checks before a start, and the start.
//! - [`roster`]: the one change a patch may need in the player's settings.
//! - [`import`]: settings of UT4 4.15, when the player asks for them. `merge`
//!   decides which values go where, and `profile` knows the file they are in.
//!
//! What a package has to look like is in [`ncp_manifest::season::Target`]. No
//! error here names a path or quotes the system's own words.

pub mod import;
mod ini;
mod merge;
pub mod patch;
pub mod platform;
pub mod play;
mod profile;
pub mod roster;
pub mod site;
pub mod unpack;

#[cfg(test)]
mod import_tests;
#[cfg(test)]
mod tests;
