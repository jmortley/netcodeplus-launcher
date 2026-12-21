//! Mouse sensitivity of Unreal Tournament (1999) and Unreal Tournament 4,
//! converted through the distance the mouse travels for one full turn
//! (cm/360). Pure arithmetic, game-neutral, no file access.
//!
//! The formulas and their constants are those of the converter at
//! <https://sens.alde.dev/> (functions `Ne` for UT99 and `ze` for UT4 in
//! its script `_app/immutable/nodes/2.14c6e4ee.js`):
//!
//! - UT99: `sensitivity = 65536 * 2.54 / (32 * 0.2 * 0.24 * 0.01111 * fov * dpi * speed * cm360)`,
//!   where `fov` is the field of view in degrees and `speed` the `Speed=`
//!   factor of the `MouseX` axis binding.
//! - UT4: `sensitivity = 360 * 2.54 / (0.01 * 0.02222 * dpi * fov * cm360)`,
//!   with the sensitivity as UT4's settings menu shows it.
//!
//! Each formula solves for the sensitivity and for cm/360 alike (the two
//! swap places). A sensitivity of one game converts to the other's without a
//! DPI: both turn a fixed angle per mouse count, so the DPI cancels out
//! ([`ut4_to_ut99`], [`ut99_to_ut4`]).
//!
//! Every function checks its inputs and its result against [`Quantity`]'s
//! range and returns [`SensError`] for a value out of range, zero, negative,
//! infinite or NaN; none panics.

use std::fmt;

use thiserror::Error;

/// Centimetres per inch: DPI counts per inch, the result is in centimetres.
const CM_PER_INCH: f64 = 2.54;

/// UT99 view units in one full turn.
const UT99_UNITS_PER_TURN: f64 = 65536.0;

/// UT99 view units per mouse count at sensitivity 1, field of view 1 degree
/// and axis speed 1.
const UT99_UNITS_PER_COUNT: f64 = 32.0 * 0.2 * 0.24 * 0.01111;

/// UT4 degrees in one full turn.
const UT4_DEGREES_PER_TURN: f64 = 360.0;

/// UT4 degrees per mouse count at menu sensitivity 1 and field of view 1
/// degree.
const UT4_DEGREES_PER_COUNT: f64 = 0.01 * 0.02222;

/// A value the functions take or give, with the range they accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantity {
    /// Mouse resolution in counts per inch: 1 to 100000.
    Dpi,
    /// Centimetres of mouse travel for a full turn: 0.1 to 10000.
    Cm360,
    /// Field of view in degrees: 1 to 179.
    Fov,
    /// UT99's `Speed=` factor of the `MouseX` axis binding: 0.001 to 1000.
    AxisSpeed,
    /// UT99's `MouseSensitivity`: 0.000001 (the smallest value the game's
    /// six decimals can hold) to 10000.
    Ut99Sensitivity,
    /// UT4's mouse sensitivity as its settings menu shows it: 0.0001 to
    /// 10000.
    Ut4Sensitivity,
}

impl Quantity {
    /// The smallest and largest value accepted.
    #[must_use]
    pub fn range(self) -> (f64, f64) {
        match self {
            Self::Dpi => (1.0, 100_000.0),
            Self::Cm360 => (0.1, 10_000.0),
            Self::Fov => (1.0, 179.0),
            Self::AxisSpeed => (0.001, 1000.0),
            Self::Ut99Sensitivity => (0.000_001, 10_000.0),
            Self::Ut4Sensitivity => (0.0001, 10_000.0),
        }
    }

    /// `value` when it lies in [`Self::range`].
    ///
    /// # Errors
    ///
    /// [`SensError::OutOfRange`] otherwise, NaN and infinities included.
    pub fn check(self, value: f64) -> Result<f64, SensError> {
        let (min, max) = self.range();
        if (min..=max).contains(&value) {
            Ok(value)
        } else {
            Err(SensError::OutOfRange {
                quantity: self,
                value,
            })
        }
    }
}

impl fmt::Display for Quantity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Dpi => "DPI",
            Self::Cm360 => "cm/360",
            Self::Fov => "field of view",
            Self::AxisSpeed => "mouse axis speed",
            Self::Ut99Sensitivity => "UT99 sensitivity",
            Self::Ut4Sensitivity => "UT4 sensitivity",
        })
    }
}

/// Why a conversion gave no number.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum SensError {
    /// An input, or the result, is outside its [`Quantity::range`].
    #[error("{quantity} {value} is outside {} to {}", .quantity.range().0, .quantity.range().1)]
    OutOfRange {
        /// Which value.
        quantity: Quantity,
        /// The value.
        value: f64,
    },
}

/// Mouse counts for one full turn in UT99 at `sensitivity`, field of view
/// `fov` and `MouseX` axis speed `speed`. The same for every DPI.
///
/// # Errors
///
/// [`SensError`] for an input out of range.
pub fn ut99_counts_per_turn(sensitivity: f64, fov: f64, speed: f64) -> Result<f64, SensError> {
    let s = Quantity::Ut99Sensitivity.check(sensitivity)?;
    let f = Quantity::Fov.check(fov)?;
    let v = Quantity::AxisSpeed.check(speed)?;
    Ok(UT99_UNITS_PER_TURN / (UT99_UNITS_PER_COUNT * f * v * s))
}

/// Mouse counts for one full turn in UT4 at menu `sensitivity` and field of
/// view `fov`. The same for every DPI.
///
/// # Errors
///
/// [`SensError`] for an input out of range.
pub fn ut4_counts_per_turn(sensitivity: f64, fov: f64) -> Result<f64, SensError> {
    let s = Quantity::Ut4Sensitivity.check(sensitivity)?;
    let f = Quantity::Fov.check(fov)?;
    Ok(UT4_DEGREES_PER_TURN / (UT4_DEGREES_PER_COUNT * f * s))
}

/// cm/360 of `counts` mouse counts per turn at `dpi`.
fn cm360(counts: f64, dpi: f64) -> Result<f64, SensError> {
    let dpi = Quantity::Dpi.check(dpi)?;
    Quantity::Cm360.check(counts * CM_PER_INCH / dpi)
}

/// Mouse counts per turn for `cm360` at `dpi`.
fn counts(cm360: f64, dpi: f64) -> Result<f64, SensError> {
    let cm = Quantity::Cm360.check(cm360)?;
    let dpi = Quantity::Dpi.check(dpi)?;
    Ok(cm * dpi / CM_PER_INCH)
}

/// cm/360 in UT99 at `sensitivity`, `dpi`, field of view `fov` and `MouseX`
/// axis speed `speed`.
///
/// # Errors
///
/// [`SensError`] for an input or the result out of range.
pub fn ut99_cm360(sensitivity: f64, dpi: f64, fov: f64, speed: f64) -> Result<f64, SensError> {
    cm360(ut99_counts_per_turn(sensitivity, fov, speed)?, dpi)
}

/// The UT99 `MouseSensitivity` that turns once per `cm360` at `dpi`, field
/// of view `fov` and `MouseX` axis speed `speed`. Write it with
/// [`ut99_sensitivity_text`].
///
/// # Errors
///
/// [`SensError`] for an input or the result out of range.
pub fn ut99_sensitivity(cm360: f64, dpi: f64, fov: f64, speed: f64) -> Result<f64, SensError> {
    let f = Quantity::Fov.check(fov)?;
    let v = Quantity::AxisSpeed.check(speed)?;
    let n = counts(cm360, dpi)?;
    Quantity::Ut99Sensitivity.check(UT99_UNITS_PER_TURN / (UT99_UNITS_PER_COUNT * f * v * n))
}

/// cm/360 in UT4 at menu `sensitivity`, `dpi` and field of view `fov`.
///
/// # Errors
///
/// [`SensError`] for an input or the result out of range.
pub fn ut4_cm360(sensitivity: f64, dpi: f64, fov: f64) -> Result<f64, SensError> {
    cm360(ut4_counts_per_turn(sensitivity, fov)?, dpi)
}

/// The UT4 menu sensitivity that turns once per `cm360` at `dpi` and field
/// of view `fov`.
///
/// # Errors
///
/// [`SensError`] for an input or the result out of range.
pub fn ut4_sensitivity(cm360: f64, dpi: f64, fov: f64) -> Result<f64, SensError> {
    let f = Quantity::Fov.check(fov)?;
    let n = counts(cm360, dpi)?;
    Quantity::Ut4Sensitivity.check(UT4_DEGREES_PER_TURN / (UT4_DEGREES_PER_COUNT * f * n))
}

/// The UT99 `MouseSensitivity` with the same cm/360 as UT4 menu sensitivity
/// `ut4_sensitivity` at UT4 field of view `ut4_fov`, for UT99 field of view
/// `ut99_fov` and `MouseX` axis speed `ut99_speed`. Needs no DPI: it cancels
/// out.
///
/// # Errors
///
/// [`SensError`] for an input or the result out of range.
pub fn ut4_to_ut99(
    ut4_sensitivity: f64,
    ut4_fov: f64,
    ut99_fov: f64,
    ut99_speed: f64,
) -> Result<f64, SensError> {
    let n = ut4_counts_per_turn(ut4_sensitivity, ut4_fov)?;
    let f = Quantity::Fov.check(ut99_fov)?;
    let v = Quantity::AxisSpeed.check(ut99_speed)?;
    Quantity::Ut99Sensitivity.check(UT99_UNITS_PER_TURN / (UT99_UNITS_PER_COUNT * f * v * n))
}

/// The UT4 menu sensitivity with the same cm/360 as UT99 `MouseSensitivity`
/// `ut99_sensitivity` at UT99 field of view `ut99_fov` and `MouseX` axis
/// speed `ut99_speed`, for UT4 field of view `ut4_fov`. Needs no DPI: it
/// cancels out.
///
/// # Errors
///
/// [`SensError`] for an input or the result out of range.
pub fn ut99_to_ut4(
    ut99_sensitivity: f64,
    ut99_fov: f64,
    ut99_speed: f64,
    ut4_fov: f64,
) -> Result<f64, SensError> {
    let n = ut99_counts_per_turn(ut99_sensitivity, ut99_fov, ut99_speed)?;
    let f = Quantity::Fov.check(ut4_fov)?;
    Quantity::Ut4Sensitivity.check(UT4_DEGREES_PER_TURN / (UT4_DEGREES_PER_COUNT * f * n))
}

/// The UT99 `MouseSensitivity` that keeps the turn of `sensitivity` at
/// field of view `fov` and `MouseX` axis speed `speed` when the field of
/// view becomes `new_fov` and the speed `new_speed`. Needs no DPI and no
/// cm/360, so a turn longer than [`Quantity::Cm360`] takes is kept too.
///
/// # Errors
///
/// [`SensError`] for an input or the result out of range.
pub fn ut99_same_turn(
    sensitivity: f64,
    fov: f64,
    speed: f64,
    new_fov: f64,
    new_speed: f64,
) -> Result<f64, SensError> {
    let n = ut99_counts_per_turn(sensitivity, fov, speed)?;
    let f = Quantity::Fov.check(new_fov)?;
    let v = Quantity::AxisSpeed.check(new_speed)?;
    Quantity::Ut99Sensitivity.check(UT99_UNITS_PER_TURN / (UT99_UNITS_PER_COUNT * f * v * n))
}

/// A UT99 sensitivity as the game writes floats into its ini files: six
/// decimals (`MouseSensitivity=1.360128`).
#[must_use]
pub fn ut99_sensitivity_text(sensitivity: f64) -> String {
    format!("{sensitivity:.6}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_turn_needs_no_distance_in_range() {
        // 0.05 at field of view 106 turns once per about 18400 cm at 100
        // DPI, beyond what a typed distance takes.
        assert!(ut99_cm360(0.05, 100.0, 106.0, 1.0).is_err());
        let same = ut99_same_turn(0.05, 106.0, 1.0, 106.0, 1.0).unwrap();
        assert!(close(same, 0.05, 1e-12));
        let doubled = ut99_same_turn(6.0, 106.0, 1.0, 106.0, 2.0).unwrap();
        assert!(close(doubled, 3.0, 1e-12));
        assert!(ut99_same_turn(0.05, 106.0, 1.0, 106.0, 0.0).is_err());
    }

    /// `a` and `b` agree to within `rel` of `b`.
    fn close(a: f64, b: f64, rel: f64) -> bool {
        ((a - b) / b).abs() <= rel
    }

    // Pairs produced by sens.alde.dev's own functions (`Ne` for UT99, `ze`
    // for UT4, taken verbatim from `_app/immutable/nodes/2.14c6e4ee.js` and
    // run under Node), not by this module.
    #[test]
    fn ut99_matches_the_converter_site() {
        // (dpi, fov, speed, cm360, sensitivity)
        for (dpi, fov, speed, cm, sens) in [
            (800.0, 90.0, 1.0, 37.0, "3.661627"),
            (1600.0, 106.0, 1.0, 30.0, "1.917173"),
            (400.0, 90.0, 6.0, 25.0, "1.806403"),
        ] {
            let got = ut99_sensitivity(cm, dpi, fov, speed).unwrap();
            assert_eq!(ut99_sensitivity_text(got), sens, "{dpi} DPI, FOV {fov}");
        }
        // Sensitivity 6 at FOV 106, speed 1.
        for (dpi, cm) in [
            (400.0, 38.343_456_987_208_16),
            (800.0, 19.171_728_493_604_08),
            (1600.0, 9.585_864_246_802_04),
        ] {
            assert!(close(ut99_cm360(6.0, dpi, 106.0, 1.0).unwrap(), cm, 1e-12));
        }
    }

    #[test]
    fn ut4_matches_the_converter_site() {
        // (dpi, fov, cm360, sensitivity)
        for (dpi, fov, cm, sens) in [
            (800.0, 100.0, 37.0, 1.390_274_162_551_390_4),
            (1600.0, 90.0, 30.0, 0.952_595_259_525_952_6),
            (800.0, 106.0, 25.0, 1.941_137_509_977_412_9),
        ] {
            assert!(close(ut4_sensitivity(cm, dpi, fov).unwrap(), sens, 1e-12));
            assert!(close(ut4_cm360(sens, dpi, fov).unwrap(), cm, 1e-12));
        }
    }

    // Parity with a `ut-sens` helper script (a player's own NixOS config),
    // which wrote MouseSensitivity=1.360128 at FOV 101, speed 1 for its
    // target of 44.38 cm/360 at 1600 DPI. Same formula, so the value reads
    // back; this is not a measurement in the game.
    #[test]
    fn parity_with_the_ut_sens_script() {
        let cm = ut99_cm360(1.360_128, 1600.0, 101.0, 1.0).unwrap();
        assert!(close(cm, 44.38, 0.0025), "{cm}");
        let sens = ut99_sensitivity(44.38, 1600.0, 101.0, 1.0).unwrap();
        assert_eq!(ut99_sensitivity_text(sens), "1.360128");
    }

    #[test]
    fn round_trips() {
        for (cm, dpi, fov, speed) in [
            (25.0, 400.0, 90.0, 1.0),
            (44.38, 1600.0, 101.0, 1.0),
            (60.0, 3200.0, 120.0, 6.0),
        ] {
            let s99 = ut99_sensitivity(cm, dpi, fov, speed).unwrap();
            assert!(close(ut99_cm360(s99, dpi, fov, speed).unwrap(), cm, 1e-12));
            let s4 = ut4_sensitivity(cm, dpi, fov).unwrap();
            assert!(close(ut4_cm360(s4, dpi, fov).unwrap(), cm, 1e-12));
            let back = ut99_to_ut4(
                ut4_to_ut99(s4, fov, 106.0, speed).unwrap(),
                106.0,
                speed,
                fov,
            );
            assert!(close(back.unwrap(), s4, 1e-12));
        }
    }

    #[test]
    fn the_dpi_cancels_between_the_games() {
        let direct = ut4_to_ut99(0.557_251_88, 104.0, 101.0, 1.0).unwrap();
        for dpi in [400.0, 800.0, 1600.0, 3200.0, 25_600.0] {
            let cm = ut4_cm360(0.557_251_88, dpi, 104.0).unwrap();
            let via_cm = ut99_sensitivity(cm, dpi, 101.0, 1.0).unwrap();
            assert!(close(via_cm, direct, 1e-12), "{dpi} DPI");
        }
        // UT4 0.5573 at FOV 104 and UT99 1.360128 at FOV 101 are both 44.38
        // cm/360 at 1600 DPI.
        assert_eq!(ut99_sensitivity_text(direct), "1.360128");
    }

    #[test]
    fn bad_inputs_are_errors() {
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e9] {
            assert!(ut99_sensitivity(bad, 800.0, 90.0, 1.0).is_err(), "cm {bad}");
            assert!(ut99_sensitivity(30.0, bad, 90.0, 1.0).is_err(), "dpi {bad}");
            assert!(
                ut99_sensitivity(30.0, 800.0, bad, 1.0).is_err(),
                "fov {bad}"
            );
            assert!(
                ut99_sensitivity(30.0, 800.0, 90.0, bad).is_err(),
                "speed {bad}"
            );
            assert!(ut99_cm360(bad, 800.0, 90.0, 1.0).is_err(), "sens {bad}");
            assert!(ut4_sensitivity(bad, 800.0, 90.0).is_err());
            assert!(ut4_cm360(bad, 800.0, 90.0).is_err());
            assert!(ut4_to_ut99(bad, 100.0, 90.0, 1.0).is_err());
            assert!(ut99_to_ut4(bad, 90.0, 1.0, 100.0).is_err());
        }
        assert_eq!(
            ut99_sensitivity(30.0, 800.0, 180.0, 1.0),
            Err(SensError::OutOfRange {
                quantity: Quantity::Fov,
                value: 180.0
            })
        );
        // Inputs in range whose result is not: a 1 mm turn at 1 DPI, FOV 1
        // and speed 0.001 needs a sensitivity far over 10000.
        let err = ut99_sensitivity(0.1, 1.0, 1.0, 0.001).unwrap_err();
        assert!(matches!(
            err,
            SensError::OutOfRange {
                quantity: Quantity::Ut99Sensitivity,
                ..
            }
        ));
        assert_eq!(
            err.to_string(),
            format!(
                "UT99 sensitivity {} is outside 0.000001 to 10000",
                match err {
                    SensError::OutOfRange { value, .. } => value,
                }
            )
        );
    }

    #[test]
    fn sensitivity_is_written_with_six_decimals() {
        assert_eq!(ut99_sensitivity_text(6.0), "6.000000");
        assert_eq!(ut99_sensitivity_text(1.360_127_6), "1.360128");
        assert_eq!(ut99_sensitivity_text(0.000_001), "0.000001");
    }
}
