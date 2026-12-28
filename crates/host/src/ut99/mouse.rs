//! The mouse values of an installed game's `User.ini` that decide how far
//! the view turns per mouse movement, and the edits that set the
//! sensitivity, the field of view and the two mouse speeds. The conversions
//! are [`crate::sens`]'s.
//!
//! Read from `User.ini` (and, for the screen size, `UnrealTournament.ini`)
//! on every call, never remembered: players change their field of view,
//! screen size and bindings all the time.
//!
//! - `MouseSensitivity` and `DesiredFOV` of `[Engine.PlayerPawn]`. The game
//!   scales mouse turns by `DesiredFOV * 0.01111` (`PlayerPawn.PlayerInput`).
//!   A missing `DesiredFOV` is refused, never assumed.
//! - `DefaultFOV` of the same section: the game sets `DesiredFOV` to it when
//!   the player spawns (`PlayerPawn.PostBeginPlay`), so a file where the two
//!   differ is refused. A missing `DefaultFOV` is refused too: the game then
//!   spawns with its built-in field of view (99 in the 469d SDK), not the
//!   file's `DesiredFOV`. The game writes the key when it closes.
//! - `FOVFix` of the same section, the field of view mode ([`FovMode`]): 0
//!   is Stretch, any other value Hor+ (469f SDK `PlayerPawn.uc` 224-229). A
//!   missing `FOVFix` is the class default 2 (defaultproperties, 5802), so
//!   Hor+. In Hor+ the game works `DesiredFOV` out again from
//!   `DesiredNarrowFOV` (the 4:3 angle) and the size of the picture it draws
//!   on the first frame of every map (`PreRender`, 2471-2485, through
//!   `ApplyNarrowFOV`, 1970-2024), so the angle the turn uses is that one
//!   ([`hor_plus_fov`]) for the screen size `UnrealTournament.ini` gives
//!   ([`viewport`]); when it gives none, the file's `DesiredFOV` (what the
//!   game worked out last time), and the turn is approximate
//!   ([`Inexact::ScreenUnknown`]). A missing `DesiredNarrowFOV` in Hor+ is
//!   refused, never assumed.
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
//! ([`inexact_in`]); the turn is then still worked out, and shown as
//! approximate with the reason. They are not refused: the sensitivity is
//! still the base of the turn, and the player may want them.

use std::io;
use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};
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
/// `fov` command (`PlayerPawn.ApplyNarrowFOV`) sets all three to one value
/// in Stretch.
const FOV_KEYS: [&str; 3] = ["DesiredFOV", "DefaultFOV", "DesiredNarrowFOV"];

/// The field of view mode key.
const FOV_FIX: &str = "FOVFix";

/// The Hor+ weapon placement key, which the game's video menu sets with
/// `FOVFix` when it switches from Stretch to Hor+.
const WEAPON_FOV_SCALE: &str = "WeaponFOVScale";

/// The smallest field of view the game draws online, and the largest
/// number its `fov` command keeps: `PlayerPawn.ApplyNarrowFOV` (469f SDK
/// `PlayerPawn.uc` 2006-2017) takes a new angle online only when the angle
/// it draws is at least 80, and clamps the number typed (the 4:3 angle in
/// Hor+) to `MaxFOV`. A server's `MinFOV` is at most 80 and its `MaxFOV` at
/// least 130 (2009-2010), and a stock server sets exactly those
/// (`GameInfo.uc` defaultproperties `MinFOV=80`, `MaxFOV=130`). So the
/// launcher takes a number when the angle it draws is at least
/// [`MIN_DRAWN_FOV`] and the number itself is at most [`MAX_FOV`]
/// ([`fov_taken`]): in Stretch the number is the angle drawn, so that is 80
/// to 130; in Hor+ the 4:3 number may be below 80 when the screen is wider
/// than 4:3.
pub const MIN_DRAWN_FOV: f64 = 80.0;

/// See [`MIN_DRAWN_FOV`].
pub const MAX_FOV: f64 = 130.0;

/// The field of view mode, `FOVFix` of `[Engine.PlayerPawn]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FovMode {
    /// `FOVFix=0`: the number is the angle drawn across the screen.
    Stretch,
    /// `FOVFix` 1 or 2: the number is a 4:3 angle, drawn wider on a wider
    /// screen.
    HorPlus,
}

/// The size of the picture the game draws, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Screen {
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// Worked out from the desktop's size (a borderless window), not read
    /// from `UnrealTournament.ini` alone.
    pub from_desktop: bool,
}

impl Screen {
    /// A size read from `UnrealTournament.ini`.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            from_desktop: false,
        }
    }

    /// `Widen` of `PlayerPawn.ApplyNarrowFOV` (469f SDK `PlayerPawn.uc`
    /// 2001-2002), in the game's 32-bit floats; never below 1.
    #[allow(clippy::cast_precision_loss)]
    fn widen(self) -> f32 {
        (0.75_f32 * self.width as f32 / self.height as f32).max(1.0)
    }
}

/// The primary display's desktop size ([`super::pc::display`]); `None` off
/// Windows and when Windows can't say.
#[must_use]
pub fn desktop() -> Option<Screen> {
    super::pc::display().map(|d| Screen {
        width: d.width,
        height: d.height,
        from_desktop: true,
    })
}

/// The angle the game draws for the 4:3 angle `narrow` in Hor+ on `screen`:
/// `Atan(Tan(FClamp(F, 1, 179) * Pi / 360) * Widen) * 360 / Pi` (469f SDK
/// `PlayerPawn.uc` 2018-2020), each step in the game's 32-bit floats. With
/// no screen size `Widen` stays 1 and the angle is `narrow`, as the game
/// does when it can't tell the size (2001-2002).
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn hor_plus_fov(narrow: f64, screen: Option<Screen>) -> f64 {
    let widen = screen.map_or(1.0, Screen::widen);
    if widen <= 1.0 {
        return narrow;
    }
    let pi = std::f32::consts::PI;
    let half = (narrow as f32).clamp(1.0, 179.0) * pi / 360.0;
    let tan = f64::from(half).tan() as f32 * widen;
    f64::from(f64::from(tan).atan() as f32 * 360.0 / pi)
}

/// The 4:3 angle that Hor+ draws as `drawn` on `screen`, the inverse of
/// [`hor_plus_fov`], as the game works out `MinNarrowFOV` (469f SDK
/// `PlayerPawn.uc` 2015), in its 32-bit floats.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn narrow_fov(drawn: f64, screen: Screen) -> f64 {
    let widen = screen.widen();
    if widen <= 1.0 {
        return drawn;
    }
    let pi = std::f32::consts::PI;
    let half = drawn as f32 * pi / 360.0;
    let tan = f64::from(half).tan() as f32 / widen;
    f64::from(f64::from(tan).atan() as f32 * 360.0 / pi)
}

/// The angle the game draws for the number `menu` in `mode` on `screen`.
#[must_use]
pub fn drawn_fov(mode: FovMode, menu: f64, screen: Option<Screen>) -> f64 {
    match mode {
        FovMode::Stretch => menu,
        FovMode::HorPlus => hor_plus_fov(menu, screen),
    }
}

/// The game takes the number `menu` in `mode` on `screen` online as it is
/// ([`MIN_DRAWN_FOV`]). Without a screen size, Hor+ is held to the angle
/// drawn without widening, the game's own fallback.
#[must_use]
pub fn fov_taken(mode: FovMode, menu: f64, screen: Option<Screen>) -> bool {
    menu.is_finite() && menu <= MAX_FOV && drawn_fov(mode, menu, screen) >= MIN_DRAWN_FOV
}

/// The size of the picture the game opens with, from the parsed
/// `UnrealTournament.ini` `game` and, for a borderless window, the desktop's
/// size `desktop` (asked only then); `None` when they do not say it.
///
/// Only the Windows client is read (`[WinDrv.WindowsClient]`; the source of
/// the other clients is not public). The game opens fullscreen when
/// `StartupFullscreen` is on, at `FullscreenViewportX` by
/// `FullscreenViewportY`, else at `WindowedViewportX` by
/// `WindowedViewportY` (469f SDK `WinDrv/Src/WinViewport.cpp` 596, 2236-2240).
/// A borderless window is a window the size of the desktop
/// (`GetBorderlessSize`, 742-748: `GetDeviceCaps` `HORZRES`/`VERTRES` of
/// the screen's device context, which Windows answers for the primary
/// display; the window is placed at 0,0, 2578), and the game saves that
/// size as `WindowedViewportX`/`Y` when it switches to it (`SetScreenMode`,
/// 354-371, then 2773-2777). So with `StartupBorderless` on the size is
/// known only when the primary display's desktop size `desktop` is known and
/// matches the saved windowed size: when they differ the desktop changed
/// since and which one the game opens with is not certain. The engine's
/// default for a missing switch is in its native code, so a missing or
/// unreadable one is unknown too.
pub fn viewport(game: &IniDoc, desktop: impl FnOnce() -> Option<Screen>) -> Option<Screen> {
    let section = GameSettings::read(game).client_section();
    if section == tune::SDL_CLIENT {
        return None;
    }
    let switch = |key| game.get(section, key).and_then(config_bool);
    let size = |key| {
        game.get(section, key)
            .and_then(|v| v.trim_ascii().parse::<u32>().ok())
            .filter(|&n| n > 0)
    };
    if switch("StartupFullscreen")? {
        return Some(Screen::new(
            size("FullscreenViewportX")?,
            size("FullscreenViewportY")?,
        ));
    }
    let windowed = Screen::new(size("WindowedViewportX")?, size("WindowedViewportY")?);
    if !switch("StartupBorderless")? {
        return Some(windowed);
    }
    desktop().filter(|d| (d.width, d.height) == (windowed.width, windowed.height))
}

/// The field of view mode of the parsed `User.ini` `doc`.
///
/// # Errors
///
/// [`MouseError::NotANumber`] for an `FOVFix` that is not a number.
pub fn fov_mode(doc: &IniDoc) -> Result<FovMode, MouseError> {
    Ok(if number(doc, PLAYER_PAWN, FOV_FIX)? == Some(0.0) {
        FovMode::Stretch
    } else {
        FovMode::HorPlus
    })
}

/// `key` of `section` as a number; `None` when missing.
fn number(doc: &IniDoc, section: &str, key: &'static str) -> Result<Option<f64>, MouseError> {
    doc.get(section, key)
        .map(|v| {
            let v = v.trim_ascii();
            v.parse::<f64>().map_err(|_| MouseError::NotANumber {
                key,
                value: v.to_string(),
            })
        })
        .transpose()
}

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
    /// The field of view the game draws, which the mouse scaling uses
    /// (`DesiredFOV` in play): in Stretch the file's `DesiredFOV`, in Hor+
    /// the one the game works out at start ([`hor_plus_fov`]), or the file's
    /// `DesiredFOV` when the screen size is not known.
    pub fov: f64,
    /// The field of view mode.
    pub mode: FovMode,
    /// The number the game's video menu shows as the field of view
    /// (`UMenuVideoClientWindow.LoadFovSettings`, 469f SDK 760-773): in
    /// Stretch `DefaultFOV` (= [`Self::fov`]), in Hor+ `DesiredNarrowFOV`.
    pub menu_fov: f64,
    /// The size of the picture the game opens with ([`viewport`]); `None`
    /// when `UnrealTournament.ini` does not say it or can't be read.
    pub screen: Option<Screen>,
    /// Mouse speed: `Speed=` of the `Axis aMouseX` binding ([`turn_speed`]).
    pub turn_speed: f64,
    /// `Speed=` of the `Axis aMouseY` binding, when it has one
    /// ([`look_speed`]). Negative when up and down are inverted this way.
    pub look_speed: Option<f64>,
}

impl Ut99Mouse {
    /// Read from a parsed `User.ini`, with the parsed `UnrealTournament.ini`
    /// `game` for the screen size (`None` when it can't be read) and the
    /// desktop's size `desktop` for a borderless window ([`viewport`]).
    ///
    /// # Errors
    ///
    /// [`MouseError`] when the file does not say how far the view turns (see
    /// the module documentation).
    pub fn read(
        doc: &IniDoc,
        game: Option<&IniDoc>,
        desktop: impl FnOnce() -> Option<Screen>,
    ) -> Result<Self, MouseError> {
        let mode = fov_mode(doc)?;
        let screen = game.and_then(|g| viewport(g, desktop));
        let saved = || -> Result<f64, MouseError> {
            let fov = number(doc, PLAYER_PAWN, "DesiredFOV")?
                .ok_or(MouseError::Missing { key: "DesiredFOV" })?;
            let default = number(doc, PLAYER_PAWN, "DefaultFOV")?
                .ok_or(MouseError::Missing { key: "DefaultFOV" })?;
            // Both are written with six decimals.
            if (default - fov).abs() > 0.000_001 {
                return Err(MouseError::FovDisagrees {
                    desired: fov,
                    default,
                });
            }
            Ok(fov)
        };
        let (fov, menu_fov) = match mode {
            FovMode::Stretch => {
                let fov = saved()?;
                (fov, fov)
            }
            FovMode::HorPlus => {
                let narrow =
                    number(doc, PLAYER_PAWN, "DesiredNarrowFOV")?.ok_or(MouseError::Missing {
                        key: "DesiredNarrowFOV",
                    })?;
                // The game works the angle out again at start; the file's
                // DesiredFOV is only its last answer.
                let fov = match screen {
                    Some(_) => hor_plus_fov(narrow, screen),
                    None => saved()?,
                };
                (fov, narrow)
            }
        };
        let fov = sens::Quantity::Fov.check(fov)?;
        let turn_speed = turn_speed(doc)?;
        let look_speed = look_speed(doc);
        Ok(Self {
            sensitivity: number(doc, PLAYER_PAWN, SENSITIVITY)?,
            fov,
            mode,
            menu_fov,
            screen,
            turn_speed,
            look_speed,
        })
    }

    /// Read the `User.ini` in the folder `system`, with the
    /// `UnrealTournament.ini` beside it and this PC's desktop ([`desktop`])
    /// for the screen size.
    ///
    /// # Errors
    ///
    /// The I/O error reading `User.ini`, or [`Self::read`]'s.
    pub fn load(system: &Path) -> io::Result<Result<Self, MouseError>> {
        let doc = IniDoc::load(&system.join(SettingsFile::User.name()))?;
        let game = game_ini(system);
        Ok(Self::read(&doc, game.as_ref(), desktop))
    }

    /// The number the field of view box shows after a switch to `mode` that
    /// keeps the picture: in Hor+ the 4:3 angle drawn as [`Self::fov`], in
    /// Stretch the angle drawn. `None` when the modes differ and the screen
    /// size is not known: the picture can't be kept.
    #[must_use]
    pub fn menu_fov_in(&self, mode: FovMode) -> Option<f64> {
        if mode == self.mode {
            return Some(self.menu_fov);
        }
        let screen = self.screen?;
        Some(match mode {
            FovMode::Stretch => self.fov,
            FovMode::HorPlus => narrow_fov(self.fov, screen),
        })
    }

    /// These values with the field of view mode `mode` and the number
    /// `typed` in the field of view box (`None`: left as shown, so after a
    /// switch of mode the picture is kept, [`Self::menu_fov_in`]). In Hor+
    /// the angle drawn follows the 4:3 number on the screen; a number the
    /// file already holds keeps the angle as read. `None` for a switch with
    /// nothing typed when the screen size is not known: keeping the number
    /// would change the view, so the number has to be typed.
    #[must_use]
    pub fn with_fov(&self, mode: FovMode, typed: Option<f64>) -> Option<Self> {
        let menu_fov = match typed {
            Some(t) => t,
            None if mode == self.mode => return Some(*self),
            None => self.menu_fov_in(mode)?,
        };
        let same_number = mode == FovMode::HorPlus
            && mode == self.mode
            && fov_text(menu_fov) == fov_text(self.menu_fov);
        let fov = if typed.is_none() || same_number {
            self.fov
        } else {
            drawn_fov(mode, menu_fov, self.screen)
        };
        Some(Self {
            fov,
            mode,
            menu_fov,
            ..*self
        })
    }

    /// The field of view `to` changes the file's (`self`): another mode, or
    /// another number to the six decimals the game keeps.
    #[must_use]
    pub fn fov_changes_to(&self, to: &Self) -> bool {
        to.mode != self.mode || fov_text(to.menu_fov) != fov_text(self.menu_fov)
    }

    /// The edits that write the field of view mode and number of `to` over
    /// the file's (`self`); none when [`Self::fov_changes_to`] says it does
    /// not change. As the game's video menu does
    /// (`UMenuVideoClientWindow.FovSettingsChanged`, 469f SDK 776-797): to
    /// Stretch `FOVFix=0` and the three field of view keys at the number
    /// ([`fov_edits`]); to Hor+ from Stretch `FOVFix=2` and
    /// `WeaponFOVScale=0.670000` (a file already in Hor+ keeps both), then
    /// `DesiredNarrowFOV` at the 4:3 number and `DesiredFOV` and `DefaultFOV`
    /// at the angle drawn, as `ApplyNarrowFOV` leaves them (`PlayerPawn.uc`
    /// 2017-2022). A missing key is added; nothing else changes.
    #[must_use]
    pub fn fov_edits_to(&self, to: &Self) -> Vec<Edit<'static>> {
        let edit = |key, value| Edit {
            file: SettingsFile::User,
            section: PLAYER_PAWN,
            when: When::Always,
            key,
            value,
        };
        if !self.fov_changes_to(to) {
            return Vec::new();
        }
        let mut edits = Vec::new();
        match to.mode {
            FovMode::Stretch => {
                if self.mode != FovMode::Stretch {
                    edits.push(edit(FOV_FIX, "0".to_string()));
                }
                edits.extend(fov_edits(to.fov));
            }
            FovMode::HorPlus => {
                if self.mode == FovMode::Stretch {
                    edits.push(edit(FOV_FIX, "2".to_string()));
                    edits.push(edit(WEAPON_FOV_SCALE, fov_text(0.67)));
                }
                edits.push(edit("DesiredNarrowFOV", fov_text(to.menu_fov)));
                edits.push(edit("DesiredFOV", fov_text(to.fov)));
                edits.push(edit("DefaultFOV", fov_text(to.fov)));
            }
        }
        edits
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

    /// The `MouseSensitivity` that turns as far per mouse movement as UT2004
    /// `MouseSensitivity` `ut2004_sensitivity` at UT2004 field of view
    /// `ut2004_fov` and `MouseX` axis speed `ut2004_speed`.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn sensitivity_from_ut2004(
        &self,
        ut2004_sensitivity: f64,
        ut2004_fov: f64,
        ut2004_speed: f64,
    ) -> Result<f64, SensError> {
        sens::ut2004_to_ut99(
            ut2004_sensitivity,
            ut2004_fov,
            ut2004_speed,
            self.fov,
            self.turn_speed,
        )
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
/// game's six decimals, as the game's own `fov` command sets them in
/// Stretch. A missing key of the three is added to the section; nothing else
/// changes.
fn fov_edits(fov: f64) -> [Edit<'static>; 3] {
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

    /// Hor+, and `UnrealTournament.ini` does not say the size of the
    /// picture the game opens with ([`viewport`]), so the angle it draws is
    /// not known.
    #[error("Your UnrealTournament.ini doesn't say your screen size, so the launcher can't tell exactly how wide your Hor+ view is.")]
    ScreenUnknown,
}

/// The parsed `UnrealTournament.ini` in the folder `system`; `None` when it
/// can't be read.
#[must_use]
pub fn game_ini(system: &Path) -> Option<IniDoc> {
    IniDoc::load(&system.join(SettingsFile::UnrealTournament.name())).ok()
}

/// What makes the turn of `user` (the parsed `User.ini`) at the field of
/// view mode `mode` only approximate; `game` is the parsed
/// `UnrealTournament.ini`, `None` when it can't be read, and `screen` the
/// screen size worked out ([`viewport`]). Empty when the cm/360 formula is
/// the whole story.
///
/// - Smoothing: only `bNoMouseSmoothing` counts; with it on, the game skips
///   all smoothing, `bMaxMouseSmoothing` included.
/// - Input, in the client section the game reads
///   ([`GameSettings::client_section`]). Windows: raw input
///   (`UseRawHIDInput`) with `RawEnhancedPointerPrecision`, else DirectInput
///   (`UseDirectInput`) with `DirectEnhancedPointerPrecision`, else the
///   desktop's pointer. SDL: `MouseInputMode` other than
///   `SDL3_INPUT_RawInput` reads the desktop's pointer.
/// - Hor+ without a screen size ([`Inexact::ScreenUnknown`]).
#[must_use]
pub fn inexact_in(
    user: &IniDoc,
    game: Option<&IniDoc>,
    mode: FovMode,
    screen: Option<Screen>,
) -> Vec<Inexact> {
    let mut found = input_inexact(user, game);
    if mode == FovMode::HorPlus && screen.is_none() {
        found.push(Inexact::ScreenUnknown);
    }
    found
}

/// [`inexact_in`] without the screen size.
fn input_inexact(user: &IniDoc, game: Option<&IniDoc>) -> Vec<Inexact> {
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
        Ut99Mouse::read(&IniDoc::parse(ini.as_bytes()), None, || None)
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

    /// `GAME_INI` with the screen keys of a real `UnrealTournament.ini`:
    /// fullscreen at `width` by `height`, windowed at 1280 by 720.
    fn game_at(width: u32, height: u32) -> String {
        GAME_INI.replace(
            "[WinDrv.WindowsClient]\r\n",
            &format!("[WinDrv.WindowsClient]\r\nWindowedViewportX=1280\r\nWindowedViewportY=720\r\nFullscreenViewportX={width}\r\nFullscreenViewportY={height}\r\nStartupFullscreen=True\r\nStartupBorderless=False\r\n"),
        )
    }

    fn read_at(user: &str, game: &str) -> Result<Ut99Mouse, MouseError> {
        read_on(user, game, None)
    }

    /// [`read_at`] on a PC whose primary display's desktop is `desktop`.
    fn read_on(user: &str, game: &str, desktop: Option<Screen>) -> Result<Ut99Mouse, MouseError> {
        Ut99Mouse::read(
            &IniDoc::parse(user.as_bytes()),
            Some(&IniDoc::parse(game.as_bytes())),
            || desktop,
        )
    }

    /// [`game_at`] in a borderless window that the game saved at `width` by
    /// `height`, as `SetScreenMode Borderless` leaves the file.
    fn borderless_at(width: u32, height: u32) -> String {
        game_at(2560, 1440)
            .replace("StartupFullscreen=True", "StartupFullscreen=False")
            .replace("StartupBorderless=False", "StartupBorderless=True")
            .replace(
                "WindowedViewportX=1280",
                &format!("WindowedViewportX={width}"),
            )
            .replace(
                "WindowedViewportY=720",
                &format!("WindowedViewportY={height}"),
            )
    }

    /// The primary display's desktop at `width` by `height`.
    fn desktop_at(width: u32, height: u32) -> Option<Screen> {
        Some(Screen {
            from_desktop: true,
            ..Screen::new(width, height)
        })
    }

    /// [`USER_INI`] in Hor+ with the 4:3 angle `narrow` (as written); its
    /// `DesiredFOV` and `DefaultFOV` stay 101, the game's last answer.
    fn hor(narrow: &str) -> String {
        USER_INI.replace("FOVFix=0", "FOVFix=2").replace(
            "DesiredNarrowFOV=101.000000",
            &format!("DesiredNarrowFOV={narrow}"),
        )
    }

    fn screen(width: u32, height: u32) -> Screen {
        Screen::new(width, height)
    }

    /// 5:4, 16:9, 21:9 and 32:9.
    const SCREENS: [(u32, u32); 4] = [(1280, 1024), (1920, 1080), (3440, 1440), (5120, 1440)];

    /// `ini` after `edits`, written as [`tune::apply_in_build`] writes them.
    fn applied(ini: &str, edits: &[Edit<'static>]) -> String {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("User.ini"), ini).unwrap();
        tune::apply_in_build(dir.path(), edits).unwrap();
        std::fs::read_to_string(dir.path().join("User.ini")).unwrap()
    }

    #[test]
    fn the_game_s_hor_plus_formula() {
        let at = |w, h| hor_plus_fov(90.0, Some(screen(w, h)));
        assert!(
            (at(1920, 1080) - 106.2602).abs() < 0.0001,
            "{}",
            at(1920, 1080)
        );
        assert!((at(2560, 1440) - 106.2602).abs() < 0.0001);
        // Widen never goes below 1: 4:3 and 5:4 draw the number itself.
        assert_eq!(at(1600, 1200), 90.0);
        assert_eq!(at(1280, 1024), 90.0);
        assert!((at(3440, 1440) - 121.7).abs() < 0.05, "{}", at(3440, 1440));
        // Without a size the game leaves Widen at 1.
        assert_eq!(hor_plus_fov(90.0, None), 90.0);
        // And back to the 4:3 angle.
        for (w, h) in SCREENS {
            assert!((narrow_fov(at(w, h), screen(w, h)) - 90.0).abs() < 0.0001);
        }
    }

    /// Hor+ at 4:3 angle 90 turns as a Stretch file at the angle drawn, as
    /// the game writes it (six decimals), on every screen.
    #[test]
    fn hor_plus_turns_as_stretch_does_at_the_angle_drawn() {
        for (w, h) in SCREENS.into_iter().chain([(2560, 1440)]) {
            let m = read_at(&hor("90.000000"), &game_at(w, h)).unwrap();
            assert_eq!(
                (m.mode, m.menu_fov, m.screen),
                (FovMode::HorPlus, 90.0, Some(screen(w, h)))
            );
            assert_eq!(m.fov, hor_plus_fov(90.0, Some(screen(w, h))));
            let drawn = fov_text(m.fov);
            let stretch =
                read(&USER_INI.replace("FOV=101.000000", &format!("FOV={drawn}"))).unwrap();
            assert_eq!(stretch.mode, FovMode::Stretch);
            let same = |a: f64, b: f64| assert!(close(a, b, 1e-8), "{w}x{h}: {a} {b}");
            same(
                m.cm360(1600.0).unwrap().unwrap(),
                stretch.cm360(1600.0).unwrap().unwrap(),
            );
            same(
                m.sensitivity_for(30.0, 800.0).unwrap(),
                stretch.sensitivity_for(30.0, 800.0).unwrap(),
            );
            same(
                m.sensitivity_from_ut4(0.5, 100.0).unwrap(),
                stretch.sensitivity_from_ut4(0.5, 100.0).unwrap(),
            );
        }
        let m = read_at(&hor("90.000000"), &game_at(2560, 1440)).unwrap();
        assert_eq!(fov_text(m.fov), "106.260201");
    }

    #[test]
    fn the_screen_size_is_the_pair_the_game_opens_with() {
        let size = |s: &str| viewport(&IniDoc::parse(s.as_bytes()), || None);
        let full = game_at(2560, 1440);
        assert_eq!(size(&full), Some(screen(2560, 1440)));
        let windowed = full.replace("StartupFullscreen=True", "StartupFullscreen=False");
        assert_eq!(size(&windowed), Some(screen(1280, 720)));
        // A borderless window takes the desktop's size, which no file holds:
        // unknown without the desktop's size.
        assert_eq!(
            size(&windowed.replace("StartupBorderless=False", "StartupBorderless=True")),
            None
        );
        // Fullscreen wins, as the game tries it first; the desktop is not
        // asked.
        assert_eq!(
            viewport(
                &IniDoc::parse(
                    full.replace("StartupBorderless=False", "StartupBorderless=True")
                        .as_bytes()
                ),
                || panic!("asked for the desktop")
            ),
            Some(screen(2560, 1440))
        );
        assert_eq!(size(&full.replace("StartupFullscreen=True\r\n", "")), None);
        assert_eq!(
            size(&full.replace("FullscreenViewportY=1440", "FullscreenViewportY=0")),
            None
        );
        assert_eq!(size(GAME_INI), None);
        let sdl = full.replace(
            "ViewportManager=WinDrv.WindowsClient",
            "ViewportManager=SDLDrv.SDLClient",
        );
        assert_eq!(size(&sdl), None);
        // Windowed and fullscreen give their own angle.
        let w = read_at(&hor("90.000000"), &windowed).unwrap();
        assert_eq!(w.fov, hor_plus_fov(90.0, Some(screen(1280, 720))));
    }

    #[test]
    fn hor_plus_without_a_screen_size_uses_the_saved_angle_and_says_so() {
        let user = hor("90.000000").replace("FOV=101.000000", "FOV=106.260201");
        let m = read_at(&user, GAME_INI).unwrap();
        assert_eq!((m.fov, m.menu_fov, m.screen), (106.260_201, 90.0, None));
        let user_doc = IniDoc::parse(user.as_bytes());
        let game = IniDoc::parse(GAME_INI.as_bytes());
        let found = inexact_in(&user_doc, Some(&game), FovMode::HorPlus, m.screen);
        assert_eq!(found, [Inexact::ScreenUnknown]);
        assert_eq!(
            found[0].to_string(),
            "Your UnrealTournament.ini doesn't say your screen size, so the launcher can't tell exactly how wide your Hor+ view is."
        );
        assert_eq!(
            inexact_in(&user_doc, None, FovMode::HorPlus, None),
            [Inexact::GameIniUnreadable, Inexact::ScreenUnknown]
        );
        // Stretch draws its number whatever the screen.
        assert_eq!(inexact_of(USER_INI, Some(GAME_INI)), []);
        // With the size known the game's own answer at start wins over the
        // file's last one.
        let m = read_at(&hor("90.000000"), &game_at(2560, 1440)).unwrap();
        assert_eq!(fov_text(m.fov), "106.260201");
        let user_doc = IniDoc::parse(hor("90.000000").as_bytes());
        let game = IniDoc::parse(game_at(2560, 1440).as_bytes());
        assert_eq!(
            inexact_in(&user_doc, Some(&game), FovMode::HorPlus, m.screen),
            []
        );
    }

    #[test]
    fn hor_plus_needs_its_4_3_angle_and_a_missing_fovfix_is_hor_plus() {
        let no_narrow = hor("90.000000").replace("DesiredNarrowFOV=90.000000\r\n", "");
        let err = read_at(&no_narrow, &game_at(2560, 1440)).unwrap_err();
        assert_eq!(
            err,
            MouseError::Missing {
                key: "DesiredNarrowFOV"
            }
        );
        assert_eq!(
            err.to_string(),
            "Your User.ini has no DesiredNarrowFOV. Start the game once, close it, then try again."
        );
        let no_fix = hor("90.000000").replace("FOVFix=2\r\n", "");
        let m = read_at(&no_fix, &game_at(1920, 1080)).unwrap();
        assert_eq!(m.mode, FovMode::HorPlus);
        assert!((m.fov - 106.2602).abs() < 0.0001);
        // FOVFix 1 is Hor+ too.
        let one = hor("90.000000").replace("FOVFix=2", "FOVFix=1");
        assert_eq!(read_at(&one, &game_at(1920, 1080)).unwrap().fov, m.fov);
    }

    #[test]
    fn the_launcher_takes_what_the_game_takes_online() {
        // Stretch: 80 to 130, whatever the screen.
        for s in [None, Some(screen(3440, 1440))] {
            for (v, taken) in [
                (79.99, false),
                (80.0, true),
                (130.0, true),
                (130.01, false),
                (f64::NAN, false),
            ] {
                assert_eq!(fov_taken(FovMode::Stretch, v, s), taken, "{v}");
            }
        }
        // Hor+ at 21:9: the 4:3 angle that draws 106 is about 73, below
        // Stretch's lowest, and taken.
        let wide = screen(3440, 1440);
        let n = narrow_fov(106.0, wide);
        assert!((n - 73.06).abs() < 0.01, "{n}");
        assert!(fov_taken(FovMode::HorPlus, n, Some(wide)));
        // Drawn under 80: not taken.
        assert!(!fov_taken(FovMode::HorPlus, 60.0, Some(screen(1920, 1080))));
        // Over 130 as a number: clamped by the game, so not taken, though
        // 130 draws far wider.
        assert!(fov_taken(FovMode::HorPlus, 130.0, Some(wide)));
        assert!(!fov_taken(FovMode::HorPlus, 130.5, Some(wide)));
        // No screen size: as drawn without widening.
        assert!(!fov_taken(FovMode::HorPlus, 79.0, None));
        assert!(fov_taken(FovMode::HorPlus, 80.0, None));
    }

    #[test]
    fn a_hor_plus_number_writes_the_three_keys_as_the_game_does() {
        let user = hor("90.000000");
        let m = read_at(&user, &game_at(2560, 1440)).unwrap();
        let to = m.with_fov(FovMode::HorPlus, Some(100.0)).unwrap();
        let drawn = hor_plus_fov(100.0, Some(screen(2560, 1440)));
        assert_eq!(
            (to.mode, to.menu_fov, to.fov),
            (FovMode::HorPlus, 100.0, drawn)
        );
        assert_eq!(
            applied(&user, &m.fov_edits_to(&to)),
            user.replace("DesiredNarrowFOV=90.000000", "DesiredNarrowFOV=100.000000")
                .replace(
                    "DesiredFOV=101.000000",
                    &format!("DesiredFOV={}", fov_text(drawn))
                )
                .replace(
                    "DefaultFOV=101.000000",
                    &format!("DefaultFOV={}", fov_text(drawn))
                )
        );
        // The same number, or none typed: nothing to write, the angle as read.
        assert_eq!(m.with_fov(FovMode::HorPlus, None), Some(m));
        assert_eq!(m.with_fov(FovMode::HorPlus, Some(90.0)), Some(m));
        assert!(m
            .fov_edits_to(&m.with_fov(FovMode::HorPlus, Some(90.0)).unwrap())
            .is_empty());
    }

    /// A switch of mode with nothing typed keeps the picture: the angle
    /// drawn (and so the turn) stays, only the number and the mode keys
    /// change, as the game's video menu writes them; switching back gives the
    /// number back exactly. At 5:4 the two modes draw the same angle, so the
    /// number stays too.
    #[test]
    fn a_switch_of_mode_keeps_the_picture() {
        let user = USER_INI
            .replace("FOV=101.000000", "FOV=106.000000")
            .replace("WeaponFOVScale=0.670000", "WeaponFOVScale=0.500000");
        for (w, h) in SCREENS {
            let game = game_at(w, h);
            let m = read_at(&user, &game).unwrap();
            let to = m.with_fov(FovMode::HorPlus, None).unwrap();
            assert_eq!(to.fov, m.fov, "{w}x{h}");
            assert_eq!(m.menu_fov_in(FovMode::HorPlus), Some(to.menu_fov));
            assert!(fov_taken(to.mode, to.menu_fov, to.screen), "{w}x{h}");
            if (w, h) == (1280, 1024) {
                assert_eq!(to.menu_fov, 106.0);
            } else {
                assert!(to.menu_fov < 106.0);
            }
            assert!((hor_plus_fov(to.menu_fov, to.screen) - 106.0).abs() < 0.0001);
            let out = applied(&user, &m.fov_edits_to(&to));
            assert_eq!(
                out,
                user.replace("FOVFix=0", "FOVFix=2")
                    .replace("WeaponFOVScale=0.500000", "WeaponFOVScale=0.670000")
                    .replace(
                        "DesiredNarrowFOV=106.000000",
                        &format!("DesiredNarrowFOV={}", fov_text(to.menu_fov))
                    ),
                "{w}x{h}"
            );
            // And back with nothing typed: the original number, exactly.
            let back = to.with_fov(FovMode::Stretch, None).unwrap();
            assert_eq!(back.menu_fov, 106.0);
            assert!(m.fov_edits_to(&back).is_empty());
            // From the file written in Hor+, Stretch keeps the picture: no
            // FOVFix 1 or 2 nor WeaponFOVScale is touched on the way back
            // but FOVFix itself.
            let now = read_at(&out, &game).unwrap();
            let stretch = now.with_fov(FovMode::Stretch, None).unwrap();
            assert!((stretch.menu_fov - 106.0).abs() < 0.0001);
            let edits = now.fov_edits_to(&stretch);
            assert_eq!(edits[0].key, "FOVFix");
            assert_eq!(edits[0].value, "0");
            assert!(edits.iter().all(|e| e.key != "WeaponFOVScale"));
        }
    }

    #[test]
    fn a_switch_to_hor_plus_from_1_or_2_keeps_fovfix_and_weapon_scale() {
        let user = hor("90.000000")
            .replace("FOVFix=2", "FOVFix=1")
            .replace("WeaponFOVScale=0.670000", "WeaponFOVScale=0.300000");
        let m = read_at(&user, &game_at(1920, 1080)).unwrap();
        let to = m.with_fov(FovMode::HorPlus, Some(95.0)).unwrap();
        let out = applied(&user, &m.fov_edits_to(&to));
        assert!(out.contains("FOVFix=1\r\n") && out.contains("WeaponFOVScale=0.300000\r\n"));
    }

    /// Without a screen size a switch can't keep the picture, so a switch
    /// with nothing typed gives nothing to write; a typed number does, held
    /// to the angle drawn without widening.
    #[test]
    fn a_switch_without_a_screen_size_needs_a_number() {
        let user = USER_INI.replace("FOV=101.000000", "FOV=106.000000");
        let sdl = game_at(1920, 1080).replace(
            "ViewportManager=WinDrv.WindowsClient",
            "ViewportManager=SDLDrv.SDLClient",
        );
        for game in [GAME_INI.to_string(), borderless_at(1920, 1080), sdl] {
            let m = read_at(&user, &game).unwrap();
            assert_eq!(m.menu_fov_in(FovMode::HorPlus), None);
            assert_eq!(m.with_fov(FovMode::HorPlus, None), None);
            let to = m.with_fov(FovMode::HorPlus, Some(106.0)).unwrap();
            assert_eq!((to.menu_fov, to.fov), (106.0, 106.0));
            assert_eq!(
                applied(&user, &m.fov_edits_to(&to)),
                user.replace("FOVFix=0", "FOVFix=2")
            );
            let hor = read_at(&hor("90.000000"), &game).unwrap();
            assert_eq!(hor.with_fov(FovMode::Stretch, None), None);
        }
    }

    /// A borderless window is the primary display's desktop: with that size
    /// known and the same as the window the game saved, a switch keeps the
    /// picture exactly as on a fullscreen of that size, so the turn stays;
    /// a desktop size that differs from the saved window is not trusted.
    #[test]
    fn a_borderless_window_takes_the_desktop_size() {
        let user = USER_INI.replace("FOV=101.000000", "FOV=106.000000");
        let m = read_on(&user, &borderless_at(1920, 1080), desktop_at(1920, 1080)).unwrap();
        assert_eq!(m.screen, desktop_at(1920, 1080));
        let to = m.with_fov(FovMode::HorPlus, None).unwrap();
        let full = read_at(&user, &game_at(1920, 1080)).unwrap();
        let full_to = full.with_fov(FovMode::HorPlus, None).unwrap();
        assert_eq!((to.menu_fov, to.fov), (full_to.menu_fov, full_to.fov));
        assert_eq!(to.fov, m.fov);
        let edits: Vec<_> = m
            .fov_edits_to(&to)
            .into_iter()
            .chain([sensitivity_edit(
                sens::ut99_same_turn(1.360_128, m.fov, 1.0, to.fov, 1.0).unwrap(),
            )])
            .collect();
        assert_eq!(
            applied(&user, &edits),
            applied(&user, &full.fov_edits_to(&full_to))
        );
        assert!(applied(&user, &edits).contains("MouseSensitivity=1.360128\r\n"));
        // Hor+ there draws as on that fullscreen.
        let hor = read_on(
            &hor("90.000000"),
            &borderless_at(2560, 1440),
            desktop_at(2560, 1440),
        )
        .unwrap();
        assert_eq!(hor.fov, hor_plus_fov(90.0, Some(screen(2560, 1440))));
        // The desktop no longer the saved window's size: unknown.
        let moved = read_on(&user, &borderless_at(1920, 1080), desktop_at(3840, 2160)).unwrap();
        assert_eq!(moved.screen, None);
        assert_eq!(moved.with_fov(FovMode::HorPlus, None), None);
    }

    /// A Hor+ view wider than Stretch takes: switching keeps the picture,
    /// which Stretch can't show, so the number is not taken.
    #[test]
    fn a_switch_to_a_stretch_number_the_game_does_not_take_is_found() {
        let m = read_at(&hor("120.000000"), &game_at(1920, 1080)).unwrap();
        let to = m.with_fov(FovMode::Stretch, None).unwrap();
        assert!(to.menu_fov > 130.0, "{}", to.menu_fov);
        assert!(!fov_taken(to.mode, to.menu_fov, to.screen));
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

    #[test]
    fn ut2004_sensitivity_converts_without_a_dpi() {
        let m = read(USER_INI).unwrap();
        // UT2004 0.16331097 at FOV 101 and speed 2 is 44.38 cm/360 at 1600
        // DPI (sens.alde.dev's `Te`), the same as this file; 0.32662194 at
        // speed 1 too.
        for (sensitivity, speed) in [(0.163_310_97, 2.0), (0.326_621_94, 1.0)] {
            let s = m
                .sensitivity_from_ut2004(sensitivity, 101.0, speed)
                .unwrap();
            assert!(m.holds(s), "{s}");
        }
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
        // As shipped, the field of view mode is the class default, Hor+,
        // and the file has no 4:3 angle yet.
        assert_eq!(
            read(STOCK_DEFUSER),
            Err(MouseError::Missing {
                key: "DesiredNarrowFOV"
            })
        );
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
        inexact_in(
            &IniDoc::parse(user.as_bytes()),
            game.as_ref(),
            FovMode::Stretch,
            None,
        )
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
        let found = |dir: &Path| inexact_in(&user, game_ini(dir).as_ref(), FovMode::Stretch, None);
        assert_eq!(found(dir.path()), [Inexact::GameIniUnreadable]);
        std::fs::write(dir.path().join("UnrealTournament.ini"), GAME_INI).unwrap();
        assert_eq!(found(dir.path()), []);
    }
}
