//! Taking settings over, on made-up profiles and folders of the test's own.
//!
//! Most profiles here are written byte by byte with [`build`], once as the
//! game would have them before and once as it should have them afterwards, and
//! the two are compared as files. Two come from the real engines' own writers
//! (`season-profile-511.bin` from UT4 4.15, `season-profile-522.bin` from the
//! season's), filled with values nobody has.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tempfile::TempDir;

use super::import::{
    apply, apply_with, look, Category, Look, Outcome, Preview, Problem, Reason, Report, Skipped,
    Stale, State, Step, Why,
};
use super::merge::{vocabulary, Pair};
use super::profile::{build, Profile, ProfileError, CLASSIC, MAX_BYTES, SEASON};

const PROFILE_PARTS: [Category; 3] = [Category::Crosshairs, Category::Keybinds, Category::Mouse];
const WHITE: [f32; 4] = [1.0; 4];

// ---- Made-up profiles ----------------------------------------------------------

type Weapon<'a> = (&'a str, &'a str, f32, [f32; 4]);
type Binds<'a> = (&'a str, [&'a str; 3]);

/// A weapon's entry. What isn't a crosshair differs between the two games.
fn weapon(version: i32, (name, reticle, scale, color): Weapon<'_>) -> Vec<u8> {
    let own = i32::try_from(name.len()).unwrap();
    build::ended(&[
        build::name("WeaponCustomizationTag", name),
        build::int("WeaponGroup", own + version),
        build::float("WeaponAutoSwitchPriority", 0.5 + own as f32),
        build::name(
            "DefaultCrosshairTag",
            if version == SEASON {
                "CrossDot"
            } else {
                "None"
            },
        ),
        build::name("CrosshairTag", reticle),
        build::float("CrosshairScaleOverride", scale),
        build::color("CrosshairColorOverride", color),
    ])
}

/// An action with a label of its own and things that are not to be touched.
fn action(version: i32, (name, keys): Binds<'_>) -> Vec<u8> {
    let key = |which: &str, key: &str| build::fields(which, "Key", &[build::name("KeyName", key)]);
    // A text of each version: only its length is the same kind of thing.
    let mut label = vec![8, 0, 0, 0, 0];
    label.extend(build::text("Keybinds"));
    label.extend(build::text(name));
    label.extend(build::text(&format!("{name} {version}")));
    if version == SEASON {
        label.extend([0xfe; 4]);
    }
    let mapping = build::ended(&[
        build::name("ActionName", name),
        build::flag("bShift", version == SEASON),
        key("Key", "None"),
    ]);
    build::ended(&[
        build::name("GameActionTag", name),
        build::raw(
            "Category",
            "ByteProperty",
            &build::text("EControlCategory"),
            &build::text("EControlCategory::Combat"),
        ),
        build::raw("MenuText", "TextProperty", &[], &label),
        key("PrimaryKey", keys[0]),
        key("SecondaryKey", keys[1]),
        key("GamepadKey", keys[2]),
        build::flag("bShowInUI", version == SEASON),
        build::flag("bOptional", version == SEASON),
        build::list("ActionMappings", "InputActionKeyMapping", &[mapping]),
        build::list("CustomBindings", "CustomKeyBinding", &[]),
    ])
}

fn revision(number: u32) -> Vec<u8> {
    build::raw(
        "SettingsRevisionNum",
        "UInt32Property",
        &[],
        &number.to_le_bytes(),
    )
}

/// A profile with somebody in it, `more` of the object's own properties, and
/// these weapons and actions.
fn made(version: i32, more: &[Vec<u8>], weapons: &[Weapon<'_>], actions: &[Binds<'_>]) -> Vec<u8> {
    let weapons: Vec<(&str, Vec<u8>)> = weapons
        .iter()
        .map(|one| (one.0, weapon(version, *one)))
        .collect();
    let actions: Vec<Vec<u8>> = actions.iter().map(|one| action(version, *one)).collect();
    let mut fields = vec![
        revision(43),
        build::string("PlayerName", &format!("Somebody {version}")),
        build::string("ClanName", "\u{dc}ber\u{1f98a}"),
        build::float("PlayerFOV", version as f32 / 5.0),
        // Nothing either game has.
        build::raw("FromTheFuture", "VectorProperty", &[], &[7; 13]),
        build::fields("Unknown", "SomeStruct", &[build::int("A", version)]),
    ];
    fields.extend(more.iter().cloned());
    fields.push(build::map("WeaponCustomizations", &weapons));
    fields.push(build::raw(
        "WeaponSkins",
        "MapProperty",
        &[build::text("NameProperty"), build::text("StrProperty")].concat(),
        &[vec![0; 4], vec![0; 4]].concat(),
    ));
    fields.push(build::list("GameActions", "KeyConfigurationInfo", &actions));
    build::file(version, &fields)
}

/// The eight properties of the object this is about, all of them written out.
struct Own<'a> {
    custom: bool,
    single: bool,
    shared: (&'a str, f32, [f32; 4]),
    smoothing: bool,
    invert: bool,
    acceleration: [f32; 3],
    sensitivity: f32,
}

impl Own<'_> {
    fn fields(&self) -> Vec<Vec<u8>> {
        let (reticle, scale, color) = self.shared;
        vec![
            build::flag("bCustomWeaponCrosshairs", self.custom),
            build::flag("bSingleCustomWeaponCrosshair", self.single),
            build::flag("bAutoWeaponSwitch", true),
            build::fields(
                "SingleCustomWeaponCrosshair",
                "WeaponCustomizationInfo",
                &[
                    build::name("CrosshairTag", reticle),
                    build::float("CrosshairScaleOverride", scale),
                    build::color("CrosshairColorOverride", color),
                ],
            ),
            build::flag("bEnableMouseSmoothing", self.smoothing),
            build::flag("bInvertMouse", self.invert),
            build::float("MouseAcceleration", self.acceleration[0]),
            build::float("MouseAccelerationPower", self.acceleration[1]),
            build::float("MouseAccelerationMax", self.acceleration[2]),
            build::float("DoubleClickTime", 0.3),
            build::float("MouseSensitivity", self.sensitivity),
            build::flag("bSingleTapWallDodge", true),
        ]
    }
}

const OLD: Own<'_> = Own {
    custom: true,
    single: false,
    shared: ("CrossCross2", 0.45, [0.0, 1.0, 0.1, 0.9]),
    smoothing: false,
    invert: true,
    acceleration: [0.25, 1.5, 9.0],
    sensitivity: 0.0031,
};
const NEW: Own<'_> = Own {
    custom: false,
    single: true,
    shared: ("CrossDot", 1.0, WHITE),
    smoothing: true,
    invert: false,
    acceleration: [0.0, 0.0, 0.0],
    sensitivity: 0.02,
};

const BLUE: [f32; 4] = [0.1, 0.2, 0.9, 0.75];
const OLD_WEAPONS: [Weapon<'_>; 4] = [
    ("Sniper_Settings", "CrossPointer", 0.3, BLUE),
    ("OldGun_Settings", "CrossDot", 1.0, WHITE),
    ("ShockRifle_Settings", "CrossCircle1", 0.812_345, BLUE),
    ("FlakCannon_Settings", "None", 2.5, WHITE),
];
const NEW_WEAPONS: [Weapon<'_>; 4] = [
    ("ShockRifle_Settings", "CrossCircle5", 1.0, WHITE),
    ("FlakCannon_Settings", "CrossBracket5", 0.8, WHITE),
    ("LightningRifle_Settings", "Sniper", 1.0, WHITE),
    ("Sniper_Settings", "Sniper", 1.0, WHITE),
];
const OLD_ACTIONS: [Binds<'_>; 6] = [
    ("Slide", ["ThumbMouseButton2", "LeftAlt", "None"]),
    ("BuyMenu", ["N", "None", "None"]),
    (
        "Fire",
        ["LeftMouseButton", "NumPadZero", "Gamepad_RightTrigger"],
    ),
    ("Jump", ["RightMouseButton", "None", "None"]),
    ("AltFire", ["SpaceBar", "None", "Gamepad_LeftTrigger"]),
    ("Taunt1", ["None", "None", "None"]),
];
const NEW_ACTIONS: [Binds<'_>; 6] = [
    ("Jump", ["SpaceBar", "None", "Gamepad_FaceButton_Bottom"]),
    (
        "AltFire",
        ["RightMouseButton", "None", "Gamepad_LeftTrigger"],
    ),
    ("Fire", ["LeftMouseButton", "None", "Gamepad_RightTrigger"]),
    ("Taunt1", ["J", "None", "Gamepad_DPad_Left"]),
    ("SeasonOnly", ["X", "None", "None"]),
    ("Slide", ["ThumbMouseButton", "None", "None"]),
];

fn old_profile() -> Vec<u8> {
    made(CLASSIC, &OLD.fields(), &OLD_WEAPONS, &OLD_ACTIONS)
}

fn new_profile() -> Vec<u8> {
    made(SEASON, &NEW.fields(), &NEW_WEAPONS, &NEW_ACTIONS)
}

/// What [`new_profile`] has to be after taking `parts` over from
/// [`old_profile`], written by the test and not by what it tests.
fn expected(parts: &[Category]) -> Vec<u8> {
    let mut own = NEW;
    let (mut weapons, mut actions) = (NEW_WEAPONS, NEW_ACTIONS);
    if parts.contains(&Category::Crosshairs) {
        (own.custom, own.single, own.shared) = (OLD.custom, OLD.single, OLD.shared);
        weapons[0] = OLD_WEAPONS[2];
        weapons[1] = OLD_WEAPONS[3];
        weapons[3] = OLD_WEAPONS[0];
    }
    if parts.contains(&Category::Keybinds) {
        actions[0] = OLD_ACTIONS[3];
        actions[1] = OLD_ACTIONS[4];
        actions[2] = OLD_ACTIONS[2];
        actions[3] = OLD_ACTIONS[5];
        actions[5] = OLD_ACTIONS[0];
    }
    if parts.contains(&Category::Mouse) {
        (own.smoothing, own.invert) = (OLD.smoothing, OLD.invert);
        (own.acceleration, own.sensitivity) = (OLD.acceleration, OLD.sensitivity);
    }
    made(SEASON, &own.fields(), &weapons, &actions)
}

fn pair(old: &[u8], new: &[u8]) -> Result<Pair, Reason> {
    let old = Profile::read(old, CLASSIC).map_err(|_| Reason::Unsupported)?;
    let new = Profile::read(new, SEASON).map_err(|_| Reason::TargetUnsupported)?;
    Pair::new(old, new)
}

/// Every choice of some of `all`.
fn choices(all: &[Category]) -> Vec<Vec<Category>> {
    (0..1_u32 << all.len())
        .map(|bits| {
            let picked = all.iter().enumerate();
            picked
                .filter(|(at, _)| bits >> at & 1 == 1)
                .map(|(_, one)| *one)
                .collect()
        })
        .collect()
}

// ---- The file ------------------------------------------------------------------

const ENGINE_OLD: &[u8] = include_bytes!("../../tests/fixtures/season-profile-511.bin");
const ENGINE_NEW: &[u8] = include_bytes!("../../tests/fixtures/season-profile-522.bin");

#[test]
fn a_profile_is_written_as_it_was_read() {
    for (bytes, version, other) in [
        (ENGINE_OLD, CLASSIC, SEASON),
        (ENGINE_NEW, SEASON, CLASSIC),
        (&old_profile(), CLASSIC, SEASON),
        (&new_profile(), SEASON, CLASSIC),
    ] {
        let profile = Profile::read(bytes, version).expect("a profile");
        assert!(profile.bytes() == bytes);
        // No other version is taken for it, nor is one without a version.
        assert_eq!(Profile::read(bytes, other), Err(ProfileError::Unsupported));
        assert_eq!(
            Profile::read(&bytes[8..], version),
            Err(ProfileError::Unsupported)
        );
    }
}

/// Nothing a broken file says is believed: it is refused, or it is a file that
/// would be written exactly like that.
#[test]
fn a_damaged_profile_is_refused() {
    let whole = made(SEASON, &NEW.fields(), &NEW_WEAPONS[..1], &NEW_ACTIONS[..1]);
    for len in 0..whole.len() {
        assert!(Profile::read(&whole[..len], SEASON).is_err(), "{len}");
    }
    assert!(Profile::read(&[&whole[..], &[0]].concat(), SEASON).is_err());
    for at in 0..whole.len() {
        for change in [0x01, 0x20, 0x80, 0xff] {
            let mut bytes = whole.clone();
            bytes[at] ^= change;
            if let Ok(profile) = Profile::read(&bytes, SEASON) {
                assert!(profile.bytes() == bytes, "{at}");
            }
        }
    }
    let large = vec![0; MAX_BYTES + 1];
    assert_eq!(
        Profile::read(&large, SEASON),
        Err(ProfileError::Unsupported)
    );
}

#[test]
fn a_profile_that_contradicts_itself_is_refused() {
    let one = |field: Vec<u8>| build::file(SEASON, &[field]);
    let read = |bytes: &[u8]| Profile::read(bytes, SEASON).map(drop);
    let none = build::ended(&[]);
    assert_eq!(read(&one(build::int("A", 1))), Ok(()));

    let twice = build::file(SEASON, &[build::int("Same", 1), build::float("sAME", 1.0)]);
    let mut inside = build::list("GameActions", "Key", &[none.clone(), none.clone()]);
    // One entry more than there are, and one less. The count is what comes
    // first after the tag.
    let of = build::text("StructProperty");
    let count = build::raw("GameActions", "ArrayProperty", &of, &[]).len();
    let mut less = inside.clone();
    assert_eq!(inside[count], 2);
    (inside[count], less[count]) = (3, 1);
    let mut deep = none.clone();
    for _ in 0..12 {
        deep = build::ended(&[build::raw(
            "Key",
            "StructProperty",
            &build::of("Key"),
            &deep,
        )]);
    }
    let types = [build::text("NameProperty"), build::text("StructProperty")].concat();
    let weapons = |body: &[u8]| build::raw("WeaponCustomizations", "MapProperty", &types, body);
    let mut guid = build::file(SEASON, &[]);
    let end = guid.len();
    guid[end - 4] = 1;
    for (what, bytes) in [
        ("one name twice", twice),
        ("too many entries", one(inside)),
        ("too few entries", one(less)),
        (
            "an endless nesting",
            one(build::raw("A", "StructProperty", &build::of("Key"), &deep)),
        ),
        (
            "a short number",
            one(build::raw("A", "FloatProperty", &[], &[0; 3])),
        ),
        (
            "a long number",
            one(build::raw("A", "IntProperty", &[], &[0; 5])),
        ),
        (
            "a switch with a value",
            one(build::raw("A", "BoolProperty", &[1], &[1])),
        ),
        (
            "half a switch",
            one(build::raw("A", "BoolProperty", &[2], &[])),
        ),
        (
            "a short color",
            one(build::raw(
                "A",
                "StructProperty",
                &build::of("LinearColor"),
                &[0; 12],
            )),
        ),
        (
            "a text without an end",
            one(build::raw("A", "StrProperty", &[], &[2, 0, 0, 0, 65, 66])),
        ),
        (
            "a text that goes on",
            one(build::raw("A", "StrProperty", &[], &[1, 0, 0, 0, 0, 0])),
        ),
        (
            "a text of no length",
            one(build::raw("A", "StrProperty", &[], &[0, 0, 0, 0x80])),
        ),
        ("keys to remove", one(weapons(&[1, 0, 0, 0, 0, 0, 0, 0]))),
        ("a map of millions", one(weapons(&[0, 0, 0, 0, 0, 0, 0, 1]))),
        (
            "a list of less than nothing",
            one(build::raw(
                "GameActions",
                "ArrayProperty",
                &build::text("StructProperty"),
                &[&[0xff; 4][..], &none].concat(),
            )),
        ),
        ("an identity at the end", guid),
    ] {
        assert!(read(&bytes).is_err(), "{what}");
    }
}

// ---- What goes where -----------------------------------------------------------

/// Each of the three parts alone and every combination, against files the test
/// has written itself. That is also the proof that nothing else changes.
#[test]
fn only_the_chosen_values_change() {
    let (old, new) = (old_profile(), new_profile());
    let pair = pair(&old, &new).expect("both");
    for parts in choices(&PROFILE_PARTS) {
        let merged = pair.merged(&parts).expect("merged");
        assert!(merged == expected(&parts), "{parts:?}");
        // Read from the disk again, there is nothing left to do.
        let again = self::pair(&old, &merged).expect("both");
        for part in &parts {
            let found = again.look(*part).expect("readable");
            assert!(found.changes.is_empty(), "{part:?}: {found:?}");
        }
    }
    // The check that stands behind this notices everything that isn't meant.
    let all = expected(&PROFILE_PARTS);
    for (parts, bytes) in [
        (&PROFILE_PARTS[..2], &all),
        (&PROFILE_PARTS[..], &new),
        (&PROFILE_PARTS[..], &old),
    ] {
        assert!(pair.check(parts, bytes).is_err());
    }
    for at in 8..all.len() {
        let mut bytes = all.clone();
        bytes[at] ^= 1;
        assert!(pair.check(&PROFILE_PARTS, &bytes).is_err(), "{at}");
    }
}

#[test]
fn the_player_is_told_what_changes_by_name() {
    let pair = pair(&old_profile(), &new_profile()).expect("both");
    let found = pair.look(Category::Crosshairs).expect("readable");
    let gone = |what| Skipped {
        what,
        why: Why::NotInSeason,
        holder: None,
    };
    assert_eq!(
        found.changes,
        [
            "custom_crosshairs",
            "single_crosshair",
            "shared_crosshair",
            "Sniper_Settings",
            "ShockRifle_Settings",
            "FlakCannon_Settings"
        ]
    );
    // A name that is in no list is not passed on.
    assert_eq!(found.skipped, [gone("other")]);
    assert_eq!((found.same, found.kept), (0, 1));

    let found = pair.look(Category::Keybinds).expect("readable");
    assert_eq!(
        found.changes,
        ["Jump", "AltFire", "Fire", "Taunt1", "Slide"]
    );
    assert_eq!(found.skipped, [gone("BuyMenu")]);
    assert_eq!((found.same, found.kept), (0, 1));

    let found = pair.look(Category::Mouse).expect("readable");
    assert_eq!(
        found.changes,
        [
            "sensitivity",
            "inversion",
            "smoothing",
            "acceleration",
            "acceleration_power",
            "acceleration_max"
        ]
    );
    assert!(found.skipped.is_empty());
}

/// Values the game left out because they are the default are values too, and a
/// property that isn't there is made where the game would write it.
#[test]
fn defaults_that_are_not_written_are_taken_over() {
    let weapons = [("Sniper_Settings", "CrossDot", 1.0, WHITE)];
    let binds = [("Fire", ["F", "None", "None"])];
    let bare = |version, more: &[Vec<u8>]| made(version, more, &weapons, &binds);
    let sensitivity = build::float("MouseSensitivity", 0.5);

    // From nothing but defaults: everything written becomes the default.
    let old = bare(CLASSIC, std::slice::from_ref(&sensitivity));
    let own = Own {
        custom: false,
        single: false,
        shared: ("None", 1.0, WHITE),
        smoothing: false,
        invert: false,
        acceleration: [0.0; 3],
        sensitivity: 0.5,
    };
    let new = bare(SEASON, &OLD.fields());
    let merged = pair(&old, &new).unwrap().merged(&PROFILE_PARTS).unwrap();
    assert!(merged == bare(SEASON, &own.fields()));

    // To nothing but defaults: only what is different is made.
    let mut few = OLD.fields();
    few.truncate(4);
    let old = bare(
        CLASSIC,
        &[&few[..], std::slice::from_ref(&sensitivity)].concat(),
    );
    let new = bare(SEASON, &[]);
    let pair = pair(&old, &new).unwrap();
    let merged = pair.merged(&PROFILE_PARTS).unwrap();
    let profile = Profile::read(&merged, SEASON).expect("a profile");
    let text = format!("{:?}", profile.fields);
    let at = |name: &str| text.find(&format!("name: \"{name}\""));
    assert!(at("bCustomWeaponCrosshairs") < at("SingleCustomWeaponCrosshair"));
    assert!(at("SingleCustomWeaponCrosshair") < at("WeaponCustomizations"));
    assert!(at("GameActions") < at("MouseSensitivity"));
    for not_made in [
        "bSingleCustomWeaponCrosshair",
        "bInvertMouse",
        "MouseAcceleration",
    ] {
        assert_eq!(at(not_made), None, "{not_made}");
    }
}

#[test]
fn floats_stay_what_they_were_to_the_last_bit() {
    for value in [
        0.0031_f32,
        0.0005,
        0.005,
        1.0 / 3.0,
        f32::MIN_POSITIVE,
        17.0,
    ] {
        let own = Own {
            sensitivity: value,
            ..OLD
        };
        let old = made(CLASSIC, &own.fields(), &OLD_WEAPONS, &OLD_ACTIONS);
        let merged = pair(&old, &new_profile())
            .unwrap()
            .merged(&[Category::Mouse])
            .unwrap();
        let mut expected = NEW;
        (expected.smoothing, expected.invert) = (OLD.smoothing, OLD.invert);
        (expected.acceleration, expected.sensitivity) = (OLD.acceleration, value);
        assert!(merged == made(SEASON, &expected.fields(), &NEW_WEAPONS, &NEW_ACTIONS));
    }
}

#[test]
fn numbers_that_are_none_are_not_taken_over() {
    let look = |own: &Own<'_>, weapons: &[Weapon<'_>], part| {
        let old = made(CLASSIC, &own.fields(), weapons, &OLD_ACTIONS);
        pair(&old, &new_profile()).unwrap().look(part).map(drop)
    };
    for bad in [f32::NAN, f32::INFINITY, -0.01, 0.0] {
        let own = Own {
            sensitivity: bad,
            ..OLD
        };
        let found = look(&own, &OLD_WEAPONS, Category::Mouse);
        assert_eq!(found, Err(Reason::Invalid), "{bad}");
        // The other parts don't suffer from it.
        assert_eq!(look(&own, &OLD_WEAPONS, Category::Crosshairs), Ok(()));
    }
    let acceleration = [0.0, f32::NEG_INFINITY, 0.0];
    let own = Own {
        acceleration,
        ..OLD
    };
    let found = look(&own, &OLD_WEAPONS, Category::Mouse);
    assert_eq!(found, Err(Reason::Invalid));

    let color = [0.0, f32::NAN, 0.0, 1.0];
    let own = Own {
        shared: ("CrossDot", 1.0, color),
        ..OLD
    };
    let found = look(&own, &OLD_WEAPONS, Category::Crosshairs);
    assert_eq!(found, Err(Reason::Invalid));
    let weapons = [("OldGun_Settings", "CrossDot", f32::INFINITY, WHITE)];
    let found = look(&OLD, &weapons, Category::Crosshairs);
    assert_eq!(found, Err(Reason::Invalid));
}

#[test]
fn a_reticle_the_season_cannot_show_is_left_out() {
    let weapons = [
        ("sniper_settings", "crossTRIAD2", 0.5, BLUE),
        ("ShockRifle_Settings", "MyOwnReticle", 1.0, BLUE),
        ("FlakCannon_Settings", "CrossDot", 11.0, BLUE),
        ("LightningRifle_Settings", "CrossDot", 0.0, BLUE),
    ];
    let skipped = |what| Skipped {
        what,
        why: Why::Reticle,
        holder: None,
    };
    let own = Own {
        single: false,
        ..OLD
    };
    let old = made(CLASSIC, &own.fields(), &weapons, &OLD_ACTIONS);
    let found_pair = pair(&old, &new_profile()).unwrap();
    let found = found_pair.look(Category::Crosshairs).unwrap();
    assert_eq!(
        found.skipped,
        [
            skipped("ShockRifle_Settings"),
            skipped("FlakCannon_Settings"),
            skipped("LightningRifle_Settings")
        ]
    );
    let mut expected = NEW_WEAPONS;
    // By its name to the game, and in the spelling of its own list.
    expected[3] = ("Sniper_Settings", "CrossTriad2", 0.5, BLUE);
    let mut season = NEW;
    (season.custom, season.single, season.shared) = (own.custom, own.single, own.shared);
    assert!(
        found_pair.merged(&[Category::Crosshairs]).unwrap()
            == made(SEASON, &season.fields(), &expected, &NEW_ACTIONS)
    );

    // One crosshair for everything, and it is none: then the season keeps how
    // it does it, too.
    let shared = ("MyOwnReticle", 1.0, WHITE);
    let own = Own {
        single: true,
        shared,
        ..OLD
    };
    let old = made(CLASSIC, &own.fields(), &weapons[..1], &OLD_ACTIONS);
    let season = Own {
        custom: false,
        single: false,
        ..NEW
    };
    let new = made(SEASON, &season.fields(), &NEW_WEAPONS, &NEW_ACTIONS);
    let found_pair = pair(&old, &new).unwrap();
    let found = found_pair.look(Category::Crosshairs).unwrap();
    assert_eq!(
        found.skipped,
        ["custom_crosshairs", "single_crosshair", "shared_crosshair"].map(skipped)
    );
    assert_eq!(found.changes, ["Sniper_Settings"]);
    assert!(
        found_pair.merged(&[Category::Crosshairs]).unwrap()
            == made(SEASON, &season.fields(), &expected, &NEW_ACTIONS)
    );
}

fn binds(old: &[Binds<'_>], new: &[Binds<'_>], expected: &[Binds<'_>]) -> Vec<Skipped> {
    let old = made(CLASSIC, &OLD.fields(), &OLD_WEAPONS, old);
    let file = |actions: &[Binds<'_>]| made(SEASON, &NEW.fields(), &NEW_WEAPONS, actions);
    let pair = pair(&old, &file(new)).expect("both");
    let merged = pair.merged(&[Category::Keybinds]).expect("merged");
    assert!(merged == file(expected), "{expected:?}");
    pair.look(Category::Keybinds).expect("readable").skipped
}

#[test]
fn a_key_that_is_taken_is_left_alone() {
    const NO: &str = "None";
    let conflict = |what, holder| Skipped {
        what,
        why: Why::Conflict,
        holder: Some(holder),
    };
    // Held by an action the old profile doesn't have. All three keys of the one
    // that would get it stay.
    let skipped = binds(
        &[("Fire", ["X", "B", "Gamepad_LeftX"])],
        &[("Talk", ["T", "x", NO]), ("Fire", ["F", NO, NO])],
        &[("Talk", ["T", "x", NO]), ("Fire", ["F", NO, NO])],
    );
    assert_eq!(skipped, [conflict("Fire", "Talk")]);

    // One that is held back is in the way of the next one, and that of another.
    let skipped = binds(
        &[
            ("Jump", ["A", NO, NO]),
            ("Slide", ["B", NO, NO]),
            ("Crouch", ["C", NO, NO]),
            ("Fire", ["Q", NO, NO]),
        ],
        &[
            ("Crouch", ["X", NO, NO]),
            ("Slide", ["C", NO, NO]),
            ("Jump", ["B", NO, NO]),
            ("Fire", ["F", NO, NO]),
            ("Talk", ["A", NO, NO]),
        ],
        &[
            ("Crouch", ["X", NO, NO]),
            ("Slide", ["C", NO, NO]),
            ("Jump", ["B", NO, NO]),
            ("Fire", ["Q", NO, NO]),
            ("Talk", ["A", NO, NO]),
        ],
    );
    assert_eq!(
        skipped,
        [
            conflict("Jump", "Talk"),
            conflict("Slide", "Jump"),
            conflict("Crouch", "Slide")
        ]
    );

    // Two actions may change places, and share a key if they did so before, in
    // either game.
    let skipped = binds(
        &[
            ("Jump", ["A", NO, "Gamepad_DPad_Down"]),
            ("Fire", ["B", "G", "Gamepad_DPad_Down"]),
            ("Talk", ["K", NO, NO]),
        ],
        &[
            ("Jump", ["B", NO, NO]),
            ("Fire", ["A", NO, NO]),
            ("Talk", ["Y", "K", NO]),
            ("TeamTalk", ["K", NO, NO]),
        ],
        &[
            ("Jump", ["A", NO, "Gamepad_DPad_Down"]),
            ("Fire", ["B", "G", "Gamepad_DPad_Down"]),
            ("Talk", ["K", NO, NO]),
            ("TeamTalk", ["K", NO, NO]),
        ],
    );
    assert_eq!(skipped, []);
}

#[test]
fn a_key_the_season_does_not_know_is_left_out() {
    let skipped = binds(
        &[
            (
                "FIRE",
                [
                    "leftmousebutton",
                    "MotionController_Left_Thumbstick",
                    "None",
                ],
            ),
            ("jump", ["spacebar", "ThumbMouseButton", "None"]),
            ("SwitchWeapon1", ["One", "MouseScrollUp", "None"]),
        ],
        &[
            ("SwitchWeapon1", ["One", "None", "None"]),
            ("Jump", ["SpaceBar", "None", "None"]),
            ("Fire", ["LeftMouseButton", "None", "None"]),
        ],
        &[
            ("SwitchWeapon1", ["One", "MouseScrollUp", "None"]),
            // What is the same to the game stays as it was written.
            ("Jump", ["SpaceBar", "ThumbMouseButton", "None"]),
            ("Fire", ["LeftMouseButton", "None", "None"]),
        ],
    );
    let why = |one: &Skipped| (one.what, one.why);
    assert_eq!(
        skipped.iter().map(why).collect::<Vec<_>>(),
        [("Fire", Why::Key)]
    );
}

/// Two of one name, an entry that lacks something the game always writes, one
/// that says it is another, and a game that is too old. Only the part that has
/// it suffers.
#[test]
fn an_unclear_profile_gives_nothing() {
    let old = old_profile();
    let look =
        |old: &[u8], new: &[u8], part| pair(old, new).and_then(|pair| pair.look(part).map(drop));
    let twice = [OLD_ACTIONS[0], ("sLIDE", ["A", "None", "None"])];
    let actions = made(CLASSIC, &OLD.fields(), &OLD_WEAPONS, &twice);
    let found = look(&actions, &new_profile(), Category::Keybinds);
    assert_eq!(found, Err(Reason::Unsupported));
    assert_eq!(look(&actions, &new_profile(), Category::Mouse), Ok(()));
    let actions = made(SEASON, &NEW.fields(), &NEW_WEAPONS, &twice);
    let found = look(&old, &actions, Category::Keybinds);
    assert_eq!(found, Err(Reason::TargetUnsupported));
    assert_eq!(look(&old, &actions, Category::Crosshairs), Ok(()));

    let weapons = [OLD_WEAPONS[0], ("SNIPER_Settings", "None", 1.0, WHITE)];
    let weapons = made(CLASSIC, &OLD.fields(), &weapons, &OLD_ACTIONS);
    let found = look(&weapons, &new_profile(), Category::Crosshairs);
    assert_eq!(found, Err(Reason::Unsupported));
    assert_eq!(look(&weapons, &new_profile(), Category::Keybinds), Ok(()));

    let other = weapon(CLASSIC, ("FlakCannon_Settings", "None", 1.0, WHITE));
    let lacking = build::ended(&[build::name("WeaponCustomizationTag", "Sniper_Settings")]);
    for entry in [other, lacking] {
        let weapons = build::map("WeaponCustomizations", &[("Sniper_Settings", entry)]);
        let old = build::file(CLASSIC, &[revision(43), weapons]);
        let found = look(&old, &new_profile(), Category::Crosshairs);
        assert_eq!(found, Err(Reason::Unsupported));
    }
    let nameless = build::ended(&[build::name("GameActionTag", "Fire")]);
    let list = build::list("GameActions", "KeyConfigurationInfo", &[nameless]);
    let found = look(
        &build::file(CLASSIC, &[revision(43), list]),
        &new_profile(),
        Category::Keybinds,
    );
    assert_eq!(found, Err(Reason::Unsupported));

    // A profile without any action, and one with none the season has.
    for actions in [&[][..], &OLD_ACTIONS[1..2]] {
        let old = made(CLASSIC, &OLD.fields(), &OLD_WEAPONS, actions);
        let found = look(&old, &new_profile(), Category::Keybinds);
        assert_eq!(found, Err(Reason::Nothing));
    }
    // Another type under a known name.
    let wrong = build::file(CLASSIC, &[revision(43), build::int("MouseSensitivity", 1)]);
    let found = look(&wrong, &new_profile(), Category::Mouse);
    assert_eq!(found, Err(Reason::Unsupported));

    for (classic, season, expected) in [
        (31, 43, Err(Reason::Unsupported)),
        (43, 39, Err(Reason::TargetUnsupported)),
        (32, 40, Ok(())),
    ] {
        let sensitivity = build::float("MouseSensitivity", 0.5);
        let old = build::file(CLASSIC, &[revision(classic), sensitivity.clone()]);
        let new = build::file(SEASON, &[revision(season), sensitivity]);
        assert_eq!(look(&old, &new, Category::Mouse), expected);
    }
}

/// Files of the real engines: 50 actions in an order of their own on one side,
/// 40 on the other. `NCP_SEASON_MERGED` names a file to put the result in, for
/// the engine to read.
#[test]
fn what_the_engines_wrote_is_merged() {
    let pair = pair(ENGINE_OLD, ENGINE_NEW).expect("both");
    let found = PROFILE_PARTS.map(|part| pair.look(part).expect("readable"));
    let counts = found
        .each_ref()
        .map(|one| (one.changes.len(), one.same, one.kept, one.skipped.len()));
    // Crosshairs: two switches, the shared one and 13 weapons, without the
    // grenade launcher.
    assert_eq!(counts, [(16, 0, 0, 1), (12, 25, 1, 13), (6, 0, 0, 0)]);
    let conflicts: Vec<_> = found[1]
        .skipped
        .iter()
        .filter(|one| one.why != Why::NotInSeason)
        .collect();
    // `X` is what the season's own action has, so the rally stays on `E`, and
    // then nobody can walk with that.
    let conflict = |what, holder| Skipped {
        what,
        why: Why::Conflict,
        holder: Some(holder),
    };
    assert_eq!(
        conflicts,
        [
            &conflict("RequestRally", "other"),
            &conflict("MoveForward", "RequestRally")
        ]
    );
    let merged = pair.merged(&PROFILE_PARTS).expect("merged");
    if let Some(path) = std::env::var_os("NCP_SEASON_MERGED") {
        fs::write(path, &merged).expect("written");
    }
    assert!(Profile::read(&merged, SEASON).is_ok());
}

// ---- Files ---------------------------------------------------------------------

type Tree = BTreeMap<String, (Vec<u8>, Option<SystemTime>)>;

/// Both games' folders.
struct Desk {
    dir: TempDir,
}

const MOD: &str = "profiles/329/Saved/Config/Mod.ini";
const HUD: &str = "profiles/329/Saved/NetcodePlus/HUDLayout.json";
const OWN_PROFILE: &str = "profiles/329/Saved/user_profile_2.4.27.local";
const OLD_MOD: &[u8] = b"\xef\xbb\xbf[UTPUGS_STATS]\r\nSendStats=True\r\n; mine\n[A]\r\nB=\"C//D\"";
const NEW_MOD: &[u8] = b"[UTPUGS_STATS]\r\nSendStats=False\r\n[Season]\r\nKeep=1\r\n";
const OLD_HUD: &[u8] = b"{\"Boxes\": [1, 2, 3]}\n\n";

impl Desk {
    /// Somebody who has played both: the HUD is the same already, the other
    /// files are not.
    fn new() -> Self {
        let desk = Self {
            dir: tempfile::tempdir().expect("a folder"),
        };
        desk.put("classic/Saved/Config/Mod.ini", OLD_MOD);
        desk.put("classic/Saved/NetcodePlus/HUDLayout.json", OLD_HUD);
        desk.put("classic/Saved/user_profile_2.local", &old_profile());
        // Not what is asked for, and there all the same.
        desk.put(
            "classic/Saved/user_profile_2-PC.local",
            b"a copy OneDrive made",
        );
        desk.put("classic/Saved/user_profile_2.4.27.local", b"an older one");
        desk.put("classic/Saved/Cloud/1234/user_profile_2", b"somebody's");
        desk.put("classic/Saved/Config/WindowsNoEditor/Input.ini", b"keys");
        desk.put(MOD, NEW_MOD);
        desk.put(HUD, OLD_HUD);
        desk.put(OWN_PROFILE, &new_profile());
        desk.put(
            "profiles/329/Saved/Config/WindowsNoEditor/Input.ini",
            b"own",
        );
        desk.put("profiles/329/Saved/user_progression_2.local", b"progress");
        desk.put("profiles/330/Saved/Config/Mod.ini", b"another release's");
        desk
    }

    fn at(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.dir.path().into(), |at: PathBuf, part| at.join(part))
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        let path = self.at(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.at(path)).unwrap();
    }

    fn classic(&self) -> PathBuf {
        self.at("classic/Saved")
    }

    fn profile(&self) -> PathBuf {
        self.at("profiles/329")
    }

    fn look(&self) -> Preview {
        look(Some(&self.classic()), &self.profile())
    }

    fn apply(&self, shown: &Preview, chosen: &[Category]) -> Result<Report, Stale> {
        apply(Some(&self.classic()), &self.profile(), shown, chosen)
    }

    /// Every file and folder, with what is in it and when it was changed.
    fn tree(&self) -> Tree {
        fn walk(root: &Path, folder: &Path, all: &mut Tree) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                let name = name.replace('\\', "/");
                if path.is_dir() {
                    all.insert(name + "/", (Vec::new(), None));
                    walk(root, &path, all);
                } else {
                    let changed = fs::metadata(&path).unwrap().modified().ok();
                    all.insert(name, (fs::read(&path).unwrap(), changed));
                }
            }
        }
        let mut all = Tree::new();
        walk(self.dir.path(), self.dir.path(), &mut all);
        all
    }
}

fn of(preview: &Preview, category: Category) -> &Look {
    let mut all = preview.looks.iter();
    all.find(|one| one.category == category).unwrap()
}

fn states(preview: &Preview) -> Vec<(State, Option<Reason>)> {
    preview
        .looks
        .iter()
        .map(|one| (one.state, one.reason))
        .collect()
}

/// The files of `tree` outside the backups, as they should be after `chosen`.
fn without_backups(tree: &Tree) -> Tree {
    let mut tree = tree.clone();
    tree.retain(|path, _| !path.starts_with("profiles/329/Backups/"));
    tree
}

/// Somebody who played before, with every choice there is.
#[test]
fn every_choice_changes_its_own_files_and_keeps_the_old_ones() {
    use Category::{Crosshairs, Hud, Keybinds, Mod, Mouse};
    for chosen in choices(&Category::ALL) {
        let desk = Desk::new();
        let before = desk.tree();
        let shown = desk.look();
        // Looking leaves no trace.
        assert_eq!(desk.tree(), before);
        let available = (State::Available, None);
        let unchanged = (State::Unchanged, None);
        assert_eq!(
            states(&shown),
            [available, unchanged, available, available, available]
        );
        assert!(of(&shown, Mod).replaces && of(&shown, Hud).replaces);

        let done = desk.apply(&shown, &chosen);
        let after = desk.tree();
        if chosen.is_empty() {
            assert_eq!(done, Err(Stale));
            assert_eq!(after, before);
            continue;
        }
        let done = done.expect("as shown");
        assert_eq!(done.problem, None);
        let outcome = |one: &Category| match one {
            Hud => (*one, Outcome::Unchanged),
            _ => (*one, Outcome::Imported),
        };
        assert_eq!(
            done.outcomes,
            chosen.iter().map(outcome).collect::<Vec<_>>()
        );

        // The files are what they should be, and all others as they were, down
        // to when they were changed.
        let mut expected_tree = before.clone();
        let parts: Vec<Category> = [Crosshairs, Keybinds, Mouse]
            .into_iter()
            .filter(|one| chosen.contains(one))
            .collect();
        let mut changed = Vec::new();
        if chosen.contains(&Mod) {
            changed.push((MOD, OLD_MOD.to_vec()));
        }
        if !parts.is_empty() {
            changed.push((OWN_PROFILE, expected(&parts)));
        }
        for (path, bytes) in &changed {
            assert!(after[*path].0 == *bytes, "{chosen:?} {path}");
            expected_tree.insert((*path).into(), after[*path].clone());
        }
        assert_eq!(without_backups(&after), { expected_tree });

        // The copies are the old files, one of each, under their own names.
        let Some(backup) = &done.backup else {
            assert!(changed.is_empty());
            assert_eq!(after, before);
            continue;
        };
        assert_eq!(
            backup.parent(),
            Some(desk.profile().join("Backups").as_path())
        );
        let name = backup.file_name().unwrap().to_str().unwrap();
        let root = format!("profiles/329/Backups/{name}/");
        let copies: Vec<(&str, &Vec<u8>)> = after
            .iter()
            .filter(|(path, _)| !path.ends_with('/'))
            .filter_map(|(path, file)| Some((path.strip_prefix(&root)?, &file.0)))
            .collect();
        let mut wanted: Vec<(&str, &Vec<u8>)> = changed
            .iter()
            .map(|(path, _)| {
                let inside = path.strip_prefix("profiles/329/").unwrap();
                (inside, &before[*path].0)
            })
            .collect();
        wanted.sort();
        assert_eq!(copies, wanted);

        // Copied back, everything is as before.
        for (inside, bytes) in copies {
            desk.put(&format!("profiles/329/{inside}"), bytes);
        }
        let contents = |tree: &Tree| -> Vec<(String, Vec<u8>)> {
            let mut all: Vec<_> = without_backups(tree)
                .into_iter()
                .map(|(path, file)| (path, file.0))
                .collect();
            all.retain(|(path, _)| path != "profiles/329/Backups/");
            all
        };
        assert_eq!(contents(&desk.tree()), contents(&before));
    }
}

#[test]
fn a_second_time_there_is_nothing_to_do() {
    let desk = Desk::new();
    let done = desk.apply(&desk.look(), &Category::ALL).expect("as shown");
    assert_eq!(done.problem, None);
    let before = desk.tree();
    let shown = desk.look();
    assert!(shown.looks.iter().all(|one| one.state == State::Unchanged));
    let again = desk.apply(&shown, &Category::ALL).expect("as shown");
    assert_eq!(again.backup, None);
    assert!(again
        .outcomes
        .iter()
        .all(|(_, outcome)| *outcome == Outcome::Unchanged));
    assert_eq!(desk.tree(), before);

    // And changed again within the same second, both copies are kept.
    for text in ["one", "two"] {
        desk.put(MOD, text.as_bytes());
        let done = desk.apply(&desk.look(), &[Category::Mod]).unwrap();
        let copy = done.backup.unwrap().join("Saved/Config/Mod.ini");
        assert_eq!(fs::read_to_string(copy).unwrap(), text);
    }
    let backups = fs::read_dir(desk.profile().join("Backups")).unwrap();
    assert_eq!(backups.count(), 3);
}

/// Before the season's game was ever started there is no profile to put
/// anything into, and none is made.
#[test]
fn without_a_profile_of_its_own_the_files_still_go() {
    let desk = Desk::new();
    fs::remove_dir_all(desk.at("profiles")).unwrap();
    let before = desk.tree();
    let shown = desk.look();
    assert_eq!(desk.tree(), before);
    let launch = (State::Unavailable, Some(Reason::LaunchFirst));
    let available = (State::Available, None);
    assert_eq!(
        states(&shown),
        [available, available, launch, launch, launch]
    );
    assert!(!of(&shown, Category::Mod).replaces && !of(&shown, Category::Hud).replaces);

    // One that can't be had spoils the whole choice, and nothing is written.
    let all = desk.apply(&shown, &Category::ALL);
    assert_eq!(all, Err(Stale));
    assert_eq!(desk.tree(), before);

    let chosen = [Category::Mod, Category::Hud];
    let done = desk.apply(&shown, &chosen).expect("as shown");
    // Nothing was replaced, so there is nothing to keep.
    assert_eq!((done.backup, done.problem), (None, None));
    assert_eq!(fs::read(desk.at(MOD)).unwrap(), OLD_MOD);
    assert_eq!(fs::read(desk.at(HUD)).unwrap(), OLD_HUD);
    assert!(!desk.at(OWN_PROFILE).exists());
    assert!(!desk.profile().join("Backups").exists());
}

#[test]
fn what_cannot_be_read_is_said_and_the_rest_goes() {
    use Category::{Crosshairs, Hud, Keybinds, Mod, Mouse};
    let reasons = |desk: &Desk| -> Vec<Option<Reason>> {
        let before = desk.tree();
        let shown = desk.look();
        assert_eq!(desk.tree(), before);
        shown.looks.iter().map(|one| one.reason).collect()
    };
    let parts = |reason| [None, None, Some(reason), Some(reason), Some(reason)];
    const OLD_PROFILE: &str = "classic/Saved/user_profile_2.local";

    let desk = Desk::new();
    desk.remove(OLD_PROFILE);
    assert_eq!(reasons(&desk), parts(Reason::Missing));
    let bad: [(&[u8], Reason); 4] = [
        (b"", Reason::Size),
        (b"something else", Reason::Unsupported),
        (&new_profile(), Reason::Unsupported),
        (&old_profile()[..2000], Reason::Unsupported),
    ];
    for (bytes, reason) in bad {
        desk.put(OLD_PROFILE, bytes);
        assert_eq!(reasons(&desk), parts(reason));
    }
    desk.put(OLD_PROFILE, &vec![7; MAX_BYTES + 1]);
    assert_eq!(reasons(&desk), parts(Reason::Size));
    desk.remove(OLD_PROFILE);
    fs::create_dir(desk.at(OLD_PROFILE)).unwrap();
    assert_eq!(reasons(&desk), parts(Reason::Unreadable));
    // What is fine still goes.
    let done = desk.apply(&desk.look(), &[Mod, Hud]).expect("as shown");
    assert_eq!(done.problem, None);

    let desk = Desk::new();
    for bytes in [&b""[..], b"something else", &old_profile()] {
        desk.put(OWN_PROFILE, bytes);
        assert_eq!(reasons(&desk), parts(Reason::TargetUnsupported));
    }
    desk.put(OWN_PROFILE, &vec![0; MAX_BYTES + 1]);
    assert_eq!(reasons(&desk), parts(Reason::TargetUnsafe));

    // The old game's other files are none of this.
    let desk = Desk::new();
    desk.remove("classic/Saved/Config/Mod.ini");
    desk.remove("classic/Saved/NetcodePlus/HUDLayout.json");
    let missing = Some(Reason::Missing);
    assert_eq!(reasons(&desk), [missing, missing, None, None, None]);
    let chosen = [Crosshairs, Keybinds, Mouse];
    let done = desk.apply(&desk.look(), &chosen).expect("as shown");
    assert_eq!(done.problem, None);
    assert_eq!(fs::read(desk.at(MOD)).unwrap(), NEW_MOD);

    // No old game at all.
    let shown = look(None, &desk.profile());
    let all: Vec<_> = shown.looks.iter().map(|one| one.reason).collect();
    assert_eq!(all, [Some(Reason::NoClassic); 5]);
    assert_eq!(apply(None, &desk.profile(), &shown, &[Mod]), Err(Stale));
    let shown = look(Some(&desk.at("not there")), &desk.profile());
    let all: Vec<_> = shown.looks.iter().map(|one| one.reason).collect();
    assert_eq!(all, [Some(Reason::Missing); 5]);
}

/// A link to the folder `to`, made as a player without rights can.
fn link_folder(to: &Path, at: &Path) {
    #[cfg(windows)]
    {
        let own = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([own(at), own(to)])
            .output()
            .expect("cmd runs");
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, at).expect("a link");
}

/// Nothing is written through a link, into a file with a second name, over one
/// that is protected, or into the old game's own folder.
#[test]
fn an_unsafe_place_is_refused() {
    let refused = |desk: &Desk, category, reason| {
        let before = desk.tree();
        let shown = desk.look();
        assert_eq!(of(&shown, category).reason, Some(reason), "{category:?}");
        assert_eq!(desk.apply(&shown, &[category]), Err(Stale));
        assert_eq!(desk.tree(), before);
    };
    // Each folder on the way, as a link.
    for folder in [
        "profiles",
        "profiles/329",
        "profiles/329/Saved",
        "profiles/329/Saved/Config",
    ] {
        let desk = Desk::new();
        let aside = desk.at("aside");
        fs::rename(desk.at(folder), &aside).unwrap();
        link_folder(&aside, &desk.at(folder));
        refused(&desk, Category::Mod, Reason::TargetUnsafe);
    }
    // A second name for the file: writing into it would change both.
    let desk = Desk::new();
    for (path, category) in [(MOD, Category::Mod), (OWN_PROFILE, Category::Mouse)] {
        fs::hard_link(desk.at(path), desk.at("second")).unwrap();
        refused(&desk, category, Reason::TargetUnsafe);
        desk.remove("second");
        assert_eq!(of(&desk.look(), category).reason, None);
    }
    // A folder in its place.
    desk.remove(MOD);
    fs::create_dir(desk.at(MOD)).unwrap();
    refused(&desk, Category::Mod, Reason::TargetUnsafe);

    // Protected.
    let desk = Desk::new();
    let protect = |on| {
        let mut rights = fs::metadata(desk.at(MOD)).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(on);
        fs::set_permissions(desk.at(MOD), rights).unwrap();
    };
    protect(true);
    refused(&desk, Category::Mod, Reason::TargetReadOnly);
    protect(false);

    // The old game's file as a link, where that can be made.
    let desk = Desk::new();
    let source = desk.at("classic/Saved/Config/Mod.ini");
    fs::rename(&source, desk.at("moved.ini")).unwrap();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(desk.at("moved.ini"), &source).is_ok();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(desk.at("moved.ini"), &source).is_ok();
    if linked {
        refused(&desk, Category::Mod, Reason::Unreadable);
    }

    // Both games in one place, by another name or one inside the other.
    let desk = Desk::new();
    let profile = desk.profile();
    link_folder(&profile.join("Saved"), &desk.at("other name"));
    for classic in [
        profile.join("Saved"),
        profile.clone(),
        desk.at("other name"),
        profile.join("Saved/Config"),
    ] {
        let before = desk.tree();
        let shown = look(Some(&classic), &profile);
        for one in &shown.looks {
            assert_eq!(one.reason, Some(Reason::SameFolder), "{classic:?}");
            let done = apply(Some(&classic), &profile, &shown, &[one.category]);
            assert_eq!(done, Err(Stale));
        }
        assert_eq!(desk.tree(), before);
    }
}

/// What has changed since it was shown is not written. What the player didn't
/// pick may have changed.
#[test]
fn only_what_was_shown_is_written() {
    let changes: [(&str, &[u8], bool, bool); 6] = [
        ("classic/Saved/Config/Mod.ini", b"[New]", false, true),
        (MOD, b"[Newer]", false, true),
        (
            "classic/Saved/user_profile_2.local",
            ENGINE_OLD,
            true,
            false,
        ),
        (OWN_PROFILE, ENGINE_NEW, true, false),
        (OWN_PROFILE, b"broken", true, false),
        (
            "classic/Saved/NetcodePlus/HUDLayout.json",
            b"{}",
            true,
            true,
        ),
    ];
    for (path, bytes, mod_goes, mouse_goes) in changes {
        for (category, goes) in [(Category::Mod, mod_goes), (Category::Mouse, mouse_goes)] {
            let desk = Desk::new();
            let shown = desk.look();
            desk.put(path, bytes);
            let before = desk.tree();
            let done = desk.apply(&shown, &[category]);
            assert_eq!(done.is_ok(), goes, "{path} {category:?}");
            if !goes {
                assert_eq!(desk.tree(), before);
                // Shown again as it is now, it is the player's to decide.
                let now = desk.look();
                assert_ne!(now, shown);
                if of(&now, category).state == State::Available {
                    assert!(desk.apply(&now, &[category]).is_ok());
                }
            }
        }
    }
    // Gone, or for another release's profile.
    let desk = Desk::new();
    let shown = desk.look();
    desk.remove(MOD);
    assert_eq!(desk.apply(&shown, &[Category::Mod]), Err(Stale));
    let shown = desk.look();
    let other = desk.at("profiles/330");
    let done = apply(Some(&desk.classic()), &other, &shown, &[Category::Mod]);
    assert_eq!(done, Err(Stale));
    assert_eq!(
        fs::read(desk.at("profiles/330/Saved/Config/Mod.ini")).unwrap(),
        b"another release's"
    );
    // Also when it looks the same there.
    desk.put("profiles/331/Saved/Config/Mod.ini", b"the same");
    desk.put("profiles/332/Saved/Config/Mod.ini", b"the same");
    let (one, other) = (desk.at("profiles/331"), desk.at("profiles/332"));
    let shown = look(Some(&desk.classic()), &one);
    assert_eq!(shown.looks, look(Some(&desk.classic()), &other).looks);
    let to = |profile: &Path| apply(Some(&desk.classic()), profile, &shown, &[Category::Mod]);
    assert_eq!(to(&other), Err(Stale));
    assert!(to(&one).is_ok());
}

/// Every step in which something can fail, with files that are replaced and one
/// that is new: afterwards all is as it was.
#[test]
fn a_failure_halfway_leaves_everything_as_it_was() {
    let prepare = || {
        let desk = Desk::new();
        desk.remove(HUD);
        desk
    };
    let run = |desk: &Desk, fail: &dyn Fn(Step, usize) -> bool| {
        let shown = desk.look();
        let mut seen = Vec::new();
        let done = apply_with(
            Some(&desk.classic()),
            &desk.profile(),
            &shown,
            &Category::ALL,
            &mut |step, _| {
                seen.push(step);
                let nth = seen.iter().filter(|one| **one == step).count();
                if fail(step, nth) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            },
        );
        (done.expect("as shown"), seen)
    };
    // All of them, when nothing fails.
    let (done, seen) = run(&prepare(), &|_, _| false);
    assert_eq!(done.problem, None);
    let count = |step| seen.iter().filter(|one| **one == step).count();
    assert_eq!(count(Step::Backup), 2);
    assert_eq!(
        [count(Step::Stage), count(Step::Commit), count(Step::Check)],
        [3; 3]
    );
    assert_eq!(count(Step::Restore), 0);

    let steps = [
        (Step::Backup, 2, Problem::Backup),
        (Step::Stage, 3, Problem::Write),
        (Step::Commit, 3, Problem::Write),
        (Step::Check, 3, Problem::Write),
    ];
    for (step, times, problem) in steps {
        for nth in 1..=times {
            let desk = prepare();
            let before = desk.tree();
            let (done, _) = run(&desk, &|at, now| (at, now) == (step, nth));
            assert_eq!(done.problem, Some(problem), "{step:?} {nth}");
            assert!(done
                .outcomes
                .iter()
                .all(|(_, outcome)| *outcome == Outcome::Kept));
            let after = desk.tree();
            let contents = |tree: &Tree| -> Vec<(String, Vec<u8>)> {
                without_backups(tree)
                    .into_iter()
                    .filter(|(path, _)| !path.ends_with('/'))
                    .map(|(path, file)| (path, file.0))
                    .collect()
            };
            assert_eq!(contents(&after), contents(&before), "{step:?} {nth}");
            // The copies are complete, or there are none.
            let copies = after
                .keys()
                .filter(|path| path.contains("/Backups/") && !path.ends_with('/'))
                .count();
            let complete = problem != Problem::Backup;
            assert_eq!(copies, if complete { 2 } else { 0 }, "{step:?} {nth}");
            assert_eq!(done.backup.is_some(), complete);
        }
    }
}

/// When not even the old file can be put back, that is said of it and of no
/// other, and the copy is there.
#[test]
fn what_cannot_be_put_back_is_said() {
    let desk = Desk::new();
    desk.remove(HUD);
    let shown = desk.look();
    let broken = desk.at(MOD);
    let done = apply_with(
        Some(&desk.classic()),
        &desk.profile(),
        &shown,
        &Category::ALL,
        &mut |step, path| match step {
            Step::Check if path.ends_with("user_profile_2.4.27.local") => {
                Err(io::ErrorKind::Other.into())
            }
            Step::Restore if path == broken => Err(io::ErrorKind::Other.into()),
            _ => Ok(()),
        },
    )
    .expect("as shown");
    assert_eq!(done.problem, Some(Problem::Write));
    let kept = Outcome::Kept;
    let outcomes: Vec<_> = done.outcomes.iter().map(|(_, outcome)| *outcome).collect();
    assert_eq!(outcomes, [Outcome::Broken, kept, kept, kept, kept]);
    assert_eq!(fs::read(desk.at(OWN_PROFILE)).unwrap(), new_profile());
    assert!(!desk.at(HUD).exists());
    let copy = done.backup.unwrap().join("Saved/Config/Mod.ini");
    assert_eq!(fs::read(copy).unwrap(), NEW_MOD);
}

/// Somebody else writes to a file right after it was placed, before or while
/// that is undone, or after that. It is found out by reading, and what they
/// wrote stays. Everything else is undone.
#[test]
fn what_is_written_after_an_import_stays() {
    for wrong in [Step::Check, Step::Restore, Step::Exchange, Step::Recheck] {
        let desk = Desk::new();
        let shown = desk.look();
        let mut undoing = false;
        let (own, other) = (desk.at(MOD), desk.at(OWN_PROFILE));
        let done = apply_with(
            Some(&desk.classic()),
            &desk.profile(),
            &shown,
            &Category::ALL,
            &mut |step, path| {
                undoing |= step == Step::Restore;
                // The exchange that is to be disturbed is the one back.
                if step == wrong && path == own && (undoing || step != Step::Exchange) {
                    fs::write(path, b"just saved by a game")?;
                }
                // What makes it undo the first one.
                if step == Step::Check && path == other {
                    return Err(io::ErrorKind::Other.into());
                }
                Ok(())
            },
        )
        .expect("as shown");
        assert_eq!(done.problem, Some(Problem::Write), "{wrong:?}");
        let outcomes: Vec<_> = done.outcomes.iter().map(|(_, outcome)| *outcome).collect();
        let (same, kept) = (Outcome::Unchanged, Outcome::Kept);
        let expected = [Outcome::Changed, same, kept, kept, kept];
        assert_eq!(outcomes, expected, "{wrong:?}");
        let theirs = fs::read(&own).unwrap();
        assert_eq!(theirs, b"just saved by a game", "{wrong:?}");
        assert_eq!(fs::read(&other).unwrap(), new_profile());
        let copy = done.backup.unwrap().join("Saved/Config/Mod.ini");
        assert_eq!(fs::read(copy).unwrap(), NEW_MOD);
    }
}

/// The same with a file that wasn't there before: what somebody else wrote is
/// not removed.
#[test]
fn a_new_file_that_changes_meanwhile_is_not_removed() {
    let desk = Desk::new();
    desk.remove(HUD);
    let shown = desk.look();
    let hud = desk.at(HUD);
    let done = apply_with(
        Some(&desk.classic()),
        &desk.profile(),
        &shown,
        &[Category::Hud],
        &mut |step, path| {
            if step == Step::Check {
                fs::write(path, b"just saved by a game")?;
            }
            Ok(())
        },
    )
    .expect("as shown");
    assert_eq!(done.outcomes, [(Category::Hud, Outcome::Changed)]);
    assert_eq!(fs::read(&hud).unwrap(), b"just saved by a game");
    assert_eq!(done.backup, None);
}

/// Another program has the file open, so an exchange has to wait, and it writes
/// before it closes it. That isn't written over, on the way there or back.
#[test]
fn what_is_written_during_a_wait_stays() {
    for back in [false, true] {
        let desk = Desk::new();
        let shown = desk.look();
        let own = desk.at(MOD);
        let mut tries = 0;
        let done = apply_with(
            Some(&desk.classic()),
            &desk.profile(),
            &shown,
            &[Category::Mod],
            &mut |step, path| {
                if step == Step::Check {
                    return Err(io::ErrorKind::Other.into());
                }
                if step == Step::Exchange {
                    tries += 1;
                    // The second time it is the one back.
                    if tries == 1 + usize::from(back) {
                        fs::write(path, b"just saved by a game")?;
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                }
                Ok(())
            },
        )
        .expect("as shown");
        assert_eq!(tries, 2 + usize::from(back));
        assert_eq!(done.outcomes, [(Category::Mod, Outcome::Changed)]);
        assert_eq!(fs::read(&own).unwrap(), b"just saved by a game");
        let copy = done.backup.unwrap().join("Saved/Config/Mod.ini");
        assert_eq!(fs::read(copy).unwrap(), NEW_MOD);
    }
}

/// A new file can't be put where there is none at the first try: a virus
/// scanner reads it. It gets there with a later one.
#[cfg(windows)]
#[test]
fn a_new_file_that_is_busy_gets_there() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let desk = Desk::new();
    desk.remove(HUD);
    let shown = desk.look();
    let hud = desk.at(HUD);
    let (mut tries, mut scanner) = (0, None);
    let done = apply_with(
        Some(&desk.classic()),
        &desk.profile(),
        &shown,
        &[Category::Hud],
        &mut |step, path| {
            if step == Step::Exchange {
                tries += 1;
                if tries == 2 {
                    scanner = None;
                }
            }
            if step == Step::Commit {
                let staged = fs::read_dir(path.parent().unwrap())?
                    .map(|entry| entry.unwrap().path())
                    .find(|path| {
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with(".tmp")
                    })
                    .expect("a staged file");
                let mut options = fs::OpenOptions::new();
                scanner = Some(options.read(true).share_mode(1).open(staged)?);
            }
            Ok(())
        },
    )
    .expect("as shown");
    assert_eq!(done.outcomes, [(Category::Hud, Outcome::Imported)]);
    assert_eq!((tries, scanner.is_none()), (2, true));
    assert!(hud.exists());
}

/// The same with a real program in the way instead of a pretended one.
#[cfg(windows)]
#[test]
fn a_file_that_is_being_written_is_waited_for() {
    use std::os::windows::fs::OpenOptionsExt as _;

    for writes in [true, false] {
        let desk = Desk::new();
        let shown = desk.look();
        let own = desk.at(MOD);
        let mut writer = None;
        let done = apply_with(
            Some(&desk.classic()),
            &desk.profile(),
            &shown,
            &[Category::Mod],
            &mut |step, path| {
                if step == Step::Commit {
                    let mut options = fs::OpenOptions::new();
                    let mut open = options.write(true).share_mode(0).open(path)?;
                    writer = Some(std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        if writes {
                            open.set_len(0).unwrap();
                            io::Write::write_all(&mut open, b"just saved by a game").unwrap();
                        }
                    }));
                }
                Ok(())
            },
        )
        .expect("as shown");
        writer.unwrap().join().unwrap();
        let found = fs::read(&own).unwrap();
        if writes {
            assert_eq!(done.outcomes, [(Category::Mod, Outcome::Changed)]);
            assert_eq!(found, b"just saved by a game");
        } else {
            assert_eq!(done.outcomes, [(Category::Mod, Outcome::Imported)]);
            assert_eq!(found, OLD_MOD);
        }
    }
}

/// Somebody else writes to a file between the copy and the exchange: their
/// version stays, and what was done before that is taken back.
#[test]
fn a_file_that_changes_meanwhile_is_not_overwritten() {
    let desk = Desk::new();
    let shown = desk.look();
    let own = desk.at(OWN_PROFILE);
    let done = apply_with(
        Some(&desk.classic()),
        &desk.profile(),
        &shown,
        &Category::ALL,
        &mut |step, path| {
            if step == Step::Commit && path == own {
                fs::write(path, b"just saved by a game")?;
            }
            Ok(())
        },
    )
    .expect("as shown");
    assert_eq!(done.problem, Some(Problem::Write));
    let outcomes: Vec<_> = done.outcomes.iter().map(|(_, outcome)| *outcome).collect();
    let (kept, same, theirs) = (Outcome::Kept, Outcome::Unchanged, Outcome::Changed);
    assert_eq!(outcomes, [kept, same, theirs, theirs, theirs]);
    assert_eq!(fs::read(&own).unwrap(), b"just saved by a game");
    assert_eq!(fs::read(desk.at(MOD)).unwrap(), NEW_MOD);
}

/// What the page gets has no name or value out of a file in it.
#[test]
fn a_preview_says_nothing_private() {
    let desk = Desk::new();
    let shown = desk.look();
    let text = serde_json::to_string(&shown.looks).unwrap();
    for private in [
        "Somebody",
        "OldGun",
        "SeasonOnly",
        "LeftAlt",
        "0.0031",
        "CrossPointer",
        "SendStats",
        "classic",
        "329",
    ] {
        assert!(!text.contains(private), "{private}");
    }
    let names = vocabulary();
    for one in &shown.looks {
        let found = &one.findings;
        let all = found.changes.iter().chain(
            found
                .skipped
                .iter()
                .flat_map(|one| [Some(&one.what), one.holder.as_ref()])
                .flatten(),
        );
        for name in all {
            assert!(names.contains(name), "{name}");
        }
    }
}

/// The names the page has words for, all of them (`tests/wire`).
#[test]
fn the_page_knows_every_name() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/wire/season-import-names.json"
    );
    let names = vocabulary();
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(&names).expect("JSON") + "\n";
        fs::write(path, text).expect("write the fixture");
        return;
    }
    let fixture = fs::read_to_string(path).expect("read the fixture");
    let fixture: Vec<String> = serde_json::from_str(&fixture).expect("a list");
    assert_eq!(fixture, names, "run this test with NCP_WIRE_WRITE=1");
}
