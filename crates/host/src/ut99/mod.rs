//! Unreal Tournament (1999) support for the UT99 tab. Built only with the
//! `ut99` feature.
//!
//! Kept apart from the UT4 modules on purpose: the two games share nothing on
//! disk (install layout, config format, how a build is updated), and keeping
//! this side in its own tree means work on either game does not touch the
//! other's files.
//!
//! - [`state`]: what the tab remembers between runs, in a state file of its
//!   own next to the launcher's.
//! - [`ini`]: reading and editing the game's `.ini` files without disturbing
//!   anything the launcher does not manage.
//! - [`iso`]: reading the original GOTY CD image, which the install copies
//!   the game's data folders from.
//! - [`stage`]: building a complete game tree from the image and the patch.
//! - [`record`]: the record a built tree carries about itself.
//! - [`switch`]: moving a newly built tree into place, going back, and
//!   finishing a switch that was interrupted.
//! - [`owner`]: proving an install root is one the launcher made, before
//!   anything under it is used, recovered or written.
//! - [`boundary`]: the one way into the live game folder: every change to
//!   it runs inside [`boundary::with_closed_owned_game`], with the root
//!   proved the launcher's and the game closed right then.
//! - [`commit`]: putting staged and checked bytes in place inside the
//!   boundary, with a policy for what becomes of the file they replace.
//! - [`links`]: the folders inside the install the launcher writes into,
//!   refused when one is a link or junction.
//! - [`preset`]: writing PG's settings preset into the tree of a first
//!   install.
//! - [`vcruntime`]: whether the Visual C++ runtime the 64-bit build needs is
//!   usable (read from the files: Wine's stand-ins and old versions are not),
//!   what to do about it, putting Microsoft's files next to the game, and what
//!   its installer's exit code means.
//! - [`tune`]: the one writer for every value the launcher puts into an
//!   installed game's ini files (this PC's values after the preset lands, the
//!   renderer, the 3D headphone audio box), and reading them back.
//! - [`pc`]: what this PC's display and playback devices run at.
//! - [`help`]: checking the downloaded help for the tab against the signed
//!   manifest.
//! - [`content`]: PG's maps and server packages, named by the signed content
//!   index, downloaded into the launcher's cache and placed into the game's normal
//!   folders while it is closed.
//! - [`mouse`]: the mouse values of `User.ini` that decide how far the view
//!   turns, and the edit that sets the sensitivity.
//! - [`aimtrainer`]: whether RT's aim trainer is in the game with the bytes
//!   the content index names, and how it is started.
//! - [`check`]: which settings PG checks (mouse handling, vertical sync)
//!   differ in the player's own ini files from PG's preset, from the preset's
//!   signed settings index.
//! - [`force`]: the settings the launcher keeps at PG's value, built into
//!   the launcher and set by it with the game closed.
//! - [`practice`]: the game type the game's Practice Session window opens
//!   on, put back after the aim trainer.
//! - [`import`]: bringing a player's settings over from another UT99
//!   folder, which is only read.
//! - [`backup`]: the settings backups taken before the settings files are
//!   changed, and putting one back.
//! - [`verified`]: a downloaded file read through the handle its digest was
//!   checked on.
//! - [`tree`]: the sizes and digests of a built tree's own files, PG's
//!   published list of them, and the checks of a tree against both.

pub mod aimtrainer;
pub mod backup;
pub mod boundary;
pub mod check;
pub mod commit;
pub mod content;
pub mod force;
pub mod help;
pub mod import;
pub mod ini;
pub mod iso;
pub mod links;
pub mod mouse;
mod no_replace;
pub mod owner;
pub mod pc;
pub mod practice;
pub mod preset;
pub mod record;
pub mod stage;
pub mod state;
pub mod switch;
pub mod tree;
pub mod tune;
pub mod vcruntime;
pub mod verified;

pub use self::state::{BuildOptions, InstalledBuild, Ut99State};
