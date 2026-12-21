//! The UT99 tab's mouse row: how far the installed game turns per mouse
//! movement (cm/360 at the player's DPI), setting it from a typed cm/360,
//! from the player's UT4 sensitivity or from the game's own sensitivity
//! typed as it is, at the field of view and the two mouse speeds the file
//! holds or ones the player types.
//!
//! Everything the turn depends on (sensitivity, field of view, the `MouseX`
//! and `MouseY` speeds) is read from the installed `User.ini` on every call
//! ([`Ut99Mouse::load`]), never remembered: players change them in the game.
//! Only the DPI is remembered, as `mouse_dpi` of the UT99 state.
//!
//! A write changes the `MouseSensitivity` line, with a new field of view
//! the three field of view lines ([`fov_edits`]), and with a new mouse speed
//! the number of that speed's `Speed=` ([`speed_edit`]), all in the same
//! write, through [`tune::apply`], with the install slot held (no install,
//! update, reset or Play meanwhile) and only while the game is closed: it
//! saves its settings when it closes and would undo the change.
//!
//! The cm/360 and UT4 ways work the sensitivity out for the left and right
//! speed; up and down then turn as their own speed gives.
//!
//! The row's boxes the player has not typed in show what the file held when
//! it was read ([`Ut99MouseStatus::basis`]). A change built on them sends
//! that basis back, and is refused without a write when the file holds
//! something else now (changed in the game, by a settings import or by a
//! restore of PG's `User.ini` meanwhile): the row then reads the file again
//! instead of writing a value the player never chose. A field of view or a
//! mouse speed is sent only when the player typed one ([`Ut99MouseShared`]).
//!
//! When a setting the cm/360 formula does not model is on (mouse smoothing,
//! acceleration, the desktop's pointer: [`inexact`]), every cm/360 the row
//! gives is called approximate, with the reasons.
//!
//! UT4 keeps its sensitivity and field of view in a binary profile
//! (`user_profile_*.local`, synced with the player's account) that the
//! launcher does not read, so the player types both.

use std::ops::RangeInclusive;
use std::path::Path;

use ncp_host::sens;
use ncp_host::ut99::boundary::{self, Ownership};
use ncp_host::ut99::ini::IniDoc;
use ncp_host::ut99::mouse::{
    fov_edits, fov_text, inexact, sensitivity_edit, speed_edit, speed_text, turn_speed, Inexact,
    MouseAxis, Ut99Mouse,
};
use ncp_host::ut99::owner;
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::switch::game_dir;
use ncp_host::ut99::tune::{self, Edit};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use super::install::{
    installed_root, refused_text, tune_text, CallerHolds, InstallSlot, GAME_RUNNING_CHANGE,
    NOT_INSTALLED,
};
use super::process::game_running_in;
use super::state;

/// The DPI the row takes.
const DPI: RangeInclusive<u32> = 100..=64_000;

/// The cm/360 the row takes.
const CM360: RangeInclusive<f64> = 1.0..=300.0;

/// The UT4 sensitivity the row takes: what UT4's settings menu accepts
/// (0 to 10, and at least 0.05, its stored minimum of 0.0005 times 100).
const UT4_SENSITIVITY: RangeInclusive<f64> = 0.05..=10.0;

/// The UT4 field of view the row takes: UT4's own limits
/// (`FOV_CONFIG_MIN`, `FOV_CONFIG_MAX`).
const UT4_FOV: RangeInclusive<f64> = 80.0..=120.0;

/// The UT99 field of view the row takes: what the game's `fov` command
/// accepts on a server that sets no limits of its own
/// (`PlayerPawn.SetDesiredFOV` in patch 469f: under 80 only offline or with
/// the server's leave, and clamped to `MaxFOV`, which is at least 130).
const UT99_FOV: RangeInclusive<f64> = 80.0..=130.0;

/// Refuse a typed UT99 field of view the row does not take; `None` keeps the
/// file's.
fn check_fov(fov: Option<f64>) -> Result<(), String> {
    match fov {
        Some(f) if !UT99_FOV.contains(&f) => Err(format!(
            "Type your field of view, from {} to {}.",
            UT99_FOV.start(),
            UT99_FOV.end()
        )),
        _ => Ok(()),
    }
}

/// The game's own sensitivity the row takes: what the conversions take
/// ([`sens::Quantity::Ut99Sensitivity`]: the smallest value the game's six
/// decimals hold, up to 10000).
const UT99_SENSITIVITY: RangeInclusive<f64> = 0.000_001..=10_000.0;

/// The size of a mouse speed the row takes: what the conversions take
/// ([`sens::Quantity::AxisSpeed`]).
const SPEED: RangeInclusive<f64> = 0.001..=1000.0;

/// The row's boxes shared by all three ways, each as the player typed it;
/// `None` keeps what the file holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ut99MouseShared {
    /// The field of view.
    pub fov: Option<f64>,
    /// The left and right mouse speed (`MouseX`'s `Speed=`).
    pub turn_speed: Option<f64>,
    /// The up and down mouse speed (`MouseY`'s `Speed=`); a negative one
    /// inverts up and down.
    pub look_speed: Option<f64>,
}

impl Ut99MouseShared {
    /// Refuse what the row does not take: left and right only positive, up
    /// and down either way, never zero or not a number.
    fn check(self) -> Result<Self, String> {
        check_fov(self.fov)?;
        match (self.turn_speed, self.look_speed) {
            (Some(v), _) if !SPEED.contains(&v) => Err(format!(
                "Type your mouse speed left/right, from {} to {}.",
                SPEED.start(),
                SPEED.end()
            )),
            (_, Some(v)) if !SPEED.contains(&v.abs()) => Err(format!(
                "Type your mouse speed up/down, from {0} to {1}, or from -{0} to -{1} to invert up and down.",
                SPEED.start(),
                SPEED.end()
            )),
            _ => Ok(self),
        }
    }
}

/// The refusal when the file changed since the boxes the player did not
/// type in were filled from it. It names no cause: the game, an import and
/// a restore all change the file.
const CHANGED: &str =
    "Your mouse settings changed since they were shown. Check the values and click Apply sensitivity again.";

/// What the row's boxes the player did not type in were filled from: the
/// mouse values of `User.ini` as read then, and the DPI the turn shown was
/// worked out at. Opaque to the row; it sends it back with a change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ut99MouseBasis {
    /// The file's sensitivity, field of view and mouse speeds, as read.
    values: String,
    /// The DPI of the turn shown; `None` when the change does not rest on
    /// a shown turn.
    dpi: Option<u32>,
}

impl Ut99MouseBasis {
    /// The basis of the values `m` with the turn shown at `dpi`.
    fn of(m: &Ut99Mouse, dpi: Option<u32>) -> Self {
        Self {
            values: values_text(m),
            dpi,
        }
    }

    /// Whether the boxes shown from this basis no longer show what `now`
    /// gives for `target`: other values in the file, or a turn shown at
    /// another DPI than the one the change is for.
    fn is_stale(&self, now: &Ut99Mouse, target: Target) -> bool {
        self.values != values_text(now) || self.dpi.is_some_and(|d| target.dpi() != Some(d))
    }
}

/// The mouse values of `m` that the row's boxes are filled from, exactly:
/// the field of view to the six decimals the game keeps, the rest as read.
fn values_text(m: &Ut99Mouse) -> String {
    format!(
        "{:?}|{}|{:?}|{:?}",
        m.sensitivity,
        fov_text(m.fov),
        m.turn_speed,
        m.look_speed
    )
}

/// The mouse row's state.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseStatus {
    /// The DPI remembered from the last change.
    pub dpi: Option<u32>,
    /// What the installed `User.ini` holds; `None` with no build installed,
    /// or when the turn can't be worked out (`problem`).
    pub now: Option<Ut99MouseNow>,
    /// Why the turn can't be worked out, for the player.
    pub problem: Option<String>,
    /// The mouse speed (`MouseX`'s `Speed=`) when it can be read, also when
    /// something else stops the turn from being worked out.
    pub speed: Option<f64>,
    /// What `now` was read as, to send back with a change that rests on a
    /// box the player did not type in; `None` without `now`.
    pub basis: Option<Ut99MouseBasis>,
}

/// The installed game's turn, read from its `User.ini` just now.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseNow {
    /// `MouseSensitivity`; `None` when the file has none yet.
    pub sensitivity: Option<f64>,
    /// The field of view the mouse scaling uses.
    pub fov: f64,
    /// cm/360 at `dpi`; `None` without a DPI or a sensitivity.
    pub cm360: Option<f64>,
    /// The DPI `cm360` is for: the one asked about, else the remembered one.
    pub dpi: Option<u32>,
    /// The mouse speed left and right: `Speed=` of `MouseX`.
    pub speed: f64,
    /// The mouse speed up and down: `Speed=` of `MouseY` as written
    /// (negative when inverted); `None` when it has no readable one.
    pub look_speed: Option<f64>,
    /// Up and down, when they turn at another rate than left and right:
    /// `MouseY`'s speed and their cm/360 at `dpi` (`None` without a DPI or a
    /// sensitivity).
    pub look: Option<Ut99MouseLook>,
    /// Why `cm360` (and every cm/360 the row gives) is only approximate,
    /// one sentence each for the player; empty when it is exact.
    pub inexact: Vec<String>,
}

/// Up and down, when `MouseY`'s speed differs from `MouseX`'s.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseLook {
    /// `MouseY`'s speed (negative when inverted this way).
    pub speed: f64,
    /// cm/360 of up and down at the DPI of the line it belongs to, always
    /// positive.
    pub cm360: Option<f64>,
}

impl Ut99MouseLook {
    /// Up and down for `m` at `dpi`; `None` when they turn like left and
    /// right.
    fn of(m: &Ut99Mouse, dpi: Option<u32>) -> Option<Self> {
        let speed = m.look_speed.filter(|_| m.look_speed_differs())?;
        Some(Self {
            speed,
            cm360: dpi.and_then(|d| m.look_cm360(f64::from(d)).ok().flatten()),
        })
    }
}

/// What a change did.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseChange {
    /// The row's state after it.
    pub status: Ut99MouseStatus,
    /// One sentence for the player.
    pub message: String,
}

/// What to set the sensitivity from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    /// A cm/360 at a DPI; `None` keeps the turn `User.ini` gives when it is
    /// read (the distance box left as shown), which is not held to the
    /// limits of a typed distance. Keeping that turn needs no DPI (it
    /// cancels out); a typed distance does.
    Cm360 {
        dpi: Option<u32>,
        cm360: Option<f64>,
    },
    /// UT4's menu sensitivity at its field of view, with the DPI when the
    /// player typed one (only for the message: it cancels out).
    Ut4 {
        sensitivity: f64,
        fov: f64,
        dpi: Option<u32>,
    },
    /// The game's own `MouseSensitivity`, with the DPI when the player typed
    /// one (only for the turn shown).
    Game { sensitivity: f64, dpi: Option<u32> },
}

impl Target {
    fn dpi(self) -> Option<u32> {
        match self {
            Self::Cm360 { dpi, .. } | Self::Ut4 { dpi, .. } | Self::Game { dpi, .. } => dpi,
        }
    }

    /// The way's name in the log.
    fn way(self) -> &'static str {
        match self {
            Self::Cm360 { .. } => "distance",
            Self::Ut4 { .. } => "ut4",
            Self::Game { .. } => "game_sensitivity",
        }
    }

    /// What was sent, for the log: `dpi=1600 distance=44.38 fov=none
    /// speed_left_right=2 speed_up_down=none`, `none` for a box sent empty.
    fn typed(self, shared: Ut99MouseShared) -> String {
        let or_none = |v: Option<f64>| v.map_or_else(|| "none".to_string(), |v| v.to_string());
        let way = match self {
            Self::Cm360 { dpi, cm360 } => format!(
                "dpi={} distance={}",
                or_none(dpi.map(f64::from)),
                cm360.map_or_else(|| "as_shown".to_string(), |v| v.to_string())
            ),
            Self::Ut4 {
                sensitivity,
                fov,
                dpi,
            } => format!(
                "dpi={} ut4_sensitivity={sensitivity} ut4_fov={fov}",
                or_none(dpi.map(f64::from))
            ),
            Self::Game { sensitivity, dpi } => format!(
                "dpi={} sensitivity={sensitivity}",
                or_none(dpi.map(f64::from))
            ),
        };
        format!(
            "{way} fov={} speed_left_right={} speed_up_down={}",
            or_none(shared.fov),
            or_none(shared.turn_speed),
            or_none(shared.look_speed)
        )
    }

    /// Refuse what the row does not take. The game's own sensitivity and the
    /// UT4 way need no DPI: one the row does not take only means no turn is
    /// shown (and none is remembered). A typed distance needs a DPI; a
    /// distance kept from the file needs none and is not held to the typed
    /// limits.
    fn check(self) -> Result<Self, String> {
        let checked = match self {
            Self::Game { sensitivity, dpi } => Self::Game {
                sensitivity,
                dpi: dpi.filter(|d| DPI.contains(d)),
            },
            Self::Ut4 {
                sensitivity,
                fov,
                dpi,
            } => Self::Ut4 {
                sensitivity,
                fov,
                dpi: dpi.filter(|d| DPI.contains(d)),
            },
            other => other,
        };
        let typed_without_dpi = matches!(
            checked,
            Self::Cm360 {
                dpi: None,
                cm360: Some(_)
            }
        );
        if typed_without_dpi || checked.dpi().is_some_and(|d| !DPI.contains(&d)) {
            return Err(format!(
                "Type your mouse DPI, from {} to {}.",
                DPI.start(),
                DPI.end()
            ));
        }
        match checked {
            Self::Cm360 {
                cm360: Some(cm360), ..
            } if !CM360.contains(&cm360) => Err(format!(
                "Type the centimetres for a full turn, from {} to {}.",
                CM360.start(),
                CM360.end()
            )),
            Self::Ut4 { sensitivity, .. } if !UT4_SENSITIVITY.contains(&sensitivity) => {
                Err(format!(
                    "Type your UT4 sensitivity as UT4's settings show it, from {} to {}.",
                    UT4_SENSITIVITY.start(),
                    UT4_SENSITIVITY.end()
                ))
            }
            Self::Ut4 { fov, .. } if !UT4_FOV.contains(&fov) => Err(format!(
                "Type your UT4 field of view, from {} to {}.",
                UT4_FOV.start(),
                UT4_FOV.end()
            )),
            Self::Game { sensitivity, .. } if !UT99_SENSITIVITY.contains(&sensitivity) => {
                Err(format!(
                    "Type the game's sensitivity, from {} to {}.",
                    UT99_SENSITIVITY.start(),
                    UT99_SENSITIVITY.end()
                ))
            }
            _ => Ok(checked),
        }
    }
}

/// The `System` folder of the installed game, when one is installed in a
/// game the launcher built ([`owner::installed`]).
fn installed_system(state_file: &Path) -> Result<Option<std::path::PathBuf>, String> {
    let ut99 = state::read(state_file)?;
    Ok(ut99
        .install_path
        .filter(|root| ut99.installed_build.is_some() && owner::installed(root).is_ok())
        .map(|root| game_dir(&root).join("System")))
}

/// The row's state, `User.ini` read now; cm/360 at `dpi` when it is one the
/// row takes, else at the remembered DPI.
fn mouse_status(state_file: &Path, dpi: Option<u32>) -> Result<Ut99MouseStatus, String> {
    let remembered = state::read(state_file)?.mouse_dpi;
    let mut status = Ut99MouseStatus {
        dpi: remembered,
        now: None,
        problem: None,
        speed: None,
        basis: None,
    };
    let Some(system) = installed_system(state_file)? else {
        return Ok(status);
    };
    let doc = match IniDoc::load(&system.join(SettingsFile::User.name())) {
        Ok(doc) => doc,
        Err(e) => {
            status.problem = Some(format!("Couldn't read your User.ini ({e})."));
            return Ok(status);
        }
    };
    status.speed = turn_speed(&doc).ok();
    match Ut99Mouse::read(&doc) {
        Err(e) => status.problem = Some(e.to_string()),
        Ok(m) => {
            let dpi = dpi.filter(|d| DPI.contains(d)).or(remembered);
            status.now = Some(Ut99MouseNow {
                sensitivity: m.sensitivity,
                fov: m.fov,
                cm360: dpi.and_then(|d| m.cm360(f64::from(d)).ok().flatten()),
                dpi,
                speed: m.turn_speed,
                look_speed: m.look_speed,
                look: Ut99MouseLook::of(&m, dpi),
                inexact: inexact(&system, &doc)
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            });
            status.basis = Some(Ut99MouseBasis::of(&m, dpi));
        }
    }
    Ok(status)
}

/// A mouse speed `to` differs from `from` as the launcher writes speeds
/// ([`speed_text`]).
fn speed_changes(to: Option<f64>, from: Option<f64>) -> bool {
    to.map(speed_text) != from.map(speed_text)
}

/// A typed mouse speed as it reads back once written ([`speed_text`]), so
/// what is worked out with it is what the file then gives.
fn as_written(speed: f64) -> Result<f64, String> {
    speed_text(speed)
        .parse()
        .map_err(|e| format!("That mouse speed can't be written ({e})."))
}

/// What setting the sensitivity from a [`Target`] would do, worked out from
/// `User.ini` as it is now.
#[derive(Debug, Clone, PartialEq)]
struct Plan {
    /// The target it was worked out for.
    target: Target,
    /// The file's values now.
    now: Ut99Mouse,
    /// The file's values with the field of view and mouse speeds to write
    /// (the file's own where none was typed), speeds as they read back.
    at: Ut99Mouse,
    /// The sensitivity to write.
    new: f64,
    /// The edits of the mouse speeds that change.
    speed_edits: Vec<Edit<'static>>,
    /// What makes its turn only approximate.
    inexact: Vec<Inexact>,
}

impl Plan {
    /// Read `User.ini` (and, for [`inexact`], `UnrealTournament.ini`) in
    /// `system` and work out the sensitivity for `target` at the field of
    /// view and mouse speeds of `shared` (else the file's), both already
    /// checked. The sensitivity follows the left and right speed.
    fn make(system: &Path, target: Target, shared: Ut99MouseShared) -> Result<Self, String> {
        let doc = IniDoc::load(&system.join(SettingsFile::User.name()))
            .map_err(|e| format!("Couldn't read your User.ini ({e})."))?;
        let now = Ut99Mouse::read(&doc).map_err(|e| e.to_string())?;
        let at = Ut99Mouse {
            fov: shared.fov.unwrap_or(now.fov),
            turn_speed: match shared.turn_speed {
                Some(v) => as_written(v)?,
                None => now.turn_speed,
            },
            look_speed: match shared.look_speed {
                Some(v) => Some(as_written(v)?),
                None => now.look_speed,
            },
            ..now
        };
        let new = match target {
            // A typed distance has its DPI (checked before).
            Target::Cm360 {
                dpi,
                cm360: Some(typed),
            } => {
                let dpi = dpi.ok_or("Type your mouse DPI.")?;
                at.sensitivity_for(typed, f64::from(dpi))
            }
            // Keeping the file's turn is the same at any DPI: carried over
            // directly, so it is not held to a typed distance's limits.
            Target::Cm360 { cm360: None, .. } => {
                let s = now
                    .sensitivity
                    .ok_or("Type the centimetres for a full turn.")?;
                sens::ut99_same_turn(s, now.fov, now.turn_speed, at.fov, at.turn_speed)
            }
            Target::Ut4 {
                sensitivity, fov, ..
            } => at.sensitivity_from_ut4(sensitivity, fov),
            Target::Game { sensitivity, .. } => Ok(sensitivity),
        }
        .map_err(|e| format!("That gives no sensitivity the game can use ({e})."))?;
        let edit = |axis, speed| speed_edit(&doc, axis, speed).map_err(|e| e.to_string());
        let mut speed_edits = Vec::new();
        if speed_changes(Some(at.turn_speed), Some(now.turn_speed)) {
            speed_edits.push(edit(MouseAxis::LeftRight, at.turn_speed)?);
        }
        if let Some(look) = at
            .look_speed
            .filter(|_| speed_changes(at.look_speed, now.look_speed))
        {
            speed_edits.push(edit(MouseAxis::UpDown, look)?);
        }
        Ok(Self {
            target,
            now,
            at,
            new,
            speed_edits,
            inexact: inexact(system, &doc),
        })
    }

    /// The value as written, with the game's six decimals.
    fn text(&self) -> String {
        sens::ut99_sensitivity_text(self.new)
    }

    /// The field of view to write differs from the file's, to the six
    /// decimals the game keeps.
    fn fov_changes(&self) -> bool {
        fov_text(self.at.fov) != fov_text(self.now.fov)
    }

    /// The left and right speed to write differs from the file's.
    fn turn_changes(&self) -> bool {
        speed_changes(Some(self.at.turn_speed), Some(self.now.turn_speed))
    }

    /// The up and down speed to write differs from the file's.
    fn look_changes(&self) -> bool {
        speed_changes(self.at.look_speed, self.now.look_speed)
    }

    /// The file already holds it all: writing changes nothing.
    fn unchanged(&self) -> bool {
        !self.fov_changes() && self.speed_edits.is_empty() && self.now.holds(self.new)
    }

    /// The edits: the sensitivity, the field of view when it changes and
    /// each mouse speed that changes.
    fn edits(&self) -> Vec<Edit<'static>> {
        let mut edits = vec![sensitivity_edit(self.new)];
        if self.fov_changes() {
            edits.extend(fov_edits(self.at.fov));
        }
        edits.extend(self.speed_edits.iter().cloned());
        edits
    }

    /// The file's values with the written sensitivity, field of view and
    /// mouse speeds, the sensitivity rounded as the game keeps it.
    fn written(&self) -> Ut99Mouse {
        Ut99Mouse {
            sensitivity: self.text().parse().ok(),
            ..self.at
        }
    }

    /// cm/360 at the target's DPI of the written value; `None` without a
    /// DPI.
    fn cm360(&self) -> Option<f64> {
        self.written()
            .cm360(f64::from(self.target.dpi()?))
            .ok()
            .flatten()
    }

    /// "1.248845: 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view
    /// 110", with "the same turn as in UT4" for a UT4 target, "about"
    /// before an approximate turn, and up and down's distance and speed in
    /// brackets when they turn at another rate.
    fn summary(&self) -> String {
        let speed = self.at.turn_speed;
        let fov = self.at.fov;
        let about = if self.inexact.is_empty() {
            ""
        } else {
            "about "
        };
        let look = Ut99MouseLook::of(&self.written(), self.target.dpi());
        let turn = match (self.cm360(), self.target.dpi()) {
            (Some(cm), Some(dpi)) => {
                let up_down = match look.as_ref().and_then(|l| l.cm360) {
                    Some(up) => format!(" (up/down {up:.2})"),
                    None => String::new(),
                };
                format!("{about}{cm:.2} cm/360 at {dpi} DPI{up_down}, ")
            }
            _ => String::new(),
        };
        let speeds = match look {
            Some(l) if l.speed < 0.0 => {
                format!("mouse speed {speed} (up/down {}, inverted)", l.speed)
            }
            Some(l) => format!("mouse speed {speed} (up/down {})", l.speed),
            None => format!("mouse speed {speed}"),
        };
        let same_as_ut4 = match self.target {
            Target::Ut4 { .. } if self.inexact.is_empty() => " the same turn as in UT4,",
            Target::Ut4 { .. } => " about the same turn as in UT4,",
            Target::Cm360 { .. } | Target::Game { .. } => "",
        };
        format!(
            "{}:{same_as_ut4} {turn}{speeds}, field of view {fov}",
            self.text()
        )
    }

    /// The sentence for a write: "Field of view set to 100, mouse speed
    /// left/right to 2 and sensitivity to …", naming only what changes
    /// besides the sensitivity.
    fn done(&self) -> String {
        let mut set = Vec::new();
        if self.fov_changes() {
            set.push(("field of view", self.at.fov.to_string()));
        }
        if self.turn_changes() {
            set.push(("mouse speed left/right", speed_text(self.at.turn_speed)));
        }
        if let Some(look) = self.at.look_speed.filter(|_| self.look_changes()) {
            set.push(("mouse speed up/down", speed_text(look)));
        }
        set.push(("sensitivity", self.summary()));
        let parts: Vec<String> = set
            .iter()
            .enumerate()
            .map(|(i, (what, value))| match i {
                0 => {
                    let (first, rest) = what.split_at(1);
                    format!("{}{rest} set to {value}", first.to_ascii_uppercase())
                }
                _ => format!("{what} to {value}"),
            })
            .collect();
        match parts.split_last() {
            Some((last, [])) => format!("{last}."),
            Some((last, rest)) => format!("{} and {last}.", rest.join(", ")),
            None => String::new(),
        }
    }

    /// The log's line for this plan applied (or found already there): the
    /// way, what was sent, the values the file holds after it and what
    /// changed (`nothing` when nothing did).
    fn log_applied(&self, typed: &str) {
        let written = self.written();
        let changed: Vec<&str> = [
            (!self.now.holds(self.new), "sensitivity"),
            (self.fov_changes(), "fov"),
            (self.turn_changes(), "speed_left_right"),
            (self.look_changes(), "speed_up_down"),
        ]
        .into_iter()
        .filter_map(|(changes, name)| changes.then_some(name))
        .collect();
        let result = format!(
            "sensitivity={} fov={} speed_left_right={} speed_up_down={}",
            self.text(),
            written.fov,
            speed_text(written.turn_speed),
            written
                .look_speed
                .map_or_else(|| "none".to_string(), speed_text)
        );
        let changed = if changed.is_empty() {
            "nothing".to_string()
        } else {
            changed.join(" ")
        };
        tracing::info!(
            way = self.target.way(),
            typed = %typed,
            result = %result,
            changed = %changed,
            "mouse sensitivity applied"
        );
    }
}

/// Set the installed game's sensitivity from `target` at the field of view
/// and mouse speeds of `shared` (else the file's), reading `User.ini` right
/// before the write; a new field of view or mouse speed is written with it,
/// in one write. `shown` is what the boxes the change rests on and the
/// player did not type in were filled from: when the file no longer gives
/// it, nothing is written, not even the DPI ([`CHANGED`]). The caller holds
/// the install slot ([`CallerHolds`]). With nothing to write the answer
/// comes without looking for the game. Otherwise the file is read, planned
/// and written again inside one boundary entry (the root proved the
/// launcher's and the game closed at the entry, the game looked for again
/// right before the write): refused while the game runs. Remembers the
/// DPI. Returns the sentence for the player. Writes one line to the UT99
/// log: what was applied ([`Plan::log_applied`]), or the refusal.
fn set_mouse(
    state_file: &Path,
    target: Target,
    shared: Ut99MouseShared,
    shown: Option<&Ut99MouseBasis>,
    game_running: impl Fn(&Path) -> bool,
) -> Result<String, String> {
    let typed = target.typed(shared);
    write_mouse(state_file, target, shared, shown, game_running, &typed).inspect_err(|e| {
        tracing::warn!(
            way = target.way(),
            typed = %typed,
            error = %e,
            "mouse sensitivity not applied"
        );
    })
}

/// [`set_mouse`] without the refusal's log line; `typed` is what was sent,
/// as the log names it.
fn write_mouse(
    state_file: &Path,
    target: Target,
    shared: Ut99MouseShared,
    shown: Option<&Ut99MouseBasis>,
    game_running: impl Fn(&Path) -> bool,
    typed: &str,
) -> Result<String, String> {
    let target = target.check()?;
    let shared = shared.check()?;
    let (root, _) = installed_root(state_file)?;
    let system = game_dir(&root).join("System");
    let read = || -> Result<Plan, String> {
        let plan = Plan::make(&system, target, shared);
        if let (Ok(plan), Some(shown)) = (&plan, shown) {
            if shown.is_stale(&plan.now, target) {
                return Err(CHANGED.into());
            }
        }
        if let Some(dpi) = target.dpi() {
            state::update(state_file, |s| s.mouse_dpi = Some(dpi))?;
        }
        plan
    };
    // The file already holds it all: the answer, and its log line.
    let nothing = |plan: &Plan| {
        plan.log_applied(typed);
        format!(
            "Your sensitivity is already {}. Nothing changed.",
            plan.summary()
        )
    };
    let plan = read()?;
    if plan.unchanged() {
        return Ok(nothing(&plan));
    }
    boundary::with_closed_owned_game(
        &root,
        &CallerHolds,
        &game_running,
        Ownership::Installed,
        |inside| {
            // Read again inside the boundary: what is written is what was
            // just read.
            let plan = read()?;
            if plan.unchanged() {
                return Ok(nothing(&plan));
            }
            tune::apply(inside, &plan.edits()).map_err(|e| tune_text(&root, e))?;
            plan.log_applied(typed);
            Ok(plan.done())
        },
    )
    .map_err(|e| refused_text(&root, &e, GAME_RUNNING_CHANGE))?
}

/// What a change would write, for the row's "After" line.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MousePreview {
    /// What would be written; `None` when the change would be refused.
    pub after: Option<Ut99MouseAfter>,
    /// Why the change would be refused, in the words the button would use.
    pub refused: Option<String>,
}

/// The sensitivity a change would write and the turn it gives.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseAfter {
    /// The value as it would be written (six decimals).
    pub sensitivity: String,
    /// cm/360 at `dpi`; `None` without a DPI.
    pub cm360: Option<f64>,
    /// The DPI typed, if any.
    pub dpi: Option<u32>,
    /// The field of view it is worked out for: the one typed, else the one
    /// read from `User.ini` just now.
    pub fov: f64,
    /// The left and right mouse speed it is worked out for: the one typed,
    /// else the one read from `User.ini` just now.
    pub speed: f64,
    /// Up and down with the written values, when they turn at another rate
    /// than left and right.
    pub look: Option<Ut99MouseLook>,
    /// `User.ini` already holds all of it: the change would write nothing.
    pub unchanged: bool,
    /// The turn is only approximate (the reasons are the row's
    /// [`Ut99MouseNow::inexact`]).
    pub approximate: bool,
}

/// What [`set_mouse`] would write for `target` with `shared`, `User.ini`
/// read now. Writes nothing (no state, no ini), takes no slot and works
/// while the game runs. Refusals that need no file come first, in
/// [`set_mouse`]'s order and words.
fn preview(
    state_file: &Path,
    target: Target,
    shared: Ut99MouseShared,
) -> Result<Ut99MousePreview, String> {
    let refused = |why: String| {
        Ok(Ut99MousePreview {
            after: None,
            refused: Some(why),
        })
    };
    let checked = target.check().and_then(|t| shared.check().map(|s| (t, s)));
    let (target, shared) = match checked {
        Ok(both) => both,
        Err(why) => return refused(why),
    };
    let Some(system) = installed_system(state_file)? else {
        return refused(NOT_INSTALLED.into());
    };
    match Plan::make(&system, target, shared) {
        Err(why) => refused(why),
        Ok(plan) => Ok(Ut99MousePreview {
            after: Some(Ut99MouseAfter {
                sensitivity: plan.text(),
                cm360: plan.cm360(),
                dpi: target.dpi(),
                fov: plan.at.fov,
                speed: plan.at.turn_speed,
                look: Ut99MouseLook::of(&plan.written(), target.dpi()),
                unchanged: plan.unchanged(),
                approximate: !plan.inexact.is_empty(),
            }),
            refused: None,
        }),
    }
}

/// [`set_mouse`] with the install slot held, then the row's state.
fn change(
    app: &AppHandle,
    target: Target,
    shared: Ut99MouseShared,
    shown: Option<&Ut99MouseBasis>,
) -> Result<Ut99MouseChange, String> {
    let slot = InstallSlot::claim()?;
    let path = state::path(app)?;
    let message = set_mouse(&path, target, shared, shown, game_running_in);
    drop(slot);
    Ok(Ut99MouseChange {
        status: mouse_status(&path, target.dpi())?,
        message: message?,
    })
}

/// The mouse row's state, with the cm/360 at `dpi` (else at the remembered
/// DPI), read from the installed `User.ini` now.
#[tauri::command]
pub fn ut99_mouse(app: AppHandle, dpi: Option<u32>) -> Result<Ut99MouseStatus, String> {
    mouse_status(&state::path(&app)?, dpi)
}

/// Set the installed game's `MouseSensitivity` so a full left and right
/// turn takes `cm360` centimetres at `dpi`, with the field of view and
/// mouse speeds of `shared` (written with it) or, where it has none, the
/// ones its `User.ini` holds now. Without `cm360` the turn the file gives
/// is kept, which needs no `dpi`. Remembers `dpi` when given. `shown` is
/// the row's basis when a box the change rests on was not typed by the
/// player; refused without a write when the file no longer gives it.
#[tauri::command]
pub fn ut99_set_mouse(
    app: AppHandle,
    dpi: Option<u32>,
    cm360: Option<f64>,
    shared: Ut99MouseShared,
    shown: Option<Ut99MouseBasis>,
) -> Result<Ut99MouseChange, String> {
    change(&app, Target::Cm360 { dpi, cm360 }, shared, shown.as_ref())
}

/// Set the installed game's `MouseSensitivity` to turn left and right as
/// far per mouse movement as UT4 menu sensitivity `sensitivity` at UT4
/// field of view `fov`, with `shared` as for [`ut99_set_mouse`]. Needs no
/// DPI; `dpi`, when given, is remembered and named in the message. `shown`
/// as for [`ut99_set_mouse`].
#[tauri::command]
pub fn ut99_mouse_from_ut4(
    app: AppHandle,
    sensitivity: f64,
    fov: f64,
    dpi: Option<u32>,
    shared: Ut99MouseShared,
    shown: Option<Ut99MouseBasis>,
) -> Result<Ut99MouseChange, String> {
    change(
        &app,
        Target::Ut4 {
            sensitivity,
            fov,
            dpi,
        },
        shared,
        shown.as_ref(),
    )
}

/// Set the installed game's `MouseSensitivity` to `sensitivity` as typed,
/// with `shared` as for [`ut99_set_mouse`]. `dpi`, when it is one the row
/// takes, is remembered and gives the turn in the message; another one is
/// left out. `shown` as for [`ut99_set_mouse`].
#[tauri::command]
pub fn ut99_set_game_sensitivity(
    app: AppHandle,
    sensitivity: f64,
    dpi: Option<u32>,
    shared: Ut99MouseShared,
    shown: Option<Ut99MouseBasis>,
) -> Result<Ut99MouseChange, String> {
    change(
        &app,
        Target::Game { sensitivity, dpi },
        shared,
        shown.as_ref(),
    )
}

/// What [`ut99_set_mouse`] would write now, without writing anything.
#[tauri::command]
pub fn ut99_preview_mouse(
    app: AppHandle,
    dpi: Option<u32>,
    cm360: Option<f64>,
    shared: Ut99MouseShared,
) -> Result<Ut99MousePreview, String> {
    preview(&state::path(&app)?, Target::Cm360 { dpi, cm360 }, shared)
}

/// What [`ut99_mouse_from_ut4`] would write now, without writing anything.
#[tauri::command]
pub fn ut99_preview_mouse_from_ut4(
    app: AppHandle,
    sensitivity: f64,
    fov: f64,
    dpi: Option<u32>,
    shared: Ut99MouseShared,
) -> Result<Ut99MousePreview, String> {
    preview(
        &state::path(&app)?,
        Target::Ut4 {
            sensitivity,
            fov,
            dpi,
        },
        shared,
    )
}

/// What [`ut99_set_game_sensitivity`] would write now, without writing
/// anything.
#[tauri::command]
pub fn ut99_preview_game_sensitivity(
    app: AppHandle,
    sensitivity: f64,
    dpi: Option<u32>,
    shared: Ut99MouseShared,
) -> Result<Ut99MousePreview, String> {
    preview(
        &state::path(&app)?,
        Target::Game { sensitivity, dpi },
        shared,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    use ncp_host::ut99::record::BuildRecord;
    use ncp_host::ut99::state::STATE_FILE;
    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    use super::*;
    use crate::ut99::install::recover_and_sync;

    /// The mouse lines of a launcher-made `User.ini` at FOV 110, speed 1.
    const USER_INI: &str = "[Engine.Input]\r\nMouseX=Axis aMouseX Speed=1.0\r\nMouseY=Axis aMouseY Speed=1.0\r\n\r\n[Engine.PlayerPawn]\r\nDesiredFOV=110.000000\r\nDefaultFOV=110.000000\r\nMouseSensitivity=6.000000\r\nFOVFix=0\r\nDesiredNarrowFOV=110.000000\r\n";

    /// The input lines of a launcher-made `UnrealTournament.ini`: raw input
    /// without acceleration, so the turn is exact.
    const GAME_INI: &str = "[Engine.Engine]\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n[WinDrv.WindowsClient]\r\nUseRawHIDInput=True\r\nUseDirectInput=False\r\nRawEnhancedPointerPrecision=False\r\nDirectEnhancedPointerPrecision=False\r\n";

    /// An installed game with `user_ini` as its `User.ini`. Returns (dir,
    /// state file, the ini's path).
    fn installed_with(user_ini: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("UnrealTournament99");
        let system = game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1u8; 32]),
            files: ["System/UnrealTournament.exe".to_string()]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&game_dir(&root))
        .unwrap();
        let ini = system.join("User.ini");
        fs::write(&ini, user_ini).unwrap();
        fs::write(system.join("UnrealTournament.ini"), GAME_INI).unwrap();
        let state_file = dir.path().join(STATE_FILE);
        state::update(&state_file, |s| s.install_path = Some(root.clone())).unwrap();
        recover_and_sync(&state_file, &root).unwrap();
        (dir, state_file, ini)
    }

    fn cm(dpi: u32, cm360: f64) -> Target {
        Target::Cm360 {
            dpi: Some(dpi),
            cm360: Some(cm360),
        }
    }

    /// The distance box left as shown: the turn the file gives at `dpi`.
    fn shown_turn(dpi: u32) -> Target {
        Target::Cm360 {
            dpi: Some(dpi),
            cm360: None,
        }
    }

    /// The distance box left as shown with no DPI: the turn the file gives.
    const KEPT_TURN: Target = Target::Cm360 {
        dpi: None,
        cm360: None,
    };

    /// With no DPI anywhere: the game's sensitivity 3 applied, then only up
    /// and down typed (-1) with the distance left as shown. The second
    /// Apply needs no DPI and keeps the sensitivity; nothing remembers one.
    #[test]
    fn with_no_dpi_only_up_down_typed_keeps_the_sensitivity() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let shown = mouse_status(&state_file, None).unwrap();
        set_mouse(
            &state_file,
            game(3.0, None),
            KEEP,
            shown.basis.as_ref(),
            |_| false,
        )
        .unwrap();
        let shown = mouse_status(&state_file, None).unwrap();
        assert_eq!(shown.basis.as_ref().unwrap().dpi, None);
        set_mouse(
            &state_file,
            KEPT_TURN,
            speeds(None, Some(-1.0)),
            shown.basis.as_ref(),
            |_| false,
        )
        .unwrap();
        let s = mouse_status(&state_file, None).unwrap();
        let now = s.now.unwrap();
        assert_eq!((now.sensitivity, now.look_speed), (Some(3.0), Some(-1.0)));
        assert_eq!(s.dpi, None);
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI
                .replace("MouseSensitivity=6.000000", "MouseSensitivity=3.000000")
                .replace("aMouseY Speed=1.0", "aMouseY Speed=-1")
        );
    }

    /// A tiny sensitivity, with no DPI, only up and down typed (-1): its turn
    /// is longer than a typed distance may be at the lowest DPI, and is kept
    /// anyway; a typed distance that long is still refused.
    #[test]
    fn with_no_dpi_a_turn_beyond_the_typed_limits_is_kept() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let user_ini = USER_INI
            .replace("110.000000", "106.000000")
            .replace("MouseSensitivity=6.000000", "MouseSensitivity=0.050000");
        let (_dir, state_file, ini) = installed_with(&user_ini);
        let shown = mouse_status(&state_file, None).unwrap();
        let p = preview(&state_file, KEPT_TURN, speeds(None, Some(-1.0))).unwrap();
        assert_eq!(p.refused, None);
        set_mouse(
            &state_file,
            KEPT_TURN,
            speeds(None, Some(-1.0)),
            shown.basis.as_ref(),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            user_ini.replace("aMouseY Speed=1.0", "aMouseY Speed=-1")
        );
        assert!(set_mouse(&state_file, cm(100, 18_000.0), KEEP, None, |_| false).is_err());
    }

    /// With no DPI, a left/right speed of 2 halves 6 to 3.
    #[test]
    fn with_no_dpi_doubling_the_speed_halves_the_sensitivity() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, _ini) =
            installed_with(&USER_INI.replace("110.000000", "106.000000"));
        let p = preview(&state_file, KEPT_TURN, speeds(Some(2.0), None)).unwrap();
        assert_eq!(p.refused, None);
        assert_eq!(p.after.unwrap().sensitivity, "3.000000");
    }

    /// With no DPI, a typed field of view or left/right speed keeps the
    /// turn the file gave, at every DPI.
    #[test]
    fn with_no_dpi_a_field_of_view_or_speed_keeps_the_turn() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for shared in [at_fov(100.0), speeds(Some(2.0), None)] {
            let (_dir, state_file, _ini) = installed_with(USER_INI);
            let shown = mouse_status(&state_file, None).unwrap();
            let before = mouse_status(&state_file, Some(800)).unwrap().now.unwrap();
            let p = preview(&state_file, KEPT_TURN, shared).unwrap();
            assert_eq!(p.refused, None, "{shared:?}");
            set_mouse(&state_file, KEPT_TURN, shared, shown.basis.as_ref(), |_| {
                false
            })
            .unwrap();
            let now = mouse_status(&state_file, Some(800)).unwrap().now.unwrap();
            assert!((now.sensitivity.unwrap() - 6.0).abs() > 0.01, "{shared:?}");
            assert!(
                (now.cm360.unwrap() - before.cm360.unwrap()).abs() < 0.001,
                "{shared:?}"
            );
        }
    }

    /// A typed distance without a DPI is refused before anything is read;
    /// so is a kept turn with a DPI the row does not take.
    #[test]
    fn a_typed_distance_needs_a_dpi_the_row_takes() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let refused = "Type your mouse DPI, from 100 to 64000.";
        for target in [
            Target::Cm360 {
                dpi: None,
                cm360: Some(30.0),
            },
            shown_turn(64_001),
        ] {
            assert_eq!(
                set_mouse(&state_file, target, at_fov(100.0), None, |_| false),
                Err(refused.to_string())
            );
        }
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
    }

    /// No shared box typed: the file's field of view and mouse speeds.
    const KEEP: Ut99MouseShared = Ut99MouseShared {
        fov: None,
        turn_speed: None,
        look_speed: None,
    };

    /// Only the field of view typed.
    fn at_fov(fov: f64) -> Ut99MouseShared {
        Ut99MouseShared {
            fov: Some(fov),
            ..KEEP
        }
    }

    /// Only the mouse speeds typed (`None`: that box left as shown).
    fn speeds(turn: Option<f64>, look: Option<f64>) -> Ut99MouseShared {
        Ut99MouseShared {
            turn_speed: turn,
            look_speed: look,
            ..KEEP
        }
    }

    fn game(sensitivity: f64, dpi: Option<u32>) -> Target {
        Target::Game { sensitivity, dpi }
    }

    #[test]
    fn sets_the_sensitivity_for_the_file_s_field_of_view() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let msg = set_mouse(&state_file, cm(1600, 44.38), KEEP, None, |_| false).unwrap();
        // 44.38 cm/360 at 1600 DPI is 1.360128 at FOV 101; at 110 it is
        // smaller by 101 / 110.
        assert_eq!(
            msg,
            "Sensitivity set to 1.248845: 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view 110."
        );
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI.replace("MouseSensitivity=6.000000", "MouseSensitivity=1.248845")
        );
        let s = mouse_status(&state_file, None).unwrap();
        assert_eq!(s.dpi, Some(1600));
        let now = s.now.unwrap();
        assert_eq!((now.fov, now.dpi), (110.0, Some(1600)));
        assert!((now.cm360.unwrap() - 44.38).abs() < 0.001);

        // The field of view changed in the game: the row shows the new
        // turn, and setting it again follows the new field of view.
        fs::write(
            &ini,
            fs::read_to_string(&ini)
                .unwrap()
                .replace("FOV=110", "FOV=90"),
        )
        .unwrap();
        let now = mouse_status(&state_file, None).unwrap().now.unwrap();
        assert_eq!(now.fov, 90.0);
        assert!((now.cm360.unwrap() - 44.38 * 110.0 / 90.0).abs() < 0.01);
        set_mouse(&state_file, cm(1600, 44.38), KEEP, None, |_| false).unwrap();
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("MouseSensitivity=1.526366\r\n"));
    }

    #[test]
    fn nothing_to_do_writes_nothing_and_does_not_look_for_the_game() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        set_mouse(&state_file, cm(800, 30.0), KEEP, None, |_| false).unwrap();
        let before = fs::read_to_string(&ini).unwrap();
        let msg = set_mouse(&state_file, cm(800, 30.0), KEEP, None, |_| {
            panic!("looked for the game")
        })
        .unwrap();
        assert!(msg.ends_with("Nothing changed."), "{msg}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), before);
    }

    #[test]
    fn a_game_the_launcher_did_not_build_is_neither_read_nor_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let game = ini.parent().unwrap().parent().unwrap().to_path_buf();
        fs::remove_file(game.join(ncp_host::ut99::record::RECORD_FILE)).unwrap();
        let err = set_mouse(&state_file, cm(1600, 44.38), KEEP, None, |_| false).unwrap_err();
        assert!(err.contains("wasn't made by this launcher"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
        assert!(mouse_status(&state_file, None).unwrap().now.is_none());
    }

    #[test]
    fn a_change_is_refused_while_the_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let err = set_mouse(&state_file, cm(800, 30.0), KEEP, None, |_| true).unwrap_err();
        assert!(err.contains("Close Unreal Tournament"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
    }

    #[test]
    fn ut4_sensitivity_needs_no_dpi() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        // UT4 0.5572519 at FOV 104 is 44.38 cm/360 at 1600 DPI (sens.alde.dev).
        let ut4 = |dpi| Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi,
        };
        let msg = set_mouse(&state_file, ut4(None), KEEP, None, |_| false).unwrap();
        assert_eq!(
            msg,
            "Sensitivity set to 1.248845: the same turn as in UT4, mouse speed 1, field of view 110."
        );
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("MouseSensitivity=1.248845\r\n"));
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, None);
        let msg = set_mouse(&state_file, ut4(Some(1600)), KEEP, None, |_| false).unwrap();
        assert_eq!(
            msg,
            "Your sensitivity is already 1.248845: the same turn as in UT4, 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view 110. Nothing changed."
        );
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, Some(1600));
    }

    #[test]
    fn out_of_range_input_is_refused_before_anything_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        for target in [
            cm(99, 30.0),
            cm(64_001, 30.0),
            cm(800, 0.5),
            cm(800, f64::NAN),
            Target::Ut4 {
                sensitivity: 11.0,
                fov: 100.0,
                dpi: None,
            },
            Target::Ut4 {
                sensitivity: 1.0,
                fov: 130.0,
                dpi: None,
            },
        ] {
            let err = set_mouse(&state_file, target, KEEP, None, |_| {
                panic!("looked for the game")
            })
            .unwrap_err();
            assert!(err.starts_with("Type "), "{err}");
        }
        assert!(!state_file.exists());
    }

    #[test]
    fn a_hor_plus_file_shows_why_and_is_not_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let hor = USER_INI.replace("FOVFix=0", "FOVFix=2");
        let (_dir, state_file, ini) = installed_with(&hor);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!(s.now, None);
        assert!(s.problem.unwrap().contains("Hor+"));
        // The mouse speed is still shown.
        assert_eq!(s.speed, Some(1.0));
        let err = set_mouse(&state_file, cm(800, 30.0), KEEP, None, |_| false).unwrap_err();
        assert!(err.contains("Hor+"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), hor);
    }

    #[test]
    fn without_an_install_there_is_nothing_to_show() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!((s.dpi, s.now, s.problem), (None, None, None));
        let err = set_mouse(&state_file, cm(800, 30.0), KEEP, None, |_| false).unwrap_err();
        assert!(err.contains("isn't installed"), "{err}");
    }

    #[test]
    fn the_preview_is_what_the_next_set_writes_and_writes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let state_before = fs::read(&state_file).unwrap();
        let p = preview(&state_file, cm(1600, 44.38), KEEP).unwrap();
        assert_eq!(p.refused, None);
        let after = p.after.unwrap();
        assert_eq!(
            (
                after.sensitivity.as_str(),
                after.dpi,
                after.fov,
                after.unchanged
            ),
            ("1.248845", Some(1600), 110.0, false)
        );
        assert!((after.cm360.unwrap() - 44.38).abs() < 0.001);
        // Neither the ini nor the state (the DPI) changed.
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
        assert_eq!(fs::read(&state_file).unwrap(), state_before);

        set_mouse(&state_file, cm(1600, 44.38), KEEP, None, |_| false).unwrap();
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains(&format!("MouseSensitivity={}\r\n", after.sensitivity)));
        let again = preview(&state_file, cm(1600, 44.38), KEEP)
            .unwrap()
            .after
            .unwrap();
        assert!(again.unchanged);
        assert_eq!(again.sensitivity, after.sensitivity);
    }

    #[test]
    fn the_preview_follows_the_file_s_field_of_view_and_ut4() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        fs::write(&ini, USER_INI.replace("FOV=110", "FOV=90")).unwrap();
        let p = preview(&state_file, cm(1600, 44.38), KEEP)
            .unwrap()
            .after
            .unwrap();
        assert_eq!((p.sensitivity.as_str(), p.fov), ("1.526366", 90.0));
        // UT4 0.5572519 at FOV 104: no DPI, no cm; with one, the cm too.
        let ut4 = |dpi| Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi,
        };
        let p = preview(&state_file, ut4(None), KEEP)
            .unwrap()
            .after
            .unwrap();
        assert_eq!((p.sensitivity.as_str(), p.cm360), ("1.526366", None));
        let p = preview(&state_file, ut4(Some(1600)), KEEP)
            .unwrap()
            .after
            .unwrap();
        assert!((p.cm360.unwrap() - 44.38).abs() < 0.001);
    }

    #[test]
    fn a_refused_preview_says_what_the_button_would() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let hor = USER_INI.replace("FOVFix=0", "FOVFix=2");
        let no_speed = USER_INI.replace("aMouseX Speed=1.0", "aMouseX");
        for (ini, target) in [
            (USER_INI.to_string(), cm(99, 30.0)),
            (USER_INI.to_string(), cm(800, 400.0)),
            (hor, cm(800, 30.0)),
            (no_speed, cm(800, 30.0)),
        ] {
            let (_dir, state_file, path) = installed_with(&ini);
            let p = preview(&state_file, target, KEEP).unwrap();
            assert_eq!(p.after, None);
            let err = set_mouse(&state_file, target, KEEP, None, |_| false).unwrap_err();
            assert_eq!(p.refused.as_deref(), Some(err.as_str()));
            assert_eq!(fs::read_to_string(&path).unwrap(), ini);
        }
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let p = preview(&state_file, cm(800, 30.0), KEEP).unwrap();
        assert_eq!(p.refused.as_deref(), Some(NOT_INSTALLED));
        assert!(!state_file.exists());
    }

    #[test]
    fn up_and_down_are_shown_when_mouse_y_has_another_speed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, _ini) = installed_with(USER_INI);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!(s.now.unwrap().look, None);

        let slow = USER_INI.replace("aMouseY Speed=1.0", "aMouseY Speed=0.8");
        let (_dir, state_file, _ini) = installed_with(&slow);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!(s.speed, Some(1.0));
        let now = s.now.unwrap();
        assert_eq!(now.speed, 1.0);
        let look = now.look.unwrap();
        assert_eq!(look.speed, 0.8);
        assert!((look.cm360.unwrap() - now.cm360.unwrap() / 0.8).abs() < 1e-9);

        // The After line's up and down is for the value that would be written.
        let after = preview(&state_file, cm(800, 30.0), KEEP)
            .unwrap()
            .after
            .unwrap();
        assert_eq!(after.speed, 1.0);
        let look = after.look.unwrap();
        assert!((look.cm360.unwrap() - 30.0 / 0.8).abs() < 0.01);
    }

    /// `USER_INI` with all three field of view lines at `fov` and the
    /// sensitivity `sensitivity`.
    fn user_ini_at(fov: &str, sensitivity: &str) -> String {
        USER_INI
            .replace("FOV=110.000000", &format!("FOV={fov}"))
            .replace(
                "MouseSensitivity=6.000000",
                &format!("MouseSensitivity={sensitivity}"),
            )
    }

    #[test]
    fn a_typed_field_of_view_is_written_with_its_sensitivity_and_nothing_else() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let msg = set_mouse(&state_file, cm(1600, 44.38), at_fov(100.0), None, |_| false).unwrap();
        let expected =
            sens::ut99_sensitivity_text(sens::ut99_sensitivity(44.38, 1600.0, 100.0, 1.0).unwrap());
        assert_eq!(
            msg,
            format!(
                "Field of view set to 100 and sensitivity to {expected}: 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view 100."
            )
        );
        // DesiredFOV, DefaultFOV, DesiredNarrowFOV and MouseSensitivity,
        // byte for byte; every other line as it was.
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            user_ini_at("100.000000", &expected)
        );
        let now = mouse_status(&state_file, None).unwrap().now.unwrap();
        assert_eq!(now.fov, 100.0);
        assert!((now.cm360.unwrap() - 44.38).abs() < 0.001);

        // The same field of view and turn again: nothing to write, and the
        // game is not looked for.
        let msg = set_mouse(&state_file, cm(1600, 44.38), at_fov(100.0), None, |_| {
            panic!("looked for the game")
        })
        .unwrap();
        assert!(msg.ends_with("Nothing changed."), "{msg}");

        // A UT4 match at a typed field of view writes it too.
        let ut4 = Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi: None,
        };
        set_mouse(&state_file, ut4, at_fov(90.0), None, |_| false).unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            user_ini_at("90.000000", "1.526366")
        );
    }

    #[test]
    fn a_missing_desired_narrow_fov_is_added_with_the_other_two() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = USER_INI.replace("DesiredNarrowFOV=110.000000\r\n", "");
        let (_dir, state_file, ini) = installed_with(&old);
        set_mouse(&state_file, cm(1600, 44.38), at_fov(90.0), None, |_| false).unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            user_ini_at("90.000000", "1.526366")
        );
    }

    #[test]
    fn the_preview_uses_the_typed_field_of_view_and_writes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let after = preview(&state_file, cm(1600, 44.38), at_fov(90.0))
            .unwrap()
            .after
            .unwrap();
        // 44.38 cm/360 at 1600 DPI and field of view 90, as when the file
        // holds 90.
        assert_eq!(
            (after.sensitivity.as_str(), after.fov, after.unchanged),
            ("1.526366", 90.0, false)
        );
        assert!((after.cm360.unwrap() - 44.38).abs() < 0.001);
        // The file's own field of view, typed: the same as typing none.
        let same = preview(&state_file, cm(1600, 44.38), at_fov(110.0))
            .unwrap()
            .after
            .unwrap();
        assert_eq!((same.sensitivity.as_str(), same.fov), ("1.248845", 110.0));
        let ut4 = Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi: Some(1600),
        };
        let p = preview(&state_file, ut4, at_fov(90.0))
            .unwrap()
            .after
            .unwrap();
        assert_eq!((p.sensitivity.as_str(), p.fov), ("1.526366", 90.0));
        assert!((p.cm360.unwrap() - 44.38).abs() < 0.001);
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
    }

    #[test]
    fn a_field_of_view_out_of_range_is_refused_and_nothing_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        for fov in [79.9, 130.5, 0.0, f64::NAN] {
            let p = preview(&state_file, cm(1600, 44.38), at_fov(fov)).unwrap();
            assert_eq!(p.after, None);
            let err = set_mouse(&state_file, cm(1600, 44.38), at_fov(fov), None, |_| {
                panic!("looked for the game")
            })
            .unwrap_err();
            assert_eq!(err, "Type your field of view, from 80 to 130.");
            assert_eq!(p.refused.as_deref(), Some(err.as_str()));
        }
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
        // Both ends are taken.
        for fov in [80.0, 130.0] {
            let p = preview(&state_file, cm(1600, 44.38), at_fov(fov)).unwrap();
            assert_eq!(p.after.unwrap().fov, fov);
        }
    }

    #[test]
    fn a_field_of_view_change_is_refused_while_the_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        // The sensitivity already gives this turn at 110; only the field of
        // view would change, and that is a write too.
        set_mouse(&state_file, cm(1600, 44.38), KEEP, None, |_| false).unwrap();
        let before = fs::read_to_string(&ini).unwrap();
        let err =
            set_mouse(&state_file, cm(1600, 44.38), at_fov(100.0), None, |_| true).unwrap_err();
        assert!(err.contains("Close Unreal Tournament"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), before);
    }

    /// UT4 0.5572519 at field of view 104: 44.38 cm/360 at 1600 DPI.
    fn ut4_match(dpi: Option<u32>) -> Target {
        Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi,
        }
    }

    /// The row showed field of view 106; the player set 110 in the game and
    /// quit; then Apply with the field of view box untouched. Neither way
    /// writes the 106 the row showed, nor anything else: the change is
    /// refused, the file and the remembered DPI stay. Read again, the row
    /// shows 110 and the change follows it.
    #[test]
    fn a_field_of_view_changed_in_the_game_since_it_was_shown_is_never_overwritten() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for target in [cm(1600, 44.38), ut4_match(Some(1600))] {
            let (_dir, state_file, ini) = installed_with(&user_ini_at("106.000000", "6.000000"));
            let shown = mouse_status(&state_file, Some(1600)).unwrap();
            assert_eq!(shown.now.unwrap().fov, 106.0);
            let basis = shown.basis.unwrap();
            let in_game = user_ini_at("110.000000", "6.000000");
            fs::write(&ini, &in_game).unwrap();
            let state_before = fs::read(&state_file).unwrap();

            let err = set_mouse(&state_file, target, KEEP, Some(&basis), |_| {
                panic!("looked for the game")
            })
            .unwrap_err();
            assert_eq!(err, CHANGED, "{target:?}");
            assert_eq!(fs::read_to_string(&ini).unwrap(), in_game);
            assert_eq!(fs::read(&state_file).unwrap(), state_before);

            let fresh = mouse_status(&state_file, Some(1600)).unwrap();
            assert_eq!(fresh.now.unwrap().fov, 110.0);
            let after = preview(&state_file, target, KEEP).unwrap().after.unwrap();
            assert_eq!(after.fov, 110.0);
            set_mouse(&state_file, target, KEEP, fresh.basis.as_ref(), |_| false).unwrap();
            assert_eq!(
                fs::read_to_string(&ini).unwrap(),
                user_ini_at("110.000000", &after.sensitivity),
                "{target:?}"
            );
        }
    }

    /// A field of view the player typed is a choice: it is written even
    /// though the game's changed since the row was read, by either way. A
    /// change that also rests on the turn the row showed (the distance box
    /// left as shown) is still refused when the file changed.
    #[test]
    fn a_typed_field_of_view_is_written_though_the_game_s_changed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for target in [cm(1600, 44.38), ut4_match(None)] {
            let (_dir, state_file, ini) = installed_with(&user_ini_at("106.000000", "6.000000"));
            let basis = mouse_status(&state_file, Some(1600))
                .unwrap()
                .basis
                .unwrap();
            fs::write(&ini, user_ini_at("110.000000", "6.000000")).unwrap();

            // The shown turn at 1600 DPI, the field of view typed.
            let err = set_mouse(&state_file, target, at_fov(106.0), Some(&basis), |_| false);
            assert_eq!(err.unwrap_err(), CHANGED, "{target:?}");
            assert_eq!(
                fs::read_to_string(&ini).unwrap(),
                user_ini_at("110.000000", "6.000000")
            );

            // Everything typed: nothing rests on what the row showed.
            let after = preview(&state_file, target, at_fov(106.0))
                .unwrap()
                .after
                .unwrap();
            let msg = set_mouse(&state_file, target, at_fov(106.0), None, |_| false).unwrap();
            assert!(msg.starts_with("Field of view set to 106 "), "{msg}");
            assert_eq!(
                fs::read_to_string(&ini).unwrap(),
                user_ini_at("106.000000", &after.sensitivity),
                "{target:?}"
            );
        }
    }

    /// The distance box showed the turn at 800 DPI; the player typed 1600
    /// and clicked Apply before the box was worked out again. That distance
    /// is not the player's at 1600 DPI, so nothing is written and the DPI is
    /// not remembered. Shown again at 1600, it applies.
    #[test]
    fn a_turn_shown_at_another_dpi_is_not_applied() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        set_mouse(&state_file, cm(800, 30.0), KEEP, None, |_| false).unwrap();
        let at_800 = mouse_status(&state_file, None).unwrap();
        let shown_cm = at_800.now.unwrap().cm360.unwrap();
        let before = (fs::read(&ini).unwrap(), fs::read(&state_file).unwrap());

        let err = set_mouse(
            &state_file,
            cm(1600, shown_cm),
            KEEP,
            at_800.basis.as_ref(),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err, CHANGED);
        assert_eq!(
            (fs::read(&ini).unwrap(), fs::read(&state_file).unwrap()),
            before
        );
        // The UT4 way does not rest on the distance box: the DPI the row
        // showed it at does not matter.
        let no_turn = Ut99MouseBasis {
            dpi: None,
            ..at_800.basis.clone().unwrap()
        };
        set_mouse(
            &state_file,
            ut4_match(Some(1600)),
            KEEP,
            Some(&no_turn),
            |_| false,
        )
        .unwrap();

        let at_1600 = mouse_status(&state_file, Some(1600)).unwrap();
        let shown_cm = at_1600.now.unwrap().cm360.unwrap();
        set_mouse(
            &state_file,
            cm(1600, shown_cm),
            KEEP,
            at_1600.basis.as_ref(),
            |_| false,
        )
        .unwrap();
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, Some(1600));
    }

    /// The row was read from the player's own `User.ini` (field of view
    /// 110, sensitivity 2.5); then, with the editor left open, the file was
    /// replaced: by "Restore PG settings, User.ini" (PG's field of view 106
    /// and sensitivity 6) or by a settings import (another install's
    /// sensitivity and mouse speed 2). Apply resting on the boxes as shown
    /// writes nothing, by either way; the row's next read shows the new
    /// file and Apply then works from it. Everything typed rests on nothing
    /// shown: it is written, worked out at the new file's mouse speed.
    #[test]
    fn apply_after_a_restore_or_an_import_reads_the_file_first() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let own = user_ini_at("110.000000", "2.500000");
        let restored = user_ini_at("106.000000", "6.000000");
        let imported = user_ini_at("110.000000", "3.200000")
            .replace("aMouseX Speed=1.0", "aMouseX Speed=2.0")
            .replace("aMouseY Speed=1.0", "aMouseY Speed=2.0");
        for (what, replaced) in [("restore", &restored), ("import", &imported)] {
            for target in [cm(1600, 44.38), ut4_match(Some(1600))] {
                let (_dir, state_file, ini) = installed_with(&own);
                let shown = mouse_status(&state_file, Some(1600)).unwrap();
                fs::write(&ini, replaced).unwrap();
                let state_before = fs::read(&state_file).unwrap();

                let err = set_mouse(&state_file, target, KEEP, shown.basis.as_ref(), |_| false)
                    .unwrap_err();
                assert_eq!(err, CHANGED, "{what} {target:?}");
                assert_eq!(&fs::read_to_string(&ini).unwrap(), replaced, "{what}");
                assert_eq!(fs::read(&state_file).unwrap(), state_before, "{what}");

                let fresh = mouse_status(&state_file, Some(1600)).unwrap();
                let after = preview(&state_file, target, KEEP).unwrap().after.unwrap();
                set_mouse(&state_file, target, KEEP, fresh.basis.as_ref(), |_| false).unwrap();
                let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
                assert_eq!(
                    now.sensitivity.map(sens::ut99_sensitivity_text),
                    Some(after.sensitivity.clone()),
                    "{what} {target:?}"
                );
                assert!((now.cm360.unwrap() - 44.38).abs() < 0.01, "{what}");
            }

            // Everything typed: written at the new file's mouse speed.
            let (_dir, state_file, ini) = installed_with(&own);
            fs::write(&ini, replaced).unwrap();
            set_mouse(&state_file, cm(1600, 44.38), at_fov(100.0), None, |_| false).unwrap();
            let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
            assert_eq!(now.fov, 100.0);
            assert!((now.cm360.unwrap() - 44.38).abs() < 0.01, "{what}");
        }
    }

    /// Without `DefaultFOV` the game spawns at a field of view the file
    /// does not show: the row says why, and nothing is written.
    #[test]
    fn a_missing_default_fov_shows_why_and_is_not_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = USER_INI.replace("DefaultFOV=110.000000\r\n", "");
        let (_dir, state_file, ini) = installed_with(&old);
        let s = mouse_status(&state_file, Some(1600)).unwrap();
        let why = "Your User.ini has no DefaultFOV. Start the game once, close it, then try again.";
        assert_eq!(s.problem.as_deref(), Some(why));
        assert!(s.now.is_none() && s.basis.is_none());
        assert_eq!(
            preview(&state_file, cm(1600, 44.38), KEEP)
                .unwrap()
                .refused
                .as_deref(),
            Some(why)
        );
        let err =
            set_mouse(&state_file, cm(1600, 44.38), at_fov(100.0), None, |_| false).unwrap_err();
        assert_eq!(err, why);
        assert_eq!(fs::read_to_string(&ini).unwrap(), old);
    }

    /// Mouse smoothing on in `User.ini`, or acceleration on in
    /// `UnrealTournament.ini`: the turn is still worked out and set, but
    /// every cm/360 the row gives says "about", with the reason.
    #[test]
    fn a_turn_changing_setting_makes_every_turn_approximate() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let smoothing = USER_INI.replace("FOVFix=0\r\n", "FOVFix=0\r\nbNoMouseSmoothing=False\r\n");
        let accel = GAME_INI.replace(
            "RawEnhancedPointerPrecision=False",
            "RawEnhancedPointerPrecision=True",
        );
        let cases = [
            (smoothing.as_str(), GAME_INI, "Mouse smoothing is not turned off in your User.ini (bNoMouseSmoothing=False), so your real turn can be a little different."),
            (USER_INI, accel.as_str(), "Mouse acceleration is not turned off in your UnrealTournament.ini (RawEnhancedPointerPrecision=True), so your real turn can change with how fast you move the mouse."),
        ];
        for (user, game, why) in cases {
            let (_dir, state_file, ini) = installed_with(user);
            fs::write(ini.with_file_name("UnrealTournament.ini"), game).unwrap();
            let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
            assert_eq!(now.inexact, [why]);
            assert!(now.cm360.is_some());
            let after = preview(&state_file, cm(1600, 44.38), KEEP)
                .unwrap()
                .after
                .unwrap();
            assert!(after.approximate);
            let msg = set_mouse(&state_file, cm(1600, 44.38), KEEP, None, |_| false).unwrap();
            assert_eq!(
                msg,
                "Sensitivity set to 1.248845: about 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view 110."
            );
            let msg =
                set_mouse(&state_file, ut4_match(None), at_fov(90.0), None, |_| false).unwrap();
            assert!(msg.contains("about the same turn as in UT4"), "{msg}");
        }
        // The launcher's own files: exact.
        let (_dir, state_file, _ini) = installed_with(USER_INI);
        let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
        assert!(now.inexact.is_empty());
        let after = preview(&state_file, cm(1600, 44.38), KEEP)
            .unwrap()
            .after
            .unwrap();
        assert!(!after.approximate);
    }

    #[test]
    fn the_game_s_sensitivity_is_written_as_typed_and_nothing_else() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let after = preview(&state_file, game(2.5, Some(1600)), KEEP)
            .unwrap()
            .after
            .unwrap();
        let cm = sens::ut99_cm360(2.5, 1600.0, 110.0, 1.0).unwrap();
        assert_eq!((after.sensitivity.as_str(), after.speed), ("2.500000", 1.0));
        assert!((after.cm360.unwrap() - cm).abs() < 1e-9);
        let msg = set_mouse(&state_file, game(2.5, Some(1600)), KEEP, None, |_| false).unwrap();
        assert_eq!(
            msg,
            format!("Sensitivity set to 2.500000: {cm:.2} cm/360 at 1600 DPI, mouse speed 1, field of view 110.")
        );
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI.replace("MouseSensitivity=6.000000", "MouseSensitivity=2.500000")
        );
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, Some(1600));
        // Without a DPI: the value, no turn.
        let p = preview(&state_file, game(3.0, None), KEEP)
            .unwrap()
            .after
            .unwrap();
        assert_eq!((p.sensitivity.as_str(), p.cm360), ("3.000000", None));
    }

    #[test]
    fn each_typed_speed_changes_only_its_own_bind() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Left/right only, by the cm way: the sensitivity follows it.
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let msg = set_mouse(
            &state_file,
            cm(1600, 44.38),
            speeds(Some(3.0), None),
            None,
            |_| false,
        )
        .unwrap();
        let s =
            sens::ut99_sensitivity_text(sens::ut99_sensitivity(44.38, 1600.0, 110.0, 3.0).unwrap());
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI
                .replace(
                    "MouseSensitivity=6.000000",
                    &format!("MouseSensitivity={s}")
                )
                .replace("aMouseX Speed=1.0", "aMouseX Speed=3")
        );
        assert!(
            msg.starts_with(&format!(
                "Mouse speed left/right set to 3 and sensitivity to {s}: 44.38 cm/360 at 1600 DPI (up/down "
            )),
            "{msg}"
        );
        assert!(
            msg.ends_with("mouse speed 3 (up/down 1), field of view 110."),
            "{msg}"
        );

        // Up/down only, by the game's own sensitivity left as it is.
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let msg = set_mouse(
            &state_file,
            game(6.0, None),
            speeds(None, Some(0.5)),
            None,
            |_| false,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI.replace("aMouseY Speed=1.0", "aMouseY Speed=0.5")
        );
        assert_eq!(
            msg,
            "Mouse speed up/down set to 0.5 and sensitivity to 6.000000: mouse speed 1 (up/down 0.5), field of view 110."
        );

        // Both, with a field of view.
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let both = Ut99MouseShared {
            fov: Some(100.0),
            turn_speed: Some(2.0),
            look_speed: Some(4.0),
        };
        let msg = set_mouse(&state_file, game(6.0, None), both, None, |_| false).unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            user_ini_at("100.000000", "6.000000")
                .replace("aMouseX Speed=1.0", "aMouseX Speed=2")
                .replace("aMouseY Speed=1.0", "aMouseY Speed=4")
        );
        assert!(
            msg.starts_with("Field of view set to 100, mouse speed left/right to 2, mouse speed up/down to 4 and sensitivity to 6.000000"),
            "{msg}"
        );
        // The same again: nothing to write, the game is not looked for.
        let msg = set_mouse(&state_file, game(6.0, None), both, None, |_| {
            panic!("looked for the game")
        })
        .unwrap();
        assert!(msg.ends_with("Nothing changed."), "{msg}");
    }

    /// `USER_INI` with up and down inverted at speed 0.8.
    fn inverted() -> String {
        USER_INI.replace("aMouseY Speed=1.0", "aMouseY Speed=-0.8")
    }

    #[test]
    fn an_inverted_up_down_keeps_its_sign_and_can_be_typed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Left/right typed: the MouseY bind stays byte for byte.
        let (_dir, state_file, ini) = installed_with(&inverted());
        let now = mouse_status(&state_file, Some(800)).unwrap().now.unwrap();
        assert_eq!(now.look_speed, Some(-0.8));
        set_mouse(
            &state_file,
            cm(800, 30.0),
            speeds(Some(2.0), None),
            None,
            |_| false,
        )
        .unwrap();
        let text = fs::read_to_string(&ini).unwrap();
        assert!(
            text.contains("\r\nMouseX=Axis aMouseX Speed=2\r\n"),
            "{text}"
        );
        assert!(
            text.contains("\r\nMouseY=Axis aMouseY Speed=-0.8\r\n"),
            "{text}"
        );

        // -0.6 typed for up/down: written as typed, read back inverted.
        let (_dir, state_file, ini) = installed_with(&inverted());
        let down = preview(&state_file, cm(800, 30.0), speeds(None, Some(-0.6)))
            .unwrap()
            .after
            .unwrap();
        let up = preview(&state_file, cm(800, 30.0), speeds(None, Some(0.6)))
            .unwrap()
            .after
            .unwrap();
        let look = down.look.clone().unwrap();
        assert_eq!(look.speed, -0.6);
        assert!(look.cm360.unwrap() > 0.0);
        assert_eq!(look.cm360, up.look.unwrap().cm360);
        assert!((look.cm360.unwrap() - 30.0 / 0.6).abs() < 0.01);
        set_mouse(
            &state_file,
            cm(800, 30.0),
            speeds(None, Some(-0.6)),
            None,
            |_| false,
        )
        .unwrap();
        let s =
            sens::ut99_sensitivity_text(sens::ut99_sensitivity(30.0, 800.0, 110.0, 1.0).unwrap());
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI
                .replace("aMouseY Speed=1.0", "aMouseY Speed=-0.6")
                .replace(
                    "MouseSensitivity=6.000000",
                    &format!("MouseSensitivity={s}")
                )
        );
        let now = mouse_status(&state_file, Some(800)).unwrap().now.unwrap();
        assert_eq!(now.look_speed, Some(-0.6));
        assert_eq!(now.look, Some(look));
    }

    /// For each way, with no speed, either speed and both typed (equal and
    /// not): what the preview shows is what set writes and the file then
    /// gives, and up and down get their own distance exactly when the two
    /// speeds then differ.
    #[test]
    fn the_preview_is_what_set_writes_for_every_way_and_speed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cases = [
            (KEEP, false),
            (speeds(Some(2.0), None), true),
            (speeds(None, Some(0.5)), true),
            (speeds(Some(2.0), Some(0.5)), true),
            (speeds(Some(0.5), Some(0.5)), false),
            (speeds(Some(1.0), Some(-1.0)), false),
        ];
        for target in [
            cm(1600, 44.38),
            ut4_match(Some(1600)),
            game(2.0, Some(1600)),
        ] {
            for (shared, differ) in cases {
                let (_dir, state_file, _ini) = installed_with(USER_INI);
                let after = preview(&state_file, target, shared).unwrap().after.unwrap();
                assert_eq!(after.look.is_some(), differ, "{target:?} {shared:?}");
                set_mouse(&state_file, target, shared, None, |_| false).unwrap();
                let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
                assert_eq!(
                    (
                        now.sensitivity.map(sens::ut99_sensitivity_text),
                        now.cm360,
                        now.speed,
                        now.look.clone()
                    ),
                    (
                        Some(after.sensitivity.clone()),
                        after.cm360,
                        after.speed,
                        after.look.clone()
                    ),
                    "{target:?} {shared:?}"
                );
                if let Some(look) = shared.look_speed {
                    assert_eq!(now.look_speed, Some(look), "{target:?} {shared:?}");
                }
                let again = preview(&state_file, target, shared).unwrap().after.unwrap();
                assert!(again.unchanged, "{target:?} {shared:?}");
            }
        }
    }

    /// The row showed the file's mouse speeds; the player changed one in the
    /// game and quit; Apply with that speed box untouched writes nothing.
    #[test]
    fn a_speed_changed_in_the_game_since_it_was_shown_is_never_overwritten() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changes = [
            USER_INI.replace("aMouseX Speed=1.0", "aMouseX Speed=2.0"),
            USER_INI.replace("aMouseY Speed=1.0", "aMouseY Speed=2.0"),
        ];
        for in_game in changes {
            for (target, shared) in [
                (cm(1600, 44.38), at_fov(100.0)),
                (game(2.0, None), speeds(Some(3.0), None)),
                (game(2.0, None), speeds(None, Some(3.0))),
            ] {
                let (_dir, state_file, ini) = installed_with(USER_INI);
                let basis = mouse_status(&state_file, Some(1600)).unwrap().basis;
                fs::write(&ini, &in_game).unwrap();
                let err = set_mouse(&state_file, target, shared, basis.as_ref(), |_| {
                    panic!("looked for the game")
                })
                .unwrap_err();
                assert_eq!(err, CHANGED, "{target:?} {shared:?}");
                assert_eq!(fs::read_to_string(&ini).unwrap(), in_game);
            }
        }
    }

    #[test]
    fn values_the_row_does_not_take_are_refused_and_nothing_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let bad: Vec<(Target, Ut99MouseShared)> = [0.0, -1.0, f64::NAN, f64::INFINITY, 1000.5]
            .map(|v| (cm(800, 30.0), speeds(Some(v), None)))
            .into_iter()
            .chain(
                [0.0, -0.0, f64::NAN, f64::NEG_INFINITY, 1000.5, -0.0001]
                    .map(|v| (cm(800, 30.0), speeds(None, Some(v)))),
            )
            .chain([0.0, -1.0, f64::NAN, 10_001.0].map(|v| (game(v, None), KEEP)))
            .collect();
        for (target, shared) in bad {
            let p = preview(&state_file, target, shared).unwrap();
            let err = set_mouse(&state_file, target, shared, None, |_| {
                panic!("looked for the game")
            })
            .unwrap_err();
            assert!(err.starts_with("Type "), "{err}");
            assert_eq!(p.refused.as_deref(), Some(err.as_str()));
        }
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
        // Both ends of each are taken, up/down inverted too.
        for v in [0.001, 1000.0] {
            for shared in [
                speeds(Some(v), None),
                speeds(None, Some(v)),
                speeds(None, Some(-v)),
            ] {
                assert!(preview(&state_file, game(6.0, None), shared)
                    .unwrap()
                    .after
                    .is_some());
            }
        }
    }

    #[test]
    fn a_speed_bind_the_launcher_can_not_rewrite_is_refused_and_nothing_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cases = [
            (
                USER_INI.replace("MouseY=Axis aMouseY Speed=1.0\r\n", ""),
                speeds(None, Some(2.0)),
                "Your User.ini has no MouseY. Start the game once, close it, then try again.",
            ),
            (
                USER_INI.replace("aMouseY Speed=1.0", "aMouseY"),
                speeds(None, Some(2.0)),
                "Your mouse binding MouseY=Axis aMouseY isn't the usual one with a single Speed= value, so the launcher can't change its speed.",
            ),
            (
                USER_INI.replace("Axis aMouseY Speed=1.0", "\"Axis aMouseY Speed=1.0\""),
                speeds(None, Some(2.0)),
                "Your mouse binding MouseY=Axis aMouseY Speed=1.0 isn't the usual one with a single Speed= value, so the launcher can't change its speed.",
            ),
            (
                USER_INI.replace("MouseY=", "MouseX=Axis aMouseX Speed=1.0\r\nMouseY="),
                speeds(Some(2.0), None),
                "Your User.ini has MouseX more than once, so the launcher can't change its speed.",
            ),
        ];
        for (ini_text, shared, why) in cases {
            let (_dir, state_file, ini) = installed_with(&ini_text);
            let p = preview(&state_file, cm(800, 30.0), shared).unwrap();
            let err = set_mouse(&state_file, cm(800, 30.0), shared, None, |_| false).unwrap_err();
            assert_eq!(err, why);
            assert_eq!(p.refused.as_deref(), Some(why));
            assert_eq!(fs::read_to_string(&ini).unwrap(), ini_text);
        }
    }

    /// A negative left and right speed is refused when the file is read, as
    /// before speeds could be typed; it is shown as the reason.
    #[test]
    fn a_negative_left_right_speed_in_the_file_is_refused_as_before() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let neg = USER_INI.replace("aMouseX Speed=1.0", "aMouseX Speed=-1.0");
        let (_dir, state_file, ini) = installed_with(&neg);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert!(s.now.is_none());
        let why = s.problem.unwrap();
        let err = set_mouse(
            &state_file,
            cm(800, 30.0),
            speeds(Some(1.0), None),
            None,
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err, why);
        assert_eq!(fs::read_to_string(&ini).unwrap(), neg);
    }

    /// The game's sensitivity works without a usable DPI: a DPI the row does
    /// not take only means no turn is shown, and it is not remembered.
    #[test]
    fn the_game_s_sensitivity_needs_no_usable_dpi() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        for dpi in [None, Some(5), Some(64_001)] {
            let p = preview(&state_file, game(2.5, dpi), KEEP).unwrap();
            assert_eq!(p.refused, None, "{dpi:?}");
            let after = p.after.unwrap();
            assert_eq!((after.cm360, after.dpi), (None, None), "{dpi:?}");
        }
        let msg = set_mouse(&state_file, game(2.5, Some(5)), KEEP, None, |_| false).unwrap();
        assert_eq!(
            msg,
            "Sensitivity set to 2.500000: mouse speed 1, field of view 110."
        );
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI.replace("MouseSensitivity=6.000000", "MouseSensitivity=2.500000")
        );
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, None);
    }

    /// The distance way with the distance left as shown and
    /// only a field of view or a mouse speed typed keeps the turn: the
    /// sensitivity is worked out for it at the new values, and the file then
    /// gives the same distance.
    #[test]
    fn only_a_field_of_view_or_speed_typed_keeps_the_shown_turn() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for shared in [
            at_fov(100.0),
            speeds(Some(2.0), None),
            speeds(None, Some(0.5)),
        ] {
            let (_dir, state_file, _ini) = installed_with(USER_INI);
            let shown = mouse_status(&state_file, Some(1600)).unwrap();
            let before = shown.now.clone().unwrap();
            let box_cm = untouched_turn(&before);
            set_mouse(
                &state_file,
                shown_turn(1600),
                shared,
                shown.basis.as_ref(),
                |_| false,
            )
            .unwrap();
            let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
            assert!((now.cm360.unwrap() - box_cm).abs() < 0.001, "{shared:?}");
            // Up and down do not enter the left and right turn: only the
            // field of view and the left/right speed move the sensitivity.
            let moved = (now.sensitivity.unwrap() - 6.0).abs() > 0.01;
            assert_eq!(moved, shared.look_speed.is_none(), "{shared:?}");
        }
    }

    /// The turn the row's state gave, at full precision (the box rounds it
    /// for display only).
    fn untouched_turn(now: &Ut99MouseNow) -> f64 {
        now.cm360.unwrap()
    }

    /// Opening the editor and clicking Apply with nothing typed sends the
    /// shown turn: the file holds it already, nothing is written.
    #[test]
    fn the_untouched_shown_turn_writes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for ini in [
            USER_INI.to_string(),
            user_ini_at("110.000000", "1.360128"),
            user_ini_at("97.500000", "3.141593"),
        ] {
            let (_dir, state_file, path) = installed_with(&ini);
            let shown = mouse_status(&state_file, Some(1600)).unwrap();
            let after = preview(&state_file, shown_turn(1600), KEEP)
                .unwrap()
                .after
                .unwrap();
            assert!(after.unchanged, "{ini}");
            let msg = set_mouse(
                &state_file,
                shown_turn(1600),
                KEEP,
                shown.basis.as_ref(),
                |_| panic!("looked for the game"),
            )
            .unwrap();
            assert!(msg.ends_with("Nothing changed."), "{msg}");
            assert_eq!(fs::read_to_string(&path).unwrap(), ini);
        }
    }

    /// Only a field of view typed, twice: to 100 and back to 110. Each
    /// Apply keeps the shown turn to the six decimals the sensitivity is
    /// written with, and the way back gives the original file byte for byte.
    #[test]
    fn a_field_of_view_round_trip_returns_the_original_sensitivity() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let start = user_ini_at("110.000000", "1.360128");
        let (_dir, state_file, ini) = installed_with(&start);
        for fov in [100.0, 110.0] {
            let shown = mouse_status(&state_file, Some(1600)).unwrap();
            let turn = untouched_turn(shown.now.as_ref().unwrap());
            set_mouse(
                &state_file,
                shown_turn(1600),
                at_fov(fov),
                shown.basis.as_ref(),
                |_| false,
            )
            .unwrap();
            let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
            assert_eq!(now.fov, fov);
            assert!(
                (now.cm360.unwrap() - turn).abs() <= turn * 1e-6,
                "{fov}: {} vs {turn}",
                now.cm360.unwrap()
            );
        }
        assert_eq!(fs::read_to_string(&ini).unwrap(), start);
    }

    /// Every Apply writes one line to the UT99 log: an info line naming the
    /// way, what was sent and what the file holds after it (with what
    /// changed), or a warn line with the refusal.
    #[test]
    fn each_apply_writes_one_line_to_the_log() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use crate::ut99::log::{LogFile, Ut99Subscriber, CAP};
        use std::sync::Arc;

        let logs = tempfile::tempdir().unwrap();
        let log = Arc::new(LogFile::in_dir(logs.path(), CAP));
        let (_dir, state_file, _ini) = installed_with(USER_INI);
        let typed = Ut99MouseShared {
            fov: Some(100.0),
            turn_speed: Some(2.0),
            look_speed: None,
        };
        let mut refused = String::new();
        // With one subscriber registered, tracing decides a line's interest
        // from the thread that first hits it; another test thread hitting
        // these lines without a subscriber would turn them off for this one.
        // A second registered subscriber makes it ask per line instead.
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        tracing::subscriber::with_default(Ut99Subscriber::new(Arc::clone(&log)), || {
            set_mouse(&state_file, cm(1600, 44.38), typed, None, |_| false).unwrap();
            set_mouse(&state_file, game(6.0, None), KEEP, None, |_| false).unwrap();
            set_mouse(&state_file, game(6.0, None), KEEP, None, |_| false).unwrap();
            refused = set_mouse(
                &state_file,
                game(5.0, Some(800)),
                at_fov(90.0),
                None,
                |_| true,
            )
            .unwrap_err();
        });
        let s =
            sens::ut99_sensitivity_text(sens::ut99_sensitivity(44.38, 1600.0, 100.0, 2.0).unwrap());
        let text = fs::read_to_string(logs.path().join("ut99.log")).unwrap();
        // Without the time stamp.
        let lines: Vec<&str> = text.lines().map(|l| l.split_once(' ').unwrap().1).collect();
        let at = "netcodeplus_launcher_lib::ut99::mouse";
        assert_eq!(
            lines,
            [
                format!("INFO {at}: mouse sensitivity applied way=distance typed=\"dpi=1600 distance=44.38 fov=100 speed_left_right=2 speed_up_down=none\" result=\"sensitivity={s} fov=100 speed_left_right=2 speed_up_down=1\" changed=\"sensitivity fov speed_left_right\""),
                format!("INFO {at}: mouse sensitivity applied way=game_sensitivity typed=\"dpi=none sensitivity=6 fov=none speed_left_right=none speed_up_down=none\" result=\"sensitivity=6.000000 fov=100 speed_left_right=2 speed_up_down=1\" changed=sensitivity"),
                format!("INFO {at}: mouse sensitivity applied way=game_sensitivity typed=\"dpi=none sensitivity=6 fov=none speed_left_right=none speed_up_down=none\" result=\"sensitivity=6.000000 fov=100 speed_left_right=2 speed_up_down=1\" changed=nothing"),
                format!("WARN {at}: mouse sensitivity not applied way=game_sensitivity typed=\"dpi=800 sensitivity=5 fov=90 speed_left_right=none speed_up_down=none\" error=\"{refused}\""),
            ]
        );
    }

    /// A turn read from the file just past a typed limit (1600 DPI, field of
    /// view 106, speed 1: sensitivity 0.191717 gives 300.000446 cm, 57.6
    /// about 0.9986 cm) is kept as it is: Apply with nothing typed, or with
    /// only a field of view, is not refused. The same distance typed is.
    #[test]
    fn a_turn_from_the_file_past_the_typed_limit_is_kept() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (sensitivity, shared) in [
            ("0.191717", KEEP),
            ("0.191717", at_fov(110.0)),
            ("57.600000", KEEP),
            ("57.600000", at_fov(110.0)),
        ] {
            let start = user_ini_at("106.000000", sensitivity);
            let (_dir, state_file, _ini) = installed_with(&start);
            let shown = mouse_status(&state_file, Some(1600)).unwrap();
            let before = shown.now.clone().unwrap().cm360.unwrap();
            assert!(!CM360.contains(&before), "{before}");
            let typed = set_mouse(
                &state_file,
                cm(1600, before),
                shared,
                shown.basis.as_ref(),
                |_| panic!("looked for the game"),
            )
            .unwrap_err();
            assert!(typed.starts_with("Type the centimetres"), "{typed}");
            set_mouse(
                &state_file,
                shown_turn(1600),
                shared,
                shown.basis.as_ref(),
                |_| false,
            )
            .unwrap();
            let now = mouse_status(&state_file, Some(1600)).unwrap().now.unwrap();
            assert!((now.cm360.unwrap() - before).abs() < 0.01, "{shared:?}");
        }
    }

    /// Match UT4 sends the DPI box's value only to name the turn: one out of
    /// range (the box is not on that way's screen) neither stops the change
    /// nor is remembered.
    #[test]
    fn match_ut4_ignores_a_dpi_out_of_range() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let target = Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi: Some(50),
        };
        let p = preview(&state_file, target, KEEP).unwrap();
        assert_eq!(p.refused, None);
        assert_eq!(p.after.unwrap().dpi, None);
        let msg = set_mouse(&state_file, target, KEEP, None, |_| false).unwrap();
        assert_eq!(
            msg,
            "Sensitivity set to 1.248845: the same turn as in UT4, mouse speed 1, field of view 110."
        );
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("MouseSensitivity=1.248845\r\n"));
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, None);
    }
}
