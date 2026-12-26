//! The UT99 tab's side of the contract (`tests/wire`, run by
//! `npm run test:wire`) for the commands of this crate: what the backend
//! sends the tab is made here from the real types, and what the tab sends
//! back is read here as the commands read it. With `NCP_WIRE_WRITE=1` the
//! generated fixture is written instead of compared.

use std::fs;
use std::path::PathBuf;

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::Deserialize;
use serde_json::Value;

use super::install::{Ut99Offer, Ut99Settings};
use super::mouse::{Ut99MouseBasis, Ut99MouseShared};
use super::{Ut99FreshDownloads, Ut99SelectedBuild};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/wire")
        .join(name)
}

fn read(name: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(fixture(name)).expect("read the fixture"))
        .expect("the fixture is JSON")
}

fn selected() -> Ut99SelectedBuild {
    Ut99SelectedBuild {
        tag: "v469f-rc7".into(),
        arch: Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([0x5e; 32]),
        size_bytes: 31_457_280,
        weak_frame_limiter: true,
        downloads: Ut99FreshDownloads {
            base: 649_633_792,
            preset: 40_960,
            runtime: 25_165_824,
            content: Some(104_857_600),
        },
    }
}

/// The selected build the tab makes its offer from is what the check sends
/// (compared as JSON: a checkout may change the file's line ends).
#[test]
fn the_selected_build_the_tab_reads_is_what_the_backend_sends() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let sent = serde_json::to_value(selected()).expect("JSON");
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(&sent).expect("JSON") + "\n";
        fs::write(fixture("selected-build.json"), text).expect("write the fixture");
        return;
    }
    assert_eq!(
        read("selected-build.json"),
        sent,
        "tests/wire/selected-build.json is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it"
    );
}

/// The offers the tab sends (`offers.json`) are the selected build and
/// files only, as Install, Update and Clean reinstall read them.
#[test]
fn the_offers_the_tab_sends_are_read_as_offers() {
    let offers = read("offers.json");
    let build: Ut99Offer = serde_json::from_value(offers["build"].clone()).expect("an offer");
    let sel = selected();
    assert_eq!(
        build,
        Ut99Offer::Build {
            tag: sel.tag,
            arch: sel.arch,
            sha256: sel.sha256,
        }
    );
    let files: Ut99Offer = serde_json::from_value(offers["files"].clone()).expect("an offer");
    assert_eq!(files, Ut99Offer::Files);
}

/// What Video & audio reads (`video-settings.json`): the renderer list, and
/// each screen mode as the backend reads it from the game's settings on a
/// 2560 x 1440 desktop. The calls the Borderless fullscreen box sends are
/// read as the command reads them.
#[test]
fn video_and_audio_reads_what_the_backend_sends() {
    use ncp_host::ut99::ini::IniDoc;
    use ncp_host::ut99::pc::Display;
    use ncp_host::ut99::tune::GameSettings;

    /// The arguments of `ut99_set_borderless`, as the command takes them.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SetBorderless {
        enabled: bool,
    }

    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let icbind = "ICBINDx11Drv.ICBINDx11RenderDevice";
    let state = |client: &str, (width, height): (u32, u32), fullscreen: &str, borderless: &str| {
        let ini = format!(
            "[Engine.Engine]\r\nGameRenderDevice={icbind}\r\nWindowedRenderDevice={icbind}\r\n\
             RenderDevice={icbind}\r\nViewportManager={client}\r\n\r\n[WinDrv.WindowsClient]\r\n\
             WindowedViewportX={width}\r\nWindowedViewportY={height}\r\n\
             StartupFullscreen={fullscreen}\r\nStartupBorderless={borderless}\r\n\
             FrameRateLimit=0\r\n\r\n[ALAudio.ALAudioSubsystem]\r\nUseHRTF=Enable\r\n"
        );
        let desktop = Display {
            width: 2560,
            height: 1440,
            current_hz: 165,
            max_hz: 165,
        };
        Ut99Settings::from_game(
            &GameSettings::read(&IniDoc::parse(ini.as_bytes())),
            Some(&desktop),
        )
    };
    let windows = "WinDrv.WindowsClient";
    let sent = serde_json::json!({
        "fullscreen": state(windows, (1280, 720), "True", "False"),
        "borderless": state(windows, (2560, 1440), "False", "True"),
        "window": state(windows, (1280, 720), "False", "False"),
        "sdl": state("SDLDrv.SDLClient", (1280, 720), "True", "False"),
    });
    let mut all = read("video-settings.json");
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        all["settings"] = sent;
        let text = serde_json::to_string_pretty(&all).expect("JSON") + "\n";
        fs::write(fixture("video-settings.json"), text).expect("write the fixture");
        return;
    }
    assert_eq!(
        all["settings"], sent,
        "tests/wire/video-settings.json is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it"
    );
    for (name, on) in [("tick", true), ("untick", false)] {
        let call = &all["calls"][name];
        assert_eq!(call["command"], "ut99_set_borderless");
        let args: SetBorderless = serde_json::from_value(call["args"].clone()).expect("args");
        assert_eq!(args.enabled, on);
    }
}

/// The arguments of `ut99_set_mouse`, as the command takes them.
#[derive(Deserialize)]
struct SetMouse {
    dpi: Option<u32>,
    cm360: Option<f64>,
    shared: Ut99MouseShared,
    shown: Option<Ut99MouseBasis>,
}

/// Each Apply the tab sends (`mouse-apply.json`) is read by the command:
/// the distance and the shared boxes as sent, the basis unchanged.
#[test]
fn the_mouse_apply_the_tab_sends_is_read_by_the_command() {
    let cases = read("mouse-apply.json");
    let cases = cases["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 7);
    for case in cases {
        let call = &case["call"];
        assert_eq!(call["command"], "ut99_set_mouse");
        let args = &call["args"];
        let set: SetMouse = serde_json::from_value(args.clone())
            .unwrap_or_else(|e| panic!("{}: {e}", case["name"]));
        assert_eq!(set.dpi.map(u64::from), args["dpi"].as_u64());
        assert_eq!(set.cm360, args["cm360"].as_f64());
        assert_eq!(set.shared.fov, args["shared"]["fov"].as_f64());
        assert_eq!(set.shared.turn_speed, args["shared"]["turnSpeed"].as_f64());
        assert_eq!(set.shared.look_speed, args["shared"]["lookSpeed"].as_f64());
        assert_eq!(
            serde_json::to_value(set.shared.mode).expect("JSON"),
            args["shared"]["mode"],
            "{}",
            case["name"]
        );
        assert_eq!(
            serde_json::to_value(&set.shown).expect("JSON"),
            args["shown"]
        );
        // No value sent under a name the command doesn't read.
        let sent = args["shared"].as_object().expect("shared");
        let got = [set.shared.fov, set.shared.turn_speed, set.shared.look_speed];
        assert_eq!(
            sent.values().filter(|v| !v.is_null()).count(),
            got.iter().flatten().count() + usize::from(set.shared.mode.is_some()),
            "{}",
            case["name"]
        );
    }
}

/// The arguments of `ut99_mouse_from_ut2004`, as the command takes them; an
/// argument it does not take is refused here.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FromUt2004 {
    sensitivity: f64,
    fov: f64,
    speed: f64,
    dpi: Option<u32>,
    shared: Ut99MouseShared,
    shown: Option<Ut99MouseBasis>,
}

/// Each "Match UT2004" the tab sends (`mouse-ut2004.json`), previewed and
/// applied, is read by the two commands with its values as sent.
#[test]
fn the_ut2004_match_the_tab_sends_is_read_by_the_command() {
    let cases = read("mouse-ut2004.json");
    let cases = cases["cases"].as_array().expect("cases");
    assert!(!cases.is_empty());
    for case in cases {
        for (call, command) in [
            ("preview", "ut99_preview_mouse_from_ut2004"),
            ("apply", "ut99_mouse_from_ut2004"),
        ] {
            let name = &case["name"];
            let call = &case[call];
            assert_eq!(call["command"], command, "{name}");
            let args = &call["args"];
            let got: FromUt2004 =
                serde_json::from_value(args.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(Some(got.sensitivity), args["sensitivity"].as_f64());
            assert_eq!(Some(got.fov), args["fov"].as_f64());
            assert_eq!(Some(got.speed), args["speed"].as_f64());
            assert_eq!(got.dpi.map(u64::from), args["dpi"].as_u64());
            assert_eq!(got.shared.fov, args["shared"]["fov"].as_f64());
            assert_eq!(got.shared.turn_speed, args["shared"]["turnSpeed"].as_f64());
            assert_eq!(got.shared.look_speed, args["shared"]["lookSpeed"].as_f64());
            assert_eq!(
                serde_json::to_value(got.shared.mode).expect("JSON"),
                args["shared"]["mode"]
            );
            // The preview sends no basis.
            assert_eq!(
                serde_json::to_value(&got.shown).expect("JSON"),
                args.get("shown").cloned().unwrap_or(Value::Null)
            );
        }
    }
}

/// What the mouse row reads (`mouse-status.json`) is what the backend
/// sends: the mode, the number the field of view box shows, the number it
/// shows after a switch of mode and the screen size, for Hor+, Stretch and
/// Hor+ without a screen size (compared as JSON).
#[test]
fn the_mouse_status_the_tab_reads_is_what_the_backend_sends() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let sent: serde_json::Map<String, Value> = super::mouse::tests::wire_statuses()
        .into_iter()
        .map(|(name, now)| (name.to_string(), serde_json::to_value(now).expect("JSON")))
        .collect();
    let sent = Value::Object(sent);
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(&sent).expect("JSON") + "\n";
        fs::write(fixture("mouse-status.json"), text).expect("write the fixture");
        return;
    }
    assert_eq!(
        read("mouse-status.json"),
        sent,
        "tests/wire/mouse-status.json is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it"
    );
}

// ---- settings backups (`backups.json`) --------------------------------------------

/// Every case value under `section.key` of `backups.json`, with its name.
fn cases(section: &str, key: &str) -> Vec<(String, Value)> {
    let all = read("backups.json");
    all[section][key]
        .as_array()
        .unwrap_or_else(|| panic!("{section}.{key}"))
        .iter()
        .map(|c| {
            let name = c["name"].as_str().expect("a name").to_string();
            let value = c.get("value").or_else(|| c.get("args")).expect("a value");
            (name, value.clone())
        })
        .collect()
}

/// `value` read as `T` (no field the type doesn't have) and written back
/// is `value`: the backend sends exactly this shape.
fn round_trips<T: serde::de::DeserializeOwned + serde::Serialize>(name: &str, value: &Value) -> T {
    let read: T = serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(&serde_json::to_value(&read).expect("JSON"), value, "{name}");
    read
}

/// The order the backend lists: the later of `at` and `restored_at` first,
/// a backup put back first on a tie.
fn listed_in_order(name: &str, list: &super::backup::Ut99Backups) {
    let used = |b: &super::backup::Ut99Backup| {
        let at = chrono::DateTime::parse_from_rfc3339(&b.at).expect("at");
        let restored = b
            .restored_at
            .as_deref()
            .map(|r| chrono::DateTime::parse_from_rfc3339(r).expect("restored_at"));
        (restored.map_or(at, |r| r.max(at)), restored.is_some())
    };
    for pair in list.backups.windows(2) {
        assert!(used(&pair[0]) >= used(&pair[1]), "{name}: {pair:?}");
    }
    assert!(
        list.backups.iter().filter(|b| !b.pinned).count()
            <= ncp_host::ut99::state::MOST_BACKUPS_KEPT as usize,
        "{name}"
    );
    if let Some(step) = &list.step {
        assert!(
            list.backups.iter().any(|b| &b.id == step),
            "{name}: the step is a listed backup"
        );
    }
}

#[test]
fn the_backups_list_the_tab_reads_is_what_the_backend_sends() {
    for section in ["list", "dismiss", "lock", "rename"] {
        for (name, value) in cases(section, "returns") {
            let list: super::backup::Ut99Backups = round_trips(&name, &value);
            listed_in_order(&name, &list);
        }
    }
    for (name, value) in cases("back_up_now", "returns")
        .into_iter()
        .chain(cases("overwrite", "returns"))
    {
        let done: super::backup::Ut99BackedUp = round_trips(&name, &value);
        listed_in_order(&name, &done.list);
    }
    for (name, value) in cases("restore", "returns") {
        let done: super::backup::Ut99Restored = round_trips(&name, &value);
        if let Some(list) = &done.list {
            listed_in_order(&name, list);
        }
    }
}

/// The sentences the tab shows for a refused or stopped step are the ones
/// the backend makes.
#[test]
fn the_backup_refusals_the_tab_shows_are_the_backends_sentences() {
    use ncp_host::ut99::backup::BackupError;
    let space = BackupError::Space {
        need: 1_153_434,
        free: 524_288,
    }
    .to_string();
    let now: Vec<String> = cases("back_up_now", "refusals")
        .into_iter()
        .map(|(_, v)| v.as_str().expect("a sentence").to_string())
        .collect();
    assert_eq!(
        now,
        [super::backup::NOW_GAME_RUNNING.to_string(), space.clone()]
    );
    for (name, value) in cases("restore", "refusals") {
        let refusal: super::backup::Ut99RestoreRefusal = round_trips(&name, &value);
        let made = match name.as_str() {
            "the game runs" => super::backup::Ut99RestoreRefusal::from(
                super::backup::RESTORE_GAME_RUNNING.to_string(),
            ),
            "too little disk space" => BackupError::Space {
                need: 1_153_434,
                free: 524_288,
            }
            .into(),
            _ => BackupError::PartWay(Box::new(ncp_host::ut99::backup::PartWay {
                file: refusal
                    .left
                    .first()
                    .cloned()
                    .expect("the file that changed"),
                backup: refusal.backup.clone(),
                restored: refusal.restored.clone(),
                left: refusal.left.clone(),
                pruned: Vec::new(),
                notes: Vec::new(),
                error: name
                    .contains("couldn't be put back")
                    .then(|| "access is denied".to_string()),
            }))
            .into(),
        };
        assert_eq!(made, refusal, "{name}");
    }
    for section in ["restore_pg", "import_done"] {
        for (name, value) in cases(section, "refusals") {
            let text = value.get("message").unwrap_or(&value);
            assert_eq!(text.as_str(), Some(space.as_str()), "{section} {name}");
        }
    }
}

/// What Restore sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreArgs {
    id: String,
    backup: bool,
    undo: bool,
    removes: Vec<String>,
    /// The command's `pg_values`, as the tab names it.
    #[serde(rename = "pgValues", default)]
    pg_values: Option<super::backup::PgValues>,
}

/// What Restore PG settings sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetArgs {
    file: String,
    backup: bool,
}

/// What Import sends, the rows aside.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportArgs {
    #[allow(dead_code)]
    list: u64,
    #[allow(dead_code)]
    digest: String,
    #[allow(dead_code)]
    rows: Value,
    backup: bool,
}

/// Every request the tab sends carries the required `backup`, and each
/// one pairs with a return of the same choice.
#[test]
fn every_backup_request_says_whether_to_back_up_first() {
    let backup_of = |section: &str, args: &Value| -> bool {
        match section {
            "restore" => {
                let a: RestoreArgs = serde_json::from_value(args.clone()).expect("args");
                assert!(a
                    .removes
                    .iter()
                    .all(|f| ncp_host::ut99::preset::SettingsFile::from_name(f).is_some()));
                a.backup
            }
            "restore_pg" => {
                let a: ResetArgs = serde_json::from_value(args.clone()).expect("args");
                assert!(ncp_host::ut99::preset::SettingsFile::from_name(&a.file).is_some());
                a.backup
            }
            _ => {
                serde_json::from_value::<ImportArgs>(args.clone())
                    .expect("args")
                    .backup
            }
        }
    };
    for section in ["restore", "restore_pg", "import_done"] {
        let all = read("backups.json");
        assert!(backup_of(section, &all[section]["args"]));
        let asked: Vec<bool> = cases(section, "requests")
            .iter()
            .map(|(_, args)| backup_of(section, args))
            .collect();
        assert_eq!(asked, [true, false], "{section}");
        // Without `backup` the request is refused.
        let mut lacking = all[section]["args"].clone();
        lacking.as_object_mut().expect("args").remove("backup");
        let refused = match section {
            "restore" => serde_json::from_value::<RestoreArgs>(lacking).is_err(),
            "restore_pg" => serde_json::from_value::<ResetArgs>(lacking).is_err(),
            _ => serde_json::from_value::<ImportArgs>(lacking).is_err(),
        };
        assert!(refused, "{section}");
        let returned: Vec<bool> = cases(section, "returns")
            .iter()
            .map(|(_, v)| !v["backup"].is_null())
            .collect();
        for choice in [true, false] {
            assert!(
                returned.contains(&choice),
                "{section}: a return with backup {choice}"
            );
        }
    }
}

/// What Dismiss sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DismissArgs {
    id: String,
}

/// Dismiss names the line it was clicked on; the stale case answers with
/// the newer step, not with none.
#[test]
fn dismiss_names_the_line_the_tab_showed() {
    let all = read("backups.json");
    let shown: DismissArgs = serde_json::from_value(all["dismiss"]["args"].clone()).expect("args");
    let asked: Vec<String> = cases("dismiss", "requests")
        .into_iter()
        .map(|(name, a)| {
            serde_json::from_value::<DismissArgs>(a)
                .unwrap_or_else(|e| panic!("{name}: {e}"))
                .id
        })
        .collect();
    assert_eq!(asked[0], shown.id);
    assert_ne!(asked[1], shown.id);
    assert!(serde_json::from_value::<DismissArgs>(serde_json::json!({})).is_err());
    let returns = cases("dismiss", "returns");
    assert!(returns[0].1["step"].is_null());
    assert_eq!(returns[1].1["step"].as_str(), Some(shown.id.as_str()));
}

/// What Save of the number of backups kept sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptArgs {
    count: Value,
}

/// The number the tab sends is the one the backend saves and answers in
/// the status; what it refuses is refused with the tab's sentence.
#[test]
fn the_number_of_backups_kept_is_saved_as_the_tab_sends_it() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let all = read("backups.json");
    let kept = &all["backups_kept"];
    let dir = tempfile::tempdir().expect("temp dir");
    let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
    let saved: Vec<u64> = cases("backups_kept", "requests")
        .into_iter()
        .map(|(name, args)| {
            let a: KeptArgs =
                serde_json::from_value(args).unwrap_or_else(|e| panic!("{name}: {e}"));
            super::install::set_backups_kept_with(&state_file, &a.count).expect(&name);
            let status =
                serde_json::to_value(super::state::read(&state_file).expect("state").backups_kept)
                    .expect("JSON");
            status.as_u64().expect("a number")
        })
        .collect();
    assert_eq!(saved, [0, 20, 100]);
    assert_eq!(kept["status_field"], "backups_kept");
    for refusal in kept["refusals"].as_array().expect("refusals") {
        let a: KeptArgs = serde_json::from_value(refusal["args"].clone()).expect("args");
        assert_eq!(
            super::install::set_backups_kept_with(&state_file, &a.count).unwrap_err(),
            refusal["value"].as_str().expect("a sentence")
        );
        assert_eq!(refusal["value"], super::install::NOT_A_COUNT);
    }
}

/// What Use PG's value for all sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsePgAllArgs {
    #[allow(dead_code)]
    basis: String,
    backup: bool,
}

/// Use PG's value for all says whether to back up first, answers the
/// backup as the tab reads it, and its backup row is one the list sends.
#[test]
fn use_pg_for_all_says_whether_to_back_up_first() {
    let all = read("backups.json");
    let section = &all["use_pg_all"];
    let asked: Vec<bool> = cases("use_pg_all", "requests")
        .into_iter()
        .map(|(name, a)| {
            serde_json::from_value::<UsePgAllArgs>(a)
                .unwrap_or_else(|e| panic!("{name}: {e}"))
                .backup
        })
        .collect();
    assert_eq!(asked, [true, false]);
    let mut lacking = section["args"].clone();
    lacking.as_object_mut().expect("args").remove("backup");
    assert!(serde_json::from_value::<UsePgAllArgs>(lacking).is_err());
    let returned: Vec<(bool, usize)> = cases("use_pg_all", "returns")
        .into_iter()
        .map(|(name, mut v)| {
            // `written` sits beside the backup fields: settings file names.
            let written: Vec<String> = serde_json::from_value(
                v.as_object_mut()
                    .expect("an answer")
                    .remove("written")
                    .expect("written"),
            )
            .expect("names");
            assert!(written
                .iter()
                .all(|f| ncp_host::ut99::preset::SettingsFile::from_name(f).is_some()));
            let backup = round_trips::<super::check::Ut99UsePgBackup>(&name, &v).backup;
            (backup.is_some(), written.len())
        })
        .collect();
    assert_eq!(returned, [(true, 2), (false, 1), (false, 0)]);
    let row: super::backup::Ut99Backup = round_trips("use_pg_all backup", &section["backup"]);
    assert_eq!(
        row.reason,
        ncp_host::ut99::backup::Reason::UsePgAll,
        "the reason kind"
    );
    let space = ncp_host::ut99::backup::BackupError::Space {
        need: 1_153_434,
        free: 524_288,
    }
    .to_string();
    for (name, v) in cases("use_pg_all", "refusals") {
        assert_eq!(v.as_str(), Some(space.as_str()), "{name}");
    }
}

/// What Clean reinstall sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReinstallArgs {
    #[allow(dead_code)]
    offer: Ut99Offer,
    backup: bool,
}

/// Clean reinstall says whether to back up first, and its backup row is
/// one the list sends.
#[test]
fn clean_reinstall_says_whether_to_back_up_first() {
    let all = read("backups.json");
    let section = &all["clean_reinstall"];
    let asked: Vec<bool> = cases("clean_reinstall", "requests")
        .into_iter()
        .map(|(name, a)| {
            serde_json::from_value::<ReinstallArgs>(a)
                .unwrap_or_else(|e| panic!("{name}: {e}"))
                .backup
        })
        .collect();
    assert_eq!(asked, [true, false]);
    let mut lacking = section["args"].clone();
    lacking.as_object_mut().expect("args").remove("backup");
    assert!(serde_json::from_value::<ReinstallArgs>(lacking).is_err());
    let row: super::backup::Ut99Backup = round_trips("clean_reinstall backup", &section["backup"]);
    assert_eq!(row.reason, ncp_host::ut99::backup::Reason::CleanReinstall);
}

/// What Install and Update send.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallArgs {
    #[allow(dead_code)]
    path: Option<String>,
    #[allow(dead_code)]
    offer: Ut99Offer,
    backup: bool,
}

/// What Repair sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RepairArgs {
    #[allow(dead_code)]
    consent: Option<ncp_host::ut99::switch::PreviousBuild>,
    #[allow(dead_code)]
    runtime_consent: Option<bool>,
    backup: bool,
}

/// What Restore previous build sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevertArgs {
    backup: bool,
}

/// Update, Repair and Restore previous build say whether to back up first;
/// their backups are rows the list sends, with the reason kinds the tab names.
#[test]
fn the_steps_that_swap_the_game_folder_say_whether_to_back_up_first() {
    let all = read("backups.json");
    let section = &all["switch_steps"];
    for request in section["requests"].as_array().expect("requests") {
        let args = request["args"].clone();
        let backup = match request["command"].as_str().expect("a command") {
            "ut99_install" => serde_json::from_value::<InstallArgs>(args.clone()).map(|a| a.backup),
            "ut99_repair" => serde_json::from_value::<RepairArgs>(args.clone()).map(|a| a.backup),
            "ut99_revert" => serde_json::from_value::<RevertArgs>(args.clone()).map(|a| a.backup),
            other => panic!("{other}"),
        }
        .unwrap_or_else(|e| panic!("{}: {e}", request["name"]));
        assert_eq!(Some(backup), args["backup"].as_bool());
        let mut lacking = args;
        lacking.as_object_mut().expect("args").remove("backup");
        let refused = match request["command"].as_str().expect("a command") {
            "ut99_install" => serde_json::from_value::<InstallArgs>(lacking).is_err(),
            "ut99_repair" => serde_json::from_value::<RepairArgs>(lacking).is_err(),
            _ => serde_json::from_value::<RevertArgs>(lacking).is_err(),
        };
        assert!(refused, "{}", request["name"]);
    }
    use ncp_host::ut99::backup::Reason;
    let reasons: Vec<Reason> = section["backups"]
        .as_array()
        .expect("backups")
        .iter()
        .map(|b| round_trips::<super::backup::Ut99Backup>("switch step backup", b).reason)
        .collect();
    assert_eq!(
        reasons,
        [
            Reason::Update {
                tag: "v469f-rc8".into(),
                arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            },
            Reason::RepairGame,
            Reason::RestorePrevious,
        ]
    );
}

/// Restore of a backup made on another build sends what any restore sends,
/// and what its question said about PG's values: the backend takes it, and
/// the backup is listed as one of another build with that answer.
#[test]
fn a_restore_of_another_build_is_sent_as_any_restore() {
    let all = read("backups.json");
    let other = &all["restore"]["other_build"];
    let args: RestoreArgs = serde_json::from_value(other["args"].clone()).expect("args");
    assert!(args.backup);
    let listed: super::backup::Ut99Backups =
        round_trips("list", &all["list"]["returns"][1]["value"]);
    let b = listed
        .backups
        .iter()
        .find(|b| b.id == args.id)
        .expect("the backup is listed");
    assert!(!b.same_build);
    assert_eq!(args.pg_values, b.pg_values);
}

// ---- Restore of another build, asked from a cold list (`restore.json`) -------------

/// The lists before and after PG's settings list was read, the refusal the
/// backend sends when the question said otherwise, and what the tab sends
/// for a Restore and an Undo asked from each list are what the backend sends
/// and reads.
#[test]
fn a_restore_asked_from_a_cold_list_is_what_the_backend_reads_and_refuses() {
    use super::backup::{PgValues, Ut99Backups, Ut99RestoreRefusal, PG_VALUES_CHANGED};
    let all = read("restore.json");
    let cold: Ut99Backups = round_trips("cold", &all["cold"]);
    let loaded: Ut99Backups = round_trips("loaded", &all["loaded"]);
    listed_in_order("cold", &cold);
    listed_in_order("loaded", &loaded);
    let refusal: Ut99RestoreRefusal = round_trips("refusal", &all["refusal"]);
    assert_eq!(
        refusal,
        Ut99RestoreRefusal {
            pg_values_changed: true,
            list: Some(Box::new(loaded.clone())),
            ..Ut99RestoreRefusal::from(PG_VALUES_CHANGED.to_string())
        }
    );
    let id = cold.step.clone().expect("the step");
    let pg = |list: &Ut99Backups| {
        list.backups
            .iter()
            .find(|b| b.id == id)
            .expect("listed")
            .pg_values
    };
    assert_eq!(pg(&cold), Some(PgValues::NoList));
    assert_eq!(pg(&loaded), Some(PgValues::Added));
    let requests = &all["requests"];
    for (name, list, undo) in [
        ("cold_restore", &cold, false),
        ("cold_undo", &cold, true),
        ("loaded_restore", &loaded, false),
        ("loaded_undo", &loaded, true),
    ] {
        let args: RestoreArgs = serde_json::from_value(requests[name].clone())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(args.id, id, "{name}");
        assert_eq!(args.undo, undo, "{name}");
        assert_eq!(args.pg_values, pg(list), "{name}");
    }
    let same: RestoreArgs = serde_json::from_value(requests["same_build"].clone()).expect("args");
    assert_eq!(same.pg_values, None);
    assert!(cold.backups.iter().any(|b| b.id == same.id && b.same_build));
}

/// An import whose status couldn't be read after it is answered as done,
/// with the warning the backend makes; the list read on the retry is one
/// the backend sends.
#[test]
fn an_import_done_without_its_status_is_what_the_backend_sends() {
    let all = read("restore.json");
    let sent = &all["import"]["done"];
    let text = |k: &str| sent[k].as_str().map(str::to_string);
    let made = super::import::Ut99ImportDone {
        status: None,
        status_warning: Some(super::import::status_unread(
            "the launcher's state couldn't be read.",
        )),
        backup: text("backup"),
        backup_at: text("backup_at"),
        pruned: Vec::new(),
        notes: Vec::new(),
        settings: 12,
        lines: Vec::new(),
    };
    assert_eq!(&serde_json::to_value(&made).expect("JSON"), sent);
    let later: super::backup::Ut99Backups = round_trips("later", &all["import"]["later"]);
    listed_in_order("later", &later);
    let at = |id: &str| {
        later
            .backups
            .iter()
            .find(|b| b.id == id)
            .map(|b| b.at.clone())
    };
    let id = made.backup.expect("the import's backup");
    assert_eq!(at(&id), made.backup_at);
    assert_ne!(later.backups[0].id, id, "a later backup is newer");
}

// ---- Repair (`repair.json`) ---------------------------------------------------------

/// What a Repair that stopped to ask again had already taken is sent as
/// the tab reads it: both fields left out when there is nothing to say.
#[test]
fn the_backup_a_repair_took_before_it_asked_again_is_what_the_tab_reads() {
    let all = read("repair.json");
    for case in all["asked_again"].as_array().expect("asked_again") {
        let name = case["name"].as_str().expect("a name");
        let taken: super::verify::Ut99RepairTaken = round_trips(name, &case["value"]);
        assert!(
            taken.pruned.is_empty() || taken.backup_taken.is_some(),
            "{name}"
        );
    }
    assert_eq!(
        serde_json::to_value(super::verify::Ut99RepairTaken::default()).unwrap(),
        serde_json::json!({})
    );
}

// ---- Undo, restore and stops (`undo.json`) -------------------------------------------

/// Every answer of `undo.json` is one the backend sends, field for field,
/// and every request one it takes.
#[test]
fn the_undo_answers_the_tab_reads_are_what_the_backend_sends() {
    use super::backup::{Ut99Backups, Ut99RestoreRefusal, Ut99Restored};
    let all = read("undo.json");
    for list in ["list_a", "list_b"] {
        let list: Ut99Backups = round_trips(list, &all[list]);
        listed_in_order("undo list", &list);
    }
    let restore = &all["restore"];
    for request in restore["requests"].as_array().expect("requests") {
        let a: RestoreArgs = serde_json::from_value(request["args"].clone()).expect("restore args");
        assert!(a
            .removes
            .iter()
            .all(|f| ncp_host::ut99::preset::SettingsFile::from_name(f).is_some()));
    }
    let gone: Ut99RestoreRefusal = round_trips("step_changed", &restore["step_changed"]["value"]);
    assert!(gone.step_changed.is_some() && !gone.removals_changed);
    let changed: Ut99RestoreRefusal =
        round_trips("removals_changed", &restore["removals_changed"]["value"]);
    assert!(changed.removals_changed && changed.step_changed.is_none());
    let _: Ut99Backups = round_trips(
        "list_while_asking",
        &restore["removals_changed"]["list_while_asking"],
    );
    let _: Ut99Restored = round_trips("removed", &restore["removed"]["value"]);
    for case in all["install_failures"]
        .as_array()
        .expect("install_failures")
    {
        let name = case["name"].as_str().expect("a name");
        let _: super::install::Ut99InstallError = round_trips(name, &case["value"]);
    }
    for case in all["repair_asks"].as_array().expect("repair_asks") {
        let name = case["name"].as_str().expect("a name");
        let mut value = case["value"].clone();
        let asks = value.as_object_mut().expect("an answer");
        assert!(asks.remove("confirm_runtime").is_some(), "{name}");
        assert!(asks.remove("confirm_previous").is_some(), "{name}");
        let _: super::verify::Ut99RepairTaken = round_trips(name, &value);
    }
}

/// What Lock and Unlock send.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LockArgs {
    id: String,
    locked: bool,
}

/// Lock and Unlock name the row's backup and say which; a request without
/// either is refused.
#[test]
fn lock_and_unlock_send_the_row_and_which() {
    let all = read("backups.json");
    let shown: LockArgs = serde_json::from_value(all["lock"]["args"].clone()).expect("args");
    assert!(shown.locked);
    let asked: Vec<(String, bool)> = cases("lock", "requests")
        .into_iter()
        .map(|(name, a)| {
            let a: LockArgs = serde_json::from_value(a).unwrap_or_else(|e| panic!("{name}: {e}"));
            (a.id, a.locked)
        })
        .collect();
    assert_eq!(asked, [(shown.id.clone(), true), (shown.id.clone(), false)]);
    for lacking in ["id", "locked"] {
        let mut args = all["lock"]["args"].clone();
        args.as_object_mut().expect("args").remove(lacking);
        assert!(
            serde_json::from_value::<LockArgs>(args).is_err(),
            "{lacking}"
        );
    }
}

/// A row without `locked` reads as unlocked and is sent so; a locked row
/// carries `locked: true`.
#[test]
fn a_row_is_locked_only_when_it_says_so() {
    let (_, list) = &cases("list", "returns")[1];
    let row: super::backup::Ut99Backup =
        round_trips("an unlocked row", &list["backups"][0].clone());
    assert!(!row.locked);
    assert!(list["backups"][0].get("locked").is_none());
    let (_, after) = &cases("lock", "returns")[0];
    let after: super::backup::Ut99Backups = round_trips("after Lock", after);
    let locked: Vec<&str> = after
        .backups
        .iter()
        .filter(|b| b.locked)
        .map(|b| b.id.as_str())
        .collect();
    let all = read("backups.json");
    assert_eq!(locked, [all["lock"]["args"]["id"].as_str().expect("id")]);
}

/// A refused Lock carries the host's sentence, and the list as it is now
/// when it could be read.
#[test]
fn a_refused_lock_carries_the_sentence_and_the_list() {
    let refusals = cases("lock", "refusals");
    let gone: super::backup::Ut99LockRefusal = round_trips(&refusals[0].0, &refusals[0].1);
    assert_eq!(
        gone.message,
        ncp_host::ut99::backup::BackupError::Gone.to_string()
    );
    let list = gone.list.expect("the list as it is now");
    listed_in_order("gone", &list);
    let busy: super::backup::Ut99LockRefusal = round_trips(&refusals[1].0, &refusals[1].1);
    assert_eq!(busy.list, None);
}

/// What Rename sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameArgs {
    id: String,
    name: String,
}

/// What Overwrite sends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OverwriteArgs {
    id: String,
}

/// Rename names the row and sends the name as typed (empty takes it away);
/// Overwrite names the pinned row. A request without a field is refused.
#[test]
fn rename_and_overwrite_send_the_row_as_the_commands_take_it() {
    let all = read("backups.json");
    let asked: Vec<(String, String)> = cases("rename", "requests")
        .into_iter()
        .map(|(n, a)| {
            let a: RenameArgs = serde_json::from_value(a).unwrap_or_else(|e| panic!("{n}: {e}"));
            (a.id, a.name)
        })
        .collect();
    let id = all["rename"]["args"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    assert_eq!(
        asked,
        [
            (id.clone(), "Sniper".to_string()),
            (id.clone(), String::new())
        ]
    );
    for lacking in ["id", "name"] {
        let mut args = all["rename"]["args"].clone();
        args.as_object_mut().expect("args").remove(lacking);
        assert!(
            serde_json::from_value::<RenameArgs>(args).is_err(),
            "{lacking}"
        );
    }
    let shown: OverwriteArgs =
        serde_json::from_value(all["overwrite"]["args"].clone()).expect("args");
    for (n, a) in cases("overwrite", "requests") {
        let a: OverwriteArgs = serde_json::from_value(a).unwrap_or_else(|e| panic!("{n}: {e}"));
        assert_eq!(a.id, shown.id);
    }
    assert!(serde_json::from_value::<OverwriteArgs>(serde_json::json!({})).is_err());
    // The row Overwrite is offered on is pinned in the list it was shown in.
    let (_, before) = &cases("lock", "returns")[0];
    let before: super::backup::Ut99Backups = round_trips("after Lock", before);
    assert!(before.backups.iter().any(|b| b.id == shown.id && b.pinned));
}

/// A row without `name`, `pinned` or `older` reads as unnamed, unpinned and
/// the newest copy; the overwritten copy says `older`, the new one `pinned`.
#[test]
fn a_row_is_named_pinned_or_older_only_when_it_says_so() {
    let (_, list) = &cases("list", "returns")[1];
    for field in ["name", "pinned", "older"] {
        assert!(list["backups"][0].get(field).is_none(), "{field}");
    }
    let row: super::backup::Ut99Backup = round_trips("a plain row", &list["backups"][0].clone());
    assert!(row.name.is_none() && !row.pinned && !row.older);
    let (_, done) = &cases("overwrite", "returns")[0];
    let done: super::backup::Ut99BackedUp = round_trips("after Overwrite", done);
    let all = read("backups.json");
    let old = all["overwrite"]["args"]["id"].as_str().expect("id");
    let pinned: Vec<&str> = done
        .list
        .backups
        .iter()
        .filter(|b| b.pinned)
        .map(|b| b.id.as_str())
        .collect();
    assert_eq!(pinned, [done.id.as_str()]);
    let older = done
        .list
        .backups
        .iter()
        .find(|b| b.id == old)
        .expect("kept");
    assert!(older.older && !older.pinned && !older.locked);
    assert_eq!(older.name.as_deref(), Some("Sniper"));
}

/// A refused Rename or Overwrite carries the host's sentence, and the list
/// as it is now when it could be read.
#[test]
fn a_refused_rename_or_overwrite_carries_the_sentence_and_the_list() {
    use ncp_host::ut99::backup::BackupError;
    let rename = cases("rename", "refusals");
    let bad: super::backup::Ut99LockRefusal = round_trips(&rename[0].0, &rename[0].1);
    assert_eq!(bad.message, BackupError::BadName.to_string());
    assert!(bad.list.is_some());
    let gone: super::backup::Ut99LockRefusal = round_trips(&rename[1].0, &rename[1].1);
    assert_eq!(gone.message, BackupError::Gone.to_string());
    let over = cases("overwrite", "refusals");
    let not: super::backup::Ut99LockRefusal = round_trips(&over[0].0, &over[0].1);
    assert_eq!(not.message, BackupError::NotPinned.to_string());
    let list = not.list.expect("the list as it is now");
    listed_in_order("no longer a profile", &list);
    let running: super::backup::Ut99LockRefusal = round_trips(&over[1].0, &over[1].1);
    assert_eq!(running.message, super::backup::NOW_GAME_RUNNING);
    assert_eq!(running.list, None);
}

// ---- Repair stopped by a list change (`repair7.json`) ------------------------------

/// When PG's list changed before the switch, the stop the tab reads is the
/// backend's, field for field: the build wasn't switched, and the backup
/// and the moved demos come after it.
#[test]
fn a_repair_stopped_by_a_list_change_is_what_the_tab_reads() {
    let all = read("repair7.json");
    for name in ["after_backup", "after_recordings_moved"] {
        let case = &all["list_changed"][name];
        let taken = case["taken"]
            .as_object()
            .map(|t| super::install::RepairTaken {
                root: std::path::PathBuf::from("/root"),
                backup: t["backup"].as_str().expect("backup").to_string(),
                pruned: t["pruned"]
                    .as_array()
                    .expect("pruned")
                    .iter()
                    .map(|p| p.as_str().expect("an id").to_string())
                    .collect(),
            });
        let sent = super::install::repair_stopped(
            super::verify::PG_CHANGED_SINCE_VERIFY.into(),
            taken.as_ref(),
            case["moved"].as_bool().expect("moved"),
        );
        assert_eq!(
            serde_json::to_value(&sent).unwrap(),
            case["error"],
            "{name}"
        );
    }
}
