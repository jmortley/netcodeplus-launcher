//! What the import may bring over, compiled into the launcher: nothing
//! downloaded can widen it.
//!
//! - [`list`]: every setting that can come over, by group, with the
//!   settings that only make sense together as one unit.
//! - [`never`]: why a setting is never brought over, for the "Kept as it
//!   is" list.
//! - [`INPUT_KEYS`]: the key names of the game's `EInputKey`, the keys of
//!   `[Engine.Input]` the game reads.
//! - [`enum_members`], [`igplus_len`]: the values InstaGibPlus's enum
//!   settings take and the size of its array settings in the builds PG's
//!   servers run ([`igplus`]).
//! - [`FIXED_IN_BINDS`]: settings PG keeps fixed that a key bind can change
//!   while the game runs.

use serde::Serialize;

use super::igplus;
use crate::ut99::force;
use crate::ut99::preset::SettingsFile;

/// `[Engine.Input]` in `User.ini`: key binds and aliases.
pub const INPUT: &str = "Engine.Input";
/// `[Engine.PlayerPawn]` in `User.ini`.
pub const PLAYER_PAWN: &str = "Engine.PlayerPawn";
/// `[DefaultPlayer]` in `User.ini`.
pub const DEFAULT_PLAYER: &str = "DefaultPlayer";
/// `[Engine.HUD]` in `User.ini`.
pub const HUD: &str = "Engine.HUD";
/// `[Botpack.ChallengeHUD]` in `User.ini`.
pub const CHALLENGE_HUD: &str = "Botpack.ChallengeHUD";
/// `[ClientSettings]` in `InstaGibPlus.ini`.
pub const IGPLUS: &str = "ClientSettings";
/// `[ALAudio.ALAudioSubsystem]` in `UnrealTournament.ini`.
pub const AUDIO: &str = "ALAudio.ALAudioSubsystem";

/// The key names of the game's `EInputKey` (`Engine/Classes/Actor.uc` of
/// the 469f SDK, the same list as `Console.uc` and `EngineClasses.h`): the
/// enum names without their first three characters (`IK_`, and `UK_` for
/// the one spelled so), `None` left out. These are the keys the game writes
/// into `[Engine.Input]` itself.
pub const INPUT_KEYS: [&str; 254] = [
    "LeftMouse",
    "RightMouse",
    "Cancel",
    "MiddleMouse",
    "Unknown05",
    "Unknown06",
    "Unknown07",
    "Backspace",
    "Tab",
    "Unknown0A",
    "Unknown0B",
    "Unknown0C",
    "Enter",
    "Unknown0E",
    "Unknown0F",
    "Shift",
    "Ctrl",
    "Alt",
    "Pause",
    "CapsLock",
    "MouseButton4",
    "MouseButton5",
    "MouseButton6",
    "MouseButton7",
    "MouseButton8",
    "Unknown1A",
    "Escape",
    "Unknown1C",
    "Unknown1D",
    "Unknown1E",
    "Unknown1F",
    "Space",
    "PageUp",
    "PageDown",
    "End",
    "Home",
    "Left",
    "Up",
    "Right",
    "Down",
    "Select",
    "Print",
    "Execute",
    "PrintScrn",
    "Insert",
    "Delete",
    "Help",
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "Unknown3A",
    "Unknown3B",
    "Unknown3C",
    "Unknown3D",
    "Unknown3E",
    "Unknown3F",
    "Unknown40",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "Unknown5B",
    "Unknown5C",
    "Unknown5D",
    "Unknown5E",
    "Unknown5F",
    "NumPad0",
    "NumPad1",
    "NumPad2",
    "NumPad3",
    "NumPad4",
    "NumPad5",
    "NumPad6",
    "NumPad7",
    "NumPad8",
    "NumPad9",
    "GreyStar",
    "GreyPlus",
    "Separator",
    "GreyMinus",
    "NumPadPeriod",
    "GreySlash",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "F13",
    "F14",
    "F15",
    "F16",
    "F17",
    "F18",
    "F19",
    "F20",
    "F21",
    "F22",
    "F23",
    "F24",
    "Unknown88",
    "Unknown89",
    "Unknown8A",
    "Unknown8B",
    "Unknown8C",
    "Unknown8D",
    "Unknown8E",
    "Unknown8F",
    "NumLock",
    "ScrollLock",
    "Unknown92",
    "Unknown93",
    "Unknown94",
    "Unknown95",
    "Unknown96",
    "Unknown97",
    "Unknown98",
    "Unknown99",
    "Unknown9A",
    "Unknown9B",
    "Unknown9C",
    "Unknown9D",
    "Unknown9E",
    "Unknown9F",
    "LShift",
    "RShift",
    "LControl",
    "RControl",
    "UnknownA4",
    "UnknownA5",
    "UnknownA6",
    "UnknownA7",
    "UnknownA8",
    "UnknownA9",
    "UnknownAA",
    "UnknownAB",
    "UnknownAC",
    "UnknownAD",
    "UnknownAE",
    "UnknownAF",
    "UnknownB0",
    "UnknownB1",
    "UnknownB2",
    "UnknownB3",
    "UnknownB4",
    "UnknownB5",
    "UnknownB6",
    "UnknownB7",
    "UnknownB8",
    "UnknownB9",
    "Semicolon",
    "Equals",
    "Comma",
    "Minus",
    "Period",
    "Slash",
    "Tilde",
    "UnknownC1",
    "UnknownC2",
    "UnknownC3",
    "UnknownC4",
    "UnknownC5",
    "UnknownC6",
    "UnknownC7",
    "Joy1",
    "Joy2",
    "Joy3",
    "Joy4",
    "Joy5",
    "Joy6",
    "Joy7",
    "Joy8",
    "Joy9",
    "Joy10",
    "Joy11",
    "Joy12",
    "Joy13",
    "Joy14",
    "Joy15",
    "Joy16",
    "UnknownD8",
    "UnknownD9",
    "UnknownDA",
    "LeftBracket",
    "Backslash",
    "RightBracket",
    "SingleQuote",
    "UnknownDF",
    "JoyX",
    "JoyY",
    "JoyZ",
    "JoyR",
    "MouseX",
    "MouseY",
    "MouseZ",
    "MouseW",
    "JoyU",
    "JoyV",
    "UnknownEA",
    "UnknownEB",
    "MouseWheelUp",
    "MouseWheelDown",
    "Unknown10E",
    "Unknown10F",
    "JoyPovUp",
    "JoyPovDown",
    "JoyPovLeft",
    "JoyPovRight",
    "UnknownF4",
    "UnknownF5",
    "Attn",
    "CrSel",
    "ExSel",
    "ErEof",
    "Play",
    "Zoom",
    "NoName",
    "PA1",
    "OEMClear",
];

/// How many `Aliases[n]` the game keeps (`ALIAS_MAX`, `Engine/Inc/UnIn.h`).
pub const ALIASES: usize = 40;

/// Checked settings PG keeps fixed that a key bind can change while the
/// game runs; the keys of [`force::RULES`] count too ([`bind_names_fixed`]).
/// A bind whose text names one is offered unticked.
pub const FIXED_IN_BINDS: [&str; 6] = [
    "bNoMouseSmoothing",
    "bMaxMouseSmoothing",
    "MouseSmoothThreshold",
    "bNoSmoothing",
    "UseRawHIDInput",
    "UseDirectInput",
];

/// A group of the import list, as the tab names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// Key binds and aliases, and the console key.
    KeyBinds,
    /// Sensitivity, the mouse axis binds and the field of view.
    Mouse,
    /// Player name and character.
    NameAndLook,
    /// Crosshair and HUD.
    CrosshairHud,
    /// Gameplay choices.
    Gameplay,
    /// InstaGibPlus's personal values.
    InstaGibPlus,
    /// Sound and music volume.
    Volume,
    /// The look of the old renderer, set for every renderer.
    Picture,
}

impl Group {
    /// Every group in the order the tab lists them.
    pub const ALL: [Self; 8] = [
        Self::KeyBinds,
        Self::Mouse,
        Self::NameAndLook,
        Self::CrosshairHud,
        Self::Gameplay,
        Self::InstaGibPlus,
        Self::Volume,
        Self::Picture,
    ];

    /// What the tab calls it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::KeyBinds => "Key binds",
            Self::Mouse => "Mouse and field of view",
            Self::NameAndLook => "Name and look",
            Self::CrosshairHud => "Crosshair and HUD",
            Self::Gameplay => "Gameplay",
            Self::InstaGibPlus => "InstaGibPlus",
            Self::Volume => "Volume",
            Self::Picture => "Picture",
        }
    }
}

/// One setting: its file, section and key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// The file.
    pub file: SettingsFile,
    /// The section, spelled as the game writes it.
    pub section: &'static str,
    /// The key, spelled as the game writes it.
    pub key: String,
}

impl Key {
    fn new(file: SettingsFile, section: &'static str, key: impl Into<String>) -> Self {
        Self {
            file,
            section,
            key: key.into(),
        }
    }
}

/// An entry of the list: one setting, or settings that come over together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// One setting, one box.
    Single(Key),
    /// Settings that only make sense together: all of them or none.
    Unit {
        /// Stable name of the unit.
        id: &'static str,
        /// What the tab calls it.
        label: &'static str,
        /// Its settings.
        keys: Vec<Key>,
    },
}

/// One entry of the list with its group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The group the tab shows it in.
    pub group: Group,
    /// What it is.
    pub kind: Kind,
}

/// The id of the mouse unit, which also carries the field of view rule.
pub const MOUSE_UNIT: &str = "mouse";
/// The id of the crosshair list unit.
pub const CROSSHAIR_UNIT: &str = "crosshairs";
/// The id of the InstaGibPlus crosshair unit.
pub const IGPLUS_CROSSHAIR_UNIT: &str = "igplus_crosshair";
/// The id of the InstaGibPlus hit sound list unit.
pub const HIT_SOUND_UNIT: &str = "hit_sounds";
/// The id of the character unit.
pub const CHARACTER_UNIT: &str = "character";

fn indexed(name: &str, count: usize) -> impl Iterator<Item = String> + '_ {
    (0..count).map(move |i| format!("{name}[{i}]"))
}

/// The keys of the InstaGibPlus array setting `name`, as many as the build
/// with the most elements has.
fn igplus_indexed(name: &str) -> impl Iterator<Item = String> + '_ {
    indexed(name, igplus_len(name))
}

fn singles(group: Group, file: SettingsFile, section: &'static str, keys: &[&str]) -> Vec<Item> {
    keys.iter()
        .map(|k| Item {
            group,
            kind: Kind::Single(Key::new(file, section, *k)),
        })
        .collect()
}

fn unit(
    group: Group,
    id: &'static str,
    label: &'static str,
    keys: impl IntoIterator<Item = Key>,
) -> Item {
    Item {
        group,
        kind: Kind::Unit {
            id,
            label,
            keys: keys.into_iter().collect(),
        },
    }
}

/// Every setting the import can bring over, in the order the tab lists
/// them. Whether the installed build reads a key is decided later, from the
/// settings index (and [`INPUT_KEYS`] for `[Engine.Input]`).
#[must_use]
pub fn list() -> Vec<Item> {
    use SettingsFile::{InstaGibPlus as Igp, UnrealTournament as Game, User};
    let mut items = Vec::new();

    // Key binds: one row per key and alias, and the console key.
    items.extend(
        INPUT_KEYS
            .iter()
            .filter(|k| !matches!(**k, "MouseX" | "MouseY"))
            .map(|k| Item {
                group: Group::KeyBinds,
                kind: Kind::Single(Key::new(User, INPUT, *k)),
            }),
    );
    items.extend(indexed("Aliases", ALIASES).map(|k| Item {
        group: Group::KeyBinds,
        kind: Kind::Single(Key::new(User, INPUT, k)),
    }));
    items.extend(singles(
        Group::KeyBinds,
        Game,
        "UWindow.WindowConsole",
        &["ConsoleKey"],
    ));

    // The turn per centimetre is the MouseX speed times the sensitivity
    // times the field of view: they come over together.
    items.push(unit(
        Group::Mouse,
        MOUSE_UNIT,
        "Mouse sensitivity and field of view",
        [
            "MouseSensitivity",
            "bInvertMouse",
            "DesiredFOV",
            "DefaultFOV",
            "DesiredNarrowFOV",
            "FOVFix",
        ]
        .into_iter()
        .map(|k| Key::new(User, PLAYER_PAWN, k))
        .chain(["MouseX", "MouseY"].map(|k| Key::new(User, INPUT, k))),
    ));

    items.extend(singles(Group::NameAndLook, User, DEFAULT_PLAYER, &["Name"]));
    items.push(unit(
        Group::NameAndLook,
        CHARACTER_UNIT,
        "Your character",
        ["Class", "skin", "Face", "Voice", "team", "OverrideClass"]
            .map(|k| Key::new(User, DEFAULT_PLAYER, k)),
    ));

    items.extend(singles(Group::CrosshairHud, User, HUD, &["HudMode"]));
    items.push(unit(
        Group::CrosshairHud,
        CROSSHAIR_UNIT,
        "Your crosshair list and pick",
        std::iter::once(Key::new(User, HUD, "Crosshair"))
            .chain(std::iter::once(Key::new(
                User,
                CHALLENGE_HUD,
                "CrosshairCount",
            )))
            .chain(indexed("CrossHairs", 20).map(|k| Key::new(User, CHALLENGE_HUD, k))),
    ));
    items.extend(singles(
        Group::CrosshairHud,
        User,
        CHALLENGE_HUD,
        &[
            "HudScale",
            "Opacity",
            "StatusScale",
            "WeaponScale",
            "FavoriteHUDColor",
            "CrosshairColor",
            "CrosshairScale",
            "bAutoCrosshairScale",
            "bSmoothCrosshair",
            "bAlwaysCenterCrosshair",
            "bTranslucentCrosshair",
            "bUseTeamColor",
            "bHideAllWeapons",
            "bHideStatus",
            "bHideAmmo",
            "bHideTeamInfo",
            "bHideFrags",
            "bHideHUD",
            "bHideNoviceMessages",
            "bHideFaces",
        ],
    ));
    items.push(unit(
        Group::CrosshairHud,
        IGPLUS_CROSSHAIR_UNIT,
        "InstaGibPlus crosshair",
        ["bUseCrosshairFactory", "CrosshairPreset"]
            .into_iter()
            .map(str::to_string)
            .chain(igplus_indexed("CrosshairLayers"))
            .map(|k| Key::new(Igp, IGPLUS, k)),
    ));

    items.extend(singles(
        Group::Gameplay,
        User,
        PLAYER_PAWN,
        &[
            "DodgeClickTime",
            "Bob",
            "Handedness",
            "bLookUpStairs",
            "bSnapToLevel",
            "bNoFlash",
            "bNoVoices",
            "bMessageBeep",
            "bNeverAutoSwitch",
            "WeaponFOVScale",
            "bLegacyVolumeBoost",
        ],
    ));
    items.push(unit(
        Group::Gameplay,
        "weapon_order",
        "Weapon order",
        indexed("WeaponPriority", 50).map(|k| Key::new(User, PLAYER_PAWN, k)),
    ));
    items.extend(singles(
        Group::Gameplay,
        User,
        "Engine.Pawn",
        &["bNeverSwitchOnPickup"],
    ));
    items.extend(singles(
        Group::Gameplay,
        User,
        "Botpack.TournamentPlayer",
        &[
            "bInstantRocket",
            "bAutoTaunt",
            "bNoAutoTaunts",
            "bNoVoiceTaunts",
            "bNoMatureLanguage",
            "bNoVoiceMessages",
            "AnnouncerVolume",
        ],
    ));

    // InstaGibPlus: the player's own values. The forced settings, the
    // smoothing, net speed and netcode settings, bUnlitSkins and the paths
    // are on the never list instead.
    items.extend(singles(
        Group::InstaGibPlus,
        Igp,
        IGPLUS,
        &[
            "bEnableHitSounds",
            "bEnableTeamHitSounds",
            "bHitSoundPitchShift",
            "bHitSoundTeamPitchShift",
            "HitSoundSource",
            "HeadshotSource",
            "HitSoundVolume",
            "HitSoundTeamVolume",
            "bDisableForceHitSounds",
        ],
    ));
    // `SelectedHitSound`, `SelectedTeamHitSound` and the older build's
    // `HitSound` and `TeamHitSound` pick from the list.
    items.push(unit(
        Group::InstaGibPlus,
        HIT_SOUND_UNIT,
        "Your hit sound list and picks",
        igplus_indexed("sHitSound")
            .chain(
                [
                    "SelectedHitSound",
                    "SelectedTeamHitSound",
                    "HitSound",
                    "TeamHitSound",
                ]
                .map(str::to_string),
            )
            .map(|k| Key::new(Igp, IGPLUS, k)),
    ));
    items.extend(singles(
        Group::InstaGibPlus,
        Igp,
        IGPLUS,
        &[
            "bEnableHitMarker",
            "bEnableTeamHitMarker",
            "HitMarkerColorMode",
            "HitMarkerColor",
            "HitMarkerTeamColor",
            "HitMarkerSize",
            "HitMarkerOffset",
            "HitMarkerDuration",
            "HitMarkerDecayExponent",
            "HitMarkerSource",
            "HitEffectSource",
            "bForceModels",
            "bDemoShowRealModels",
            "bTeamInfo",
            "bShootDead",
            "DesiredSkin",
            "DesiredSkinFemale",
            "DesiredTeamSkin",
            "DesiredTeamSkinFemale",
            "TeamColor",
            "EnemyColor",
            "bSkinEnemyUseIndexMap",
            "bSkinTeamUseIndexMap",
        ],
    ));
    items.push(unit(
        Group::InstaGibPlus,
        "skin_enemy_map",
        "Enemy skin map",
        igplus_indexed("SkinEnemyIndexMap").map(|k| Key::new(Igp, IGPLUS, k)),
    ));
    items.push(unit(
        Group::InstaGibPlus,
        "skin_team_map",
        "Team skin map",
        igplus_indexed("SkinTeamIndexMap").map(|k| Key::new(Igp, IGPLUS, k)),
    ));
    items.extend(singles(
        Group::InstaGibPlus,
        Igp,
        IGPLUS,
        &[
            "cShockBeam",
            "bHideOwnBeam",
            "bBeamEnableLight",
            "BeamScale",
            "BeamFadeCurve",
            "BeamDuration",
            "BeamOriginMode",
            "BeamDestinationMode",
            "SSRRingType",
            "FraggerScopeChoice",
            "FlipAnimationFix",
            "bShowFPS",
            "FPSLocationX",
            "FPSLocationY",
            "FPSDetail",
            "FPSCounterSmoothingStrength",
            "bEnableKillFeed",
            "KillFeedX",
            "KillFeedY",
            "KillFeedSpeed",
            "KillFeedScale",
            "bEnableNetStats",
            "bNetStatsUnconfirmedTime",
            "bNetStatsLocationError",
            "bNetStatsFrameTime",
            "NetStatsLocationX",
            "NetStatsLocationY",
            "NetStatsWidth",
            "bSpectatorShowDamageNumbers",
            "DamageNumberDuration",
            "DamageNumberFade",
            "bShowDeathReport",
            "bLostTradeNotification",
            "bNoOwnFootsteps",
            "bAllowWeaponShake",
            "bReduceEyeHeightInAir",
            "bSmoothFOVChanges",
            "bEnableKillCam",
            "KillCamMinDelay",
            "bAutoReady",
            "bDoEndShot",
            "bAutoDemo",
            "DemoMask",
            "DemoChar",
        ],
    ));

    items.extend(singles(
        Group::Volume,
        Game,
        AUDIO,
        &["SoundVolume", "MusicVolume"],
    ));
    items
}

/// Why a setting is never brought over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Never {
    /// A setting the launcher keeps at PG's value ([`force::RULES`]); the
    /// rule's own sentence.
    Forced(&'static str),
    /// Mouse smoothing, acceleration, raw input and mouse look: the
    /// settings the check looks at.
    Mouse,
    /// Network speed and netcode.
    Network,
    /// A value PG sets for the player's own good.
    PgValue,
    /// Speech volume: carries the sounds of other players.
    Speech,
    /// Brightness and every renderer, display and sound device setting.
    Device,
    /// A saved password.
    Secret,
    /// A folder or package of the old install, or the game's own wiring.
    Path,
    /// Aim help for offline play: does nothing on a server, so it stays at
    /// PG's value for everyone.
    AimHelp,
}

impl Never {
    /// The reason, for the "Kept as it is" list. `Forced` and `Secret` are
    /// whole sentences; the others complete "<setting> …".
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Forced(sentence) => sentence,
            Self::Mouse => "stays at PG's value, for the lowest input lag.",
            Self::Network => "stays at PG's value, which suits PG's servers.",
            Self::PgValue => "stays at PG's value, which helps you see other players.",
            Self::Speech => {
                "stays at PG's value: it carries the jumps, landings and deaths of other players."
            }
            Self::Device => {
                "stays as it is here. You can change it in the launcher or in the game."
            }
            Self::Secret => "Saved passwords are never brought over.",
            Self::Path => "stays as it is here: it names folders of the game you picked.",
            Self::AimHelp => "stays at PG's value. It only helps aim against bots, never online.",
        }
    }
}

/// The settings the settings check looks at, as the preset marks them
/// (`;!check`), plus mouse look: never imported, whatever the index says.
pub const CHECKED: [(SettingsFile, &str, &str); 11] = [
    (SettingsFile::User, PLAYER_PAWN, "MouseSmoothThreshold"),
    (SettingsFile::User, PLAYER_PAWN, "bNoMouseSmoothing"),
    (SettingsFile::User, PLAYER_PAWN, "bMaxMouseSmoothing"),
    (SettingsFile::User, PLAYER_PAWN, "bAlwaysMouseLook"),
    (SettingsFile::InstaGibPlus, IGPLUS, "bNoSmoothing"),
    (
        SettingsFile::UnrealTournament,
        "WinDrv.WindowsClient",
        "UseRawHIDInput",
    ),
    (
        SettingsFile::UnrealTournament,
        "WinDrv.WindowsClient",
        "UseDirectInput",
    ),
    (
        SettingsFile::UnrealTournament,
        "WinDrv.WindowsClient",
        "NoEnhancedPointerPrecision",
    ),
    (
        SettingsFile::UnrealTournament,
        "WinDrv.WindowsClient",
        "RawEnhancedPointerPrecision",
    ),
    (
        SettingsFile::UnrealTournament,
        "WinDrv.WindowsClient",
        "DirectEnhancedPointerPrecision",
    ),
    (
        SettingsFile::UnrealTournament,
        "SDLDrv.SDLClient",
        "MouseInputMode",
    ),
];

/// Network speed and InstaGibPlus netcode keys PG sets for its servers and
/// no rule of [`force::RULES`] holds.
const NETWORK: [(SettingsFile, &str, &str); 6] = [
    (
        SettingsFile::UnrealTournament,
        "Engine.Player",
        "ConfiguredInternetSpeed",
    ),
    (
        SettingsFile::UnrealTournament,
        "Engine.Player",
        "ConfiguredLanSpeed",
    ),
    (
        SettingsFile::UnrealTournament,
        "IpDrv.TcpNetDriver",
        "MaxClientRate",
    ),
    (SettingsFile::InstaGibPlus, IGPLUS, "DesiredNetUpdateRate"),
    (SettingsFile::InstaGibPlus, IGPLUS, "SmoothVRController"),
    (
        SettingsFile::InstaGibPlus,
        IGPLUS,
        "CameraCorrectionSmoothingTime",
    ),
];

/// Whether `section` holds renderer, display or sound device settings.
#[must_use]
pub fn is_device_section(section: &str) -> bool {
    let lower = section.to_ascii_lowercase();
    lower.ends_with("renderdevice")
        || lower.ends_with("audiosubsystem")
        || lower.ends_with("subsystem")
        || lower.ends_with("client")
        || lower.starts_with("galaxy.")
        || lower.starts_with("cluster.")
        || lower == "engine.engine"
}

/// Whether `key` holds a saved password.
#[must_use]
pub fn is_secret(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("password") || lower.contains("secret") || lower == "clientkey"
}

/// Lists of typed commands and addresses the game remembers, as (section,
/// key without its index): the console's history (`open <server>?password=…`,
/// `adminlogin …`) and the Open Location window's (`<server>?password=…`).
/// Each counts as saved passwords as a whole.
const TYPED_HISTORY: [(&str, &str); 2] = [
    ("UWindow.UWindowConsoleClientWindow", "History["),
    ("UBrowser.UBrowserOpenCW", "OpenHistory["),
];

/// Whether the line `key` of `section` holds a saved password or another
/// secret: never brought over by an import, and left out of an export.
/// The one test both use.
#[must_use]
pub fn is_secret_entry(section: &str, key: &str) -> bool {
    let section = section.trim_ascii();
    let key = key.trim_ascii();
    is_secret(key)
        || (section.eq_ignore_ascii_case(PLAYER_PAWN) && key.eq_ignore_ascii_case("ngSecretSet"))
        || TYPED_HISTORY.iter().any(|(s, prefix)| {
            section.eq_ignore_ascii_case(s)
                && key
                    .get(..prefix.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
        })
}

/// Whether the line `key` = `value` of `section` is left out of an export:
/// a saved password ([`is_secret_entry`]); the server admin name and e-mail
/// a listen server shows (`AdminName`, `AdminEmail`), personal data in a
/// file players pass around; or a value that carries a credential
/// ([`holds_credential`]), such as a key bind that logs in as admin. The
/// import never brings the first two over; it brings key binds over as
/// they are, from a folder or an export file alike.
#[must_use]
pub fn is_left_out_of_export(section: &str, key: &str, value: &str) -> bool {
    let key = key.trim_ascii();
    is_secret_entry(section, key)
        || key.eq_ignore_ascii_case("AdminName")
        || key.eq_ignore_ascii_case("AdminEmail")
        || holds_credential(value)
}

/// Words that, anywhere in a value, mean it may carry a password or a
/// login: `adminlogin <x>`, `admin login <x>`, `open <server>?password=<x>`,
/// `setpassword <x>`, `mutate … password <x>`, `?adminpassword=`. Broad on
/// purpose: a bind left out is harmless, a password passed on is not, so a
/// `say` text with one of these words goes too.
const CREDENTIAL_WORDS: [&str; 5] = ["password", "passwd", "login", "secret", "?admin"];

/// Whether `value` may carry a credential: it holds one of
/// [`CREDENTIAL_WORDS`], compared without regard to ASCII case.
#[must_use]
pub fn holds_credential(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    CREDENTIAL_WORDS.iter().any(|w| lower.contains(w))
}

/// Why the setting `key` of `section` in `file` is never brought over;
/// `None` for a setting this list does not name (which comes over only when
/// [`list`] names it).
#[must_use]
pub fn never(file: SettingsFile, section: &str, key: &str) -> Option<Never> {
    let same = |(f, s, k): &(SettingsFile, &str, &str)| {
        *f == file && s.eq_ignore_ascii_case(section) && k.eq_ignore_ascii_case(key)
    };
    // A rule that holds an exact value keeps the key out. A rule that only
    // caps a renderer setting lets the old value come over through the
    // picture's own row (`look::lod`), which writes only values that keep
    // the rule; here it is a device setting like the rest of its section.
    let rule = force::RULES.iter().find(|r| {
        r.file == file
            && r.key.eq_ignore_ascii_case(key.trim_ascii())
            && force::governs(file, section, key)
    });
    if let Some(rule) = rule {
        let capped = rule.kind == force::Kind::AtMost
            && rule.sections == force::Sections::Renderers
            && is_device_section(section);
        if !capped {
            return Some(Never::Forced(rule.sentence));
        }
    }
    if is_secret_entry(section, key) {
        return Some(Never::Secret);
    }
    if CHECKED.iter().any(same) {
        return Some(Never::Mouse);
    }
    let lower = key.to_ascii_lowercase();
    if NETWORK.iter().any(same)
        || (file == SettingsFile::InstaGibPlus && lower.ends_with("useclientsideanimations"))
    {
        return Some(Never::Network);
    }
    if file == SettingsFile::InstaGibPlus && lower == "bunlitskins" {
        return Some(Never::PgValue);
    }
    if file == SettingsFile::User
        && section.eq_ignore_ascii_case(PLAYER_PAWN)
        && lower == "myautoaim"
    {
        return Some(Never::AimHelp);
    }
    if file == SettingsFile::UnrealTournament
        && section.eq_ignore_ascii_case(AUDIO)
        && matches!(lower.as_str(), "speechvolume" | "usespeechvolume")
    {
        return Some(Never::Speech);
    }
    let volume = section.eq_ignore_ascii_case(AUDIO)
        && matches!(lower.as_str(), "soundvolume" | "musicvolume");
    if file == SettingsFile::UnrealTournament && is_device_section(section) && !volume {
        return Some(Never::Device);
    }
    if (file == SettingsFile::InstaGibPlus && lower == "demopath")
        || (file == SettingsFile::UnrealTournament
            && matches!(
                section.to_ascii_lowercase().as_str(),
                "core.system" | "engine.gameengine" | "url"
            ))
    {
        return Some(Never::Path);
    }
    None
}

/// The variants of the InstaGibPlus client setting `key`, any case.
fn igplus_settings(key: &str) -> impl Iterator<Item = &'static igplus::Setting> + '_ {
    igplus::SETTINGS
        .iter()
        .filter(move |s| s.key.eq_ignore_ascii_case(key))
}

/// The values the InstaGibPlus enum setting `key` takes: the members every
/// build that has the key declares. `None` when `key` is not an enum
/// setting. A value is taken only when it is one of them exactly, case
/// included: how InstaGibPlus reads a name in another case has not been
/// read from the source, so it is not assumed.
#[must_use]
pub fn enum_members(key: &str) -> Option<Vec<&'static str>> {
    let variants: Vec<_> = igplus_settings(key).collect();
    let first = variants.iter().find(|s| !s.members.is_empty())?;
    Some(
        first
            .members
            .iter()
            .copied()
            .filter(|m| variants.iter().all(|s| s.members.contains(m)))
            .collect(),
    )
}

/// How many elements of the InstaGibPlus setting `key` the build with the
/// most has: 1 for a setting that is not an array, 0 when no build has it.
#[must_use]
pub fn igplus_len(key: &str) -> usize {
    igplus_settings(key).map(|s| s.len).max().unwrap_or(0)
}

/// How many elements of the InstaGibPlus setting `key` the build whose
/// package suffix starts with `build` has; 0 when it has no such key.
#[must_use]
pub fn igplus_len_in(build: &str, key: &str) -> usize {
    igplus_settings(key)
        .find(|s| s.builds.iter().any(|b| b.starts_with(build)))
        .map_or(0, |s| s.len)
}

/// Whether the bind text `value` names a setting PG keeps fixed
/// ([`FIXED_IN_BINDS`], [`force::RULES`]).
#[must_use]
pub fn bind_names_fixed(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    FIXED_IN_BINDS
        .iter()
        .copied()
        .chain(force::RULES.iter().map(|r| r.key))
        .any(|k| lower.contains(&k.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered_keys() -> Vec<Key> {
        list()
            .into_iter()
            .flat_map(|item| match item.kind {
                Kind::Single(key) => vec![key],
                Kind::Unit { keys, .. } => keys,
            })
            .collect()
    }

    #[test]
    fn no_listed_key_is_on_the_never_list() {
        for key in offered_keys() {
            assert_eq!(
                never(key.file, key.section, &key.key),
                None,
                "{} [{}] {}",
                key.file.name(),
                key.section,
                key.key
            );
        }
    }

    #[test]
    fn no_listed_key_is_forced_or_checked() {
        for key in offered_keys() {
            assert!(!force::governs(key.file, key.section, &key.key), "{key:?}");
            assert!(
                !CHECKED.iter().any(|(f, s, k)| *f == key.file
                    && s.eq_ignore_ascii_case(key.section)
                    && k.eq_ignore_ascii_case(&key.key)),
                "{key:?}"
            );
        }
    }

    #[test]
    fn no_key_is_listed_twice() {
        let keys = offered_keys();
        for (i, a) in keys.iter().enumerate() {
            assert!(
                !keys[i + 1..].iter().any(|b| b.file == a.file
                    && b.section.eq_ignore_ascii_case(a.section)
                    && b.key.eq_ignore_ascii_case(&a.key)),
                "{a:?}"
            );
        }
    }

    /// One case per row of the design's "never imported" table.
    #[test]
    fn every_kind_of_setting_kept_has_its_reason() {
        use SettingsFile::{InstaGibPlus as Igp, UnrealTournament as Game, User};
        let forced = |key: &str| {
            Never::Forced(
                force::RULES
                    .iter()
                    .find(|r| r.key == key)
                    .expect(key)
                    .sentence,
            )
        };
        let cases: [(SettingsFile, &str, &str, Never); 27] = [
            // Capped, not fixed: the picture's own row brings it over
            // (`look::lod`); here it is a device setting.
            (Game, "D3D11Drv.D3D11RenderDevice", "LODBias", Never::Device),
            (
                Game,
                "D3D9Drv.D3D9RenderDevice",
                "MaxLogTextureSize",
                forced("MaxLogTextureSize"),
            ),
            (
                Game,
                "D3D9Drv.D3D9RenderDevice",
                "UseTripleBuffering",
                forced("UseTripleBuffering"),
            ),
            // Another renderer's key of the same name is not held.
            (
                Game,
                "D3DDrv.D3DRenderDevice",
                "UseTripleBuffering",
                Never::Device,
            ),
            (
                Igp,
                IGPLUS,
                "bUseOldMouseInput",
                forced("bUseOldMouseInput"),
            ),
            (User, PLAYER_PAWN, "bNoMouseSmoothing", Never::Mouse),
            (User, PLAYER_PAWN, "MouseSmoothThreshold", Never::Mouse),
            (Igp, IGPLUS, "bNoSmoothing", Never::Mouse),
            (Game, "WinDrv.WindowsClient", "UseRawHIDInput", Never::Mouse),
            (Game, "SDLDrv.SDLClient", "MouseInputMode", Never::Mouse),
            (
                Game,
                "D3D11Drv.D3D11RenderDevice",
                "UseVSync",
                Never::Device,
            ),
            (Game, "WinDrv.WindowsClient", "Brightness", Never::Device),
            (
                Game,
                "WinDrv.WindowsClient",
                "FullscreenViewportX",
                Never::Device,
            ),
            (
                Game,
                "Galaxy.GalaxyAudioSubsystem",
                "SoundVolume",
                Never::Device,
            ),
            (
                Game,
                "Engine.Player",
                "ConfiguredInternetSpeed",
                Never::Network,
            ),
            (Game, "IpDrv.TcpNetDriver", "MaxClientRate", Never::Network),
            (Igp, IGPLUS, "DesiredNetspeed", forced("DesiredNetspeed")),
            (Igp, IGPLUS, "DesiredNetUpdateRate", Never::Network),
            (
                Igp,
                IGPLUS,
                "bEnableLocationOffsetFix",
                forced("bEnableLocationOffsetFix"),
            ),
            (
                Igp,
                IGPLUS,
                "bShockBeamUseClientSideAnimations",
                forced("bShockBeamUseClientSideAnimations"),
            ),
            // An older build's animation key no rule holds.
            (Igp, IGPLUS, "bShockUseClientSideAnimations", Never::Network),
            (Igp, IGPLUS, "bUnlitSkins", Never::PgValue),
            (User, PLAYER_PAWN, "MyAutoAim", Never::AimHelp),
            (Game, AUDIO, "SpeechVolume", Never::Speech),
            (User, PLAYER_PAWN, "Password", Never::Secret),
            (Igp, IGPLUS, "ServerAdminPasswords[3]", Never::Secret),
            (Igp, IGPLUS, "DemoPath", Never::Path),
        ];
        for (file, section, key, why) in cases {
            assert_eq!(never(file, section, key), Some(why), "{section} {key}");
        }
        assert_eq!(never(Game, AUDIO, "UseSpeechVolume"), Some(Never::Speech));
        assert_eq!(never(Game, "Core.System", "Paths[0]"), Some(Never::Path));
        assert_eq!(
            never(User, PLAYER_PAWN, "ngWorldSecret"),
            Some(Never::Secret)
        );
        assert_eq!(never(Game, AUDIO, "SoundVolume"), None);
        assert_eq!(never(Game, AUDIO, "MusicVolume"), None);
    }

    #[test]
    fn input_keys_drop_the_enum_prefix_including_the_odd_spelling() {
        assert!(INPUT_KEYS.contains(&"Unknown10F"));
        assert!(INPUT_KEYS.contains(&"MouseButton8"));
        assert!(!INPUT_KEYS.contains(&"None"));
        assert!(!INPUT_KEYS
            .iter()
            .any(|k| k.starts_with("IK_") || k.starts_with("UK_")));
    }

    #[test]
    fn enum_members_are_those_of_every_build_with_the_key() {
        assert_eq!(
            enum_members("HitSoundSource").unwrap(),
            ["HSSRC_Server", "HSSRC_Client"]
        );
        assert_eq!(
            enum_members("FlipAnimationFix").unwrap(),
            ["FAF_Off", "FAF_Instant", "FAF_FinishFlip"]
        );
        assert_eq!(enum_members("bShowFPS"), None);
        for setting in igplus::SETTINGS {
            for build in setting.builds {
                assert!(
                    igplus::BUILDS.iter().any(|b| b.name == *build),
                    "{}: {build}",
                    setting.key
                );
            }
        }
    }

    #[test]
    fn every_instagibplus_key_the_import_names_is_a_client_setting_of_a_build() {
        let named = offered_keys()
            .into_iter()
            .map(|k| (k.file, k.section.to_string(), k.key))
            .chain(
                CHECKED
                    .iter()
                    .chain(&NETWORK)
                    .map(|(f, s, k)| (*f, (*s).to_string(), (*k).to_string())),
            )
            .filter(|(file, _, _)| *file == SettingsFile::InstaGibPlus);
        let mut seen = 0;
        for (_, section, key) in named {
            seen += 1;
            assert_eq!(section, IGPLUS);
            let (name, element) = match key.strip_suffix(']').and_then(|k| k.split_once('[')) {
                Some((name, n)) => (name, n.parse::<usize>().unwrap()),
                None => (key.as_str(), 0),
            };
            assert!(element < igplus_len(name), "{key}");
        }
        assert!(seen > 100, "{seen}");
    }

    #[test]
    fn array_settings_have_the_elements_of_the_build_with_the_most() {
        let layers = |k: &Key| k.key.starts_with("CrosshairLayers[");
        assert_eq!(offered_keys().iter().filter(|k| layers(k)).count(), 32);
        assert_eq!(igplus_len_in("next-netcode-", "CrosshairLayers"), 32);
        assert_eq!(igplus_len_in("master-", "CrosshairLayers"), 10);
        assert_eq!(igplus_len_in("master-", "HeadshotSource"), 0);
        assert_eq!(igplus_len("sHitSound"), 16);
        assert_eq!(igplus_len("bShowFPS"), 1);
        assert_eq!(igplus_len("NoSuchSetting"), 0);
    }

    #[test]
    fn a_bind_naming_a_fixed_setting_is_found_in_any_case() {
        assert!(bind_names_fixed("set D3D11Drv.D3D11RenderDevice lodbias 2"));
        assert!(bind_names_fixed(
            "mutate x | set input busemouseinput 1 | UseRawHIDInput"
        ));
        assert!(bind_names_fixed("set ClientSettings desirednetspeed 20000"));
        assert!(!bind_names_fixed("Fire"));
        assert!(!bind_names_fixed("Say gg"));
    }

    /// The preset's `;!check` markers, read from FragMath's preset overlay
    /// files: none of them may be on the import list. Needs a FragMath
    /// checkout; set `FRAGMATH_PRESET_DIR` to its `launcher/ut99/preset`.
    #[test]
    #[ignore = "reads the preset files of a FragMath checkout"]
    fn no_listed_key_is_a_check_key_of_the_preset() {
        let dir = std::env::var("FRAGMATH_PRESET_DIR").expect("FRAGMATH_PRESET_DIR");
        let keys = offered_keys();
        let mut seen = 0;
        for file in SettingsFile::ALL {
            let text =
                std::fs::read_to_string(std::path::Path::new(&dir).join(file.name())).unwrap();
            let mut section = String::new();
            let mut marked = false;
            for line in text.lines() {
                if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                    section = name.to_string();
                } else if line.trim_start().starts_with(";!check") {
                    marked = true;
                } else if line.trim_start().starts_with(';') {
                } else if let Some((key, _)) = line.split_once('=').filter(|_| marked) {
                    marked = false;
                    seen += 1;
                    assert!(
                        never(file, &section, key).is_some(),
                        "{key} is checked but not on the never list"
                    );
                    assert!(!keys.iter().any(|o| o.file == file
                        && o.section.eq_ignore_ascii_case(&section)
                        && o.key.eq_ignore_ascii_case(key)));
                }
            }
        }
        assert!(seen > 0, "no ;!check marker found");
    }
}
