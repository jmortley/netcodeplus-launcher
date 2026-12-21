//! The mouse values of an installed game's `User.ini` that decide how far
//! the view turns per mouse movement, and the edits that set the
//! sensitivity, the field of view and the two mouse speeds. The conversions
//! are [`crate::sens`]'s.
//!
//! Read from `User.ini` on every call, never remembered: players change
//! their field of view and bindings all the time.
//!
//! - `MouseSensitivity` and `DesiredFOV` of `[Engine.PlayerPawn]`. The game
//!   scales mouse turns by `DesiredFOV * 0.01111` (`PlayerPawn.PlayerInput`).
//!   A missing `DesiredFOV` is refused, never assumed.
//! - `DefaultFOV` of the same section: the game sets `DesiredFOV` to it when
//!   the player spawns (`PlayerPawn.PostBeginPlay`), so a file where the two
//!   differ is refused. A missing `DefaultFOV` is refused too: the game then
//!   spawns with its built-in field of view (99 in the 469d SDK), not the
//!   file's `DesiredFOV`. The game writes the key when it closes.
//! - `FOVFix` of the same section: with any value but 0 ("Hor+"), the game
//!   recomputes `DesiredFOV` from `DesiredNarrowFOV` and the window's shape
//!   whenever the window size changes, so the file's value need not be the
//!   one in play. Refused. A missing `FOVFix` is the class default 2 (469f
//!   SDK `PlayerPawn.uc` defaultproperties), so it is refused too.
//! - The `Speed=` of the `Axis aMouseX` command bound to `MouseX` in
//!   `[Engine.Input]`. The engine's default for a missing `Speed=` is in its
//!   native code, which is not public, so a binding without one is refused.
//!   `MouseY`'s speed only tilts the view up and down; it is read to tell the
//!   player when it differs.
//! - Either speed is changed only by [`speed_edit`], which rewrites the
//!   number of that one `Speed=` and nothing else of the binding, and
//!   refuses a binding it can't rewrite that way.
//!
//! Some settings change the turn in ways the cm/360 formula does not model
//! ([`inexact`]); the turn is then still worked out, and shown as
//! approximate with the reason. They are not refused: the sensitivity is
//! still the base of the turn, and the player may want them.

use std::io;
use std::ops::Range;
use std::path::Path;

use thiserror::Error;

use super::ini::IniDoc;
use super::preset::SettingsFile;
use super::tune::{self, Edit, GameSettings, When};
use crate::sens::{self, SensError};

/// The player's own settings section.
const PLAYER_PAWN: &str = "Engine.PlayerPawn";

/// The key bindings section.
const INPUT: &str = "Engine.Input";

/// The key the sensitivity is written to.
const SENSITIVITY: &str = "MouseSensitivity";

/// The keys of [`PLAYER_PAWN`] that hold the field of view. The game's own
/// `fov` command (`PlayerPawn.SetDesiredFOV`) sets all three to one value
/// when `FOVFix` is 0, which [`Ut99Mouse::read`] requires.
const FOV_KEYS: [&str; 3] = ["DesiredFOV", "DefaultFOV", "DesiredNarrowFOV"];

/// Why `User.ini`'s mouse values give no turn distance. The messages are for
/// the player.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum MouseError {
    /// A key the turn depends on is missing.
    #[error("Your User.ini has no {key}. Start the game once, close it, then try again.")]
    Missing {
        /// The key.
        key: &'static str,
    },

    /// A value is not a number.
    #[error("{key}={value} in your User.ini isn't a number.")]
    NotANumber {
        /// The key.
        key: &'static str,
        /// The value as written.
        value: String,
    },

    /// `DesiredFOV` and `DefaultFOV` differ.
    #[error("Your User.ini holds two fields of view ({desired} and {default}). Set your field of view in the game, close it, then try again.")]
    FovDisagrees {
        /// `DesiredFOV`.
        desired: f64,
        /// `DefaultFOV`.
        default: f64,
    },

    /// `FOVFix` is not 0.
    #[error(
        "Your field of view mode is Hor+. Set it to Stretch in the game's video menu to use this."
    )]
    HorPlus,

    /// `MouseX` does not turn the view with exactly one `Axis aMouseX`.
    #[error("Your mouse's left and right movement isn't bound to turning the usual way (MouseX={binding}).")]
    NoTurnBinding {
        /// The `MouseX` binding as written.
        binding: String,
    },

    /// The `Axis aMouseX` command has no `Speed=`.
    #[error(
        "Your mouse binding MouseX={binding} has no Speed= value, so the turn can't be worked out."
    )]
    NoSpeed {
        /// The `MouseX` binding as written.
        binding: String,
    },

    /// A speed to set, but its line as written is not exactly one `Axis`
    /// command for the axis with a readable `Speed=`.
    #[error("Your mouse binding {key}={binding} isn't the usual one with a single Speed= value, so the launcher can't change its speed.")]
    SpeedNotSettable {
        /// `MouseX` or `MouseY`.
        key: &'static str,
        /// The binding as the game reads it.
        binding: String,
    },

    /// A speed to set, but its binding is written more than once.
    #[error("Your User.ini has {key} more than once, so the launcher can't change its speed.")]
    Repeated {
        /// `MouseX` or `MouseY`.
        key: &'static str,
    },

    /// A value is outside what the conversions take.
    #[error("{0}")]
    Range(#[from] SensError),
}

/// What decides the turn in an installed game's `User.ini`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ut99Mouse {
    /// `MouseSensitivity`; `None` when the file has none (the game then uses
    /// its own default until one is written).
    pub sensitivity: Option<f64>,
    /// `DesiredFOV`, the field of view the mouse scaling uses.
    pub fov: f64,
    /// Mouse speed: `Speed=` of the `Axis aMouseX` binding ([`turn_speed`]).
    pub turn_speed: f64,
    /// `Speed=` of the `Axis aMouseY` binding, when it has one
    /// ([`look_speed`]). Negative when up and down are inverted this way.
    pub look_speed: Option<f64>,
}

impl Ut99Mouse {
    /// Read from a parsed `User.ini`.
    ///
    /// # Errors
    ///
    /// [`MouseError`] when the file does not say how far the view turns (see
    /// the module documentation).
    pub fn read(doc: &IniDoc) -> Result<Self, MouseError> {
        let number = |section: &str, key: &'static str| -> Result<Option<f64>, MouseError> {
            doc.get(section, key)
                .map(|v| {
                    let v = v.trim_ascii();
                    v.parse::<f64>().map_err(|_| MouseError::NotANumber {
                        key,
                        value: v.to_string(),
                    })
                })
                .transpose()
        };
        if number(PLAYER_PAWN, "FOVFix")? != Some(0.0) {
            return Err(MouseError::HorPlus);
        }
        let fov =
            number(PLAYER_PAWN, "DesiredFOV")?.ok_or(MouseError::Missing { key: "DesiredFOV" })?;
        let default =
            number(PLAYER_PAWN, "DefaultFOV")?.ok_or(MouseError::Missing { key: "DefaultFOV" })?;
        // Both are written with six decimals.
        if (default - fov).abs() > 0.000_001 {
            return Err(MouseError::FovDisagrees {
                desired: fov,
                default,
            });
        }
        let fov = sens::Quantity::Fov.check(fov)?;
        let turn_speed = turn_speed(doc)?;
        let look_speed = look_speed(doc);
        Ok(Self {
            sensitivity: number(PLAYER_PAWN, SENSITIVITY)?,
            fov,
            turn_speed,
            look_speed,
        })
    }

    /// Read the `User.ini` in the folder `system`.
    ///
    /// # Errors
    ///
    /// The I/O error reading it, or [`Self::read`]'s.
    pub fn load(system: &Path) -> io::Result<Result<Self, MouseError>> {
        let doc = IniDoc::load(&system.join(SettingsFile::User.name()))?;
        Ok(Self::read(&doc))
    }

    /// The current cm/360 at `dpi`; `None` without a `MouseSensitivity`.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn cm360(&self, dpi: f64) -> Result<Option<f64>, SensError> {
        self.sensitivity
            .map(|s| sens::ut99_cm360(s, dpi, self.fov, self.turn_speed))
            .transpose()
    }

    /// The cm/360 at `dpi` of up and down (pitch, scaled like the turn but by
    /// `MouseY`'s speed): `None` without a `MouseSensitivity` or a `MouseY`
    /// speed. Inverted (negative) speeds count by their size.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn look_cm360(&self, dpi: f64) -> Result<Option<f64>, SensError> {
        match (self.sensitivity, self.look_speed) {
            (Some(s), Some(look)) => sens::ut99_cm360(s, dpi, self.fov, look.abs()).map(Some),
            _ => Ok(None),
        }
    }

    /// The `MouseSensitivity` that gives `cm360` at `dpi`.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn sensitivity_for(&self, cm360: f64, dpi: f64) -> Result<f64, SensError> {
        sens::ut99_sensitivity(cm360, dpi, self.fov, self.turn_speed)
    }

    /// The `MouseSensitivity` that turns as far per mouse movement as UT4
    /// menu sensitivity `ut4_sensitivity` at UT4 field of view `ut4_fov`.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn sensitivity_from_ut4(
        &self,
        ut4_sensitivity: f64,
        ut4_fov: f64,
    ) -> Result<f64, SensError> {
        sens::ut4_to_ut99(ut4_sensitivity, ut4_fov, self.fov, self.turn_speed)
    }

    /// `MouseY` has a speed of its own that differs from `MouseX`'s in size,
    /// so up and down turn at another rate than left and right. (Only its
    /// sign differing means inverted, not a different rate.)
    #[must_use]
    pub fn look_speed_differs(&self) -> bool {
        self.look_speed
            .is_some_and(|v| v.abs() != self.turn_speed.abs())
    }

    /// Writing `sensitivity` changes nothing: the file already holds that
    /// value to the six decimals the game keeps.
    #[must_use]
    pub fn holds(&self, sensitivity: f64) -> bool {
        self.sensitivity.is_some_and(|s| {
            sens::ut99_sensitivity_text(s) == sens::ut99_sensitivity_text(sensitivity)
        })
    }
}

/// The mouse speed: the `Speed=` of the one `Axis aMouseX` command bound to
/// `MouseX` in `[Engine.Input]` (section, key, `Axis`, `aMouseX` and `Speed=`
/// with ASCII case ignored; commands separated by `|`).
///
/// # Errors
///
/// [`MouseError::Missing`] without a `MouseX` key, [`MouseError::NoSpeed`]
/// for an `Axis aMouseX` without a readable `Speed=` (the engine's default
/// for that is in its native code, which is not public),
/// [`MouseError::NoTurnBinding`] for none or several `Axis aMouseX`, and
/// [`MouseError::Range`] for a speed outside
/// [`sens::Quantity::AxisSpeed`]'s range (0 and negative included).
pub fn turn_speed(doc: &IniDoc) -> Result<f64, MouseError> {
    let binding = doc
        .get(INPUT, "MouseX")
        .ok_or(MouseError::Missing { key: "MouseX" })?
        .trim_ascii();
    match axis_speed(binding, "aMouseX") {
        AxisSpeed::Speed { value, .. } => Ok(sens::Quantity::AxisSpeed.check(value)?),
        AxisSpeed::NoSpeed => Err(MouseError::NoSpeed {
            binding: binding.to_string(),
        }),
        AxisSpeed::NotOnce => Err(MouseError::NoTurnBinding {
            binding: binding.to_string(),
        }),
    }
}

/// The up and down speed: the `Speed=` of the one `Axis aMouseY` command
/// bound to `MouseY` in `[Engine.Input]`; `None` when there is none.
#[must_use]
pub fn look_speed(doc: &IniDoc) -> Option<f64> {
    match axis_speed(doc.get(INPUT, "MouseY")?, "aMouseY") {
        AxisSpeed::Speed { value, .. } => Some(value),
        AxisSpeed::NoSpeed | AxisSpeed::NotOnce => None,
    }
}

/// What a binding says about one axis.
enum AxisSpeed {
    /// One `Axis <name>` command, with this `Speed=` whose number is the
    /// bytes `at` of the binding.
    Speed { value: f64, at: Range<usize> },
    /// One `Axis <name>` command, without a readable `Speed=`.
    NoSpeed,
    /// None, or more than one.
    NotOnce,
}

/// The pieces of `text` between single `sep` bytes, each with where it
/// starts in `text`, counting from `start`.
fn pieces(
    text: &str,
    start: usize,
    sep: impl Fn(char) -> bool,
) -> impl Iterator<Item = (usize, &str)> {
    text.split(sep).scan(start, |at, piece| {
        let here = *at;
        // Every separator is one ASCII byte.
        *at += piece.len() + 1;
        Some((here, piece))
    })
}

/// The `Speed=` of the `Axis <axis>` command in `binding`, whose commands are
/// separated by `|` (ASCII case ignored, as the engine does).
fn axis_speed(binding: &str, axis: &str) -> AxisSpeed {
    let mut found = pieces(binding, 0, |c| c == '|').filter_map(|(start, command)| {
        let mut words =
            pieces(command, start, |c| c.is_ascii_whitespace()).filter(|(_, w)| !w.is_empty());
        let is_axis = words
            .next()
            .is_some_and(|(_, w)| w.eq_ignore_ascii_case("Axis"))
            && words
                .next()
                .is_some_and(|(_, w)| w.eq_ignore_ascii_case(axis));
        is_axis.then(|| {
            words
                .find_map(|(at, w)| {
                    w.get(..6)
                        .filter(|p| p.eq_ignore_ascii_case("Speed="))
                        .map(|_| (w[6..].parse::<f64>(), at + 6..at + w.len()))
                })
                .and_then(|(value, at)| value.ok().map(|value| (value, at)))
        })
    });
    match (found.next(), found.next()) {
        (Some(Some((value, at))), None) => AxisSpeed::Speed { value, at },
        (Some(None), None) => AxisSpeed::NoSpeed,
        _ => AxisSpeed::NotOnce,
    }
}

/// One of the two mouse axes whose speed [`speed_edit`] sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAxis {
    /// Left and right: `MouseX`, `Axis aMouseX`.
    LeftRight,
    /// Up and down: `MouseY`, `Axis aMouseY`.
    UpDown,
}

impl MouseAxis {
    /// The key of `[Engine.Input]` and the axis command bound to it.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::LeftRight => ("MouseX", "aMouseX"),
            Self::UpDown => ("MouseY", "aMouseY"),
        }
    }
}

/// A mouse speed as the launcher writes it: at most six decimals, without
/// trailing zeros (`1`, `0.8`, `-0.6`).
#[must_use]
pub fn speed_text(speed: f64) -> String {
    let text = format!("{speed:.6}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    match text {
        "-0" => "0".to_string(),
        t => t.to_string(),
    }
}

/// The edit that sets the `Speed=` of `axis`'s binding in `[Engine.Input]`
/// of the parsed `User.ini` `doc` to `speed` ([`speed_text`]), for
/// [`super::tune::apply`]. Only the number after that one `Speed=` changes:
/// the rest of the line, every other command of the binding and every other
/// line stay byte for byte.
///
/// # Errors
///
/// [`MouseError::Missing`] without the key, [`MouseError::Repeated`] when
/// the section holds the key more than once (setting one would remove the
/// others), and [`MouseError::SpeedNotSettable`] when the line as written
/// is not exactly one `Axis` command for the axis with a readable `Speed=`.
pub fn speed_edit(doc: &IniDoc, axis: MouseAxis, speed: f64) -> Result<Edit<'static>, MouseError> {
    let (key, command) = axis.names();
    let mut lines = doc
        .entries(INPUT)
        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v);
    let raw = match (lines.next(), lines.next()) {
        (None, _) => return Err(MouseError::Missing { key }),
        (Some(_), Some(_)) => return Err(MouseError::Repeated { key }),
        (Some(raw), None) => raw,
    };
    // Read from the bytes as written, so the span points into them; the
    // quotes the game would strip from around a value stay where they are.
    match axis_speed(raw, command) {
        AxisSpeed::Speed { at, .. } => Ok(Edit {
            file: SettingsFile::User,
            section: INPUT,
            when: When::Always,
            key,
            value: format!(
                "{}{}{}",
                &raw[..at.start],
                speed_text(speed),
                &raw[at.end..]
            ),
        }),
        AxisSpeed::NoSpeed | AxisSpeed::NotOnce => Err(MouseError::SpeedNotSettable {
            key,
            binding: doc.get(INPUT, key).unwrap_or(raw).to_string(),
        }),
    }
}

/// The edit that writes `sensitivity` as `MouseSensitivity` into
/// `[Engine.PlayerPawn]` of `User.ini`, with the game's six decimals, for
/// [`super::tune::apply`]. Only that one line changes.
#[must_use]
pub fn sensitivity_edit(sensitivity: f64) -> Edit<'static> {
    Edit {
        file: SettingsFile::User,
        section: PLAYER_PAWN,
        when: When::Always,
        key: SENSITIVITY,
        value: sens::ut99_sensitivity_text(sensitivity),
    }
}

/// A field of view as the game writes it: six decimals.
#[must_use]
pub fn fov_text(fov: f64) -> String {
    format!("{fov:.6}")
}

/// The edits that write `fov` into `DesiredFOV`, `DefaultFOV` and
/// `DesiredNarrowFOV` of `[Engine.PlayerPawn]` of `User.ini`, with the
/// game's six decimals, as the game's own `fov` command sets them. A missing
/// key of the three is added to the section; nothing else changes.
#[must_use]
pub fn fov_edits(fov: f64) -> [Edit<'static>; 3] {
    FOV_KEYS.map(|key| Edit {
        file: SettingsFile::User,
        section: PLAYER_PAWN,
        when: When::Always,
        key,
        value: fov_text(fov),
    })
}

/// Why a worked-out turn is only approximate. The messages are for the
/// player, one sentence each.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Inexact {
    /// `bNoMouseSmoothing` of `[Engine.PlayerPawn]` is not on. The game then
    /// averages each mouse movement with the one before and drops what is
    /// left over when the mouse stops (`PlayerPawn.PlayerInput`), so the turn
    /// is not a fixed amount per count. Missing is the class default, on.
    #[error("Mouse smoothing is not turned off in your User.ini (bNoMouseSmoothing={value}), so your real turn can be a little different.")]
    Smoothing {
        /// The value as written.
        value: String,
    },

    /// The acceleration of the mouse input in use is not off.
    #[error("Mouse acceleration is not turned off in your UnrealTournament.ini ({key}={value}), so your real turn can change with how fast you move the mouse.")]
    Acceleration {
        /// The key.
        key: &'static str,
        /// The value as written.
        value: String,
    },

    /// The game reads the desktop's pointer, whose speed and acceleration
    /// are set outside the game's files.
    #[error("Your game reads the mouse through your desktop's pointer ({key}={value} in UnrealTournament.ini), so its pointer speed and acceleration change your real turn.")]
    Pointer {
        /// The key.
        key: &'static str,
        /// The value as written.
        value: String,
    },

    /// A key that decides how the game reads the mouse is missing or not
    /// `True` or `False`. Its built-in value is in the engine's native code,
    /// which is not public.
    #[error("Your UnrealTournament.ini has no readable {key}, so the launcher can't tell whether mouse acceleration changes your real turn.")]
    InputUnknown {
        /// The key.
        key: &'static str,
    },

    /// `UnrealTournament.ini` can't be read.
    #[error("Your UnrealTournament.ini can't be read, so the launcher can't tell whether mouse acceleration changes your real turn.")]
    GameIniUnreadable,
}

/// What makes the turn of `user` (the parsed `User.ini` in the folder
/// `system`) only approximate, reading `UnrealTournament.ini` from `system`
/// now. Empty when the cm/360 formula is the whole story.
#[must_use]
pub fn inexact(system: &Path, user: &IniDoc) -> Vec<Inexact> {
    let game = IniDoc::load(&system.join(SettingsFile::UnrealTournament.name())).ok();
    inexact_in(user, game.as_ref())
}

/// [`inexact`] for parsed files; `game` is `None` when
/// `UnrealTournament.ini` can't be read.
///
/// - Smoothing: only `bNoMouseSmoothing` counts; with it on, the game skips
///   all smoothing, `bMaxMouseSmoothing` included.
/// - Input, in the client section the game reads
///   ([`GameSettings::client_section`]). Windows: raw input
///   (`UseRawHIDInput`) with `RawEnhancedPointerPrecision`, else DirectInput
///   (`UseDirectInput`) with `DirectEnhancedPointerPrecision`, else the
///   desktop's pointer. SDL: `MouseInputMode` other than
///   `SDL3_INPUT_RawInput` reads the desktop's pointer.
fn inexact_in(user: &IniDoc, game: Option<&IniDoc>) -> Vec<Inexact> {
    let mut found = Vec::new();
    if let Some(value) = user.get(PLAYER_PAWN, "bNoMouseSmoothing") {
        if config_bool(value) != Some(true) {
            found.push(Inexact::Smoothing {
                value: value.trim_ascii().to_string(),
            });
        }
    }
    let Some(game) = game else {
        found.push(Inexact::GameIniUnreadable);
        return found;
    };
    let section = GameSettings::read(game).client_section();
    let value = |key| game.get(section, key).map(|v| v.trim_ascii().to_string());
    let switch = |key: &'static str| match value(key) {
        Some(v) => config_bool(&v)
            .map(|on| (on, v))
            .ok_or(Inexact::InputUnknown { key }),
        None => Err(Inexact::InputUnknown { key }),
    };
    let input = if section == tune::SDL_CLIENT {
        match value("MouseInputMode") {
            None => Some(Inexact::InputUnknown {
                key: "MouseInputMode",
            }),
            Some(v) if v.eq_ignore_ascii_case("SDL3_INPUT_RawInput") => None,
            Some(v) => Some(Inexact::Pointer {
                key: "MouseInputMode",
                value: v,
            }),
        }
    } else {
        let accel = |key: &'static str| match switch(key) {
            Ok((false, _)) => None,
            Ok((true, value)) => Some(Inexact::Acceleration { key, value }),
            Err(e) => Some(e),
        };
        match switch("UseRawHIDInput") {
            Err(e) => Some(e),
            Ok((true, _)) => accel("RawEnhancedPointerPrecision"),
            Ok((false, raw)) => match switch("UseDirectInput") {
                Err(e) => Some(e),
                Ok((true, _)) => accel("DirectEnhancedPointerPrecision"),
                Ok((false, _)) => Some(Inexact::Pointer {
                    key: "UseRawHIDInput",
                    value: raw,
                }),
            },
        }
    };
    found.extend(input);
    found
}

/// A config `bool` as the engine reads one (ASCII case ignored); `None` for
/// anything else.
fn config_bool(value: &str) -> Option<bool> {
    let v = value.trim_ascii();
    ["True", "Yes", "On", "1"]
        .iter()
        .any(|w| v.eq_ignore_ascii_case(w))
        .then_some(true)
        .or_else(|| {
            ["False", "No", "Off", "0"]
                .iter()
                .any(|w| v.eq_ignore_ascii_case(w))
                .then_some(false)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ut99::tune;

    /// Cut from a launcher-made install's `User.ini` (CRLF, sections in the
    /// game's order), with the values a `ut-sens` helper script wrote.
    const USER_INI: &str = "[DefaultPlayer]\r\nName=Player\r\nClass=BotPack.TMale1\r\nteam=255\r\n\r\n[Engine.Input]\r\nAlt=\r\nLeftMouse=Fire\r\nRightMouse=Jump\r\nMiddleMouse=\r\nRightBracket=InventoryNext\r\nMouseX=Axis aMouseX Speed=1\r\nMouseY=Axis aMouseY Speed=1\r\nMouseW=\r\nMouseWheelDown=NextWeapon\r\nMouseWheelUp=PrevWeapon\r\n\r\n[Engine.PlayerPawn]\r\nWeaponPriority[0]=None\r\nbMaxMouseSmoothing=False\r\nbNoMouseSmoothing=True\r\nDodgeClickTime=0.230000\r\nBob=0.000000\r\nDesiredFOV=101.000000\r\nDefaultFOV=101.000000\r\nMyAutoAim=1.000000\r\nbAlwaysMouseLook=True\r\nMouseSensitivity=1.360128\r\nWeaponPriority[20]=None\r\nFOVFix=0\r\nWeaponFOVScale=0.670000\r\nDesiredNarrowFOV=101.000000\r\n\r\n[Engine.HUD]\r\nHudMode=0\r\n";

    fn read(ini: &str) -> Result<Ut99Mouse, MouseError> {
        Ut99Mouse::read(&IniDoc::parse(ini.as_bytes()))
    }

    fn close(a: f64, b: f64, rel: f64) -> bool {
        ((a - b) / b).abs() <= rel
    }

    // Parity with the ut-sens script: its own target written back.
    #[test]
    fn reads_the_turn_the_helper_script_wrote() {
        let m = read(USER_INI).unwrap();
        assert_eq!(m.sensitivity, Some(1.360_128));
        assert_eq!((m.fov, m.turn_speed, m.look_speed), (101.0, 1.0, Some(1.0)));
        assert!(close(m.cm360(1600.0).unwrap().unwrap(), 44.38, 0.0025));
        assert!(m.holds(m.sensitivity_for(44.38, 1600.0).unwrap()));
        assert!(!m.look_speed_differs());
    }

    #[test]
    fn the_written_value_follows_the_file_s_field_of_view() {
        let at = |fov: &str| {
            let m = read(&USER_INI.replace("FOV=101.000000", &format!("FOV={fov}"))).unwrap();
            sens::ut99_sensitivity_text(m.sensitivity_for(37.0, 800.0).unwrap())
        };
        // 37 cm/360 at 800 DPI and speed 1. FOV 90 is the pair sens.alde.dev's
        // own `Ne` gives (3.661627); the others scale with 90 / FOV.
        assert_eq!(at("90.000000"), "3.661627");
        assert_eq!(at("106.000000"), "3.108929");
        assert_eq!(at("110.000000"), "2.995877");
    }

    #[test]
    fn a_different_up_down_speed_is_reported_and_only_left_right_counts() {
        let m = read(&USER_INI.replace("aMouseY Speed=1", "aMouseY Speed=0.8")).unwrap();
        assert_eq!(m.turn_speed, 1.0);
        assert_eq!(m.look_speed, Some(0.8));
        assert!(m.look_speed_differs());
        let fast = read(&USER_INI.replace("aMouseX Speed=1", "aMouseX Speed=2.0")).unwrap();
        assert!(fast.look_speed_differs());
        assert!(close(
            fast.sensitivity_for(30.0, 800.0).unwrap() * 2.0,
            m.sensitivity_for(30.0, 800.0).unwrap(),
            1e-12
        ));
    }

    #[test]
    fn bindings_are_read_as_the_engine_splits_them() {
        let speed = |b: &str| match axis_speed(b, "aMouseX") {
            AxisSpeed::Speed { value, .. } => Ok(value),
            AxisSpeed::NoSpeed => Err("no speed"),
            AxisSpeed::NotOnce => Err("not once"),
        };
        assert_eq!(speed("Axis aMouseX Speed=1.0"), Ok(1.0));
        assert_eq!(speed("axis AMOUSEX speed=6"), Ok(6.0));
        assert_eq!(speed("Count bXAxis | Axis aMouseX Speed=2.0"), Ok(2.0));
        assert_eq!(speed("Axis aMouseX"), Err("no speed"));
        assert_eq!(speed("Axis aMouseX Speed=fast"), Err("no speed"));
        assert_eq!(speed(""), Err("not once"));
        assert_eq!(speed("Axis aStrafe Speed=1"), Err("not once"));
        assert_eq!(
            speed("Axis aMouseX Speed=1 | Axis aMouseX Speed=1"),
            Err("not once")
        );
    }

    /// `ini` after [`speed_edit`] of `axis` to `speed`, written as
    /// [`tune::apply_in_build`] writes it; the edit's error otherwise.
    fn with_speed(ini: &str, axis: MouseAxis, speed: f64) -> Result<String, MouseError> {
        let edit = speed_edit(&IniDoc::parse(ini.as_bytes()), axis, speed)?;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("User.ini"), ini).unwrap();
        tune::apply_in_build(dir.path(), &[edit]).unwrap();
        Ok(std::fs::read_to_string(dir.path().join("User.ini")).unwrap())
    }

    #[test]
    fn a_speed_edit_changes_only_that_speed_s_number() {
        assert_eq!(
            with_speed(USER_INI, MouseAxis::LeftRight, 2.5).unwrap(),
            USER_INI.replace("aMouseX Speed=1", "aMouseX Speed=2.5")
        );
        assert_eq!(
            with_speed(USER_INI, MouseAxis::UpDown, -0.6).unwrap(),
            USER_INI.replace("aMouseY Speed=1", "aMouseY Speed=-0.6")
        );
        // Other commands, the spelling, the blanks and what follows the
        // number stay as written.
        let busy = USER_INI.replace(
            "MouseX=Axis aMouseX Speed=1\r\n",
            "mousex=Count bXAxis |  axis AMOUSEX   speed=+6.000 Invert  \r\n",
        );
        assert_eq!(
            with_speed(&busy, MouseAxis::LeftRight, 1.25).unwrap(),
            busy.replace("speed=+6.000 ", "speed=1.25 ")
        );
        assert_eq!(speed_text(1.0), "1");
        assert_eq!(speed_text(0.123_456_7), "0.123457");
    }

    #[test]
    fn a_binding_a_speed_edit_can_not_rewrite_is_refused() {
        let cases = [
            (
                USER_INI.replace("MouseY=Axis aMouseY Speed=1\r\n", ""),
                MouseError::Missing { key: "MouseY" },
            ),
            (
                USER_INI.replace("MouseY=", "MouseY=Axis aMouseY Speed=1\r\nMouseY="),
                MouseError::Repeated { key: "MouseY" },
            ),
            (
                USER_INI.replace("aMouseY Speed=1", "aMouseY"),
                MouseError::SpeedNotSettable {
                    key: "MouseY",
                    binding: "Axis aMouseY".into(),
                },
            ),
            (
                USER_INI.replace("Axis aMouseY Speed=1", "\"Axis aMouseY Speed=1\""),
                MouseError::SpeedNotSettable {
                    key: "MouseY",
                    binding: "Axis aMouseY Speed=1".into(),
                },
            ),
            (
                USER_INI.replace("Axis aMouseY Speed=1", "Axis aLookUp Speed=1"),
                MouseError::SpeedNotSettable {
                    key: "MouseY",
                    binding: "Axis aLookUp Speed=1".into(),
                },
            ),
        ];
        for (ini, want) in cases {
            assert_eq!(with_speed(&ini, MouseAxis::UpDown, 2.0), Err(want));
        }
    }

    #[test]
    fn what_can_not_be_worked_out_is_refused() {
        let no_speed = USER_INI.replace("aMouseX Speed=1", "aMouseX");
        assert!(matches!(read(&no_speed), Err(MouseError::NoSpeed { .. })));
        let unbound = USER_INI.replace("MouseX=Axis aMouseX Speed=1", "MouseX=");
        assert!(matches!(
            read(&unbound),
            Err(MouseError::NoTurnBinding { .. })
        ));
        let no_fov = USER_INI.replace("DesiredFOV=101.000000\r\n", "");
        assert_eq!(
            read(&no_fov),
            Err(MouseError::Missing { key: "DesiredFOV" })
        );
        let split = USER_INI.replace("DefaultFOV=101.000000", "DefaultFOV=106.000000");
        assert!(matches!(read(&split), Err(MouseError::FovDisagrees { .. })));
        let text = USER_INI.replace("DesiredFOV=101.000000", "DesiredFOV=wide");
        assert!(matches!(
            read(&text),
            Err(MouseError::NotANumber {
                key: "DesiredFOV",
                ..
            })
        ));
        let wide = USER_INI.replace(
            "DesiredFOV=101.000000\r\nDefaultFOV=101.000000",
            "DesiredFOV=200.000000\r\nDefaultFOV=200.000000",
        );
        assert!(matches!(read(&wide), Err(MouseError::Range(_))));
    }

    #[test]
    fn hor_plus_is_refused_and_so_is_a_missing_fovfix() {
        let hor = read(&USER_INI.replace("FOVFix=0", "FOVFix=2")).unwrap_err();
        assert_eq!(hor, MouseError::HorPlus);
        assert_eq!(
            hor.to_string(),
            "Your field of view mode is Hor+. Set it to Stretch in the game's video menu to use this."
        );
        assert_eq!(
            read(&USER_INI.replace("FOVFix=0\r\n", "")),
            Err(MouseError::HorPlus)
        );
    }

    #[test]
    fn no_sensitivity_yet_still_gives_the_new_one() {
        let m = read(&USER_INI.replace("MouseSensitivity=1.360128\r\n", "")).unwrap();
        assert_eq!(m.sensitivity, None);
        assert_eq!(m.cm360(800.0), Ok(None));
        assert!(!m.holds(1.0));
    }

    #[test]
    fn the_edit_changes_only_the_sensitivity_line() {
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("User.ini");
        let fov110 = USER_INI.replace("FOV=101.000000", "FOV=110.000000");
        std::fs::write(&ini, &fov110).unwrap();
        let m = Ut99Mouse::load(dir.path()).unwrap().unwrap();
        let new = m.sensitivity_for(44.38, 1600.0).unwrap();
        tune::apply_in_build(dir.path(), &[sensitivity_edit(new)]).unwrap();
        let text = sens::ut99_sensitivity_text(new);
        assert_eq!(text, "1.248845");
        assert_eq!(
            std::fs::read_to_string(&ini).unwrap(),
            fov110.replace(
                "MouseSensitivity=1.360128",
                &format!("MouseSensitivity={text}")
            )
        );
        let after = Ut99Mouse::load(dir.path()).unwrap().unwrap();
        assert!(close(after.cm360(1600.0).unwrap().unwrap(), 44.38, 1e-6));
        assert!(after.holds(new));
    }

    #[test]
    fn ut4_sensitivity_converts_without_a_dpi() {
        let m = read(USER_INI).unwrap();
        // UT4 0.5572519 at FOV 104 is 44.38 cm/360 at 1600 DPI
        // (sens.alde.dev's `ze`), the same as this file.
        let s = m.sensitivity_from_ut4(0.557_251_9, 104.0).unwrap();
        assert!(m.holds(s));
    }

    /// Lines copied from the 469f RC7 patch's own `System/DefUser.ini` (the
    /// file the game makes `User.ini` from; LF, as shipped): the mouse
    /// bindings with their neighbours and the whole `[Engine.PlayerPawn]`.
    /// The stock file has no `MouseSensitivity`, `DesiredFOV`, `DefaultFOV`
    /// or `FOVFix`: the game uses the class defaults (`PlayerPawn.uc`
    /// defaultproperties: 3, 90, 90 and 2) until it saves them.
    const STOCK_DEFUSER: &str = "[Engine.Input]\nAliases[2]=(Command=\"Axis aBaseY  Speed=+300.0\",Alias=MoveForward)\nAliases[3]=(Command=\"Axis aBaseY  Speed=-300.0\",Alias=MoveBackward)\nRightBracket=InventoryNext\nMouseX=Axis aMouseX Speed=6.0\nMouseY=Axis aMouseY Speed=6.0\nMouseW=\nNone=\nJoyV=Axis aLookUp speed=-3\n\n[Engine.PlayerPawn]\nWeaponPriority[0]=Translocator\nWeaponPriority[1]=ChainSaw\nWeaponPriority[2]=ImpactHammer\nWeaponPriority[3]=enforcer\nWeaponPriority[4]=doubleenforcer\nWeaponPriority[5]=ShockRifle\nWeaponPriority[6]=ut_biorifle\nWeaponPriority[7]=PulseGun\nWeaponPriority[8]=SniperRifle\nWeaponPriority[9]=ripper\nWeaponPriority[10]=minigun2\nWeaponPriority[11]=UT_FlakCannon\nWeaponPriority[12]=UT_Eightball\nWeaponPriority[13]=WarheadLauncher\nWeaponPriority[14]=None\nWeaponPriority[15]=None\nWeaponPriority[16]=None\nWeaponPriority[17]=None\nWeaponPriority[18]=None\nWeaponPriority[19]=None\nbMaxMouseSmoothing=False\nbNoMouseSmoothing=True\nDodgeClickTime=0.250000\n\n[Engine.HUD]\n";

    /// [`STOCK_DEFUSER`] after the game saved its class defaults, with the
    /// field of view mode switched to Stretch (`FOVFix=0`).
    fn stock_saved() -> String {
        STOCK_DEFUSER.replace(
            "DodgeClickTime=0.250000\n",
            "DodgeClickTime=0.250000\nDesiredFOV=90.000000\nDefaultFOV=90.000000\nMouseSensitivity=3.000000\nFOVFix=0\n",
        )
    }

    #[test]
    fn the_stock_file_s_mouse_speed_is_six() {
        let doc = IniDoc::parse(STOCK_DEFUSER.as_bytes());
        assert_eq!(turn_speed(&doc), Ok(6.0));
        assert_eq!(look_speed(&doc), Some(6.0));
        // As shipped, the field of view mode is the class default, Hor+.
        assert_eq!(read(STOCK_DEFUSER), Err(MouseError::HorPlus));
    }

    #[test]
    fn the_stock_values_give_their_turn_and_a_set_follows_speed_six() {
        let m = read(&stock_saved()).unwrap();
        assert_eq!(
            (m.sensitivity, m.fov, m.turn_speed, m.look_speed),
            (Some(3.0), 90.0, 6.0, Some(6.0))
        );
        assert!(!m.look_speed_differs());
        // Sensitivity 3, speed 6, FOV 90: 7.53 cm/360 at 800 DPI.
        assert!(close(m.cm360(800.0).unwrap().unwrap(), 7.526_679, 1e-6));
        assert_eq!(m.look_cm360(800.0), m.cm360(800.0));
        // sens.alde.dev's own `Ne` for 400 DPI, FOV 90, speed 6, 25 cm:
        // 1.806403. At speed 1 it would be six times that.
        let s = m.sensitivity_for(25.0, 400.0).unwrap();
        assert_eq!(sens::ut99_sensitivity_text(s), "1.806403");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("User.ini"), stock_saved()).unwrap();
        tune::apply_in_build(dir.path(), &[sensitivity_edit(s)]).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("User.ini")).unwrap(),
            stock_saved().replace("MouseSensitivity=3.000000", "MouseSensitivity=1.806403")
        );
    }

    #[test]
    fn old_files_spell_the_binding_in_many_ways() {
        for line in [
            "MouseX=Axis aMouseX Speed=6",
            "MouseX=Axis aMouseX speed=6.0",
            "MouseX=Axis aMouseX SPEED=+6.0",
            "MouseX=  Axis   aMouseX   Speed=6.0  ",
            "MouseX=Axis aMouseX Speed=6.0 | Something",
            "MouseX=Count bXAxis | Axis aMouseX Speed=6.0",
            "mousex=Axis aMouseX Speed=6.0",
            "MOUSEX=axis AMOUSEX Speed=6.0",
        ] {
            let ini = stock_saved().replace("MouseX=Axis aMouseX Speed=6.0", line);
            assert_eq!(read(&ini).map(|m| m.turn_speed), Ok(6.0), "{line}");
        }
        let lower = stock_saved().replace("[Engine.Input]", "[engine.input]");
        assert_eq!(read(&lower).map(|m| m.turn_speed), Ok(6.0));
    }

    #[test]
    fn a_binding_without_a_speed_is_refused_and_named() {
        let ini = stock_saved().replace("MouseX=Axis aMouseX Speed=6.0", "MouseX=Axis aMouseX");
        let err = read(&ini).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Your mouse binding MouseX=Axis aMouseX has no Speed= value, so the turn can't be worked out."
        );
        assert_eq!(turn_speed(&IniDoc::parse(ini.as_bytes())), Err(err));
    }

    #[test]
    fn up_and_down_follow_mouse_y_s_speed() {
        // Inverted by a negative speed: the same rate, not a different one.
        let inverted =
            read(&stock_saved().replace("aMouseY Speed=6.0", "aMouseY Speed=-6.0")).unwrap();
        assert!(!inverted.look_speed_differs());
        assert_eq!(inverted.look_cm360(800.0), inverted.cm360(800.0));
        // Slower up and down: a longer distance for a full turn.
        let slow = read(&stock_saved().replace("aMouseY Speed=6.0", "aMouseY Speed=4.8")).unwrap();
        assert!(slow.look_speed_differs());
        let (lr, ud) = (
            slow.cm360(800.0).unwrap().unwrap(),
            slow.look_cm360(800.0).unwrap().unwrap(),
        );
        assert!(close(ud, lr * 6.0 / 4.8, 1e-12));
        // No MouseY speed: nothing to say about up and down.
        let none =
            read(&stock_saved().replace("MouseY=Axis aMouseY Speed=6.0", "MouseY=")).unwrap();
        assert_eq!(none.look_cm360(800.0), Ok(None));
    }

    /// The game spawns with `DefaultFOV`, so without it the file's
    /// `DesiredFOV` is not the field of view in play: refused, with the way
    /// to get the key written.
    #[test]
    fn a_missing_default_fov_is_refused() {
        let err = read(&USER_INI.replace("DefaultFOV=101.000000\r\n", "")).unwrap_err();
        assert_eq!(err, MouseError::Missing { key: "DefaultFOV" });
        assert_eq!(
            err.to_string(),
            "Your User.ini has no DefaultFOV. Start the game once, close it, then try again."
        );
    }

    /// The input lines of the preset's `UnrealTournament.ini`: raw input
    /// without acceleration in both client sections, the Windows one in use.
    const GAME_INI: &str = "[Engine.Engine]\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n[WinDrv.WindowsClient]\r\nUseRawHIDInput=True\r\nUseDirectInput=False\r\nNoEnhancedPointerPrecision=True\r\nRawEnhancedPointerPrecision=False\r\nDirectEnhancedPointerPrecision=False\r\n\r\n[SDLDrv.SDLClient]\r\nMouseInputMode=SDL3_INPUT_RawInput\r\n";

    fn inexact_of(user: &str, game: Option<&str>) -> Vec<Inexact> {
        let game = game.map(|g| IniDoc::parse(g.as_bytes()));
        inexact_in(&IniDoc::parse(user.as_bytes()), game.as_ref())
    }

    #[test]
    fn the_preset_s_input_gives_an_exact_turn() {
        assert_eq!(inexact_of(USER_INI, Some(GAME_INI)), []);
        // A missing bNoMouseSmoothing is the class default, on; with it on,
        // the strongest smoothing mode is never reached.
        let no_key = USER_INI.replace("bNoMouseSmoothing=True\r\n", "");
        assert_eq!(inexact_of(&no_key, Some(GAME_INI)), []);
        let max_ignored = USER_INI.replace("bMaxMouseSmoothing=False", "bMaxMouseSmoothing=True");
        assert_eq!(inexact_of(&max_ignored, Some(GAME_INI)), []);
        // The Linux game's raw input.
        let sdl = GAME_INI.replace(
            "ViewportManager=WinDrv.WindowsClient",
            "ViewportManager=SDLDrv.SDLClient",
        );
        assert_eq!(inexact_of(USER_INI, Some(&sdl)), []);
    }

    #[test]
    fn mouse_smoothing_makes_the_turn_approximate() {
        let on = USER_INI.replace("bNoMouseSmoothing=True", "bNoMouseSmoothing=False");
        let found = inexact_of(&on, Some(GAME_INI));
        assert_eq!(
            found,
            [Inexact::Smoothing {
                value: "False".into()
            }]
        );
        assert_eq!(
            found[0].to_string(),
            "Mouse smoothing is not turned off in your User.ini (bNoMouseSmoothing=False), so your real turn can be a little different."
        );
        // The turn itself is still worked out.
        assert!(read(&on).is_ok());
    }

    #[test]
    fn acceleration_and_the_desktop_pointer_make_the_turn_approximate() {
        let one = |game: &str| {
            let found = inexact_of(USER_INI, Some(game));
            assert_eq!(found.len(), 1, "{found:?}");
            found.into_iter().next().unwrap()
        };
        let raw_accel = GAME_INI.replace(
            "RawEnhancedPointerPrecision=False",
            "RawEnhancedPointerPrecision=True",
        );
        let found = one(&raw_accel);
        assert_eq!(
            found,
            Inexact::Acceleration {
                key: "RawEnhancedPointerPrecision",
                value: "True".into()
            }
        );
        assert_eq!(
            found.to_string(),
            "Mouse acceleration is not turned off in your UnrealTournament.ini (RawEnhancedPointerPrecision=True), so your real turn can change with how fast you move the mouse."
        );
        // DirectInput's own acceleration counts only with raw input off.
        let direct = GAME_INI
            .replace("UseRawHIDInput=True", "UseRawHIDInput=False")
            .replace("UseDirectInput=False", "UseDirectInput=True");
        assert_eq!(inexact_of(USER_INI, Some(&direct)), []);
        assert_eq!(
            one(&direct.replace(
                "DirectEnhancedPointerPrecision=False",
                "DirectEnhancedPointerPrecision=True"
            )),
            Inexact::Acceleration {
                key: "DirectEnhancedPointerPrecision",
                value: "True".into()
            }
        );
        assert_eq!(
            inexact_of(
                USER_INI,
                Some(&raw_accel.replace("UseRawHIDInput=True", "UseRawHIDInput=False"))
            ),
            [Inexact::Pointer {
                key: "UseRawHIDInput",
                value: "False".into()
            }]
        );
        let pointer = one(&GAME_INI.replace("UseRawHIDInput=True", "UseRawHIDInput=False"));
        assert_eq!(
            pointer.to_string(),
            "Your game reads the mouse through your desktop's pointer (UseRawHIDInput=False in UnrealTournament.ini), so its pointer speed and acceleration change your real turn."
        );
        let sdl_desktop = GAME_INI
            .replace(
                "ViewportManager=WinDrv.WindowsClient",
                "ViewportManager=SDLDrv.SDLClient",
            )
            .replace("SDL3_INPUT_RawInput", "SDL3_INPUT_Standard");
        assert_eq!(
            one(&sdl_desktop),
            Inexact::Pointer {
                key: "MouseInputMode",
                value: "SDL3_INPUT_Standard".into()
            }
        );
    }

    #[test]
    fn unknown_input_settings_make_the_turn_approximate() {
        assert_eq!(
            inexact_of(
                USER_INI,
                Some(&GAME_INI.replace("UseRawHIDInput=True\r\n", ""))
            ),
            [Inexact::InputUnknown {
                key: "UseRawHIDInput"
            }]
        );
        assert_eq!(
            inexact_of(
                USER_INI,
                Some(&GAME_INI.replace(
                    "RawEnhancedPointerPrecision=False",
                    "RawEnhancedPointerPrecision=maybe"
                ))
            ),
            [Inexact::InputUnknown {
                key: "RawEnhancedPointerPrecision"
            }]
        );
        let found = inexact_of(USER_INI, None);
        assert_eq!(found, [Inexact::GameIniUnreadable]);
        assert_eq!(
            found[0].to_string(),
            "Your UnrealTournament.ini can't be read, so the launcher can't tell whether mouse acceleration changes your real turn."
        );
        // Read from the folder: a missing file is one that can't be read.
        let dir = tempfile::tempdir().unwrap();
        let user = IniDoc::parse(USER_INI.as_bytes());
        assert_eq!(inexact(dir.path(), &user), [Inexact::GameIniUnreadable]);
        std::fs::write(dir.path().join("UnrealTournament.ini"), GAME_INI).unwrap();
        assert_eq!(inexact(dir.path(), &user), []);
    }
}
