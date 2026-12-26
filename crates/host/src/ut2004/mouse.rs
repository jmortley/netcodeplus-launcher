//! The mouse values of `User.ini` that decide how far the view turns: the
//! sensitivity, the field of view and the two axis speeds.
//!
//! The game multiplies a mouse count by the axis's `Speed=`, by
//! `MouseSensitivity` and by `DesiredFOV * 0.01111` (`PlayerInput.uc`), and
//! sets `DesiredFOV` to `DefaultFOV` when the player spawns
//! (`PlayerController.FixFOV`). The tab does the cm/360 arithmetic
//! (`src/ut2004-mouse.ts`); this reads and writes the values.

use std::io;
use std::path::Path;

use ncp_manifest::ut2004::{IniFile, Setting};
use serde::{Deserialize, Serialize};

use super::settings;
use crate::sens::Quantity;
use crate::ut99::ini::IniDoc;
use crate::ut99::mouse::{look_speed, speed_edit, turn_speed, MouseAxis};

const INPUT: &str = "Engine.PlayerInput";
const CONTROLLER: &str = "Engine.PlayerController";

/// What the game takes online: its `fov` command refuses less than 80 there
/// and clamps to 170 (`PlayerController.uc`).
const FOV: std::ops::RangeInclusive<f64> = 80.0..=170.0;

/// The values the player sets.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Mouse {
    /// `MouseSensitivity`.
    pub sensitivity: f64,
    /// `DefaultFOV`, the one a player spawns with.
    pub fov: f64,
    /// `Speed=` of the left/right axis.
    pub speed: f64,
    /// `Speed=` of the up/down axis (negative: inverted); `None` when the
    /// binding has no readable one.
    pub look_speed: Option<f64>,
}

fn number(doc: &IniDoc, section: &str, key: &str) -> io::Result<f64> {
    doc.get(section, key)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            io::Error::other(format!(
                "Your User.ini has no readable {key}. Start UT2004 once, close it, then try again."
            ))
        })
}

fn read_doc(doc: &IniDoc) -> io::Result<Mouse> {
    Ok(Mouse {
        sensitivity: number(doc, INPUT, "MouseSensitivity")?,
        fov: number(doc, CONTROLLER, "DefaultFOV")?,
        speed: turn_speed(doc).map_err(io::Error::other)?,
        look_speed: look_speed(doc),
    })
}

/// The values in the settings files in `system`, and why the real turn may
/// differ from the one worked out from them, one sentence each.
///
/// # Errors
///
/// `User.ini` can't be read, or does not hold them in the usual way.
pub fn read(system: &Path) -> io::Result<(Mouse, Vec<String>)> {
    let doc = settings::load(system, IniFile::User)?;
    let mouse = read_doc(&doc)?;
    let is = |doc: &IniDoc, section: &str, key: &str, usual: f64| {
        number(doc, section, key).map_or(true, |v| (v - usual).abs() < 1e-6)
    };
    let mut notes = Vec::new();
    if !is(&doc, INPUT, "MouseSmoothingMode", 0.0) {
        notes.push("Mouse smoothing is on, so your real turn can be a little different.".into());
    }
    if !is(&doc, INPUT, "MouseAccelThreshold", 0.0) {
        notes.push(
            "Mouse acceleration is on, so your real turn changes with how fast you move.".into(),
        );
    }
    let multiplied = settings::load(system, IniFile::Ut2004).is_ok_and(|game| {
        ["MouseXMultiplier", "MouseYMultiplier"]
            .iter()
            .any(|key| !is(&game, "WinDrv.WindowsClient", key, 1.0))
    });
    if multiplied {
        notes.push(
            "Your UT2004.ini also multiplies mouse movement (MouseXMultiplier, MouseYMultiplier), which isn't counted here."
                .into(),
        );
    }
    Ok((mouse, notes))
}

fn check(wanted: &Mouse, now: &Mouse) -> Result<(), String> {
    let sensitivity = Quantity::Ut99Sensitivity;
    if sensitivity.check(wanted.sensitivity).is_err() {
        return Err("Type a game sensitivity above 0.".into());
    }
    if (wanted.fov - now.fov).abs() > 1e-6 && !FOV.contains(&wanted.fov) {
        return Err(format!(
            "Type a field of view from {} to {}: the game takes no other online.",
            FOV.start(),
            FOV.end()
        ));
    }
    if Quantity::AxisSpeed.check(wanted.speed).is_err() {
        return Err("Type a left/right mouse speed above 0.".into());
    }
    if wanted
        .look_speed
        .is_some_and(|v| Quantity::AxisSpeed.check(v.abs()).is_err())
    {
        return Err("Type an up/down mouse speed other than 0.".into());
    }
    Ok(())
}

/// The ini lines that turn `now` into `wanted`. Of a binding only the number
/// after its `Speed=` changes, and only when that speed does.
fn edits(doc: &IniDoc, now: &Mouse, wanted: &Mouse) -> Result<Vec<Setting>, String> {
    let line = |section: &str, key: &str, value: String| Setting {
        file: IniFile::User,
        section: section.into(),
        key: key.into(),
        values: vec![value],
    };
    let mut lines = vec![line(
        INPUT,
        "MouseSensitivity",
        format!("{:.6}", wanted.sensitivity),
    )];
    for key in ["DesiredFOV", "DefaultFOV"] {
        lines.push(line(CONTROLLER, key, format!("{:.6}", wanted.fov)));
    }
    let speeds = [
        (MouseAxis::LeftRight, Some(now.speed), Some(wanted.speed)),
        (MouseAxis::UpDown, now.look_speed, wanted.look_speed),
    ];
    for (axis, was, to) in speeds {
        let Some(to) = to.filter(|to| was != Some(*to)) else {
            continue;
        };
        let edit = speed_edit(doc, axis, to).map_err(|e| e.to_string())?;
        lines.push(line(edit.section, edit.key, edit.value));
    }
    Ok(lines)
}

/// Write `wanted` into the install at `root`, after a backup. `seen` is what
/// the player was shown: when the file holds something else by now, nothing is
/// written. Returns how many values changed.
///
/// # Errors
///
/// A message for the player.
pub fn set(root: &Path, seen: &Mouse, wanted: &Mouse, backups: &Path) -> Result<usize, String> {
    let doc = settings::load(&root.join("System"), IniFile::User).map_err(|e| e.to_string())?;
    let now = read_doc(&doc).map_err(|e| e.to_string())?;
    if now != *seen {
        return Err(
            "Your mouse settings changed since they were shown. Check them, then apply again."
                .into(),
        );
    }
    check(wanted, &now)?;
    let lines = edits(&doc, &now, wanted)?;
    settings::apply(root, &lines, backups, "Before a mouse change").map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const USER: &str = "[Engine.Input]\r\nMouseX=Count bXAxis | Axis aMouseX Speed=2.0\r\nMouseY=Count bYAxis | Axis aMouseY Speed=2.0\r\n[Engine.PlayerController]\r\nDesiredFOV=95.000000\r\nDefaultFOV=95.000000\r\n[Engine.PlayerInput]\r\nMouseSmoothingMode=0\r\nMouseSensitivity=0.250000\r\nMouseAccelThreshold=0.000000\r\n";

    fn game(user: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("game/System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("User.ini"), user).unwrap();
        fs::write(
            system.join("UT2004.ini"),
            "[WinDrv.WindowsClient]\r\nMouseXMultiplier=1.000000\r\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn writes_only_the_numbers() {
        let dir = game(USER);
        let (root, backups) = (dir.path().join("game"), dir.path().join("backups"));
        let (seen, notes) = read(&root.join("System")).unwrap();
        assert_eq!(notes, Vec::<String>::new());
        assert_eq!(set(&root, &seen, &seen, &backups), Ok(0));
        let wanted = Mouse {
            sensitivity: 0.5,
            fov: 100.0,
            speed: 1.5,
            look_speed: Some(-2.0),
        };
        assert_eq!(set(&root, &seen, &wanted, &backups), Ok(5));
        let expected = USER
            .replace("0.250000", "0.500000")
            .replace("95.000000", "100.000000")
            .replace("aMouseX Speed=2.0", "aMouseX Speed=1.5")
            .replace("aMouseY Speed=2.0", "aMouseY Speed=-2");
        let path = root.join("System/User.ini");
        assert_eq!(fs::read_to_string(path).unwrap(), expected);
        assert_eq!(read(&root.join("System")).unwrap().0, wanted);
        // Built on values the file no longer holds.
        assert!(set(&root, &seen, &wanted, &backups).is_err());
    }

    #[test]
    fn refuses_what_the_game_does_not_take() {
        let dir = game(USER);
        let (root, backups) = (dir.path().join("game"), dir.path().join("backups"));
        let (seen, _) = read(&root.join("System")).unwrap();
        for bad in [
            Mouse {
                sensitivity: 0.0,
                ..seen
            },
            Mouse {
                sensitivity: f64::NAN,
                ..seen
            },
            Mouse { fov: 70.0, ..seen },
            Mouse { fov: 171.0, ..seen },
            Mouse {
                speed: -1.0,
                ..seen
            },
            Mouse {
                look_speed: Some(0.0),
                ..seen
            },
        ] {
            assert!(set(&root, &seen, &bad, &backups).is_err(), "{bad:?}");
        }
        assert!(!backups.exists());
    }

    #[test]
    fn says_what_the_turn_leaves_out() {
        let user = USER
            .replace("SmoothingMode=0", "SmoothingMode=1")
            .replace("AccelThreshold=0", "AccelThreshold=3");
        let dir = game(&user);
        let system = dir.path().join("game/System");
        fs::write(
            system.join("UT2004.ini"),
            "[WinDrv.WindowsClient]\nMouseYMultiplier=2\n",
        )
        .unwrap();
        assert_eq!(read(&system).unwrap().1.len(), 3);
        fs::write(system.join("User.ini"), "[Engine.Input]\n").unwrap();
        assert!(read(&system).is_err());
    }
}
