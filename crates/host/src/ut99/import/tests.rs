//! The import from end to end: the list, Import and going back with its backup, on folders made
//! here. The old files are shaped like real ones (sections, keys, line
//! endings, mod sections) with made-up values.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;

use super::apply::{Pick, Request};
use super::look;
use super::plan::{self, Context, Plan, Reserved, Target};
use super::policy::{self, Group};
use super::read::read_folder;
use super::shim::{apply, apply_with, restore};
use super::ImportError;
use crate::ut99::backup::{self, BackupError};
use crate::ut99::check::{Checked, ForceMark, Index, Known};
use crate::ut99::ini::IniDoc;
use crate::ut99::preset::SettingsFile;
use crate::ut99::record::BuildRecord;
use crate::ut99::switch::game_dir;

const TAG: &str = "v469f-rc7";
const STAMP: &str = "20261218-140200";

fn crosshairs(prefix: &str) -> String {
    (0..20)
        .map(|i| format!("CrossHairs[{i}]={prefix}{}\r\n", i + 1))
        .collect()
}

/// This install's `User.ini`, shaped like PG's preset.
fn target_user() -> String {
    format!(
        "; PG's settings.\r\n\r\n[DefaultPlayer]\r\nName=Player\r\nClass=Botpack.TMale2\r\nteam=255\r\n\
         skin=SoldierSkins.blkt\r\nFace=SoldierSkins.Othello\r\nVoice=BotPack.VoiceMaleTwo\r\n\r\n\
         [Engine.Input]\r\nAliases[0]=(Command=\"Button bFire | Fire\",Alias=Fire)\r\nLeftMouse=Fire\r\n\
         RightMouse=AltFire\r\nF=Feign\r\nMouseX=Axis aMouseX Speed=1.0\r\nMouseY=Axis aMouseY Speed=1.0\r\n\
         Tilde=\r\nSpace=Jump\r\n\r\n\
         [Engine.PlayerPawn]\r\nDodgeClickTime=0.250000\r\nBob=0.000000\r\nMouseSensitivity=1.500000\r\n\
         DesiredFOV=106.000000\r\nDefaultFOV=106.000000\r\nDesiredNarrowFOV=106.000000\r\nFOVFix=0\r\n\
         bInvertMouse=False\r\nbNoMouseSmoothing=True\r\nMouseSmoothThreshold=0.000000\r\nPassword=\r\n\r\n\
         [Engine.HUD]\r\nHudMode=0\r\nCrosshair=9\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nOpacity=16\r\nCrosshairCount=20\r\n{}FavoriteHUDColor=0\r\n\
         CrosshairColor=(R=0,G=255,B=0)\r\n",
        crosshairs("Botpack.CHair")
    )
}

const TARGET_GAME: &str = "[URL]\r\nName=Player\r\n\r\n[Engine.Engine]\r\n\
    GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n[D3D11Drv.D3D11RenderDevice]\r\nLODBias=0.000000\r\n\
    UseVSync=False\r\n\r\n[WinDrv.WindowsClient]\r\nUseRawHIDInput=True\r\nBrightness=0.500000\r\n\r\n\
    [ALAudio.ALAudioSubsystem]\r\nSoundVolume=128\r\nMusicVolume=0\r\nSpeechVolume=128\r\nUseSpeechVolume=True\r\n\r\n\
    [Engine.Player]\r\nConfiguredInternetSpeed=100000\r\n\r\n[UWindow.WindowConsole]\r\nConsoleKey=192\r\n";

const TARGET_IGP: &str = "[ClientSettings]\r\nbUseOldMouseInput=False\r\nbNoSmoothing=True\r\n\
    DesiredNetspeed=100000\r\nbUnlitSkins=True\r\nHitSoundSource=HSSRC_Server\r\nHeadshotSource=HDSRC_Server\r\n\
    bAutoDemo=True\r\nbShowFPS=False\r\nsHitSound[0]=InstaGibPlusAssets_v2.HitSound\r\n\
    sHitSound[1]=finalzjehitsounds.(All).clack\r\nsHitSound[2]=\r\nsHitSound[3]=\r\n\
    SelectedHitSound=0\r\nbUseCrosshairFactory=False\r\n\
    CrosshairPreset=0\r\nCrosshairLayers[0]=(Texture=\"\",OffsetX=0,Color=(R=0,G=0,B=0,A=0),bUse=False)\r\n\
    CrosshairLayers[1]=(Texture=\"\",OffsetX=0,Color=(R=0,G=0,B=0,A=0),bUse=False)\r\n\
    HitMarkerColor=(R=255,G=0,B=0,A=255)\r\nServerAdminPasswords[0]=\r\n";

/// Made-up saved passwords the old files hold; none may show in the list.
const SECRETS: [&str; 4] = [
    "hunter2secret",
    "worldsecretvalue",
    "leaguesecretvalue",
    "adminsecretvalue",
];

/// A `User.ini` as 469e writes it after some play: binds of its own, a
/// field of view mode, passwords, and the sections of server mods.
fn old_user_469e() -> String {
    format!(
        "[URL]\r\nProtocol=unreal\r\n\r\n[Engine.Input]\r\nAliases[0]=(Command=\"Button bFire | Fire\",Alias=Fire)\r\n\
         LeftMouse=Fire\r\nRightMouse=AltFire\r\nF=Feign\r\nQ=Say gg wp\r\n\
         E=set D3D11Drv.D3D11RenderDevice LODBias 1\r\nMouseX=Axis aMouseX Speed=2.0\r\n\
         MouseY=Axis aMouseY Speed=2.0\r\nTilde=\r\nUnknown5B=\r\nGreyMinus=\r\nMouseButton4=SwitchWeapon 4\r\n\
         StrProperty0=\r\nSpace=Jump\r\n\r\n\
         [Engine.PlayerPawn]\r\nDodgeClickTime=0.200000\nBob=0.000000\r\nMouseSensitivity=3.200000\r\n\
         DesiredFOV=100.000000\r\nDefaultFOV=100.000000\r\nDesiredNarrowFOV=90.000000\r\nFOVFix=1\r\n\
         bInvertMouse=False\r\nbNoMouseSmoothing=False\r\nMouseSmoothThreshold=0.070000\r\n\
         Password={pw}\r\nngWorldSecret={ws}\r\n\r\n\
         [DefaultPlayer]\r\nName=OldName\r\nClass=Botpack.TMale2\r\nteam=1\r\nskin=SoldierSkins.blkt\r\n\
         Face=SoldierSkins.Othello\r\nVoice=BotPack.VoiceMaleTwo\r\n\r\n\
         [Engine.HUD]\r\nHudMode=2\r\nCrosshair=3\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nOpacity=12\r\nCrosshairCount=20\r\n{}\r\n\
         [UTPureRC7H.UTPureClient]\r\nbNoMotd=True\r\n\r\n[LeagueAS140.LeagueAS_Inventory]\r\n\
         PlayerPassword=leaguesecretvalue\r\n\r\n[IACEv08c.ACEEULA]\r\nAccepted=True\r\n",
        crosshairs("Botpack.CHair"),
        pw = SECRETS[0],
        ws = SECRETS[1],
    )
}

/// A `User.ini` from before 469e: no `FOVFix`, no `DesiredNarrowFOV`.
const OLD_USER_436: &str = "[Engine.Input]\r\nMouseX=Axis aMouseX Speed=1.0\r\n\r\n\
    [Engine.PlayerPawn]\r\nMouseSensitivity=2.000000\r\nDesiredFOV=101.000000\r\nDefaultFOV=101.000000\r\n\
    bInvertMouse=False\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=16\r\n";

pub(super) struct Fx {
    pub(super) _dir: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) old: PathBuf,
}

impl Fx {
    pub(super) fn game(&self) -> PathBuf {
        game_dir(&self.root)
    }

    pub(super) fn system(&self) -> PathBuf {
        self.game().join("System")
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.system().join(name)).unwrap()
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::write(self.system().join(name), text).unwrap();
    }

    fn write_old(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::write(self.old.join("System").join(name), text).unwrap();
    }
}

/// An install the launcher made, with PG-shaped settings files, and an
/// empty other folder.
pub(super) fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("UnrealTournament99");
    let game = game_dir(&root);
    for folder in ["System", "Textures", "Sounds", "Music", "Maps"] {
        fs::create_dir_all(game.join(folder)).unwrap();
    }
    for file in [
        "System/Botpack.u",
        "Textures/SoldierSkins.utx",
        "Textures/ZaxXHair.utx",
    ] {
        fs::write(game.join(file), b"pkg").unwrap();
    }
    fs::write(game.join("System/User.ini"), target_user()).unwrap();
    fs::write(game.join("System/UnrealTournament.ini"), TARGET_GAME).unwrap();
    fs::write(game.join("System/InstaGibPlus.ini"), TARGET_IGP).unwrap();
    BuildRecord {
        tag: TAG.into(),
        arch: Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([1; 32]),
        files: BTreeSet::from(["System/UnrealTournament.exe".to_string()]),
        hashes: Default::default(),
        options: None,
        preset: None,
        clean_install: false,
        settings_from: None,
        placed: Default::default(),
    }
    .save(&game)
    .unwrap();
    let old = dir.path().join("OldUT");
    for folder in ["System", "Textures", "Sounds"] {
        fs::create_dir_all(old.join(folder)).unwrap();
    }
    // A UT99 folder has its UnrealTournament.ini.
    fs::write(
        old.join("System/UnrealTournament.ini"),
        "[URL]\r\nProtocol=unreal\r\n",
    )
    .unwrap();
    Fx {
        _dir: dir,
        root,
        old,
    }
}

/// The settings index of this install's build: every key of its files,
/// with the checked and forced marks the preset has.
pub(super) fn index_of(fx: &Fx) -> Index {
    let mut index = Index::default();
    for file in SettingsFile::ALL {
        let Ok(bytes) = fs::read(fx.system().join(file.name())) else {
            continue;
        };
        let doc = IniDoc::parse(&bytes);
        let sections: Vec<String> = doc.section_names().map(str::to_string).collect();
        for section in sections {
            for (key, value) in doc.entries(&section) {
                index.known.push(Known {
                    file,
                    section: section.clone(),
                    key: key.to_string(),
                    value: value.to_string(),
                });
            }
        }
    }
    for (file, section, key) in [
        (SettingsFile::User, "Engine.PlayerPawn", "bNoMouseSmoothing"),
        (
            SettingsFile::User,
            "Engine.PlayerPawn",
            "MouseSmoothThreshold",
        ),
        (
            SettingsFile::UnrealTournament,
            "WinDrv.WindowsClient",
            "UseRawHIDInput",
        ),
        (SettingsFile::InstaGibPlus, "ClientSettings", "bNoSmoothing"),
    ] {
        index.checked.push(Checked {
            file,
            section: section.into(),
            key: key.into(),
            value: String::new(),
            comment: vec![],
            game_default: None,
        });
    }
    index.forced.push(ForceMark {
        file: SettingsFile::UnrealTournament,
        section: "D3D11Drv.D3D11RenderDevice".into(),
        key: "LODBias".into(),
        kind: "at_most".into(),
        value: "0.000000".into(),
    });
    index
}

fn plan_with(fx: &Fx, index: &Index, reserved: Option<&Reserved>) -> Plan {
    let old = read_folder(&fx.old, &fx.root).unwrap();
    let target = Target::load(&fx.game()).unwrap();
    plan::build(&old, &target, &Context { index, reserved })
}

fn plan_of(fx: &Fx) -> Plan {
    let index = index_of(fx);
    let reserved = Reserved::new([]);
    plan_with(fx, &index, Some(&reserved))
}

fn row<'a>(plan: &'a Plan, id: &str) -> Option<&'a plan::Row> {
    plan.preview.rows().find(|r| r.id == id)
}

fn picks(plan: &Plan, ids: &[&str]) -> Vec<Pick> {
    plan.preview
        .rows()
        .filter(|r| ids.is_empty() || ids.contains(&r.id.as_str()))
        .map(|r| Pick {
            id: r.id.clone(),
            entries: r.entries.clone(),
            answer: None,
        })
        .collect()
}

fn import(fx: &Fx, plan: &Plan, ids: &[&str]) -> Result<super::apply::Applied, ImportError> {
    let index = index_of(fx);
    let reserved = Reserved::new([]);
    let picks = picks(plan, ids);
    apply(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: Some(&reserved),
        },
        STAMP,
        Utc::now(),
        &|| true,
    )
}

fn user_value(fx: &Fx, section: &str, key: &str) -> Option<String> {
    super::read::get(&IniDoc::parse(&fx.read("User.ini")), section, key)
}

// ---- the list ------------------------------------------------------------------

#[test]
fn a_469e_user_ini_gives_the_expected_rows() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let plan = plan_of(&fx);
    let binds: Vec<&str> = plan
        .preview
        .rows()
        .filter(|r| r.group == Group::KeyBinds)
        .map(|r| r.label.as_str())
        .collect();
    // Empty `Unknown5B=` and `GreyMinus=` for keys this install lacks give
    // no row, `StrProperty0` is not a key, the same `Tilde=` is no change.
    assert_eq!(binds, ["MouseButton4", "E", "Q"]);
    let e = row(&plan, "User.ini|Engine.Input|E").unwrap();
    assert!(!e.ticked, "a bind naming LODBias starts unticked");
    assert!(e.note.is_some());
    assert!(row(&plan, "User.ini|Engine.Input|Q").unwrap().ticked);

    let mouse = row(&plan, "unit:mouse").unwrap();
    let keys: Vec<&str> = mouse.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "MouseSensitivity",
            "DesiredFOV",
            "DefaultFOV",
            "DesiredNarrowFOV",
            "FOVFix",
            "MouseX",
            "MouseY"
        ]
    );
    assert_eq!(mouse.entries[0].now.as_deref(), Some("1.500000"));
    assert_eq!(mouse.entries[0].yours, "3.200000");
    // FOVFix=1 is the player's choice: imported as it is.
    assert_eq!(mouse.entries[4].yours, "1");

    assert!(row(&plan, "User.ini|DefaultPlayer|Name").is_some());
    assert_eq!(row(&plan, "unit:character").unwrap().entries.len(), 1);
    assert!(row(&plan, "User.ini|Engine.HUD|HudMode").is_some());
    assert!(row(&plan, "User.ini|Botpack.ChallengeHUD|Opacity").is_some());
    let crosshair = row(&plan, "unit:crosshairs").unwrap();
    assert_eq!(crosshair.entries.len(), 1, "only the pick differs");

    let kept = plan.preview.kept.join("\n");
    assert!(kept.contains("bNoMouseSmoothing"), "{kept}");
    assert!(kept.contains("MouseSmoothThreshold"), "{kept}");
    assert!(
        kept.contains("Saved passwords are never brought over."),
        "{kept}"
    );
    assert!(kept.contains("server mods"), "{kept}");
}

#[test]
fn no_secret_appears_anywhere_in_the_list() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nServerAdminPasswords[0]=adminsecretvalue\r\nbShowFPS=True\r\n",
    );
    let json = serde_json::to_string(&plan_of(&fx).preview).unwrap();
    assert!(old_user_469e().contains(SECRETS[0]) && old_user_469e().contains(SECRETS[1]));
    for secret in SECRETS {
        assert!(!json.contains(secret), "{secret} in {json}");
    }
}

#[test]
fn a_user_ini_from_before_fovfix_keeps_its_field_of_view() {
    let fx = fixture();
    fx.write_old("User.ini", OLD_USER_436);
    let plan = plan_of(&fx);
    let mouse = row(&plan, "unit:mouse").unwrap();
    let get = |k: &str| {
        mouse
            .entries
            .iter()
            .find(|e| e.key == k)
            .map(|e| e.yours.as_str())
    };
    assert_eq!(get("DesiredFOV"), Some("101.000000"));
    assert_eq!(get("DefaultFOV"), Some("101.000000"));
    assert_eq!(get("DesiredNarrowFOV"), Some("101.000000"));
    assert_eq!(get("FOVFix"), None, "this install already has FOVFix=0");
    assert_eq!(get("MouseSensitivity"), Some("2.000000"));
    let notes = &plan
        .preview
        .groups
        .iter()
        .find(|g| g.group == Group::Mouse)
        .unwrap()
        .notes;
    assert!(notes
        .iter()
        .any(|n| n.contains("no field of view mode") && n.contains("(101.000000)")));
    // The old game had no raw input line, so the list says so.
    assert!(notes.iter().any(|n| n.contains("pointer speed")));

    // With FOVFix=2 here, the import writes FOVFix=0.
    fx.write("User.ini", target_user().replace("FOVFix=0", "FOVFix=2"));
    let plan = plan_of(&fx);
    let mouse = row(&plan, "unit:mouse").unwrap();
    let fix = mouse.entries.iter().find(|e| e.key == "FOVFix").unwrap();
    assert_eq!((fix.now.as_deref(), fix.yours.as_str()), (Some("2"), "0"));
}

#[test]
fn fovfix_2_is_imported_as_it_is() {
    let fx = fixture();
    fx.write_old(
        "User.ini",
        "[Engine.PlayerPawn]\r\nDesiredFOV=90.000000\r\nDefaultFOV=110.000000\r\nDesiredNarrowFOV=90.000000\r\nFOVFix=2\r\n",
    );
    let plan = plan_of(&fx);
    let mouse = row(&plan, "unit:mouse").unwrap();
    let fix = mouse.entries.iter().find(|e| e.key == "FOVFix").unwrap();
    assert_eq!(fix.yours, "2");
    assert_eq!(
        mouse
            .entries
            .iter()
            .find(|e| e.key == "DefaultFOV")
            .unwrap()
            .yours,
        "110.000000"
    );
}

#[test]
fn an_unchanged_value_gives_no_row_and_numbers_compare_by_value() {
    let fx = fixture();
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\nOpacity=16.0\r\nCrosshairCount=20\r\n",
    );
    assert!(plan_of(&fx).preview.groups.is_empty());
}

#[test]
fn a_key_the_build_does_not_read_is_kept_with_the_reason() {
    let fx = fixture();
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\nOpacity=10\r\nHudScale=2\r\n",
    );
    let plan = plan_of(&fx);
    assert!(row(&plan, "User.ini|Botpack.ChallengeHUD|Opacity").is_some());
    assert!(row(&plan, "User.ini|Botpack.ChallengeHUD|HudScale").is_none());
    assert!(plan
        .preview
        .kept
        .contains(&"HudScale is left out: this version of the game doesn't use it.".to_string()));
}

#[test]
fn values_are_checked_against_the_game_s_ranges() {
    let fx = fixture();
    let cases = [
        ("Opacity=15", true),
        ("Opacity=1", true),
        ("Opacity=0", false),
        ("Opacity=17", false),
        ("Opacity=lots", false),
        ("HudMode=x", false),
        ("bHideHUD=True", false), // not known to this index
    ];
    for (line, offered) in cases {
        fx.write_old(
            "User.ini",
            format!(
                "[Botpack.ChallengeHUD]\r\n[Engine.HUD]\r\n[Botpack.ChallengeHUD]\r\n{line}\r\n"
            ),
        );
        let index = index_of(&fx);
        let plan = plan_with(&fx, &index, Some(&Reserved::new([])));
        let key = line.split('=').next().unwrap();
        let found = plan.preview.rows().any(|r| r.label == key);
        assert_eq!(found, offered, "{line}");
    }
    for (fov, offered) in [("179", true), ("180", false), ("1", true), ("0", false)] {
        fx.write_old(
            "User.ini",
            format!("[Engine.PlayerPawn]\r\nDesiredFOV={fov}\r\nFOVFix=0\r\n"),
        );
        assert_eq!(row(&plan_of(&fx), "unit:mouse").is_some(), offered, "{fov}");
    }
    for (count, pick, offered) in [
        ("20", "19", true),
        ("21", "3", false),
        ("5", "5", false),
        ("5", "4", true),
    ] {
        fx.write_old(
            "User.ini",
            format!("[Engine.HUD]\r\nCrosshair={pick}\r\n[Botpack.ChallengeHUD]\r\nCrosshairCount={count}\r\n"),
        );
        assert_eq!(
            row(&plan_of(&fx), "unit:crosshairs").is_some(),
            offered,
            "{count} {pick}"
        );
    }
    for (sens, offered) in [
        ("1000", true),
        ("1000.5", false),
        ("0", false),
        ("0.01", true),
    ] {
        fx.write_old(
            "User.ini",
            format!("[Engine.PlayerPawn]\r\nMouseSensitivity={sens}\r\nFOVFix=0\r\n"),
        );
        assert_eq!(
            row(&plan_of(&fx), "unit:mouse").is_some(),
            offered,
            "{sens}"
        );
    }
    for (vol, offered) in [("255", true), ("256", false)] {
        fx.write_old(
            "UnrealTournament.ini",
            format!("[ALAudio.ALAudioSubsystem]\r\nSoundVolume={vol}\r\n"),
        );
        assert_eq!(
            row(
                &plan_of(&fx),
                "UnrealTournament.ini|ALAudio.ALAudioSubsystem|SoundVolume"
            )
            .is_some(),
            offered,
            "{vol}"
        );
    }
}

#[test]
fn colours_must_have_the_same_shape() {
    let fx = fixture();
    for (value, offered) in [
        ("(R=0,G=255,B=0,A=255)", true),
        ("(R=0,G=256,B=0,A=255)", false),
        ("(R=0,G=255,B=0)", false),
        ("red", false),
    ] {
        fx.write_old(
            "InstaGibPlus.ini",
            format!("[ClientSettings]\r\nHitMarkerColor={value}\r\n"),
        );
        assert_eq!(
            row(
                &plan_of(&fx),
                "InstaGibPlus.ini|ClientSettings|HitMarkerColor"
            )
            .is_some(),
            offered,
            "{value}"
        );
    }
    // PG's value without A; the game writes A, which is a colour's field.
    for (value, offered) in [
        ("(R=0,G=0,B=255,A=0)", true),
        ("(R=0,G=0,B=255)", true),
        ("(R=0,G=0)", false),
        ("(R=0,G=0,B=255,X=1)", false),
    ] {
        fx.write_old(
            "User.ini",
            format!("[Botpack.ChallengeHUD]\r\nCrosshairColor={value}\r\n"),
        );
        assert_eq!(
            row(
                &plan_of(&fx),
                "User.ini|Botpack.ChallengeHUD|CrosshairColor"
            )
            .is_some(),
            offered,
            "{value}"
        );
    }
}

#[test]
fn an_enum_value_must_be_a_member_of_the_build() {
    let fx = fixture();
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nHitSoundSource=HSSRC_Client\r\nHeadshotSource=HDSRC_Both\r\n",
    );
    let plan = plan_of(&fx);
    assert!(row(&plan, "InstaGibPlus.ini|ClientSettings|HitSoundSource").is_some());
    assert!(row(&plan, "InstaGibPlus.ini|ClientSettings|HeadshotSource").is_none());
    assert!(plan.preview.kept.iter().any(|k| k
        == "HeadshotSource is left out: it is a value this version of InstaGibPlus doesn't use."));
    // Another case of a member is not assumed to work.
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nHitSoundSource=hssrc_client\r\n",
    );
    assert!(row(
        &plan_of(&fx),
        "InstaGibPlus.ini|ClientSettings|HitSoundSource"
    )
    .is_none());
}

#[test]
fn an_unknown_enum_member_is_never_written() {
    let fx = fixture();
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nHeadshotSource=HDSRC_Both\r\nbShowFPS=True\r\n",
    );
    let plan = plan_of(&fx);
    import(&fx, &plan, &[]).unwrap();
    let doc = IniDoc::parse(&fx.read("InstaGibPlus.ini"));
    assert_eq!(
        super::read::get(&doc, "ClientSettings", "HeadshotSource").as_deref(),
        Some("HDSRC_Server")
    );
    assert_eq!(
        super::read::get(&doc, "ClientSettings", "bShowFPS").as_deref(),
        Some("True")
    );
}

#[test]
fn values_an_old_next_netcode_install_wrote_come_over() {
    // InstaGibPlus.ini of an install that played on next-netcode-246be8e7:
    // members of its enums other than the default, and the last element of
    // its arrays. This install's file has those keys at their defaults.
    let fx = fixture();
    fx.write(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nHeadshotSource=HDSRC_Server\r\nHitEffectSource=HESRC_Client\r\n\
         FlipAnimationFix=FAF_FinishFlip\r\nHitSoundSource=HSSRC_Server\r\n\
         HitMarkerSource=HMSRC_Server\r\nHitMarkerColorMode=HMCM_FriendOrFoe\r\n\
         SkinEnemyIndexMap[15]=0\r\nSkinTeamIndexMap[15]=0\r\n",
    );
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nHeadshotSource=HDSRC_Client\r\nHitEffectSource=HESRC_Server\r\n\
         FlipAnimationFix=FAF_Instant\r\nHitSoundSource=HSSRC_Client\r\n\
         HitMarkerSource=HMSRC_Client\r\nHitMarkerColorMode=HMCM_TeamColor\r\n\
         SkinEnemyIndexMap[15]=3\r\nSkinTeamIndexMap[15]=4\r\n",
    );
    let plan = plan_of(&fx);
    for key in [
        "HeadshotSource",
        "HitEffectSource",
        "FlipAnimationFix",
        "HitSoundSource",
        "HitMarkerSource",
        "HitMarkerColorMode",
    ] {
        assert!(
            row(&plan, &format!("InstaGibPlus.ini|ClientSettings|{key}")).is_some(),
            "{key}"
        );
    }
    for unit in ["unit:skin_enemy_map", "unit:skin_team_map"] {
        assert!(row(&plan, unit).is_some(), "{unit}");
    }
}

#[test]
fn a_single_byte_file_brings_ascii_values_only() {
    let fx = fixture();
    fx.write_old("User.ini", b"[Botpack.ChallengeHUD]\r\n[DefaultPlayer]\r\nName=J\xF6rg\r\n[Engine.HUD]\r\nHudMode=3\r\n");
    let plan = plan_of(&fx);
    assert!(row(&plan, "User.ini|DefaultPlayer|Name").is_none());
    assert!(row(&plan, "User.ini|Engine.HUD|HudMode").is_some());
    assert!(plan.preview.kept.contains(
        &"Your name is left out: it has characters the launcher can't read safely.".to_string()
    ));
    fx.write_old(
        "User.ini",
        b"[Botpack.ChallengeHUD]\r\n[DefaultPlayer]\r\nName=Jorg\r\n",
    );
    assert!(row(&plan_of(&fx), "User.ini|DefaultPlayer|Name").is_some());
    // UTF-8 carries the same name.
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\n[DefaultPlayer]\r\nName=Jörg\r\n",
    );
    assert!(row(&plan_of(&fx), "User.ini|DefaultPlayer|Name").is_some());
}

#[test]
fn an_empty_name_is_not_offered() {
    let fx = fixture();
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\n[DefaultPlayer]\r\nName=\r\n",
    );
    assert!(row(&plan_of(&fx), "User.ini|DefaultPlayer|Name").is_none());
}

#[test]
fn utf16_bare_cr_repeated_sections_and_keys_read_as_the_game_reads_them() {
    let fx = fixture();
    let text = "[Engine.HUD]\rHudMode=1\r[Botpack.ChallengeHUD]\rOpacity=9\r[engine.hud]\rHudMode=3\r\nCrosshair=2\r\n";
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fx.write_old("User.ini", bytes);
    let plan = plan_of(&fx);
    assert_eq!(
        row(&plan, "User.ini|Engine.HUD|HudMode").unwrap().entries[0].yours,
        "3"
    );
    assert_eq!(
        row(&plan, "User.ini|Botpack.ChallengeHUD|Opacity")
            .unwrap()
            .entries[0]
            .yours,
        "9"
    );
    assert_eq!(row(&plan, "unit:crosshairs").unwrap().entries[0].yours, "2");
}

#[test]
fn nothing_on_the_never_list_is_offered() {
    let fx = fixture();
    fx.write_old(
        "UnrealTournament.ini",
        "[URL]\r\nName=Other\r\n[Engine.Engine]\r\nGameRenderDevice=OpenGLDrv.OpenGLRenderDevice\r\n\
         [D3D11Drv.D3D11RenderDevice]\r\nLODBias=4\r\nUseVSync=True\r\n[WinDrv.WindowsClient]\r\nUseRawHIDInput=False\r\n\
         Brightness=0.900000\r\n[ALAudio.ALAudioSubsystem]\r\nSpeechVolume=0\r\nUseSpeechVolume=False\r\nSoundVolume=200\r\n\
         [Engine.Player]\r\nConfiguredInternetSpeed=2600\r\n",
    );
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nbUseOldMouseInput=True\r\nbNoSmoothing=False\r\nDesiredNetspeed=25000\r\nbUnlitSkins=False\r\n\
         bEnableLocationOffsetFix=False\r\nDesiredNetUpdateRate=60\r\nDemoPath=C:\\Demos\\\r\nbAutoDemo=False\r\n",
    );
    fx.write_old("User.ini", old_user_469e());
    let plan = plan_of(&fx);
    let offered: Vec<(String, String)> = plan
        .preview
        .rows()
        .flat_map(|r| r.entries.iter().map(|e| (e.section.clone(), e.key.clone())))
        .collect();
    for (section, key) in &offered {
        let file = SettingsFile::ALL
            .into_iter()
            .find(|f| {
                plan.preview.rows().any(|r| {
                    r.entries
                        .iter()
                        .any(|e| e.file == f.name() && &e.key == key && &e.section == section)
                })
            })
            .unwrap();
        assert_eq!(policy::never(file, section, key), None, "{section} {key}");
    }
    let keys: Vec<&str> = offered.iter().map(|(_, k)| k.as_str()).collect();
    assert!(keys.contains(&"SoundVolume"));
    assert!(keys.contains(&"bAutoDemo"), "bAutoDemo is the player's");
    for never in [
        "LODBias",
        "UseVSync",
        "UseRawHIDInput",
        "Brightness",
        "SpeechVolume",
        "UseSpeechVolume",
        "ConfiguredInternetSpeed",
        "bUseOldMouseInput",
        "bNoSmoothing",
        "DesiredNetspeed",
        "bUnlitSkins",
        "bEnableLocationOffsetFix",
        "DesiredNetUpdateRate",
        "DemoPath",
        "GameRenderDevice",
        "Password",
        "bNoMouseSmoothing",
        "MouseSmoothThreshold",
    ] {
        assert!(!keys.contains(&never), "{never} offered");
    }
    let kept = plan.preview.kept.join("\n");
    // Direct3D 11's value was never drawn with: the old game played with
    // OpenGL, which has none, so nothing about it is said.
    assert!(!kept.contains("LODBias"), "{kept}");
    assert!(kept.contains("Brightness, renderer"), "{kept}");
    assert!(kept.contains("SpeechVolume"), "{kept}");
    assert!(kept.contains("bUnlitSkins"), "{kept}");
}

// ---- packs ------------------------------------------------------------------------

/// A pack defining the textures `textures` (no group) and the sounds
/// `sounds` (in group `(All)`).
pub(super) fn pack(textures: &[&str], sounds: &[&str]) -> Vec<u8> {
    let mut exports: Vec<(i64, i32, &str)> = vec![(-5, 0, "(All)")];
    exports.extend(textures.iter().map(|t| (-3, 0, *t)));
    exports.extend(sounds.iter().map(|s| (-4, 1, *s)));
    super::package::tests::package(
        &[
            ("Core", "Package", 0, "Core"),
            ("Core", "Package", 0, "Engine"),
            ("Core", "Class", -2, "Texture"),
            ("Core", "Class", -2, "Sound"),
            ("Core", "Class", -1, "Package"),
        ],
        &exports,
    )
}

/// An old `User.ini` with these crosshair list entries (slot, value) and
/// this pick, the other slots as this install has them.
fn crosshair_old(pick: usize, slots: &[(usize, &str)]) -> String {
    let list: String = (0..20)
        .map(|i| {
            let value = slots.iter().find(|(s, _)| *s == i).map_or_else(
                || format!("Botpack.CHair{}", i + 1),
                |(_, v)| (*v).to_string(),
            );
            format!("CrossHairs[{i}]={value}\r\n")
        })
        .collect();
    format!(
        "[Engine.HUD]\r\nCrosshair={pick}\r\n[Botpack.ChallengeHUD]\r\nCrosshairCount=20\r\n{list}"
    )
}

fn left_out<'a>(plan: &'a Plan, id: &str) -> &'a [String] {
    &row(plan, id).unwrap().left_out
}

#[test]
fn a_crosshair_whose_pack_is_nowhere_is_left_out_and_the_rest_comes_over() {
    let fx = fixture();
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    // The pick is a crosshair that comes over: it keeps pointing at it.
    fx.write_old(
        "User.ini",
        crosshair_old(0, &[(0, "MyXHair.Cross"), (1, "DewXHair.Cross")]),
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:crosshairs").unwrap();
    let keys: Vec<&str> = unit.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["Crosshair", "CrossHairs[0]"]);
    assert_eq!(
        unit.left_out,
        ["Crosshair 1 is left out: its file DewXHair is in neither this install nor the folder you picked."]
    );
    assert_eq!(unit.packs[0].name, "MyXHair.utx");
    import(&fx, &plan, &[]).unwrap();
    assert_eq!(
        user_value(&fx, "Engine.HUD", "Crosshair").as_deref(),
        Some("0")
    );
    assert_eq!(
        user_value(&fx, "Botpack.ChallengeHUD", "CrossHairs[0]").as_deref(),
        Some("MyXHair.Cross")
    );
    // The slot left out keeps this install's value; no slot moves.
    assert_eq!(
        user_value(&fx, "Botpack.ChallengeHUD", "CrossHairs[1]").as_deref(),
        Some("Botpack.CHair2")
    );
    assert_eq!(
        user_value(&fx, "Botpack.ChallengeHUD", "CrossHairs[2]").as_deref(),
        Some("Botpack.CHair3")
    );

    // The pick is the crosshair left out, and the crosshair this install
    // shows (#9) is still in its place: it stays selected.
    let fx = fixture();
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    fx.write_old(
        "User.ini",
        crosshair_old(1, &[(0, "MyXHair.Cross"), (1, "DewXHair.Cross")]),
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:crosshairs").unwrap();
    assert!(!unit.entries.iter().any(|e| e.key == "Crosshair"));
    assert_eq!(
        unit.left_out[1],
        "Your selected crosshair couldn't come over, so this install's crosshair stays selected."
    );
    import(&fx, &plan, &[]).unwrap();
    assert_eq!(
        user_value(&fx, "Engine.HUD", "Crosshair").as_deref(),
        Some("9")
    );
}

/// This install's `Botpack.u` with the stock crosshairs `CHair1` ... `CHair20`.
fn stock_crosshairs(fx: &Fx) {
    let names: Vec<String> = (1..=20).map(|i| format!("CHair{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    fs::write(fx.game().join("System/Botpack.u"), pack(&names, &[])).unwrap();
}

#[test]
fn a_pick_left_out_follows_this_install_s_crosshair_to_its_new_slot() {
    let fx = fixture();
    stock_crosshairs(&fx);
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    // This install shows CHair10 (slot 9). The old list puts its own
    // crosshair in slot 9 and CHair10 in slot 3, and picks a crosshair
    // that is nowhere (slot 1).
    fx.write_old(
        "User.ini",
        crosshair_old(
            1,
            &[
                (1, "DewXHair.Cross"),
                (3, "Botpack.CHair10"),
                (9, "MyXHair.Cross"),
            ],
        ),
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:crosshairs").unwrap();
    let pick = unit.entries.iter().find(|e| e.key == "Crosshair").unwrap();
    assert_eq!((pick.now.as_deref(), pick.yours.as_str()), (Some("9"), "3"));
    assert!(unit.left_out[1].ends_with("so this install's crosshair stays selected."));
    import(&fx, &plan, &[]).unwrap();
    assert_eq!(
        user_value(&fx, "Engine.HUD", "Crosshair").as_deref(),
        Some("3")
    );
    assert_eq!(
        user_value(&fx, "Botpack.ChallengeHUD", "CrossHairs[3]").as_deref(),
        Some("Botpack.CHair10")
    );
}

#[test]
fn a_pick_left_out_goes_to_its_own_slot_when_this_install_s_crosshair_is_gone() {
    let fx = fixture();
    stock_crosshairs(&fx);
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    // CHair10 (this install's pick) is replaced and nowhere else; slot 1,
    // left out, keeps this install's CHair2.
    fx.write_old(
        "User.ini",
        crosshair_old(1, &[(1, "DewXHair.Cross"), (9, "MyXHair.Cross")]),
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:crosshairs").unwrap();
    let pick = unit.entries.iter().find(|e| e.key == "Crosshair").unwrap();
    assert_eq!(pick.yours, "1");
    assert_eq!(
        unit.left_out[1],
        "Your selected crosshair couldn't come over, and this install's crosshair isn't in your list any more, so Crosshair 1 is selected."
    );
    import(&fx, &plan, &[]).unwrap();
    assert_eq!(
        user_value(&fx, "Engine.HUD", "Crosshair").as_deref(),
        Some("1")
    );
    assert_eq!(
        user_value(&fx, "Botpack.ChallengeHUD", "CrossHairs[1]").as_deref(),
        Some("Botpack.CHair2")
    );
}

#[test]
fn a_hit_sound_pick_left_out_follows_this_install_s_sound() {
    let igplus = |fx: &Fx| {
        super::read::get(
            &IniDoc::parse(&fx.read("InstaGibPlus.ini")),
            "ClientSettings",
            "SelectedHitSound",
        )
    };
    // This install plays InstaGibPlusAssets_v2.HitSound (slot 0); the old
    // list moves it to slot 2 and picks a sound that is nowhere (slot 1).
    let fx = fixture();
    fs::write(
        fx.game().join("System/InstaGibPlusAssets_v2.u"),
        pack(&[], &["HitSound"]),
    )
    .unwrap();
    fs::write(fx.old.join("Sounds/MySounds.uax"), pack(&[], &["Ding"])).unwrap();
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nsHitSound[1]=Gone.(All).Bell\r\n\
         sHitSound[2]=InstaGibPlusAssets_v2.HitSound\r\nSelectedHitSound=1\r\n",
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:hit_sounds").unwrap();
    let pick = unit
        .entries
        .iter()
        .find(|e| e.key == "SelectedHitSound")
        .unwrap();
    assert_eq!(pick.yours, "2");
    assert_eq!(
        unit.left_out[1],
        "Your selected hit sound couldn't come over, so this install's hit sound stays selected."
    );
    import(&fx, &plan, &[]).unwrap();
    assert_eq!(igplus(&fx).as_deref(), Some("2"));

    // Without it in the list: the left-out slot, which keeps this
    // install's sound there.
    let fx = fixture();
    fs::write(fx.old.join("Sounds/MySounds.uax"), pack(&[], &["Ding"])).unwrap();
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nsHitSound[1]=Gone.(All).Bell\r\n\
         SelectedHitSound=1\r\n",
    );
    let plan = plan_of(&fx);
    assert!(left_out(&plan, "unit:hit_sounds")[1]
        .ends_with("isn't in your list any more, so Hit sound 1 is selected."));
    import(&fx, &plan, &[]).unwrap();
    assert_eq!(igplus(&fx).as_deref(), Some("1"));
    assert_eq!(
        super::read::get(
            &IniDoc::parse(&fx.read("InstaGibPlus.ini")),
            "ClientSettings",
            "sHitSound[1]"
        )
        .as_deref(),
        Some("finalzjehitsounds.(All).clack")
    );
}

#[test]
fn the_named_object_is_looked_up_in_the_pack_that_will_be_used() {
    // This install has the pack, but not the object.
    let fx = fixture();
    fs::write(
        fx.game().join("Textures/ZaxXHair.utx"),
        pack(&["LGCross12"], &[]),
    )
    .unwrap();
    fx.write_old(
        "User.ini",
        crosshair_old(1, &[(0, "ZaxXHair.Nope"), (1, "ZaxXHair.LGCross12")]),
    );
    let plan = plan_of(&fx);
    assert_eq!(
        left_out(&plan, "unit:crosshairs"),
        ["Crosshair 0 is left out: this install's file ZaxXHair.utx has no picture named Nope."]
    );
    let keys: Vec<&str> = row(&plan, "unit:crosshairs")
        .unwrap()
        .entries
        .iter()
        .map(|e| e.key.as_str())
        .collect();
    assert_eq!(keys, ["Crosshair", "CrossHairs[1]"]);
    // The other folder's copy of a same-name pack doesn't count: the game
    // uses this install's.
    fs::write(fx.old.join("Textures/ZaxXHair.utx"), pack(&["Nope"], &[])).unwrap();
    assert_eq!(left_out(&plan_of(&fx), "unit:crosshairs").len(), 1);

    // Two references into a pack that would be copied: checked against the
    // other folder's file; only the object it has comes over.
    let fx = fixture();
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    fx.write_old(
        "User.ini",
        crosshair_old(0, &[(0, "MyXHair.Cross"), (1, "MyXHair.Missing")]),
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:crosshairs").unwrap();
    assert!(unit.entries.iter().any(|e| e.key == "CrossHairs[0]"));
    assert_eq!(
        unit.left_out,
        ["Crosshair 1 is left out: the file MyXHair.utx in the folder you picked has no picture named Missing."]
    );
    assert_eq!(unit.packs.len(), 1);
    // A texture reference into a sound is not a texture.
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&[], &["Cross"])).unwrap();
    assert!(row(&plan_of(&fx), "unit:crosshairs").is_none());
}

#[test]
fn a_hit_sound_and_a_crosshair_layer_go_entry_by_entry_too() {
    let fx = fixture();
    fs::write(fx.old.join("Sounds/MySounds.uax"), pack(&[], &["Ding"])).unwrap();
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Dot"], &[])).unwrap();
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nsHitSound[1]=Gone.(All).Bell\r\n\
         SelectedHitSound=1\r\nSelectedTeamHitSound=0\r\nbUseCrosshairFactory=True\r\n\
         CrosshairLayers[0]=(Texture=\"MyXHair.Dot\",ScaleX=1,ScaleY=1,bUse=True)\r\nCrosshairLayers[1]=(Texture=\"Gone.Ring\",bUse=True)\r\n",
    );
    let plan = plan_of(&fx);
    let sounds = row(&plan, "unit:hit_sounds").unwrap();
    let keys: Vec<&str> = sounds.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(
        keys,
        ["sHitSound[0]", "SelectedHitSound"],
        "SelectedTeamHitSound=0 is this install's already"
    );
    assert_eq!(sounds.left_out.len(), 2);
    assert_eq!(
        sounds.left_out[0],
        "Hit sound 1 is left out: its file Gone is in neither this install nor the folder you picked."
    );
    assert!(sounds.left_out[1].starts_with("Your selected hit sound couldn't come over"));
    let layers = row(&plan, "unit:igplus_crosshair").unwrap();
    let keys: Vec<&str> = layers.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["bUseCrosshairFactory", "CrosshairLayers[0]"]);
    assert_eq!(layers.left_out.len(), 1);
    assert!(layers.left_out[0].starts_with("IG+ crosshair layer 1 is left out: "));
}

#[test]
fn a_character_part_that_is_nowhere_stays_this_install_s() {
    let fx = fixture();
    fs::write(
        fx.game().join("System/Botpack.u"),
        super::package::tests::package(
            &[("Core", "Package", 0, "Core")],
            &[(0, 0, "TMale2"), (0, 0, "VoiceMaleTwo")],
        ),
    )
    .unwrap();
    // A model that is nowhere takes its skin and face with it, though this
    // install has them.
    fs::write(
        fx.game().join("Textures/NinjaSkins.utx"),
        pack(&["Ninja1", "ninja5Shadow"], &[]),
    )
    .unwrap();
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\n[DefaultPlayer]\r\nClass=CustomModels.Ninja\r\nskin=NinjaSkins.ninja\r\n\
         Face=NinjaSkins.Shadow\r\nteam=1\r\nVoice=BotPack.VoiceMaleTwo\r\n",
    );
    let plan = plan_of(&fx);
    let unit = row(&plan, "unit:character").unwrap();
    let keys: Vec<&str> = unit.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["team"]);
    assert_eq!(unit.left_out.len(), 3);
    assert_eq!(
        unit.left_out,
        [
            "Your model is left out: its file CustomModels is in neither this install nor the folder you picked.",
            "Your skin is left out, because your model is left out.",
            "Your face is left out, because your model is left out.",
        ]
    );
    // A voice class the installed package has comes over; one it lacks
    // doesn't.
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\n[DefaultPlayer]\r\nVoice=BotPack.VoiceFemaleOne\r\n",
    );
    let plan = plan_of(&fx);
    assert!(row(&plan, "unit:character").is_none());
    assert!(plan
        .preview
        .kept
        .iter()
        .any(|k| k == "Your voice is left out: this install's file Botpack.u has no voice named VoiceFemaleOne."));
    // A model only the other folder has is never copied.
    fs::create_dir_all(fx.old.join("System")).unwrap();
    fs::write(
        fx.old.join("System/CustomModels.u"),
        super::package::tests::package(&[("Core", "Package", 0, "Core")], &[(0, 0, "Ninja")]),
    )
    .unwrap();
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\n[DefaultPlayer]\r\nClass=CustomModels.Ninja\r\n",
    );
    let plan = plan_of(&fx);
    assert!(plan
        .preview
        .kept
        .iter()
        .any(|k| k.contains("doesn't copy models")));
}

#[test]
fn a_pack_is_copied_only_under_a_free_name_with_a_verified_index() {
    let fx = fixture();
    // The pick is another slot, so the row stays when the entry is left out.
    fx.write_old("User.ini", crosshair_old(1, &[(0, "MyXHair.Cross")]));
    fs::write(fx.old.join("Textures/myxhair.UTX"), pack(&["Cross"], &[])).unwrap();
    let index = index_of(&fx);
    // Without a verified content index nothing is copied.
    let plan = plan_with(&fx, &index, None);
    assert!(left_out(&plan, "unit:crosshairs")[0]
        .ends_with("can be copied only when PG's files are up to date. Try again later."));
    // With it, the pack comes along, spelled as on disk.
    let plan = plan_of(&fx);
    assert_eq!(
        row(&plan, "unit:crosshairs").unwrap().packs[0].name,
        "myxhair.UTX"
    );
    // A name the content index reserves (its download may still be pending),
    // in another folder and case, is not taken.
    let reserved = Reserved::new(["Music/MYXHAIR.umx"]);
    let plan = plan_with(&fx, &index, Some(&reserved));
    assert_eq!(
        left_out(&plan, "unit:crosshairs")[0],
        "Crosshair 0 is left out: PG has a file of the same name as myxhair.UTX, so yours isn't copied."
    );
    // A preset pack name is reserved too.
    fx.write_old("User.ini", crosshair_old(1, &[(0, "CrossDot.Cross")]));
    fs::write(fx.old.join("Textures/CrossDot.utx"), pack(&["Cross"], &[])).unwrap();
    assert!(
        left_out(&plan_of(&fx), "unit:crosshairs")[0].contains("PG has a file of the same name")
    );
    // A custom pack made in the editor (with a class in it) is the player's
    // own and comes over.
    let with_class = super::package::tests::package(
        &[
            ("Core", "Package", 0, "Engine"),
            ("Core", "Class", -1, "Texture"),
        ],
        &[(-2, 0, "Cross"), (0, 0, "Mine")],
    );
    fs::write(fx.old.join("Textures/myxhair.UTX"), with_class).unwrap();
    fx.write_old("User.ini", crosshair_old(0, &[(0, "MyXHair.Cross")]));
    assert_eq!(
        row(&plan_of(&fx), "unit:crosshairs").unwrap().packs.len(),
        1
    );
    // A file that isn't a package is not copied.
    fs::write(fx.old.join("Textures/myxhair.UTX"), b"not a package").unwrap();
    assert!(row(&plan_of(&fx), "unit:crosshairs").is_none());
}

/// What the writes of an import did, in order: `pack <name>` and `ini <name>`.
type Log = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

/// [`apply_with`] for every row of `plan`, logging each write in `log`;
/// `fail_pack` names a pack whose copy fails, and `race` is put at every
/// pack's place right before it is copied, as if it showed up then.
fn import_logged(
    fx: &Fx,
    plan: &Plan,
    log: &Log,
    fail_pack: Option<&str>,
    race: Option<&[u8]>,
) -> Result<super::apply::Applied, ImportError> {
    let index = index_of(fx);
    let reserved = Reserved::new([]);
    let picks = picks(plan, &[]);
    let (packs, inis) = (log.clone(), log.clone());
    apply_with(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: Some(&reserved),
        },
        (STAMP, Utc::now()),
        &|| true,
        &mut super::apply::Steps {
            place_pack: &mut |g, dir, target, bytes, accepted| {
                let name = target.file_name().unwrap().to_string_lossy().into_owned();
                packs.borrow_mut().push(format!("pack {name}"));
                if fail_pack == Some(name.as_str()) {
                    return Err(std::io::Error::other("disk full"));
                }
                if let Some(theirs) = race {
                    fs::write(target, theirs)?;
                }
                super::write_file(g, dir, target, bytes, accepted)
            },
            write_ini: &mut |g, tmp, path, new, accepted| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                inis.borrow_mut().push(format!("ini {name}"));
                super::apply::commit_ini(g, tmp, path, new, accepted)
            },
        },
    )
}

fn two_packs(fx: &Fx) {
    fs::write(fx.old.join("Sounds/MySounds.uax"), pack(&[], &["Ding"])).unwrap();
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    fx.write_old("User.ini", crosshair_old(0, &[(0, "MyXHair.Cross")]));
    fx.write_old(
        "InstaGibPlus.ini",
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nbShowFPS=True\r\n",
    );
}

#[test]
fn every_pack_is_in_place_before_any_settings_file_is_written() {
    let fx = fixture();
    two_packs(&fx);
    let plan = plan_of(&fx);
    let log = Log::default();
    let applied = import_logged(&fx, &plan, &log, None, None).unwrap();
    assert_eq!(
        *log.borrow(),
        [
            "pack MyXHair.utx",
            "pack MySounds.uax",
            "ini InstaGibPlus.ini",
            "ini User.ini"
        ]
    );
    assert_eq!(
        applied.packs,
        ["Textures/MyXHair.utx", "Sounds/MySounds.uax"]
    );
    assert_eq!(
        fs::read(fx.game().join("Sounds/MySounds.uax")).unwrap(),
        pack(&[], &["Ding"])
    );
    // Putting the backup back leaves the packs.
    restore(&fx.root, applied.backup.as_deref().unwrap(), None, &|| true).unwrap();
    assert!(fx.game().join("Sounds/MySounds.uax").is_file());
}

#[test]
fn a_failed_copy_leaves_every_settings_file_as_it_was() {
    let fx = fixture();
    two_packs(&fx);
    let before = system_bytes(&fx);
    let plan = plan_of(&fx);
    let log = Log::default();
    let err = import_logged(&fx, &plan, &log, Some("MySounds.uax"), None).unwrap_err();
    assert!(err.to_string().contains("MySounds.uax"), "{err}");
    assert_eq!(*log.borrow(), ["pack MyXHair.utx", "pack MySounds.uax"]);
    assert_eq!(system_bytes(&fx), before);
    // The pack copied before the failure stays: it is the player's own.
    assert!(fx.game().join("Textures/MyXHair.utx").is_file());
    // The backup was taken before the first write of any kind.
    assert_eq!(backup::list(&fx.root).unwrap().len(), 1);
}

/// [`apply_with`] for every row of `plan`, with the packs `shown` as the
/// list showed them and `accepted` saying whether its settings list is
/// still the accepted one; every write logged in `log`.
fn import_shown(
    fx: &Fx,
    plan: &Plan,
    shown: &[super::plan::PackSource],
    accepted: &dyn Fn() -> bool,
    log: &Log,
) -> Result<super::apply::Applied, ImportError> {
    let index = index_of(fx);
    let reserved = Reserved::new([]);
    let picks = picks(plan, &[]);
    let (packs, inis) = (log.clone(), log.clone());
    apply_with(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: shown,
            accepted,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: Some(&reserved),
        },
        (STAMP, Utc::now()),
        &|| true,
        &mut super::apply::Steps {
            place_pack: &mut |g, dir, target, bytes, accepted| {
                let name = target.file_name().unwrap().to_string_lossy().into_owned();
                packs.borrow_mut().push(format!("pack {name}"));
                super::write_file(g, dir, target, bytes, accepted)
            },
            write_ini: &mut |g, tmp, path, new, accepted| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                inis.borrow_mut().push(format!("ini {name}"));
                super::apply::commit_ini(g, tmp, path, new, accepted)
            },
        },
    )
}

#[test]
fn a_pack_swapped_since_the_list_was_shown_is_not_copied() {
    // The other folder's crosshair pack is replaced by another one with the
    // same picture after the list was made: its bytes aren't the ones shown.
    let fx = fixture();
    two_packs(&fx);
    let before = system_bytes(&fx);
    let shown = plan_of(&fx);
    fs::write(
        fx.old.join("Textures/MyXHair.utx"),
        pack(&["Cross", "Other"], &[]),
    )
    .unwrap();
    let now = plan_of(&fx);
    assert_eq!(now.preview.digest, shown.preview.digest);
    let log = Log::default();
    let err = import_shown(&fx, &now, &shown.packs, &|| true, &log).unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert!(log.borrow().is_empty());
    assert_eq!(system_bytes(&fx), before);
    assert!(!fx.game().join("Textures/MyXHair.utx").exists());
}

#[test]
fn a_settings_list_withdrawn_while_the_import_runs_stops_it_before_the_settings_files() {
    // Withdrawn before Import: nothing at all.
    let fx = fixture();
    two_packs(&fx);
    let before = system_bytes(&fx);
    let plan = plan_of(&fx);
    let log = Log::default();
    let err = import_shown(&fx, &plan, &plan.packs, &|| false, &log).unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert!(log.borrow().is_empty());
    assert!(!backup::backups_dir(&fx.root).exists());

    // Withdrawn while the copies are made: no pack, no settings file.
    let asked = &std::cell::Cell::new(0);
    let after = |n: usize| {
        move || {
            asked.set(asked.get() + 1);
            asked.get() <= n
        }
    };
    let err = import_shown(&fx, &plan, &plan.packs, &after(1), &log).unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert!(log.borrow().is_empty());
    assert_eq!(system_bytes(&fx), before);

    // Withdrawn while the packs are copied, right before the second one's
    // move: the first stays, the second isn't copied, no settings file is
    // written and Undo isn't moved to this import.
    asked.set(0);
    let err = import_shown(&fx, &plan, &plan.packs, &after(3), &log).unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "PG's settings list for this build changed while the import ran, so MySounds.uax wasn't copied. Your settings files weren't changed."
                .into()
        )
    );
    assert_eq!(*log.borrow(), ["pack MyXHair.utx", "pack MySounds.uax"]);
    assert!(fx.game().join("Textures/MyXHair.utx").is_file());
    assert!(!fx.game().join("Sounds/MySounds.uax").exists());
    assert_eq!(system_bytes(&fx), before);

    // The same list all along: imported.
    let fx = fixture();
    two_packs(&fx);
    let plan = plan_of(&fx);
    import_shown(&fx, &plan, &plan.packs, &|| true, &Log::default()).unwrap();
}

#[test]
fn a_same_name_pack_counts_only_with_the_same_bytes() {
    // The same bytes appear after the list was made: they count as present.
    let fx = fixture();
    two_packs(&fx);
    let plan = plan_of(&fx);
    fs::write(fx.game().join("Sounds/MySounds.uax"), pack(&[], &["Ding"])).unwrap();
    let applied = import(&fx, &plan, &[]).unwrap();
    assert_eq!(applied.packs, ["Textures/MyXHair.utx"]);
    assert_eq!(
        super::read::get(
            &IniDoc::parse(&fx.read("InstaGibPlus.ini")),
            "ClientSettings",
            "sHitSound[0]"
        )
        .as_deref(),
        Some("MySounds.(All).Ding")
    );

    // Other bytes: never overwritten, nothing written, and the list made
    // again leaves the entries out that the file there can't serve.
    let fx = fixture();
    two_packs(&fx);
    let plan = plan_of(&fx);
    let theirs = pack(&[], &["Other"]);
    fs::write(fx.game().join("Sounds/MySounds.uax"), &theirs).unwrap();
    let before = system_bytes(&fx);
    assert_eq!(import(&fx, &plan, &[]).unwrap_err(), ImportError::Changed);
    assert_eq!(system_bytes(&fx), before);
    assert_eq!(
        fs::read(fx.game().join("Sounds/MySounds.uax")).unwrap(),
        theirs
    );
    let plan = plan_of(&fx);
    assert!(row(&plan, "unit:hit_sounds").is_none());
    assert!(plan
        .preview
        .kept
        .iter()
        .any(|k| k == "Hit sound 0 is left out: this install's file MySounds.uax has no sound named (All).Ding."));
}

/// A file of a pack's name that shows up while the import copies it.
#[test]
fn a_pack_that_shows_up_during_the_copy_is_never_overwritten() {
    // Other bytes than the pack's: the import stops before any settings
    // file, and that file stays as it is.
    let fx = fixture();
    two_packs(&fx);
    let plan = plan_of(&fx);
    let log = Log::default();
    let theirs = pack(&["Other"], &[]);
    let err = import_logged(&fx, &plan, &log, None, Some(&theirs)).unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert_eq!(*log.borrow(), ["pack MyXHair.utx"]);
    assert_eq!(
        fs::read(fx.game().join("Textures/MyXHair.utx")).unwrap(),
        theirs
    );
    assert_eq!(fx.read("User.ini"), target_user().as_bytes());
    assert_eq!(fx.read("InstaGibPlus.ini"), TARGET_IGP.as_bytes());

    // The same bytes as the pack's: it counts, and the settings are written.
    let fx = fixture();
    fs::write(fx.old.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    fx.write_old("User.ini", crosshair_old(0, &[(0, "MyXHair.Cross")]));
    let plan = plan_of(&fx);
    let log = Log::default();
    let applied = import_logged(&fx, &plan, &log, None, Some(&pack(&["Cross"], &[]))).unwrap();
    assert!(applied.packs.is_empty(), "nothing of ours was copied");
    assert_eq!(*log.borrow(), ["pack MyXHair.utx", "ini User.ini"]);
    assert_eq!(
        user_value(&fx, "Botpack.ChallengeHUD", "CrossHairs[0]").as_deref(),
        Some("MyXHair.Cross")
    );
}

// ---- Import ----------------------------------------------------------------------

#[test]
fn only_the_ticked_rows_are_written_and_nothing_else_changes() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let before_user = fx.read("User.ini");
    let before_game = fx.read("UnrealTournament.ini");
    let before_igp = fx.read("InstaGibPlus.ini");
    let plan = plan_of(&fx);
    let applied = import(
        &fx,
        &plan,
        &["User.ini|Engine.HUD|HudMode", "User.ini|Engine.Input|Q"],
    )
    .unwrap();
    assert_eq!(applied.settings, 2);
    assert_eq!(
        user_value(&fx, "Engine.HUD", "HudMode").as_deref(),
        Some("2")
    );
    assert_eq!(
        user_value(&fx, "Engine.Input", "Q").as_deref(),
        Some("Say gg wp")
    );
    assert_eq!(
        user_value(&fx, "Botpack.ChallengeHUD", "Opacity").as_deref(),
        Some("16")
    );
    // Every other line is as it was.
    let after = String::from_utf8(fx.read("User.ini")).unwrap();
    let expected = String::from_utf8(before_user.clone())
        .unwrap()
        .replace("HudMode=0", "HudMode=2")
        .replace("Space=Jump\r\n", "Space=Jump\r\nQ=Say gg wp\r\n");
    assert_eq!(after, expected);
    assert_eq!(fx.read("UnrealTournament.ini"), before_game);
    assert_eq!(fx.read("InstaGibPlus.ini"), before_igp);
    // The backup holds the three files as they were before.
    let taken = backup::list(&fx.root).unwrap();
    assert_eq!(taken.len(), 1);
    assert_eq!(Some(taken[0].id.as_str()), applied.backup.as_deref());
    assert_eq!(taken[0].meta.build.tag, TAG);
    let copies = backup::backups_dir(&fx.root)
        .join(&taken[0].id)
        .join("System");
    assert_eq!(fs::read(copies.join("User.ini")).unwrap(), before_user);
    assert_eq!(
        fs::read(copies.join("UnrealTournament.ini")).unwrap(),
        before_game
    );
    assert_eq!(
        fs::read(copies.join("InstaGibPlus.ini")).unwrap(),
        before_igp
    );
    assert_eq!(applied.files, ["User.ini"]);
}

#[test]
fn a_section_this_install_lacks_is_added_and_a_missing_file_is_created() {
    let fx = fixture();
    fs::remove_file(fx.system().join("InstaGibPlus.ini")).unwrap();
    fx.write_old(
        "User.ini",
        "[Botpack.ChallengeHUD]\r\n[Botpack.TournamentPlayer]\r\nbInstantRocket=True\r\n",
    );
    fx.write_old("InstaGibPlus.ini", "[ClientSettings]\r\nbShowFPS=True\r\n");
    let mut index = index_of(&fx);
    for (file, section, key, value) in [
        (
            SettingsFile::User,
            "Botpack.TournamentPlayer",
            "bInstantRocket",
            "False",
        ),
        (
            SettingsFile::InstaGibPlus,
            "ClientSettings",
            "bShowFPS",
            "False",
        ),
    ] {
        index.known.push(Known {
            file,
            section: section.into(),
            key: key.into(),
            value: value.into(),
        });
    }
    let reserved = Reserved::new([]);
    let plan = plan_with(&fx, &index, Some(&reserved));
    let picks = picks(&plan, &[]);
    let applied = apply(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: Some(&reserved),
        },
        STAMP,
        Utc::now(),
        &|| true,
    )
    .unwrap();
    assert!(String::from_utf8(fx.read("User.ini"))
        .unwrap()
        .ends_with("\r\n[Botpack.TournamentPlayer]\r\nbInstantRocket=True\r\n"));
    assert_eq!(
        super::read::get(
            &IniDoc::parse(&fx.read("InstaGibPlus.ini")),
            "ClientSettings",
            "bShowFPS"
        )
        .as_deref(),
        Some("True")
    );
    assert!(applied.files.contains(&"InstaGibPlus.ini".to_string()));
    // Putting the backup back removes the file it didn't have.
    let done = restore(&fx.root, applied.backup.as_deref().unwrap(), None, &|| true).unwrap();
    assert!(!fx.system().join("InstaGibPlus.ini").exists());
    assert!(done.removed.contains(&"InstaGibPlus.ini".to_string()));
}

/// Every file of the install's `System` folder with its bytes.
fn system_bytes(fx: &Fx) -> Vec<(String, Vec<u8>)> {
    let mut all: Vec<(String, Vec<u8>)> = fs::read_dir(fx.system())
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    all.sort();
    all
}

#[test]
fn a_stale_list_is_refused_and_nothing_is_written() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let plan = plan_of(&fx);
    // This install's value changed since the list (the player played).
    fx.write("User.ini", target_user().replace("HudMode=0", "HudMode=1"));
    let before = system_bytes(&fx);
    assert_eq!(import(&fx, &plan, &[]).unwrap_err(), ImportError::Changed);
    assert_eq!(system_bytes(&fx), before);
    assert!(!backup::backups_dir(&fx.root).exists(), "no backup folder");

    // The other folder changed since the list.
    fx.write("User.ini", target_user());
    let plan = plan_of(&fx);
    fx.write_old(
        "User.ini",
        old_user_469e().replace("Opacity=12", "Opacity=11"),
    );
    assert_eq!(import(&fx, &plan, &[]).unwrap_err(), ImportError::Changed);
    assert!(!backup::backups_dir(&fx.root).exists());

    // A row the list never had, or a value it did not show.
    let plan = plan_of(&fx);
    let mut forged = picks(&plan, &["User.ini|Engine.HUD|HudMode"]);
    forged[0].entries[0].yours = "9".into();
    let index = index_of(&fx);
    let reserved = Reserved::new([]);
    let ctx = Context {
        index: &index,
        reserved: Some(&reserved),
    };
    let request = |picks: &[Pick]| {
        apply(
            &fx.root,
            Request {
                picked: &fx.old,
                digest: &plan.preview.digest,
                picks,
                unticked: &[],
                packs: &plan.packs,
                accepted: &|| true,
                writing: &|_, _| Ok(()),
                progress: &|_| {},
            },
            &ctx,
            STAMP,
            Utc::now(),
            &|| true,
        )
    };
    assert_eq!(request(&forged).unwrap_err(), ImportError::Changed);
    let unknown = vec![Pick {
        id: "UnrealTournament.ini|D3D11Drv.D3D11RenderDevice|LODBias".into(),
        entries: vec![],
        answer: None,
    }];
    assert_eq!(request(&unknown).unwrap_err(), ImportError::Changed);
    assert_eq!(request(&[]).unwrap_err(), ImportError::Nothing);
    assert!(!backup::backups_dir(&fx.root).exists());
}

#[test]
fn the_game_running_refuses_and_nothing_is_written() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let plan = plan_of(&fx);
    let before = system_bytes(&fx);
    let index = index_of(&fx);
    let picks = picks(&plan, &[]);
    let err = apply(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: None,
        },
        STAMP,
        Utc::now(),
        &|| false,
    )
    .unwrap_err();
    assert_eq!(err, ImportError::GameRunning);
    assert_eq!(system_bytes(&fx), before);
    assert!(!backup::backups_dir(&fx.root).exists());
}

#[test]
fn an_install_the_launcher_did_not_make_is_refused() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let plan = plan_of(&fx);
    fs::remove_file(fx.game().join(crate::ut99::record::RECORD_FILE)).unwrap();
    let before = system_bytes(&fx);
    assert!(matches!(
        import(&fx, &plan, &[]),
        Err(ImportError::NotOurs(_))
    ));
    assert_eq!(system_bytes(&fx), before);
    fs::write(fx.game().join(crate::ut99::record::RECORD_FILE), b"{}").unwrap();
    assert!(matches!(
        import(&fx, &plan, &[]),
        Err(ImportError::NotOurs(_))
    ));
    assert!(restore(&fx.root, "20261218-140200", None, &|| true).is_err());
    assert_eq!(system_bytes(&fx), before);
}

#[cfg(unix)]
#[test]
fn an_install_root_that_is_a_link_is_refused() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let plan = plan_of(&fx);
    let link = fx.root.with_file_name("Linked");
    std::os::unix::fs::symlink(&fx.root, &link).unwrap();
    let index = index_of(&fx);
    let picks = picks(&plan, &[]);
    let err = apply(
        &link,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: None,
        },
        STAMP,
        Utc::now(),
        &|| true,
    );
    assert!(matches!(err, Err(ImportError::NotOurs(_))));
}

#[test]
fn a_failure_on_the_second_file_keeps_the_backup_and_it_puts_all_back() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    fx.write_old("InstaGibPlus.ini", "[ClientSettings]\r\nbShowFPS=True\r\n");
    let before = system_bytes(&fx);
    let plan = plan_of(&fx);
    let index = index_of(&fx);
    let picks = picks(&plan, &[]);
    let mut writes = 0;
    let err = apply_with(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: None,
        },
        (STAMP, Utc::now()),
        &|| true,
        &mut super::apply::Steps {
            place_pack: &mut |g, dir, target, bytes, accepted| {
                super::write_file(g, dir, target, bytes, accepted)
            },
            write_ini: &mut |g, tmp, path, new, accepted| {
                writes += 1;
                if writes == 2 {
                    return Err(std::io::Error::other("disk full"));
                }
                super::apply::commit_ini(g, tmp, path, new, accepted)
            },
        },
    )
    .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)));
    // InstaGibPlus.ini comes first in file order and was written.
    assert_ne!(fx.read("InstaGibPlus.ini"), TARGET_IGP.as_bytes());
    assert_eq!(fx.read("User.ini"), target_user().as_bytes());
    let id = backup::list(&fx.root).unwrap()[0].id.clone();
    restore(&fx.root, &id, None, &|| true).unwrap();
    assert_eq!(system_bytes(&fx), before);
}

#[test]
fn a_second_import_in_the_same_second_gets_its_own_backup() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let first = import(&fx, &plan_of(&fx), &["User.ini|Engine.HUD|HudMode"]).unwrap();
    let second = import(&fx, &plan_of(&fx), &["User.ini|Engine.Input|Q"]).unwrap();
    assert_eq!(first.backup.as_deref(), Some(STAMP));
    assert_eq!(second.backup, Some(format!("{STAMP}-2")));
}

// ---- going back with the backup ---------------------------------------------------

#[test]
fn the_backup_puts_back_the_exact_bytes_of_all_three_files() {
    let fx = fixture();
    // Mixed line endings and a file without a final newline, byte for byte.
    let user = format!(
        "{}Opacity=16",
        target_user().replace("Bob=0.000000\r\n", "Bob=0.000000\n")
    );
    fx.write("User.ini", &user);
    fx.write_old("User.ini", old_user_469e());
    fx.write_old(
        "UnrealTournament.ini",
        "[ALAudio.ALAudioSubsystem]\r\nSoundVolume=200\r\nMusicVolume=10\r\n",
    );
    fx.write_old("InstaGibPlus.ini", "[ClientSettings]\r\nbShowFPS=True\r\n");
    let before = system_bytes(&fx);
    let applied = import(&fx, &plan_of(&fx), &[]).unwrap();
    assert_eq!(applied.files.len(), 3);
    // The game saved its settings since: every file changed again.
    for name in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
        let mut bytes = fx.read(name);
        bytes.extend_from_slice(b"\r\n; played\r\n");
        fx.write(name, bytes);
    }
    let id = applied.backup.unwrap();
    let done = restore(&fx.root, &id, None, &|| true).unwrap();
    assert_eq!(done.restored.len(), 3);
    assert_eq!(system_bytes(&fx), before);
    // Again: nothing left to change.
    let again = restore(&fx.root, &id, None, &|| true).unwrap();
    assert!(again.restored.is_empty() && again.removed.is_empty());
    assert_eq!(system_bytes(&fx), before);
}

#[test]
fn the_backup_is_not_put_back_while_the_game_runs_and_is_on_another_build() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let before = fx.read("User.ini");
    let applied = import(&fx, &plan_of(&fx), &[]).unwrap();
    let id = applied.backup.unwrap();
    let imported = fx.read("User.ini");
    assert!(restore(&fx.root, &id, None, &|| false).is_err());
    assert_eq!(fx.read("User.ini"), imported);
    let mut record = BuildRecord::load(&fx.game()).unwrap();
    record.tag = "v469f-rc8".into();
    record.save(&fx.game()).unwrap();
    let done = restore(&fx.root, &id, None, &|| true).unwrap();
    assert_eq!(done.new_settings, backup::NewSettings::NoRecord);
    assert_eq!(fx.read("User.ini"), before);
}

#[test]
fn a_backup_whose_copy_was_edited_is_not_put_back() {
    let fx = fixture();
    fx.write_old("User.ini", old_user_469e());
    let applied = import(&fx, &plan_of(&fx), &[]).unwrap();
    let id = applied.backup.unwrap();
    let imported = fx.read("User.ini");
    let copy = backup::backups_dir(&fx.root)
        .join(&id)
        .join("System/User.ini");
    fs::write(&copy, b"[Engine.Input]\r\nQ=other\r\n").unwrap();
    assert_eq!(
        restore(&fx.root, &id, None, &|| true).unwrap_err(),
        BackupError::NotABackup
    );
    assert_eq!(fx.read("User.ini"), imported);
    assert_eq!(
        restore(&fx.root, "../x", None, &|| true).unwrap_err(),
        BackupError::NotABackup
    );
}

// ---- real folders ----------------------------------------------------------------

/// The list for real old installs, printed as counts only (no value, no
/// key of the old files). Reads, never writes, the folders it is given:
///
/// - `IMPORT_REAL_PRESET`: an unpacked preset zip (`System/*.ini`, packs);
/// - `IMPORT_REAL_TREE`: a launcher-made game folder, whose package files
///   are linked in as the packages a fresh install has (their export
///   tables are read);
/// - `IMPORT_REAL_INDEX`: the settings index of that build;
/// - `IMPORT_REAL_CONTENT`: the content index;
/// - `IMPORT_REAL_OLD`: the old folders, separated by `;`.
#[cfg(unix)]
#[test]
#[ignore = "reads real folders named by environment variables"]
fn real_old_installs_in_counts() {
    let env = |k: &str| PathBuf::from(std::env::var(k).unwrap_or_else(|_| panic!("{k}")));
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("game");
    let preset = env("IMPORT_REAL_PRESET");
    let tree = env("IMPORT_REAL_TREE");
    for folder in ["System", "Textures", "Sounds", "Music", "Maps"] {
        fs::create_dir_all(game.join(folder)).unwrap();
        for source in [preset.join(folder), tree.join(folder)] {
            let Ok(entries) = fs::read_dir(&source) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let text = name.to_string_lossy().to_ascii_lowercase();
                let dest = game.join(folder).join(&name);
                if dest.exists() || (text.ends_with(".ini") && !source.starts_with(&preset)) {
                    continue;
                }
                if text.ends_with(".ini") {
                    fs::copy(entry.path(), dest).unwrap();
                } else {
                    std::os::unix::fs::symlink(entry.path(), dest).unwrap();
                }
            }
        }
    }
    let index_bytes = fs::read(env("IMPORT_REAL_INDEX")).unwrap();
    let index = crate::ut99::check::parse_index(&index_bytes, TAG, None).unwrap();
    let content: serde_json::Value =
        serde_json::from_slice(&fs::read(env("IMPORT_REAL_CONTENT")).unwrap()).unwrap();
    let paths: Vec<String> = content["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().to_string())
        .collect();
    let reserved = Reserved::new(paths.iter().map(String::as_str));
    let target = Target::load(&game).unwrap();
    let listed = policy::list();
    let on_list = |file: &str, section: &str, key: &str| {
        listed.iter().any(|item| {
            let keys: Vec<&policy::Key> = match &item.kind {
                policy::Kind::Single(k) => vec![k],
                policy::Kind::Unit { keys, .. } => keys.iter().collect(),
            };
            keys.iter().any(|k| {
                k.file.name() == file
                    && k.section.eq_ignore_ascii_case(section)
                    && k.key.eq_ignore_ascii_case(key)
            })
        })
    };
    for old in std::env::var("IMPORT_REAL_OLD").unwrap().split(';') {
        let old = read_folder(std::path::Path::new(old), dir.path()).unwrap();
        let plan = plan::build(
            &old,
            &target,
            &Context {
                index: &index,
                reserved: Some(&reserved),
            },
        );
        println!("== {}", old.picked.display());
        println!(
            "   files read: {}, not read: {}",
            plan.preview.found.len(),
            plan.preview.unread.len()
        );
        for group in &plan.preview.groups {
            let units = group.rows.iter().filter(|r| r.unit).count();
            let settings: usize = group.rows.iter().map(|r| r.entries.len()).sum();
            let unticked = group.rows.iter().filter(|r| !r.ticked).count();
            let left: usize = group.rows.iter().map(|r| r.left_out.len()).sum();
            println!(
                "   {}: {} rows ({} units, {} unticked), {} settings, {} left out, {} notes",
                group.label,
                group.rows.len(),
                units,
                unticked,
                settings,
                left,
                group.notes.len()
            );
        }
        println!("   kept as it is: {} lines", plan.preview.kept.len());
        println!("   packs to copy: {}", plan.packs.len());
        // Only package references (file names of packs), never other values.
        for line in plan.preview.rows().flat_map(|r| r.left_out.iter()) {
            println!("   left out: {line}");
        }
        for line in plan
            .preview
            .kept
            .iter()
            .filter(|k| k.contains(" has no ") || k.contains(" in neither "))
        {
            println!("   kept: {line}");
        }
        println!("   demos or screenshots there: {}", plan.preview.demos);
        for row in plan.preview.rows() {
            // The picture rows follow the look's own write policy.
            if row.group == Group::Picture {
                for e in &row.entries {
                    assert_eq!(e.file, "UnrealTournament.ini");
                    assert!(look::write::allowed(&e.section, &e.key), "{}", e.key);
                }
                println!(
                    "   picture row {}: {} settings, {} lines",
                    row.id,
                    row.entries.len(),
                    row.lines.len()
                );
                continue;
            }
            for e in &row.entries {
                let file = SettingsFile::from_name(&e.file).unwrap();
                assert_eq!(policy::never(file, &e.section, &e.key), None, "{}", e.key);
                assert!(
                    on_list(&e.file, &e.section, &e.key),
                    "{} not on the list",
                    e.key
                );
                assert!(!policy::is_secret(&e.key));
            }
        }
    }
}

// ---- the picture look -------------------------------------------------------------

/// A made-up Direct3D 11 binary and its MD5.
const OLD_D3D11: &[u8] = b"a 32-bit D3D11Drv.dll";
const OLD_D3D11_MD5: &str = "02cf161ae19755a2231931e25347eedd";
/// Another one.
const OTHER_D3D11: &[u8] = b"another D3D11Drv.dll";
const OTHER_D3D11_MD5: &str = "ffc15849ed1f7b78c213c71941ecc70f";

fn d3d11_build(
    bytes: &[u8],
    md5: &'static str,
    profile: look::model::Profile,
) -> look::builds::Build {
    look::builds::Build {
        renderer: look::model::Renderer::D3d11,
        file: "D3D11DRV.DLL",
        size: bytes.len() as u64,
        md5,
        ident: "UT v469f - RC7",
        platform: look::model::Platform::Windows,
        arch: look::model::Arch::X86,
        profile,
    }
}

fn with_builds<T>(builds: Vec<look::builds::Build>, f: impl FnOnce() -> T) -> T {
    look::TEST_BUILDS.set(Some(builds));
    let out = f();
    look::TEST_BUILDS.set(None);
    out
}

const OLD_LOOK: &str = "[URL]\r\nProtocol=unreal\r\n\r\n[Engine.Engine]\r\n\
    GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n\
    [WinDrv.WindowsClient]\r\nBrightness=0.600000\r\nStartupFullscreen=True\r\n\r\n\
    [D3D11Drv.D3D11RenderDevice]\r\nGammaMode=D3D9\r\nGammaOffset=0.2\r\nGammaOffsetBlue=0.05\r\n\
    LightMode=BrighterActors\r\nAntialiasMode=MSAA_4x\r\nBloom=True\r\nBloomAmount=90\r\nUseVSync=True\r\n\
    LODBias=2\r\nHighDetailActors=False\r\n\r\n\
    [OpenGLDrv.OpenGLRenderDevice]\r\nGammaOffset=3\r\nSwapInterval=1\r\n";

fn old_look(fx: &Fx) {
    fx.write_old("UnrealTournament.ini", OLD_LOOK);
    fx.write_old("User.ini", old_user_469e());
    fx.write_old("D3D11Drv.dll", OLD_D3D11);
}

fn ut_value(fx: &Fx, section: &str, key: &str) -> Option<String> {
    super::read::get(
        &IniDoc::parse(&fx.read("UnrealTournament.ini")),
        section,
        key,
    )
}

#[test]
fn the_picture_rows_come_with_the_rest_and_undo_puts_every_byte_back() {
    let fx = fixture();
    old_look(&fx);
    with_builds(
        vec![d3d11_build(
            OLD_D3D11,
            OLD_D3D11_MD5,
            look::model::Profile::Rc7,
        )],
        || {
            let plan = plan_of(&fx);
            let picture = plan
                .preview
                .groups
                .iter()
                .find(|g| g.group == Group::Picture)
                .expect("a Picture group");
            let ids: Vec<&str> = picture.rows.iter().map(|r| r.id.as_str()).collect();
            assert_eq!(
                ids,
                [look::TONE, look::LIGHT, look::AA, look::FILTER, look::BLOOM]
            );
            assert!(picture.rows.iter().all(|r| r.ticked && r.unit));
            // A known build: the one line it always had, nothing about the
            // build or skipped settings.
            assert_eq!(
                picture.notes,
                ["These come from the Direct3D 11 settings in the folder you picked and are set for every renderer here. The renderer you play with stays the same."]
            );
            // Only the look's own keys, none of the old file's others.
            for e in picture.rows.iter().flat_map(|r| &r.entries) {
                assert!(!look::write::never(&e.section, &e.key), "{}", e.key);
                assert_ne!(e.section, "Engine.Engine");
            }
            // The other groups are there as before.
            assert!(row(&plan, "unit:binds").is_some() || plan.preview.groups.len() > 1);
            let kept = plan.preview.kept.join("\n");
            assert!(kept.contains("Other renderer, display"), "{kept}");

            let before = system_bytes(&fx);
            let applied = import(&fx, &plan, &[]).unwrap();
            assert!(applied
                .groups
                .iter()
                .any(|(g, rows, _)| *g == Group::Picture && *rows == 5));
            assert_eq!(
                ut_value(&fx, "WinDrv.WindowsClient", "Brightness").as_deref(),
                Some("0.600000")
            );
            assert_eq!(
                ut_value(&fx, "SDLDrv.SDLClient", "Brightness").as_deref(),
                Some("0.600000")
            );
            let d3d11 = "D3D11Drv.D3D11RenderDevice";
            assert_eq!(
                ut_value(&fx, d3d11, "GammaOffset").as_deref(),
                Some("0.200000")
            );
            assert_eq!(
                ut_value(&fx, d3d11, "LightMode").as_deref(),
                Some("BrighterActors")
            );
            assert_eq!(ut_value(&fx, d3d11, "Bloom").as_deref(), Some("True"));
            assert_eq!(
                ut_value(&fx, "VulkanDrv.VulkanRenderDevice", "BloomAmount").as_deref(),
                Some("90")
            );
            assert_eq!(
                ut_value(&fx, "VulkanDrv.VulkanRenderDevice", "GammaOffsetBlue").as_deref(),
                Some("0.050000")
            );
            // k = 1.4, 1.4, 1.45 at B = 0.6: ICBIND DX9 mode.
            assert_eq!(
                ut_value(&fx, "ICBINDx11Drv.ICBINDx11RenderDevice", "GammaMode").as_deref(),
                Some("DX9")
            );
            assert_eq!(
                ut_value(&fx, "D3D9Drv.D3D9RenderDevice", "Brightness").as_deref(),
                Some("0")
            );
            // Never written: the old lag, forced and PG-kept values, the
            // renderer choice, the other renderer's section.
            assert_eq!(ut_value(&fx, d3d11, "UseVSync").as_deref(), Some("False"));
            assert_eq!(ut_value(&fx, d3d11, "LODBias").as_deref(), Some("0.000000"));
            assert_eq!(ut_value(&fx, d3d11, "HighDetailActors"), None);
            assert_eq!(
                ut_value(&fx, "OpenGLDrv.OpenGLRenderDevice", "SwapInterval"),
                None
            );
            assert_ne!(
                ut_value(&fx, "OpenGLDrv.OpenGLRenderDevice", "GammaOffset").as_deref(),
                Some("3")
            );
            assert_eq!(
                ut_value(&fx, "Engine.Engine", "GameRenderDevice").as_deref(),
                Some("D3D11Drv.D3D11RenderDevice")
            );

            restore(&fx.root, applied.backup.as_deref().unwrap(), None, &|| true).unwrap();
            // Every file has its bytes from before the import.
            let after: Vec<_> = system_bytes(&fx)
                .into_iter()
                .filter(|(n, _)| !n.contains(".backup-"))
                .collect();
            assert_eq!(after, before);
        },
    );
}

#[test]
fn a_renderer_file_changed_after_the_list_is_refused() {
    let fx = fixture();
    old_look(&fx);
    with_builds(
        vec![
            d3d11_build(OLD_D3D11, OLD_D3D11_MD5, look::model::Profile::Rc7),
            d3d11_build(OTHER_D3D11, OTHER_D3D11_MD5, look::model::Profile::Rc7),
        ],
        || {
            let plan = plan_of(&fx);
            let before = system_bytes(&fx);
            // The same formulas, the same rows; still another file.
            fx.write_old("D3D11Drv.dll", OTHER_D3D11);
            assert_eq!(
                import(&fx, &plan, &[look::TONE]).unwrap_err(),
                ImportError::Changed
            );
            assert_eq!(system_bytes(&fx), before);
            // A list made now imports.
            let plan = plan_of(&fx);
            import(&fx, &plan, &[look::TONE]).unwrap();
        },
    );
}

#[test]
fn a_build_that_can_t_be_told_skips_only_the_look() {
    let fx = fixture();
    // The settings in System with no renderer beside them; System64 has a
    // Windows and a Linux file of it, of builds with different formulas.
    fx.write_old("UnrealTournament.ini", OLD_LOOK);
    fx.write_old("User.ini", old_user_469e());
    fs::create_dir_all(fx.old.join("System64")).unwrap();
    fs::write(fx.old.join("System64/D3D11Drv.dll"), OLD_D3D11).unwrap();
    fs::write(fx.old.join("System64/D3D11Drv.so"), OTHER_D3D11).unwrap();
    with_builds(
        vec![
            d3d11_build(OLD_D3D11, OLD_D3D11_MD5, look::model::Profile::Rc7),
            look::builds::Build {
                file: "D3D11DRV.SO",
                platform: look::model::Platform::Linux,
                ..d3d11_build(
                    OTHER_D3D11,
                    OTHER_D3D11_MD5,
                    look::model::Profile::Rc7NoClampProof,
                )
            },
        ],
        || {
            let plan = plan_of(&fx);
            assert!(!plan
                .preview
                .groups
                .iter()
                .any(|g| g.group == Group::Picture));
            assert!(plan
                .preview
                .kept
                .iter()
                .any(|k| k == look::Skip::Ambiguous.sentence(super::read::Source::Folder)));
            assert!(plan.preview.rows().count() > 0, "the other rows stay");
            assert!(plan
                .preview
                .kept
                .iter()
                .any(|k| k.starts_with("Brightness, renderer")));
        },
    );
}

/// The line of the Picture group for a build the table doesn't know.
fn assumed_line(renderer: &str) -> String {
    format!(
        "The launcher doesn't know this version of {renderer}, so it read these settings the way your game here does. Check the picture in the game after importing."
    )
}

#[test]
fn an_unknown_build_of_an_offered_renderer_is_read_as_the_build_here_and_says_so() {
    let fx = fixture();
    old_look(&fx);
    let picture_of = |plan: &Plan| {
        plan.preview
            .groups
            .iter()
            .find(|g| g.group == Group::Picture)
            .cloned()
            .expect("a Picture group")
    };
    // The same file read as a known build of the latest audited formulas.
    let known = known_d3d11(|| picture_of(&plan_of(&fx)));
    // No table entry matches the old file, nor this install's (it has
    // none): the latest audited formulas.
    with_builds(Vec::new(), || {
        let old = read_folder(&fx.old, &fx.root).unwrap();
        let found = look::prepare_known(&old, &fx.game()).found.unwrap();
        assert_eq!(found.matched, look::Matched::Assumed);
        assert_eq!(
            found.profile,
            look::model::Profile::latest_audited(look::model::Renderer::D3d11)
        );
        let plan = plan_of(&fx);
        let picture = picture_of(&plan);
        // The same rows as for the known build.
        assert_eq!(picture.rows, known.rows);
        let ids: Vec<&str> = picture.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            [look::TONE, look::LIGHT, look::AA, look::FILTER, look::BLOOM]
        );
        // The known build's line, then the build line, then the settings
        // this install's settings don't have, named. A key this install's
        // settings have but the look doesn't read (UseVSync) is dropped
        // without a line.
        assert_eq!(picture.notes[..1], known.notes[..]);
        assert_eq!(picture.notes[1], assumed_line("Direct3D 11"));
        assert_eq!(
            picture.notes[2],
            "1 setting in the folder you picked was skipped because it doesn't matter for the renderers here: HighDetailActors."
        );
        assert_eq!(picture.notes.len(), 3);
        assert!(!plan
            .preview
            .kept
            .iter()
            .any(|k| k.contains("isn't one we know")));

        let before = system_bytes(&fx);
        let applied = import(&fx, &plan, &[]).unwrap();
        assert_eq!(
            ut_value(&fx, "VulkanDrv.VulkanRenderDevice", "BloomAmount").as_deref(),
            Some("90")
        );
        restore(&fx.root, applied.backup.as_deref().unwrap(), None, &|| true).unwrap();
        let after: Vec<_> = system_bytes(&fx)
            .into_iter()
            .filter(|(n, _)| !n.contains(".backup-"))
            .collect();
        assert_eq!(after, before);
    });
}

#[test]
fn an_unknown_build_is_read_with_the_formulas_of_the_build_installed_here() {
    let fx = fixture();
    old_look(&fx);
    // This install's Direct3D 11 is a known build of other formulas.
    fx.write("D3D11Drv.dll", OTHER_D3D11);
    let here = d3d11_build(
        OTHER_D3D11,
        OTHER_D3D11_MD5,
        look::model::Profile::Rc7NoClampProof,
    );
    let (found, token) = with_builds(vec![here], || {
        let old = read_folder(&fx.old, &fx.root).unwrap();
        let p = look::prepare_known(&old, &fx.game());
        (p.found.unwrap(), p.token)
    });
    assert_eq!(found.matched, look::Matched::Assumed);
    assert_eq!(found.profile, look::model::Profile::Rc7NoClampProof);
    // Known and assumed with the same formulas are bound to different
    // digests: a list made one way can't be imported the other way.
    let token_of =
        || look::prepare_known(&read_folder(&fx.old, &fx.root).unwrap(), &fx.game()).token;
    fs::remove_file(fx.system().join("D3D11Drv.dll")).unwrap();
    let assumed = with_builds(Vec::new(), token_of);
    let known = known_d3d11(token_of);
    assert_ne!(assumed, known);
    assert_ne!(token, assumed);
}

#[cfg(unix)]
#[test]
fn a_pack_linked_from_outside_the_picked_folder_is_not_read() {
    let fx = fixture();
    fx.write_old("User.ini", crosshair_old(1, &[(0, "MyXHair.Cross")]));
    let outside = fx.old.parent().unwrap().join("MyXHair.utx");
    fs::write(&outside, pack(&["Cross"], &[])).unwrap();
    std::os::unix::fs::symlink(&outside, fx.old.join("Textures/MyXHair.utx")).unwrap();
    let plan = plan_of(&fx);
    assert_eq!(
        left_out(&plan, "unit:crosshairs")[0],
        "Crosshair 0 is left out: its file MyXHair.utx leads outside the folder you picked, so it isn't copied."
    );
    assert!(plan.packs.is_empty());
}

// ---- export files: only what differs, and the renderer ----------------------------

/// Make the old folder an unpacked export file: its marker at the top.
fn as_export(fx: &Fx) {
    fs::write(
        fx.old.join(super::export::MARKER),
        format!("{{\"format\":{}}}", super::export::FORMAT),
    )
    .unwrap();
}

#[test]
fn importing_this_install_s_own_settings_file_changes_no_picture_setting() {
    let fx = fixture();
    // This install: Direct3D 11 with a look of its own, and other renderers
    // set by hand away from what that look translates to.
    let mut doc = IniDoc::parse(TARGET_GAME.as_bytes());
    for (section, key, value) in [
        ("WinDrv.WindowsClient", "Brightness", "0.800000"),
        ("D3D11Drv.D3D11RenderDevice", "GammaOffset", "0.100000"),
        ("D3D11Drv.D3D11RenderDevice", "AntialiasMode", "MSAA_2x"),
        ("OpenGLDrv.OpenGLRenderDevice", "UseShaderGamma", "True"),
        ("OpenGLDrv.OpenGLRenderDevice", "GammaOffset", "0.300000"),
        ("VulkanDrv.VulkanRenderDevice", "AntialiasMode", "MSAA_4x"),
        ("D3D9Drv.D3D9RenderDevice", "Brightness", "5"),
        ("D3D9Drv.D3D9RenderDevice", "MaxAnisotropy", "16"),
        (
            "XOpenGLDrv.XOpenGLRenderDevice",
            "GammaMultiplier",
            "2.000000",
        ),
    ] {
        doc.set(section, key, value).unwrap();
    }
    let own = doc.to_bytes();
    fs::write(fx.system().join("UnrealTournament.ini"), &own).unwrap();
    fx.write_old("UnrealTournament.ini", &own);
    fx.write_old("User.ini", old_user_469e());
    fx.write_old("D3D11Drv.dll", OLD_D3D11);
    as_export(&fx);
    with_builds(
        vec![d3d11_build(
            OLD_D3D11,
            OLD_D3D11_MD5,
            look::model::Profile::Rc7,
        )],
        || {
            let plan = plan_of(&fx);
            assert!(!plan
                .preview
                .groups
                .iter()
                .any(|g| g.group == Group::Picture));
            assert!(plan
                .preview
                .rows()
                .flat_map(|r| &r.entries)
                .all(|e| e.file != SettingsFile::UnrealTournament.name()));
            import(&fx, &plan, &[]).unwrap();
            assert_eq!(fx.read("UnrealTournament.ini"), own);
        },
    );
}

// ---- the renderer the old install played with ------------------------------------

/// An old install that played with Direct3D 9, with a look of its own.
const OLD_D3D9: &str = "[URL]\r\nProtocol=unreal\r\n\r\n[Engine.Engine]\r\n\
    GameRenderDevice=D3D9Drv.D3D9RenderDevice\r\nWindowedRenderDevice=D3D9Drv.D3D9RenderDevice\r\n\
    RenderDevice=D3D9Drv.D3D9RenderDevice\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n\
    [WinDrv.WindowsClient]\r\nBrightness=0.700000\r\nStartupFullscreen=True\r\n\r\n\
    [D3D9Drv.D3D9RenderDevice]\r\nGammaOffset=0.1\r\nUseAA=True\r\nNumAASamples=4\r\n";

/// [`OLD_D3D11`] as a made-up Direct3D 9 binary.
fn d3d9_build() -> look::builds::Build {
    look::builds::Build {
        renderer: look::model::Renderer::D3d9,
        file: "D3D9DRV.DLL",
        ..d3d11_build(OLD_D3D11, OLD_D3D11_MD5, look::model::Profile::Rc7)
    }
}

const D3D9: &str = "D3D9Drv.D3D9RenderDevice";

/// This install's settings with the Direct3D 9 settings PG's index knows,
/// and [`OLD_D3D9`] exported beside its binary.
fn d3d9_export(fx: &Fx, binary: &[u8]) {
    fs::write(
        fx.system().join("UnrealTournament.ini"),
        format!("{TARGET_GAME}\r\n[{D3D9}]\r\nGammaOffset=-0.200000\r\nUseAA=False\r\nNumAASamples=4\r\n"),
    )
    .unwrap();
    fx.write_old("UnrealTournament.ini", OLD_D3D9);
    fx.write_old("D3D9Drv.dll", binary);
    as_export(fx);
}
const DEVICE_KEYS: [&str; 3] = ["GameRenderDevice", "WindowedRenderDevice", "RenderDevice"];

/// The `[Engine.Engine]` section's lines of this install's file.
fn engine_lines(fx: &Fx) -> Vec<(String, String)> {
    IniDoc::parse(&fx.read("UnrealTournament.ini"))
        .entries("Engine.Engine")
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn the_renderer_the_old_install_played_with_is_offered_first_and_written_with_the_look() {
    let fx = fixture();
    d3d9_export(&fx, OLD_D3D11);
    with_builds(vec![d3d9_build()], || {
        let plan = plan_of(&fx);
        let picture = plan
            .preview
            .groups
            .iter()
            .find(|g| g.group == Group::Picture)
            .expect("a Picture group");
        let first = &picture.rows[0];
        assert_eq!(first.id, look::RENDERER);
        assert_eq!(first.label, "Renderer");
        assert!(first.ticked && !first.unit);
        assert_eq!(
            first.lines,
            ["The file you picked was played with Direct3D 9."]
        );
        // What the Renderer list writes for Direct3D 9, nothing else.
        let edits = crate::ut99::tune::renderer_edits(D3D9).unwrap();
        let written: Vec<(&str, &str, &str)> = first
            .entries
            .iter()
            .map(|e| (e.section.as_str(), e.key.as_str(), e.yours.as_str()))
            .collect();
        let listed: Vec<(&str, &str, &str)> = edits
            .iter()
            .map(|e| (e.section, e.key, e.value.as_str()))
            .collect();
        assert_eq!(written, listed);
        assert_eq!(
            first.entries[0].now.as_deref(),
            Some("D3D11Drv.D3D11RenderDevice")
        );
        // The look comes with it, into every renderer.
        let ids: Vec<&str> = picture.rows.iter().map(|r| r.id.as_str()).collect();
        assert!(
            ids.contains(&look::TONE) && ids.contains(&look::AA),
            "{ids:?}"
        );
        assert_eq!(
            picture.notes,
            ["These come from the Direct3D 9 settings in the file you picked and are set for every renderer here."]
        );

        let original = fx.read("UnrealTournament.ini");
        let applied = import(&fx, &plan, &[]).unwrap();
        // The file is the original with the Renderer list's edits, then the
        // look's values, each as the list shows it.
        let mut expected = IniDoc::parse(&original);
        crate::ut99::tune::edit_doc(&mut expected, &edits).unwrap();
        for e in picture.rows.iter().skip(1).flat_map(|r| &r.entries) {
            expected.set(&e.section, &e.key, &e.yours).unwrap();
        }
        assert_eq!(fx.read("UnrealTournament.ini"), expected.to_bytes());
        for e in picture.rows.iter().flat_map(|r| &r.entries) {
            assert_eq!(
                ut_value(&fx, &e.section, &e.key).as_deref(),
                Some(e.yours.as_str()),
                "{} {}",
                e.section,
                e.key
            );
        }
        // The backup puts the renderer back with the rest.
        restore(&fx.root, applied.backup.as_deref().unwrap(), None, &|| true).unwrap();
        assert_eq!(fx.read("UnrealTournament.ini"), original);
    });
}

/// The row names the renderer, not the list's label of it ("(default)").
#[test]
fn the_renderer_row_names_icbind_without_calling_it_the_default() {
    let fx = fixture();
    fx.write_old(
        "UnrealTournament.ini",
        OLD_D3D9.replace(
            "D3D9Drv.D3D9RenderDevice",
            "ICBINDx11Drv.ICBINDx11RenderDevice",
        ),
    );
    as_export(&fx);
    let plan = with_builds(vec![], || plan_of(&fx));
    assert_eq!(
        row(&plan, look::RENDERER).expect("a renderer row").lines,
        ["The file you picked was played with ICBIND."]
    );
}

#[test]
fn an_unticked_renderer_row_leaves_the_renderer_as_it_is() {
    let fx = fixture();
    d3d9_export(&fx, OLD_D3D11);
    with_builds(vec![d3d9_build()], || {
        let plan = plan_of(&fx);
        let before = engine_lines(&fx);
        let others: Vec<&str> = plan
            .preview
            .rows()
            .filter(|r| r.id != look::RENDERER)
            .map(|r| r.id.as_str())
            .collect();
        assert!(others.contains(&look::TONE));
        import(&fx, &plan, &others).unwrap();
        assert_eq!(engine_lines(&fx), before);
        assert_eq!(
            ut_value(&fx, "Engine.Engine", "GameRenderDevice").as_deref(),
            Some("D3D11Drv.D3D11RenderDevice")
        );
    });
}

#[test]
fn the_same_renderer_and_one_the_launcher_does_not_offer_get_no_renderer_row() {
    for (device, why) in [
        ("D3D11Drv.D3D11RenderDevice", None),
        (
            "GlideDrv.GlideRenderDevice",
            Some(look::Skip::OldRenderer.sentence(super::read::Source::Export)),
        ),
    ] {
        let fx = fixture();
        fx.write_old(
            "UnrealTournament.ini",
            OLD_D3D9.replace("D3D9Drv.D3D9RenderDevice", device),
        );
        fx.write_old("D3D9Drv.dll", OLD_D3D11);
        as_export(&fx);
        fx.write_old("D3D11Drv.dll", OLD_D3D11);
        let plan = with_builds(
            vec![d3d11_build(
                OLD_D3D11,
                OLD_D3D11_MD5,
                look::model::Profile::Rc7,
            )],
            || plan_of(&fx),
        );
        assert!(row(&plan, look::RENDERER).is_none(), "{device}");
        assert!(plan
            .preview
            .rows()
            .flat_map(|r| &r.entries)
            .all(|e| e.section != "Engine.Engine"));
        if let Some(why) = why {
            assert!(plan.preview.kept.iter().any(|k| k == why), "{device}");
        }
    }
}

#[test]
fn an_offered_renderer_of_a_build_not_known_is_offered_with_the_look_read_as_here() {
    let fx = fixture();
    d3d9_export(&fx, OTHER_D3D11);
    with_builds(vec![d3d9_build()], || {
        let plan = plan_of(&fx);
        let picture = plan
            .preview
            .groups
            .iter()
            .find(|g| g.group == Group::Picture)
            .expect("a Picture group");
        let ids: Vec<&str> = picture.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids[0], look::RENDERER);
        assert!(ids.len() > 1, "{ids:?}");
        assert!(picture.notes.contains(&assumed_line("Direct3D 9")));
        let unknown = look::Skip::Unknown.sentence(super::read::Source::Export);
        assert!(!plan.preview.kept.iter().any(|k| k == unknown));
        import(&fx, &plan, &[]).unwrap();
        for key in DEVICE_KEYS {
            assert_eq!(
                ut_value(&fx, "Engine.Engine", key).as_deref(),
                Some(D3D9),
                "{key}"
            );
        }
    });
}

#[test]
fn the_look_is_worked_out_the_same_with_the_renderer_switched_or_not() {
    // The Renderer list writes only [Engine.Engine]'s three keys, which the
    // look neither reads nor writes: the picture rows don't depend on the
    // renderer row's box.
    let fx = fixture();
    d3d9_export(&fx, OLD_D3D11);
    with_builds(vec![d3d9_build()], || {
        let picture = |plan: &Plan| -> Vec<plan::Row> {
            plan.preview
                .rows()
                .filter(|r| r.group == Group::Picture && r.id != look::RENDERER)
                .cloned()
                .collect()
        };
        let on_d3d11 = picture(&plan_of(&fx));
        let mut doc = IniDoc::parse(&fx.read("UnrealTournament.ini"));
        crate::ut99::tune::edit_doc(&mut doc, &crate::ut99::tune::renderer_edits(D3D9).unwrap())
            .unwrap();
        fs::write(fx.system().join("UnrealTournament.ini"), doc.to_bytes()).unwrap();
        let plan = plan_of(&fx);
        assert!(row(&plan, look::RENDERER).is_none());
        assert_eq!(picture(&plan), on_d3d11);
    });
}

/// Import every row of `plan`, with `before` run before each settings
/// file is written (an error stops the write there).
fn import_steps(
    fx: &Fx,
    plan: &Plan,
    before: &mut dyn FnMut(&std::path::Path) -> std::io::Result<()>,
) -> Result<super::apply::Applied, ImportError> {
    let index = index_of(fx);
    let picks = picks(plan, &[]);
    apply_with(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &index,
            reserved: None,
        },
        (STAMP, Utc::now()),
        &|| true,
        &mut super::apply::Steps {
            place_pack: &mut |g, dir, target, bytes, accepted| {
                super::write_file(g, dir, target, bytes, accepted)
            },
            write_ini: &mut |g, tmp, path, new, accepted| {
                before(path)?;
                super::apply::commit_ini(g, tmp, path, new, accepted)
            },
        },
    )
}

#[test]
fn the_renderer_switch_is_written_once_with_the_rest_or_not_at_all() {
    let is_game_ini = |path: &std::path::Path| path.ends_with("UnrealTournament.ini");
    // A failure while writing: the renderer here stays, and Undo puts back
    // whatever was written before it.
    let fx = fixture();
    d3d9_export(&fx, OLD_D3D11);
    fx.write_old("User.ini", old_user_469e());
    with_builds(vec![d3d9_build()], || {
        let before = system_bytes(&fx);
        let original = fx.read("UnrealTournament.ini");
        let plan = plan_of(&fx);
        assert!(row(&plan, look::RENDERER).is_some());
        let err = import_steps(&fx, &plan, &mut |path| {
            if is_game_ini(path) {
                return Err(std::io::Error::other("disk full"));
            }
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(err, ImportError::Io(_)));
        assert_eq!(fx.read("UnrealTournament.ini"), original);
        restore(&fx.root, STAMP, None, &|| true).unwrap();
        let after: Vec<(String, Vec<u8>)> = system_bytes(&fx)
            .into_iter()
            .filter(|(n, _)| !n.contains(".backup-"))
            .collect();
        assert_eq!(after, before);
    });
    // Without one: the switch and the look in one write of the file.
    let fx = fixture();
    d3d9_export(&fx, OLD_D3D11);
    with_builds(vec![d3d9_build()], || {
        let plan = plan_of(&fx);
        let mut writes = 0;
        import_steps(&fx, &plan, &mut |path| {
            if is_game_ini(path) {
                writes += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(writes, 1);
        assert_eq!(
            ut_value(&fx, "Engine.Engine", "GameRenderDevice").as_deref(),
            Some(D3D9)
        );
    });
}

// ---- texture sharpness (LODBias) ---------------------------------------------------

const D3D11_SECTION: &str = "D3D11Drv.D3D11RenderDevice";

/// [`old_look`] with `LODBias` = `value` in the old Direct3D 11 section, or
/// none.
fn lod_look(fx: &Fx, value: Option<&str>) {
    old_look(fx);
    let line = value.map_or(String::new(), |v| format!("LODBias={v}\r\n"));
    fx.write_old(
        "UnrealTournament.ini",
        OLD_LOOK.replace("LODBias=2\r\n", &line),
    );
}

/// `f` with the old Direct3D 11 binary a known build.
fn known_d3d11<T>(f: impl FnOnce() -> T) -> T {
    with_builds(
        vec![d3d11_build(
            OLD_D3D11,
            OLD_D3D11_MD5,
            look::model::Profile::Rc7,
        )],
        f,
    )
}

/// Set `key` = `value` in `section` of this install's `UnrealTournament.ini`.
fn set_here(fx: &Fx, section: &str, key: &str, value: &str) {
    let mut doc = IniDoc::parse(&fx.read("UnrealTournament.ini"));
    doc.set(section, key, value).unwrap();
    fx.write("UnrealTournament.ini", doc.to_bytes());
}

/// A setting of a row: its section, the value here, the old value and the
/// value after import.
type Shown = (String, Option<String>, Option<String>, String);

/// The settings of the texture sharpness row.
fn lod_entries(plan: &Plan) -> Option<Vec<Shown>> {
    row(plan, look::lod::ID).map(|r| {
        r.entries
            .iter()
            .map(|e| {
                assert_eq!(e.key, "LODBias");
                (
                    e.section.clone(),
                    e.now.clone(),
                    e.old.clone(),
                    e.yours.clone(),
                )
            })
            .collect()
    })
}

#[test]
fn a_negative_lod_bias_comes_over_for_every_renderer_that_reads_it_and_undo_restores() {
    let fx = fixture();
    lod_look(&fx, Some("-1.000000"));
    known_d3d11(|| {
        let plan = plan_of(&fx);
        let lod = row(&plan, look::lod::ID).expect("a texture sharpness row");
        assert_eq!(lod.group, Group::Picture);
        assert_eq!(lod.label, "Texture sharpness");
        assert!(lod.ticked && lod.unit);
        assert!(lod.lines.is_empty(), "{:?}", lod.lines);
        let minus = "-1.000000".to_string();
        // ICBIND has no such setting; this install has the key in Direct3D
        // 11 only.
        assert_eq!(
            lod_entries(&plan).unwrap(),
            [
                (
                    D3D11_SECTION.into(),
                    Some("0.000000".into()),
                    Some(minus.clone()),
                    minus.clone()
                ),
                (
                    "VulkanDrv.VulkanRenderDevice".into(),
                    None,
                    None,
                    minus.clone()
                ),
                (
                    "OpenGLDrv.OpenGLRenderDevice".into(),
                    None,
                    None,
                    minus.clone()
                ),
                (
                    "XOpenGLDrv.XOpenGLRenderDevice".into(),
                    None,
                    None,
                    minus.clone()
                ),
                ("D3D9Drv.D3D9RenderDevice".into(), None, None, minus.clone()),
            ]
        );
        // One row for it, and no "Kept as it is" line about it.
        let rows_with_it = plan
            .preview
            .rows()
            .filter(|r| {
                r.entries
                    .iter()
                    .any(|e| e.key.eq_ignore_ascii_case("LODBias"))
            })
            .count();
        assert_eq!(rows_with_it, 1);
        let kept = plan.preview.kept.join("\n");
        assert!(!kept.contains("LODBias"), "{kept}");

        let before = system_bytes(&fx);
        let applied = import(&fx, &plan, &[]).unwrap();
        for section in [
            D3D11_SECTION,
            "VulkanDrv.VulkanRenderDevice",
            "OpenGLDrv.OpenGLRenderDevice",
            "XOpenGLDrv.XOpenGLRenderDevice",
            "D3D9Drv.D3D9RenderDevice",
        ] {
            assert_eq!(
                ut_value(&fx, section, "LODBias").as_deref(),
                Some("-1.000000")
            );
        }
        assert_eq!(
            ut_value(&fx, "ICBINDx11Drv.ICBINDx11RenderDevice", "LODBias"),
            None
        );
        // The launcher's own rule leaves the value alone.
        let files = crate::ut99::check::PlayerFiles::load(&fx.system()).unwrap();
        assert!(crate::ut99::force::fixes(&files)
            .iter()
            .all(|f| f.rule.key != "LODBias"));
        // A second list from the same folder has nothing left to bring.
        assert!(row(&plan_of(&fx), look::lod::ID).is_none());

        restore(&fx.root, applied.backup.as_deref().unwrap(), None, &|| true).unwrap();
        let after: Vec<_> = system_bytes(&fx)
            .into_iter()
            .filter(|(n, _)| !n.contains(".backup-"))
            .collect();
        assert_eq!(after, before);
    });
}

#[test]
fn texture_sharpness_unticked_or_its_group_unticked_writes_nothing() {
    let fx = fixture();
    lod_look(&fx, Some("-1.000000"));
    known_d3d11(|| {
        let plan = plan_of(&fx);
        assert!(row(&plan, look::lod::ID).is_some());
        let others: Vec<&str> = plan
            .preview
            .rows()
            .filter(|r| r.id != look::lod::ID)
            .map(|r| r.id.as_str())
            .collect();
        import(&fx, &plan, &others).unwrap();
        assert_eq!(
            ut_value(&fx, D3D11_SECTION, "LODBias").as_deref(),
            Some("0.000000")
        );
        assert_eq!(
            ut_value(&fx, "VulkanDrv.VulkanRenderDevice", "LODBias"),
            None
        );
    });
    let fx = fixture();
    lod_look(&fx, Some("-1.000000"));
    known_d3d11(|| {
        let plan = plan_of(&fx);
        let not_picture: Vec<&str> = plan
            .preview
            .rows()
            .filter(|r| r.group != Group::Picture)
            .map(|r| r.id.as_str())
            .collect();
        import(&fx, &plan, &not_picture).unwrap();
        assert_eq!(
            ut_value(&fx, D3D11_SECTION, "LODBias").as_deref(),
            Some("0.000000")
        );
    });
}

#[test]
fn a_sharper_install_takes_the_old_picture_s_texture_sharpness_too() {
    // This install draws sharper than the old one: what comes over is the
    // old picture, 0 where the old game drew with 0 or with a value our
    // servers don't allow.
    for (old, line) in [
        (
            None,
            "The folder you picked doesn't set it for Direct3D 11, so it is set to 0, as the game starts it.",
        ),
        (
            Some("2"),
            "The old value (2) is above 0. Our servers don't allow a blurred texture setting (LODBias above 0).",
        ),
        (
            Some("sharp"),
            "The old value (sharp) isn't a number, so it is set to 0.",
        ),
    ] {
        let fx = fixture();
        lod_look(&fx, old);
        set_here(&fx, D3D11_SECTION, "LODBias", "-1.500000");
        known_d3d11(|| {
            let plan = plan_of(&fx);
            assert_eq!(
                lod_entries(&plan).expect("a texture sharpness row"),
                [(
                    D3D11_SECTION.into(),
                    Some("-1.500000".into()),
                    old.map(str::to_string),
                    "0.000000".into()
                )],
                "{old:?}"
            );
            assert_eq!(row(&plan, look::lod::ID).unwrap().lines, [line]);
            import(&fx, &plan, &[]).unwrap();
            assert_eq!(
                ut_value(&fx, D3D11_SECTION, "LODBias").as_deref(),
                Some("0.000000"),
                "{old:?}"
            );
        });
    }
}

#[test]
fn texture_sharpness_this_install_already_has_or_can_t_take_gets_no_row() {
    let rule = "Our servers don't allow a blurred texture setting (LODBias above 0).";
    for (old, kept) in [
        // Above 0: this install already has PG's value; the rule says why.
        (Some("2"), Some(rule.to_string())),
        // None: the old game drew with 0, as this install does.
        (None, None),
        (Some("0"), None),
        // Lower than Direct3D 11 takes.
        (
            Some("-20"),
            Some(
                "Texture sharpness stays as it is here: the old value (-20) is lower than the renderers take."
                    .to_string(),
            ),
        ),
    ] {
        let fx = fixture();
        lod_look(&fx, old);
        known_d3d11(|| {
            let plan = plan_of(&fx);
            assert!(row(&plan, look::lod::ID).is_none(), "{old:?}");
            let about: Vec<&String> = plan
                .preview
                .kept
                .iter()
                .filter(|k| k.contains("LODBias") || k.starts_with("Texture sharpness"))
                .collect();
            assert_eq!(about, kept.iter().collect::<Vec<_>>(), "{old:?}");
        });
    }
    // The lowest value taken comes over.
    let fx = fixture();
    lod_look(&fx, Some("-16"));
    known_d3d11(|| {
        assert_eq!(lod_entries(&plan_of(&fx)).unwrap()[0].3, "-16.000000");
    });
}

#[test]
fn xopengl_s_whole_numbers_are_said_under_the_row() {
    for (old, line) in [
        (
            "-0.5",
            Some("XOpenGL takes whole numbers only, so it uses 0."),
        ),
        (
            "-1.5",
            Some("XOpenGL takes whole numbers only, so it uses -1."),
        ),
        ("-2", None),
    ] {
        let fx = fixture();
        lod_look(&fx, Some(old));
        known_d3d11(|| {
            let plan = plan_of(&fx);
            let lines = &row(&plan, look::lod::ID).unwrap().lines;
            assert_eq!(lines.first().map(String::as_str), line, "{old}");
        });
    }
}

#[test]
fn texture_sharpness_comes_without_the_look_but_not_from_a_renderer_not_offered() {
    // The build can't be told (a known file and an unknown one beside the
    // settings): the look stays, the plain number comes.
    let fx = fixture();
    lod_look(&fx, Some("-1.000000"));
    fx.write_old("D3D11Drv.so", b"another file");
    known_d3d11(|| {
        let plan = plan_of(&fx);
        let picture = plan
            .preview
            .groups
            .iter()
            .find(|g| g.group == Group::Picture)
            .expect("a Picture group");
        let ids: Vec<&str> = picture.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, [look::lod::ID]);
        assert_eq!(
            picture.notes,
            ["These come from the Direct3D 11 settings in the folder you picked and are set for every renderer here. The renderer you play with stays the same."]
        );
        assert!(plan.preview.kept.contains(
            &look::Skip::Ambiguous
                .sentence(super::read::Source::Folder)
                .to_string()
        ));
        import(&fx, &plan, &[]).unwrap();
        assert_eq!(
            ut_value(&fx, D3D11_SECTION, "LODBias").as_deref(),
            Some("-1.000000")
        );
    });
    // A renderer this launcher doesn't offer: nothing of it comes.
    let fx = fixture();
    fx.write_old(
        "UnrealTournament.ini",
        "[Engine.Engine]\r\nGameRenderDevice=D3DDrv.D3DRenderDevice\r\n\r\n\
         [D3DDrv.D3DRenderDevice]\r\nLODBias=-1.000000\r\n",
    );
    fx.write_old("User.ini", old_user_469e());
    let plan = plan_of(&fx);
    assert!(row(&plan, look::lod::ID).is_none());
    assert!(plan
        .preview
        .rows()
        .flat_map(|r| &r.entries)
        .all(|e| !e.key.eq_ignore_ascii_case("LODBias")));
    assert!(plan.preview.kept.contains(
        &look::Skip::OldRenderer
            .sentence(super::read::Source::Folder)
            .to_string()
    ));
}

#[test]
fn an_export_brings_texture_sharpness_after_the_renderer_switch_and_its_own_changes_nothing() {
    // Played with Vulkan, no build named: the renderer row and the plain
    // number, worked out against this install with the switch made.
    let fx = fixture();
    fx.write_old(
        "UnrealTournament.ini",
        "[Engine.Engine]\r\nGameRenderDevice=VulkanDrv.VulkanRenderDevice\r\n\r\n\
         [VulkanDrv.VulkanRenderDevice]\r\nLODBias=-2.000000\r\n\r\n\
         [D3D11Drv.D3D11RenderDevice]\r\nLODBias=0.000000\r\n",
    );
    fx.write_old("User.ini", old_user_469e());
    as_export(&fx);
    let plan = plan_of(&fx);
    let ids: Vec<&str> = plan
        .preview
        .rows()
        .filter(|r| r.group == Group::Picture)
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(ids, [look::RENDERER, look::lod::ID]);
    let entries = lod_entries(&plan).unwrap();
    assert_eq!(
        entries[0],
        (
            D3D11_SECTION.into(),
            Some("0.000000".into()),
            None,
            "-2.000000".into()
        )
    );
    assert_eq!(
        entries[1],
        (
            "VulkanDrv.VulkanRenderDevice".into(),
            None,
            Some("-2.000000".into()),
            "-2.000000".into()
        )
    );
    import(&fx, &plan, &[look::lod::ID]).unwrap();
    assert_eq!(
        ut_value(&fx, "Engine.Engine", "GameRenderDevice").as_deref(),
        Some(D3D11_SECTION)
    );
    assert_eq!(
        ut_value(&fx, "VulkanDrv.VulkanRenderDevice", "LODBias").as_deref(),
        Some("-2.000000")
    );

    // This install's own file: nothing to bring, whatever renderer reads
    // what.
    let fx = fixture();
    set_here(&fx, D3D11_SECTION, "LODBias", "-1.000000");
    set_here(&fx, "OpenGLDrv.OpenGLRenderDevice", "LODBias", "0.000000");
    let own = fx.read("UnrealTournament.ini");
    fx.write_old("UnrealTournament.ini", &own);
    fx.write_old("User.ini", old_user_469e());
    fx.write_old("D3D11Drv.dll", OLD_D3D11);
    as_export(&fx);
    known_d3d11(|| {
        let plan = plan_of(&fx);
        assert!(row(&plan, look::lod::ID).is_none());
        import(&fx, &plan, &[]).unwrap();
        assert_eq!(fx.read("UnrealTournament.ini"), own);
    });
}
