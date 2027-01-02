//! Crosshairs, keybinds and mouse settings from a UT4 4.15 profile, put into
//! the season's own one.
//!
//! Nothing but those values is taken. What a weapon or an action is, in which
//! order they come and what they do is the season's, and so is everything that
//! has no counterpart. Names are compared as the game does, without regard to
//! case, and no value is ever put on another name than its own.
//!
//! What the player is told are names from the lists in here, never text or
//! values out of a profile.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use super::import::{Category, Reason};
use super::profile::{
    fold, get, list, list_mut, restore, revision, set, structure, structure_mut, weapons,
    weapons_mut, Profile, ProfileError, Property, Value, OBJECT_ORDER, SEASON, WEAPON_ORDER,
};

/// UT4 itself throws a profile away that is older than this.
const OLDEST_CLASSIC: u32 = 32;
/// The season's game changes the crosshairs of older ones when it loads them.
const OLDEST_SEASON: u32 = 40;

const CUSTOM: &str = "bCustomWeaponCrosshairs";
const SINGLE: &str = "bSingleCustomWeaponCrosshair";
const SHARED: &str = "SingleCustomWeaponCrosshair";
const WEAPON: &str = "WeaponCustomizationInfo";
const TAG: &str = "CrosshairTag";
const SCALE: &str = "CrosshairScaleOverride";
const COLOR: &str = "CrosshairColorOverride";
/// The sizes the game's own crosshair menu allows.
const SCALES: std::ops::RangeInclusive<f32> = 0.00001..=10.0;

const ACTIONS: &str = "GameActions";
const ACTION: &str = "KeyConfigurationInfo";
const KEYS: [&str; 3] = ["PrimaryKey", "SecondaryKey", "GamepadKey"];
const NONE: &str = "None";

/// The mouse settings: the game's name, and the one the page has words for.
const MOUSE: [(&str, &str); 6] = [
    ("MouseSensitivity", "sensitivity"),
    ("bInvertMouse", "inversion"),
    ("bEnableMouseSmoothing", "smoothing"),
    ("MouseAcceleration", "acceleration"),
    ("MouseAccelerationPower", "acceleration_power"),
    ("MouseAccelerationMax", "acceleration_max"),
];

/// Every reticle both games have (`DefaultWeaponCrosshairs`, and the season's
/// crosshair blueprints). A weapon with any other gets no crosshair at all.
const RETICLES: [&str; 23] = [
    NONE,
    "CrossDot",
    "CrossBracket1",
    "CrossBracket2",
    "CrossBracket3",
    "CrossBracket4",
    "CrossBracket5",
    "CrossCircle1",
    "CrossCircle2",
    "CrossCircle3",
    "CrossCircle4",
    "CrossCircle5",
    "CrossCross1",
    "CrossCross2",
    "CrossCross3",
    "CrossCross4",
    "CrossCross5",
    "CrossCross6",
    "CrossPointer",
    "CrossTriad1",
    "CrossTriad2",
    "CrossTriad3",
    "Sniper",
];

/// The weapons the page has names for (`EpicWeaponCustomizationTags`).
const WEAPON_NAMES: [&str; 14] = [
    "BioRifle_Settings",
    "ImpactHammer_Settings",
    "Enforcer_Settings",
    "LinkGun_Settings",
    "Minigun_Settings",
    "Translocator_Settings",
    "FlakCannon_Settings",
    "Redeemer_Settings",
    "RocketLauncher_Settings",
    "ShockRifle_Settings",
    "IGShockRifle_Settings",
    "Sniper_Settings",
    "GrenadeLauncher_Settings",
    "LightningRifle_Settings",
];

/// The actions the page has names for: those of both games
/// (`UUTProfileSettings::GetDefaultGameActions`), and four that older profiles
/// still have.
const ACTION_NAMES: [&str; 43] = [
    "MoveForward",
    "MoveBackward",
    "MoveLeft",
    "MoveRight",
    "Jump",
    "Crouch",
    "Slide",
    "SingleTapDodge",
    "Fire",
    "AltFire",
    "NextWeapon",
    "PrevWeapon",
    "BestWeapon",
    "ThrowWeapon",
    "ActivateSpecial",
    // Written like this in the game.
    "ToggleWepaonWheel",
    "SwitchWeapon1",
    "SwitchWeapon2",
    "SwitchWeapon3",
    "SwitchWeapon4",
    "SwitchWeapon5",
    "SwitchWeapon6",
    "SwitchWeapon7",
    "SwitchWeapon8",
    "SwitchWeapon9",
    "SwitchWeapon0",
    "Taunt1",
    "Taunt2",
    "GroupTaunt",
    "ShowMenu",
    "ShowScores",
    "ShowConsole",
    "Talk",
    "TeamTalk",
    "ComsMenu",
    "FeignDeath",
    "DropCarriedObject",
    "RequestRally",
    "PushToTalk",
    "TurnLeft",
    "TurnRight",
    "SelectTrans",
    "BuyMenu",
];
/// What has none of those names.
const OTHER: &str = "other";

/// Every key both engines know (`EKeys`). `None` is an action without one.
#[rustfmt::skip]
const KEY_NAMES: [&str; 183] = [
    NONE,
    "A", "A_AccentGrave", "Acceleration", "Add", "Ampersand", "Android_Back", "Android_Menu",
    "Android_Volume_Down", "Android_Volume_Up", "AnyKey", "Apostrophe", "Asterix", "B",
    "BackSpace", "Backslash", "C", "C_Cedille", "CapsLock", "Caret", "Colon", "Comma", "D",
    "Decimal", "Delete", "Divide", "Dollar", "Down", "E", "E_AccentAigu", "E_AccentGrave",
    "Eight", "End", "Enter", "Equals", "Escape", "Exclamation", "F", "F1", "F10", "F11", "F12",
    "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "Five", "Four", "G", "Gamepad_DPad_Down",
    "Gamepad_DPad_Left", "Gamepad_DPad_Right", "Gamepad_DPad_Up", "Gamepad_FaceButton_Bottom",
    "Gamepad_FaceButton_Left", "Gamepad_FaceButton_Right", "Gamepad_FaceButton_Top",
    "Gamepad_LeftShoulder", "Gamepad_LeftStick_Down", "Gamepad_LeftStick_Left",
    "Gamepad_LeftStick_Right", "Gamepad_LeftStick_Up", "Gamepad_LeftThumbstick",
    "Gamepad_LeftTrigger", "Gamepad_LeftTriggerAxis", "Gamepad_LeftX", "Gamepad_LeftY",
    "Gamepad_RightShoulder", "Gamepad_RightStick_Down", "Gamepad_RightStick_Left",
    "Gamepad_RightStick_Right", "Gamepad_RightStick_Up", "Gamepad_RightThumbstick",
    "Gamepad_RightTrigger", "Gamepad_RightTriggerAxis", "Gamepad_RightX", "Gamepad_RightY",
    "Gamepad_Special_Left", "Gamepad_Special_Left_X", "Gamepad_Special_Left_Y",
    "Gamepad_Special_Right", "Gesture_Flick", "Gesture_Pinch", "Gesture_Rotate", "Global_Back",
    "Global_Menu", "Global_Pause", "Global_Play", "Global_View", "Gravity", "H", "Home", "Hyphen",
    "I", "Insert", "J", "K", "L", "Left", "LeftAlt", "LeftBracket", "LeftCommand", "LeftControl",
    "LeftMouseButton", "LeftParantheses", "LeftShift", "M", "MiddleMouseButton",
    "MouseScrollDown", "MouseScrollUp", "MouseWheelAxis", "MouseX", "MouseY", "Multiply", "N",
    "Nine", "NumLock", "NumPadEight", "NumPadFive", "NumPadFour", "NumPadNine", "NumPadOne",
    "NumPadSeven", "NumPadSix", "NumPadThree", "NumPadTwo", "NumPadZero", "O", "One", "P",
    "PS4_Special", "PageDown", "PageUp", "Pause", "Period", "Q", "Quote", "R", "Right",
    "RightAlt", "RightBracket", "RightCommand", "RightControl", "RightMouseButton",
    "RightParantheses", "RightShift", "RotationRate", "S", "ScrollLock", "Section", "Semicolon",
    "Seven", "Six", "Slash", "SpaceBar", "Steam_Back_Left", "Steam_Back_Right", "Steam_Touch_0",
    "Steam_Touch_1", "Steam_Touch_2", "Steam_Touch_3", "Subtract", "T", "Tab", "Three",
    "ThumbMouseButton", "ThumbMouseButton2", "Tilde", "Tilt", "Two", "U", "Underscore", "Up", "V",
    "W", "X", "Y", "Z", "Zero",
];

/// Why something of a category is not taken over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// The season's profile has no such weapon or action.
    NotInSeason,
    /// The season's game has no such reticle, or not in that size.
    Reticle,
    /// The season's game knows no such key.
    Key,
    /// The key belongs to an action that is not changed.
    Conflict,
}

/// Something that stays as it is, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// One of the names in this file.
    pub what: &'static str,
    /// The reason.
    pub why: Why,
    /// For a conflict, the action that has the key.
    pub holder: Option<&'static str>,
}

/// What taking over a category changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Findings {
    /// What changes, each by one of the names in this file.
    pub changes: Vec<&'static str>,
    /// How many are the same already.
    pub same: usize,
    /// How many the season has and the old profile doesn't.
    pub kept: usize,
    /// What is not taken over.
    pub skipped: Vec<Skipped>,
}

impl Findings {
    fn count(&mut self, what: &'static str, changes: bool) {
        if changes {
            self.changes.push(what);
        } else {
            self.same += 1;
        }
    }

    fn skip(&mut self, what: &'static str, why: Why, holder: Option<&'static str>) {
        self.skipped.push(Skipped { what, why, holder });
    }
}

/// The spelling in `names` of what the game takes for the same name.
fn known<'a>(names: &[&'a str], name: &str) -> Option<&'a str> {
    names
        .iter()
        .find(|one| one.eq_ignore_ascii_case(name))
        .copied()
}

fn called(names: &[&'static str], name: &str) -> &'static str {
    known(names, name).unwrap_or(OTHER)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Reticle {
    name: String,
    scale: u32,
    color: [u8; 16],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Crosshairs {
    custom: bool,
    single: bool,
    shared: Reticle,
    weapons: Vec<(String, Reticle)>,
}

type Keys = [String; 3];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Action {
    name: String,
    keys: Keys,
}

/// The values of one category, as they are in a profile or as they will be.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Values {
    Crosshairs(Crosshairs),
    Keybinds(Vec<Action>),
    Mouse([Value; 6]),
}

type Read<T> = Result<T, ProfileError>;

/// The value of `name`, or `default` where the game leaves that out.
fn or(fields: &[Property], name: &str, default: Value) -> Read<Value> {
    Ok(get(fields, name, &default)?.unwrap_or(default))
}

/// The value of `name` where the game never leaves one out.
fn always(fields: &[Property], name: &str, like: &Value) -> Read<Value> {
    get(fields, name, like)?.ok_or(ProfileError::Damaged)
}

fn flag(fields: &[Property], name: &str) -> Read<bool> {
    Ok(or(fields, name, Value::Flag(false))? == Value::Flag(true))
}

impl Reticle {
    /// What a new `FWeaponCustomizationInfo` has.
    fn defaults() -> [(&'static str, Value); 3] {
        let one = 1_f32.to_le_bytes();
        let mut white = [0; 16];
        for part in white.chunks_exact_mut(4) {
            part.copy_from_slice(&one);
        }
        [
            (TAG, Value::Name(NONE.into())),
            (SCALE, Value::Float(1_f32.to_bits())),
            (COLOR, Value::Color(white)),
        ]
    }

    /// The crosshair in the structure `fields`. In an entry of the map every
    /// value is there; in the shared one the game leaves defaults out.
    fn read(fields: &[Property], entry: bool) -> Read<Self> {
        let [name, scale, color] = Self::defaults().map(|(name, default)| {
            if entry {
                always(fields, name, &default)
            } else {
                or(fields, name, default)
            }
        });
        match (name?, scale?, color?) {
            (Value::Name(name), Value::Float(scale), Value::Color(color)) => {
                Ok(Self { name, scale, color })
            }
            _ => Err(ProfileError::Unsupported),
        }
    }

    fn write(&self, from: &Self, fields: &mut Vec<Property>) -> Read<()> {
        for (changed, name, value) in [
            (self.name != from.name, TAG, Value::Name(self.name.clone())),
            (self.scale != from.scale, SCALE, Value::Float(self.scale)),
            (self.color != from.color, COLOR, Value::Color(self.color)),
        ] {
            if changed {
                set(fields, &WEAPON_ORDER, name, &value)?;
            }
        }
        Ok(())
    }

    /// Whether its numbers are numbers.
    fn is_sound(&self) -> bool {
        f32::from_bits(self.scale).is_finite()
            && self.color.chunks_exact(4).all(|part| {
                let part = f32::from_le_bytes([part[0], part[1], part[2], part[3]]);
                part.is_finite() && part >= 0.0
            })
    }

    /// This one in place of `old`, if the season's game can show it. A name that
    /// is the same to the game stays as it was written.
    fn instead_of(&self, old: &Self) -> Option<Self> {
        let name = known(&RETICLES, &self.name)?;
        let same = name.eq_ignore_ascii_case(&old.name);
        SCALES.contains(&f32::from_bits(self.scale)).then(|| Self {
            name: if same { old.name.clone() } else { name.into() },
            ..self.clone()
        })
    }
}

impl Values {
    fn read(category: Category, profile: &Profile) -> Read<Self> {
        let fields = &profile.fields;
        Ok(match category {
            Category::Crosshairs => {
                let shared = structure(fields, SHARED, WEAPON)?.unwrap_or(&[]);
                let mut seen = HashSet::new();
                let mut all = Vec::new();
                for (name, inside) in weapons(fields)? {
                    // The entry says itself whose it is. Two answers are none.
                    let own = always(inside, "WeaponCustomizationTag", &Value::Name(NONE.into()))?;
                    let Value::Name(own) = own else {
                        return Err(ProfileError::Unsupported);
                    };
                    if fold(&own) != fold(name) || !seen.insert(fold(name)) {
                        return Err(ProfileError::Unsupported);
                    }
                    all.push((name.to_string(), Reticle::read(inside, true)?));
                }
                Self::Crosshairs(Crosshairs {
                    custom: flag(fields, CUSTOM)?,
                    single: flag(fields, SINGLE)?,
                    shared: Reticle::read(shared, false)?,
                    weapons: all,
                })
            }
            Category::Keybinds => {
                let text = Value::Name(NONE.into());
                let mut seen = HashSet::new();
                let mut all = Vec::new();
                for action in list(fields, ACTIONS, ACTION)? {
                    let Value::Name(name) = always(action, "GameActionTag", &text)? else {
                        return Err(ProfileError::Unsupported);
                    };
                    if fold(&name) == fold(NONE) || !seen.insert(fold(&name)) {
                        return Err(ProfileError::Unsupported);
                    }
                    let mut keys = Keys::default();
                    for (key, which) in keys.iter_mut().zip(KEYS) {
                        let inside =
                            structure(action, which, "Key")?.ok_or(ProfileError::Damaged)?;
                        let Value::Name(found) = always(inside, "KeyName", &text)? else {
                            return Err(ProfileError::Unsupported);
                        };
                        *key = found;
                    }
                    all.push(Action { name, keys });
                }
                Self::Keybinds(all)
            }
            Category::Mouse => {
                let mut all = MOUSE.map(|_| Value::Flag(false));
                for (value, (name, _)) in all.iter_mut().zip(MOUSE) {
                    let default = if name.starts_with('b') {
                        Value::Flag(false)
                    } else {
                        Value::Float(0)
                    };
                    *value = or(fields, name, default)?;
                }
                Self::Mouse(all)
            }
            Category::Mod | Category::Hud => return Err(ProfileError::Unsupported),
        })
    }

    /// Put these into `profile`, which has `from`. Only what is different is
    /// touched.
    fn write(&self, from: &Self, profile: &mut Profile) -> Read<()> {
        let fields = &mut profile.fields;
        match (self, from) {
            (Self::Crosshairs(new), Self::Crosshairs(old)) => {
                for (name, new, old) in [
                    (CUSTOM, new.custom, old.custom),
                    (SINGLE, new.single, old.single),
                ] {
                    if new != old {
                        set(fields, &OBJECT_ORDER, name, &Value::Flag(new))?;
                    }
                }
                if new.shared != old.shared {
                    let shared = structure_mut(fields, &OBJECT_ORDER, SHARED, WEAPON)?;
                    new.shared.write(&old.shared, shared)?;
                }
                let entries = new.weapons.iter().zip(&old.weapons);
                for (inside, ((_, new), (_, old))) in weapons_mut(fields)?.into_iter().zip(entries)
                {
                    new.write(old, inside)?;
                }
            }
            (Self::Keybinds(new), Self::Keybinds(old)) => {
                let actions = new.iter().zip(old);
                for (inside, (new, old)) in list_mut(fields, ACTIONS)?.iter_mut().zip(actions) {
                    for (at, which) in KEYS.into_iter().enumerate() {
                        if new.keys[at] != old.keys[at] {
                            let key = structure_mut(inside, &[], which, "Key")?;
                            let name = Value::Name(new.keys[at].clone());
                            set(key, &[], "KeyName", &name)?;
                        }
                    }
                }
            }
            (Self::Mouse(new), Self::Mouse(old)) => {
                for ((new, old), (name, _)) in new.iter().zip(old).zip(MOUSE) {
                    if new != old {
                        set(fields, &OBJECT_ORDER, name, new)?;
                    }
                }
            }
            _ => return Err(ProfileError::Unsupported),
        }
        Ok(())
    }
}

/// Give `after` the values of `category` that `before` has, which makes the two
/// the same if nothing else is different.
fn undo(category: Category, before: &Profile, after: &mut Profile) -> Read<()> {
    let (before, after) = (&before.fields, &mut after.fields);
    match category {
        Category::Crosshairs => {
            restore(before, after, CUSTOM)?;
            restore(before, after, SINGLE)?;
            match structure(before, SHARED, WEAPON)? {
                None => restore(before, after, SHARED)?,
                Some(before) => {
                    let after = structure_mut(after, &OBJECT_ORDER, SHARED, WEAPON)?;
                    for name in [TAG, SCALE, COLOR] {
                        restore(before, after, name)?;
                    }
                }
            }
            for ((_, before), after) in weapons(before)?.into_iter().zip(weapons_mut(after)?) {
                for name in [TAG, SCALE, COLOR] {
                    restore(before, after, name)?;
                }
            }
        }
        Category::Keybinds => {
            let actions = list(before, ACTIONS, ACTION)?;
            for (before, after) in actions.iter().zip(list_mut(after, ACTIONS)?) {
                for which in KEYS {
                    let before = structure(before, which, "Key")?.ok_or(ProfileError::Damaged)?;
                    let after = structure_mut(after, &[], which, "Key")?;
                    restore(before, after, "KeyName")?;
                }
            }
        }
        Category::Mouse => {
            for (name, _) in MOUSE {
                restore(before, after, name)?;
            }
        }
        Category::Mod | Category::Hud => {}
    }
    Ok(())
}

/// What the season's profile has of a category afterwards, and what that
/// changes.
fn plan(
    category: Category,
    classic: &Values,
    season: &Values,
) -> Result<(Values, Findings), Reason> {
    let mut found = Findings::default();
    let values = match (classic, season) {
        (Values::Crosshairs(theirs), Values::Crosshairs(ours)) => {
            Values::Crosshairs(crosshairs(theirs, ours, &mut found)?)
        }
        (Values::Keybinds(theirs), Values::Keybinds(ours)) => {
            Values::Keybinds(keybinds(theirs, ours, &mut found)?)
        }
        (Values::Mouse(theirs), Values::Mouse(ours)) => {
            for (at, ((theirs, ours), (_, what))) in theirs.iter().zip(ours).zip(MOUSE).enumerate()
            {
                if let Value::Float(bits) = theirs {
                    let value = f32::from_bits(*bits);
                    // A mouse that doesn't move is no setting the game can save,
                    // and a missing one reads the same.
                    if !value.is_finite() || value < 0.0 || (at == 0 && value == 0.0) {
                        return Err(Reason::Invalid);
                    }
                }
                found.count(what, theirs != ours);
            }
            Values::Mouse(theirs.clone())
        }
        _ => {
            debug_assert!(false, "{category:?}");
            return Err(Reason::Unsupported);
        }
    };
    Ok((values, found))
}

fn crosshairs(
    theirs: &Crosshairs,
    ours: &Crosshairs,
    found: &mut Findings,
) -> Result<Crosshairs, Reason> {
    let sound = |reticle: &Reticle| reticle.is_sound();
    if !sound(&theirs.shared) || !theirs.weapons.iter().all(|(_, reticle)| sound(reticle)) {
        return Err(Reason::Invalid);
    }
    let mut new = ours.clone();
    let shared = theirs.shared.instead_of(&ours.shared);
    // "One crosshair for every weapon" without that crosshair would show
    // another one everywhere.
    let mode = [
        ("custom_crosshairs", theirs.custom, &mut new.custom),
        ("single_crosshair", theirs.single, &mut new.single),
    ];
    for (what, theirs_on, on) in mode {
        if shared.is_some() || !theirs.single {
            found.count(what, *on != theirs_on);
            *on = theirs_on;
        } else if *on == theirs_on {
            found.same += 1;
        } else {
            found.skip(what, Why::Reticle, None);
        }
    }
    match shared {
        Some(shared) => {
            found.count("shared_crosshair", shared != ours.shared);
            new.shared = shared;
        }
        None => found.skip("shared_crosshair", Why::Reticle, None),
    }
    let mut matched = 0;
    for (name, reticle) in &theirs.weapons {
        let what = called(&WEAPON_NAMES, name);
        let Some((_, own)) = new
            .weapons
            .iter_mut()
            .find(|(other, _)| fold(other) == fold(name))
        else {
            found.skip(what, Why::NotInSeason, None);
            continue;
        };
        matched += 1;
        match reticle.instead_of(own) {
            Some(reticle) => {
                found.count(what, reticle != *own);
                *own = reticle;
            }
            None => found.skip(what, Why::Reticle, None),
        }
    }
    found.kept = ours.weapons.len() - matched;
    Ok(new)
}

fn keybinds(
    theirs: &[Action],
    ours: &[Action],
    found: &mut Findings,
) -> Result<Vec<Action>, Reason> {
    let places: HashMap<String, usize> = ours
        .iter()
        .enumerate()
        .map(|(at, action)| (fold(&action.name), at))
        .collect();
    // The keys each of the season's actions gets. `None` where it keeps its own.
    let mut given: Vec<Option<Keys>> = vec![None; ours.len()];
    let mut matched = 0;
    for action in theirs {
        let what = called(&ACTION_NAMES, &action.name);
        let Some(&at) = places.get(&fold(&action.name)) else {
            found.skip(what, Why::NotInSeason, None);
            continue;
        };
        matched += 1;
        let mut keys = ours[at].keys.clone();
        let mut all_known = true;
        for (own, key) in keys.iter_mut().zip(&action.keys) {
            match known(&KEY_NAMES, key) {
                // The same key to the game stays as it was written.
                Some(key) if key.eq_ignore_ascii_case(own) => {}
                Some(key) => *own = key.to_string(),
                None => all_known = false,
            }
        }
        if all_known {
            given[at] = Some(keys);
        } else {
            found.skip(what, Why::Key, None);
        }
    }
    if matched == 0 {
        return Err(Reason::Nothing);
    }
    found.kept = ours.len() - matched;

    // No key may end up on a second action that is not changed along with it. An
    // action that is held back for that keeps its keys, which can be in the way
    // of another one, so this is looked at until nothing changes any more.
    loop {
        let mut kept: HashMap<String, usize> = HashMap::new();
        for (at, _) in given.iter().enumerate().filter(|(_, keys)| keys.is_none()) {
            for key in &ours[at].keys {
                kept.entry(fold(key)).or_insert(at);
            }
        }
        kept.remove(&fold(NONE));
        let mut held = Vec::new();
        for (at, keys) in given.iter().enumerate() {
            let new = keys.iter().flatten().map(|key| fold(key));
            // One it has already is nothing new, even if another has it too.
            let mut new = new.filter(|key| ours[at].keys.iter().all(|own| fold(own) != *key));
            if let Some(holder) = new.find_map(|key| kept.get(&key)) {
                held.push((at, *holder));
            }
        }
        if held.is_empty() {
            break;
        }
        for (at, holder) in held {
            given[at] = None;
            found.skip(
                called(&ACTION_NAMES, &ours[at].name),
                Why::Conflict,
                Some(called(&ACTION_NAMES, &ours[holder].name)),
            );
        }
    }

    Ok(ours
        .iter()
        .zip(given)
        .map(|(own, keys)| {
            let Some(keys) = keys else {
                return own.clone();
            };
            found.count(called(&ACTION_NAMES, &own.name), keys != own.keys);
            Action {
                name: own.name.clone(),
                keys,
            }
        })
        .collect())
}

/// A UT4 4.15 profile and the season's, both read.
pub(super) struct Pair {
    classic: Profile,
    season: Profile,
}

impl Pair {
    /// # Errors
    ///
    /// [`Reason`] when one of them was written by a game that is too old.
    pub(super) fn new(classic: Profile, season: Profile) -> Result<Self, Reason> {
        match (revision(&classic), revision(&season)) {
            (Ok(OLDEST_CLASSIC..), Ok(OLDEST_SEASON..)) => Ok(Self { classic, season }),
            (Ok(OLDEST_CLASSIC..), _) => Err(Reason::TargetUnsupported),
            _ => Err(Reason::Unsupported),
        }
    }

    fn plan(&self, category: Category) -> Result<(Values, Values, Findings), Reason> {
        let classic = Values::read(category, &self.classic).map_err(|_| Reason::Unsupported)?;
        let season = Values::read(category, &self.season).map_err(|_| Reason::TargetUnsupported)?;
        let (new, found) = plan(category, &classic, &season)?;
        Ok((season, new, found))
    }

    /// What taking over `category` changes.
    ///
    /// # Errors
    ///
    /// [`Reason`] when it can't be.
    pub(super) fn look(&self, category: Category) -> Result<Findings, Reason> {
        // Written and read again already, so that the player isn't offered what
        // couldn't be done afterwards.
        self.merged(&[category])?;
        Ok(self.plan(category)?.2)
    }

    /// The season's profile with `categories` of the other one in it, as a file
    /// that was read again and found to be exactly that.
    ///
    /// # Errors
    ///
    /// [`Reason`] when one of them can't be taken over.
    pub(super) fn merged(&self, categories: &[Category]) -> Result<Vec<u8>, Reason> {
        let mut profile = self.season.clone();
        for category in categories {
            let (old, new, _) = self.plan(*category)?;
            new.write(&old, &mut profile)
                .map_err(|_| Reason::TargetUnsupported)?;
        }
        let bytes = profile.bytes();
        self.check(categories, &bytes)?;
        Ok(bytes)
    }

    /// Whether `bytes` are the season's profile with exactly the values that
    /// `categories` give it, and everything else as it was.
    ///
    /// # Errors
    ///
    /// [`Reason`] when they are not.
    pub(super) fn check(&self, categories: &[Category], bytes: &[u8]) -> Result<(), Reason> {
        let wrong = |_| Reason::TargetUnsupported;
        let again = Profile::read(bytes, SEASON).map_err(wrong)?;
        let mut after = again.clone();
        for category in categories {
            let (_, new, _) = self.plan(*category)?;
            if Values::read(*category, &again).map_err(wrong)? != new {
                return Err(Reason::TargetUnsupported);
            }
            undo(*category, &self.season, &mut after).map_err(wrong)?;
        }
        if self.season.bytes() != after.bytes() {
            return Err(Reason::TargetUnsupported);
        }
        Ok(())
    }
}

/// The names the page has to have words for.
#[cfg(test)]
pub(super) fn vocabulary() -> Vec<&'static str> {
    let mut all = vec!["custom_crosshairs", "single_crosshair", "shared_crosshair"];
    all.extend(WEAPON_NAMES);
    all.extend(ACTION_NAMES);
    all.extend(MOUSE.map(|(_, what)| what));
    all.push(OTHER);
    all
}
