//! Export settings and Import from export: a zip made from one install and
//! unpacked gives the import the same list as that install's folder; the
//! zip's checks; saved passwords left out; nothing written into the game
//! folder.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use zip::write::SimpleFileOptions;

use super::apply::{Pick, Request};
use super::export::{self, ExportError, MARKER};
use super::plan::{self, Context, Plan, Reserved, Target};
use super::policy;
use super::read::read_folder;
use super::shim::apply;
use super::tests::{fixture, index_of, pack, Fx};
use super::unpack::{self, UnpackError, MARK};

const STAMP: &str = "20261219-120000";

/// Every file under `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path);
            } else {
                let bytes = if meta.file_type().is_symlink() {
                    fs::read_link(&path)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                        .into_bytes()
                } else {
                    fs::read(&path).unwrap()
                };
                out.insert(path.strip_prefix(dir).unwrap().to_path_buf(), bytes);
            }
        }
    }
    out
}

/// The settings PG checks, as these tests' settings list names them:
/// vertical sync off in two of the renderers the tab offers.
static PG_CHECKED: std::sync::LazyLock<Vec<crate::ut99::check::Checked>> =
    std::sync::LazyLock::new(|| {
        [
            ("D3D11Drv.D3D11RenderDevice", "UseVSync"),
            ("OpenGLDrv.OpenGLRenderDevice", "SwapInterval"),
        ]
        .into_iter()
        .map(|(section, key)| crate::ut99::check::Checked {
            file: crate::ut99::preset::SettingsFile::UnrealTournament,
            section: section.into(),
            key: key.into(),
            value: if key == "UseVSync" { "False" } else { "0" }.into(),
            comment: vec!["Vertical sync off.".into()],
            game_default: None,
        })
        .collect()
    });

/// The export's check against [`PG_CHECKED`].
fn gate() -> export::Gate<'static> {
    export::Gate {
        checked: &PG_CHECKED,
        client: crate::ut99::check::Client::Linux,
    }
}

/// The renderer lines of `[Engine.Engine]` naming Direct3D 11 all three.
const ENGINE_D3D11: &str = "GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\nWindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\n";

/// `UnrealTournament.ini` of `fx` with one renderer named by all three
/// renderer lines, as a game the tab set up has it (the export's check
/// wants one renderer the tab offers), and every setting the export checks
/// in the renderer sections it has: Direct3D 11's and OpenGL's, as PG's
/// preset writes them (a setting missing with no known value refuses the
/// export).
fn one_renderer(fx: &Fx) {
    let path = fx.system().join("UnrealTournament.ini");
    let text = fs::read_to_string(&path).unwrap();
    let text = if text.contains("GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n") {
        text.replace(
            "GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n",
            ENGINE_D3D11,
        )
    } else {
        format!("[Engine.Engine]\r\n{ENGINE_D3D11}\r\n{text}")
    };
    fs::write(&path, text).unwrap();
    for (section, key, value) in [
        ("D3D11Drv.D3D11RenderDevice", "LODBias", "0.000000"),
        ("D3D11Drv.D3D11RenderDevice", "MaxLogTextureSize", "8"),
        ("D3D11Drv.D3D11RenderDevice", "UseVSync", "False"),
        ("OpenGLDrv.OpenGLRenderDevice", "LODBias", "0.000000"),
        ("OpenGLDrv.OpenGLRenderDevice", "MaxLogTextureSize", "8"),
        ("OpenGLDrv.OpenGLRenderDevice", "SwapInterval", "0"),
    ] {
        set_game(fx, section, key, value);
    }
}

/// An install whose settings use a crosshair pack and a hit sound pack of
/// its own, in its `Textures` and `Sounds`.
fn source_install() -> Fx {
    let fx = fixture();
    one_renderer(&fx);
    let game = fx.game();
    fs::write(game.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    fs::write(game.join("Sounds/MySounds.uax"), pack(&[], &["Ding"])).unwrap();
    // A pack no setting names stays out of the export.
    fs::write(game.join("Textures/Unused.utx"), pack(&["Other"], &[])).unwrap();
    let crosshairs: String = (0..20)
        .map(|i| {
            if i == 0 {
                "CrossHairs[0]=MyXHair.Cross\r\n".to_string()
            } else {
                format!("CrossHairs[{i}]=Botpack.CHair{}\r\n", i + 1)
            }
        })
        .collect();
    fs::write(
        fx.system().join("User.ini"),
        format!(
            "[Engine.PlayerPawn]\r\nMouseSensitivity=2.500000\r\n\r\n[Engine.HUD]\r\nCrosshair=0\r\n\r\n\
             [Botpack.ChallengeHUD]\r\nOpacity=12\r\nCrosshairCount=20\r\n{crosshairs}"
        ),
    )
    .unwrap();
    fs::write(
        fx.system().join("InstaGibPlus.ini"),
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    held(&fx);
    fx
}

/// `fx` after the launcher kept its forced settings, as it does when the
/// tab opens and before Play.
fn held(fx: &Fx) {
    crate::ut99::boundary::testing::guarded_system(&fx.system(), crate::ut99::force::enforce)
        .unwrap();
}

/// The list for importing the folder `old` into the install `target`.
fn plan_for(old: &Path, target: &Fx) -> Plan {
    let old = read_folder(old, &target.root).unwrap();
    let index = index_of(target);
    let reserved = Reserved::new([]);
    plan::build(
        &old,
        &Target::load(&target.game()).unwrap(),
        &Context {
            index: &index,
            reserved: Some(&reserved),
        },
    )
}

/// The export of `fx` into `dir/name`.
fn export_to(fx: &Fx, dir: &Path, name: &str) -> PathBuf {
    let dest = dir.join(name);
    export::export(&fx.root, &dest, "1.2.3", Utc::now(), gate()).unwrap();
    dest
}

/// The bytes of each entry of the zip at `path`, by name.
fn entries(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut e = zip.by_index(i).unwrap();
            let mut bytes = Vec::new();
            io::copy(&mut e, &mut bytes).unwrap();
            (e.name().unwrap().to_string(), bytes)
        })
        .collect()
}

#[test]
fn an_export_imported_into_another_install_gives_the_list_of_the_folder() {
    let source = source_install();
    let target = fixture();
    let out = tempfile::tempdir().unwrap();
    let zip_path = export_to(&source, out.path(), "my settings.zip");

    let names: Vec<String> = entries(&zip_path).into_keys().collect();
    assert_eq!(
        names,
        [
            "Sounds/MySounds.uax",
            "System/InstaGibPlus.ini",
            "System/UnrealTournament.ini",
            "System/User.ini",
            "Textures/MyXHair.utx",
            MARKER,
        ]
    );

    let base = out.path().join("unpacked");
    let folder = unpack::unpack(&zip_path, &base).unwrap();
    let direct = plan_for(&source.game(), &target);
    let from_zip = plan_for(&folder, &target);

    // The list names the export file, not the folder it was unpacked to.
    assert_eq!(from_zip.preview.source, "my settings.zip");
    let mut same = from_zip.preview.clone();
    same.source.clone_from(&direct.preview.source);
    // The digest also covers how the renderer was identified, and the
    // fixture has no renderer: each says so in its own words.
    same.digest.clone_from(&direct.preview.digest);
    let no_renderer = |from| super::look::Skip::NoBinary.sentence(from).to_string();
    for k in &mut same.kept {
        if *k == no_renderer(super::read::Source::Export) {
            *k = no_renderer(super::read::Source::Folder);
        }
    }
    assert_eq!(same, direct.preview);
    let packs = |p: &Plan| {
        p.packs
            .iter()
            .map(|s| (s.row.clone(), s.pack.clone(), s.sha256))
            .collect::<Vec<_>>()
    };
    assert_eq!(packs(&from_zip), packs(&direct));
    let copied: Vec<&str> = from_zip
        .packs
        .iter()
        .map(|p| p.pack.name.as_str())
        .collect();
    assert_eq!(copied, ["MyXHair.utx", "MySounds.uax"]);

    // Import from the unpacked folder: both packs arrive.
    let index = index_of(&target);
    let reserved = Reserved::new([]);
    let picks: Vec<Pick> = from_zip
        .preview
        .rows()
        .map(|r| Pick {
            id: r.id.clone(),
            entries: r.entries.clone(),
            answer: None,
        })
        .collect();
    let applied = apply(
        &target.root,
        Request {
            picked: &folder,
            digest: &from_zip.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &from_zip.packs,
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
    let taken = crate::ut99::backup::list(&target.root).unwrap();
    assert_eq!(
        taken[0].meta.reason,
        crate::ut99::backup::Reason::Import {
            source: "my settings.zip".into()
        }
    );
    assert_eq!(Some(&taken[0].id), applied.backup.as_ref());
    assert_eq!(
        fs::read(target.game().join("Textures/MyXHair.utx")).unwrap(),
        pack(&["Cross"], &[])
    );
    assert_eq!(
        fs::read(target.game().join("Sounds/MySounds.uax")).unwrap(),
        pack(&[], &["Ding"])
    );

    // Closing the list removes the folder and what holds it.
    let holder = folder.parent().unwrap().to_path_buf();
    assert!(unpack::discard(&base, &folder).unwrap());
    assert!(!holder.exists());
}

#[test]
fn the_marker_says_what_the_export_is() {
    let source = source_install();
    let out = tempfile::tempdir().unwrap();
    let zip_path = export_to(&source, out.path(), "s.zip");
    let marker: serde_json::Value = serde_json::from_slice(&entries(&zip_path)[MARKER]).unwrap();
    assert_eq!(marker["format"], 1);
    assert_eq!(marker["launcher"], "1.2.3");
    assert_eq!(marker["build"], "v469f-rc7");
    assert_eq!(marker["arch"], "windows-amd64");
    assert!(marker["exported_at"].is_string());
}

// ---- saved passwords ---------------------------------------------------------

const SECRET_VALUES: [&str; 10] = [
    "pawnsecret1",
    "worldsecret2",
    "historysecret3",
    "adminsecret4",
    "savedsecret5",
    "igpsecret6",
    "leaguesecret7",
    "opensecret8",
    "Admin Person9",
    "person10@example.com",
];

/// Settings files holding saved passwords in all three files and the
/// server admin's name and e-mail, with the lines that must go marked by
/// the value they hold.
fn secret_files() -> [(&'static str, String); 3] {
    let [pawn, world, history, admin, saved, igp, league, open, name, mail] = SECRET_VALUES;
    [
        (
            "User.ini",
            format!(
                "[Engine.PlayerPawn]\r\nMouseSensitivity=2.000000\r\nPassword={pawn}\r\nngWorldSecret={world}\r\n\
                 ngSecretSet=True\r\n\r\n[UWindow.UWindowConsoleClientWindow]\r\nHistory[0]=open 1.2.3.4?password={history}\r\n\
                 History[1]=quit\r\n\r\n[LeagueAS140.LeagueAS_Inventory]\r\nPlayerPassword={league}\nbKeep=True\r\n\
                 [Botpack.ChallengeHUD]\r\nOpacity=10"
            ),
        ),
        (
            "UnrealTournament.ini",
            format!(
                "[Engine.Engine]\r\n{ENGINE_D3D11}\r\n[URL]\r\nProtocol=unreal\r\n\r\n[UTServerAdmin.UTServerAdmin]\r\nAdminUsername=admin\r\nAdminPassword ={admin}\r\n\r\n\
                 [UMenu.UMenuRootWindow]\r\nSavedPasswords[0]=1.2.3.4:7777 {saved}\r\nGUIScale=1\r\n\r\n\
                 [UBrowser.UBrowserOpenCW]\r\nOpenHistory[0]=uk1.example.eu:7797?password={open}\r\n\r\n\
                 [Engine.GameReplicationInfo]\r\nServerName=My server\r\nAdminName={name}\r\nAdminEmail={mail}\r\n"
            ),
        ),
        (
            "InstaGibPlus.ini",
            format!(
                "[ClientSettings]\r\nbShowFPS=True\r\nServerAdminPasswords[0]={igp}\r\nServerAdminPasswords[1]=\r\n\
                 DesiredNetspeed=100000\r\nbEnableLocationOffsetFix=False\r\nFakeCAPInterval=0.000000\r\n\
                 bBioUseClientSideAnimations=True\r\nbShockBeamUseClientSideAnimations=True\r\n\
                 bShockProjectileUseClientSideAnimations=True\r\nbPulseUseClientSideAnimations=True\r\n\
                 bRipperUseClientSideAnimations=True\r\nbFlakUseClientSideAnimations=True\r\n\
                 bRocketUseClientSideAnimations=True\r\nbSniperUseClientSideAnimations=True\r\n\
                 bTranslocatorUseClientSideAnimations=True\r\n"
            ),
        ),
    ]
}

/// `text` without the lines whose key [`policy::is_left_out_of_export`] names,
/// cut by hand at every line end.
fn without_secret_lines(text: &str) -> Vec<u8> {
    let mut out = String::new();
    let mut section = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let eol = if rest[end..].starts_with("\r\n") {
            2
        } else {
            usize::from(end < rest.len())
        };
        let line = &rest[..end];
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
        }
        let secret = line
            .split_once('=')
            .is_some_and(|(k, v)| policy::is_left_out_of_export(&section, k, v));
        if !secret {
            out.push_str(&rest[..end + eol]);
        }
        rest = &rest[end + eol..];
    }
    out.into_bytes()
}

#[test]
fn saved_passwords_are_left_out_of_the_export_and_nothing_else_changes() {
    let source = fixture();
    for (name, text) in secret_files() {
        fs::write(source.system().join(name), text).unwrap();
    }
    let before = tree(&source.root);
    let out = tempfile::tempdir().unwrap();
    // Its files have no renderer section: the settings checked are known
    // to read as PG's without their keys.
    let known: Vec<crate::ut99::check::Checked> = PG_CHECKED
        .iter()
        .map(|c| crate::ut99::check::Checked {
            game_default: Some(c.value.clone()),
            ..c.clone()
        })
        .collect();
    let zip_path = out.path().join("s.zip");
    export::export(
        &source.root,
        &zip_path,
        "1.2.3",
        Utc::now(),
        export::Gate {
            checked: &known,
            client: crate::ut99::check::Client::Linux,
        },
    )
    .unwrap();
    assert_eq!(tree(&source.root), before, "the game folder is unchanged");

    let files = entries(&zip_path);
    for (name, text) in secret_files() {
        let bytes = &files[&format!("System/{name}")];
        let lossy = String::from_utf8_lossy(bytes);
        for secret in SECRET_VALUES {
            assert!(!lossy.contains(secret), "{name} still holds {secret}");
        }
        assert_eq!(*bytes, without_secret_lines(&text), "{name}");
    }
    // Only the secret lines went: the rest is still there.
    let user = String::from_utf8_lossy(&files["System/User.ini"]).into_owned();
    assert!(
        !user.contains("History[1]"),
        "the console history goes whole"
    );
    assert!(user.contains("bKeep=True\r\n[Botpack.ChallengeHUD]\r\nOpacity=10"));
    let game = String::from_utf8_lossy(&files["System/UnrealTournament.ini"]).into_owned();
    assert!(game.contains("AdminUsername=admin\r\n\r\n[UMenu.UMenuRootWindow]\r\nGUIScale=1\r\n"));

    // Imported, no row writes a secret.
    let target = fixture();
    let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();
    let plan = plan_for(&folder, &target);
    for row in plan.preview.rows() {
        for e in &row.entries {
            assert!(!policy::is_secret_entry(&e.section, &e.key), "{}", e.key);
            for secret in SECRET_VALUES {
                assert!(!e.yours.contains(secret));
            }
        }
    }
}

#[test]
fn typed_histories_count_as_saved_passwords() {
    assert!(policy::is_secret_entry(
        "UWindow.UWindowConsoleClientWindow",
        "History[12]"
    ));
    assert!(policy::is_secret_entry(
        "UBrowser.UBrowserOpenCW",
        "OpenHistory[3]"
    ));
    assert!(!policy::is_secret_entry("Engine.PlayerPawn", "History[0]"));
    assert_eq!(
        policy::never(
            crate::ut99::preset::SettingsFile::User,
            "UWindow.UWindowConsoleClientWindow",
            "History[0]"
        ),
        Some(policy::Never::Secret)
    );
}

// ---- what an export reads and writes ----------------------------------------

#[cfg(unix)]
#[test]
fn a_linked_settings_file_refuses_the_export() {
    use crate::ut99::ini::link_refusal;

    let source = fixture();
    let elsewhere = tempfile::tempdir().unwrap();
    let real = elsewhere.path().join("User.ini");
    fs::write(&real, "[Engine.PlayerPawn]\r\nMouseSensitivity=1\r\n").unwrap();
    let user = source.system().join("User.ini");
    fs::remove_file(&user).unwrap();
    std::os::unix::fs::symlink(&real, &user).unwrap();
    let before = tree(&source.root);

    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    fs::write(&dest, b"the player's older file").unwrap();
    let err = export::export(&source.root, &dest, "1.2.3", Utc::now(), gate()).unwrap_err();
    assert_eq!(err, ExportError::Read(link_refusal(&user).to_string()));
    assert_eq!(tree(&source.root), before);
    // The file at the chosen name is as it was, and nothing else is there.
    assert_eq!(
        tree(out.path()),
        BTreeMap::from([(PathBuf::from("s.zip"), b"the player's older file".to_vec())])
    );
}

#[test]
fn an_export_never_writes_into_the_install() {
    let source = source_install();
    let before = tree(&source.root);
    let err = export::export(
        &source.root,
        &source.game().join("System/s.zip"),
        "1.2.3",
        Utc::now(),
        gate(),
    )
    .unwrap_err();
    assert_eq!(err, ExportError::InInstall);
    assert_eq!(tree(&source.root), before);

    let out = tempfile::tempdir().unwrap();
    export_to(&source, out.path(), "s.zip");
    assert_eq!(tree(&source.root), before, "byte for byte as before");
}

#[test]
fn a_failed_write_leaves_the_chosen_name_as_it_was() {
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    fs::write(&dest, b"older").unwrap();
    let err = export::place(&dest, |file| {
        file.write_all(b"half a zip")?;
        Err(io::Error::other("disk full"))
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "disk full");
    assert_eq!(
        tree(out.path()),
        BTreeMap::from([(PathBuf::from("s.zip"), b"older".to_vec())])
    );

    // Without a file there, none is left behind either.
    fs::remove_file(&dest).unwrap();
    export::place(&dest, |_| Err(io::Error::other("disk full"))).unwrap_err();
    assert!(tree(out.path()).is_empty());
}

#[test]
fn an_existing_file_at_the_chosen_name_is_replaced_whole() {
    let source = source_install();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    fs::write(&dest, b"older").unwrap();
    export::export(&source.root, &dest, "1.2.3", Utc::now(), gate()).unwrap();
    assert!(entries(&dest).contains_key(MARKER));
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
}

// ---- checking a zip before anything is unpacked -------------------------------

const MARKER_JSON: &[u8] = br#"{"format":1,"launcher":"1.2.3"}"#;
const USER: &[u8] = b"[Engine.PlayerPawn]\r\nMouseSensitivity=1\r\n";

/// A zip of `files`, each added as a regular file.
fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        w.start_file(*name, SimpleFileOptions::default()).unwrap();
        w.write_all(bytes).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// Unpack `bytes` as `name` under a fresh base: the result and whether the
/// base is still empty.
fn try_unpack(bytes: &[u8]) -> (Result<PathBuf, UnpackError>, bool) {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("in.zip");
    fs::write(&zip_path, bytes).unwrap();
    let base = dir.path().join("base");
    let result = unpack::unpack(&zip_path, &base);
    let empty = !base.exists() || fs::read_dir(&base).unwrap().next().is_none();
    (result, empty)
}

fn refused(bytes: &[u8], why: &UnpackError, what: &str) {
    let (result, empty) = try_unpack(bytes);
    assert_eq!(result.as_ref().err(), Some(why), "{what}");
    assert!(empty, "{what}: something was unpacked");
}

#[test]
fn a_zip_without_the_marker_or_with_another_format_is_refused() {
    refused(
        &zip_of(&[("System/UnrealTournament.ini", USER)]),
        &UnpackError::NotExport,
        "no marker",
    );
    refused(
        &zip_of(&[(MARKER, b"not json"), ("System/UnrealTournament.ini", USER)]),
        &UnpackError::NotExport,
        "marker that doesn't read",
    );
    refused(
        &zip_of(&[
            (MARKER, br#"{"format":2}"#),
            ("System/UnrealTournament.ini", USER),
        ]),
        &UnpackError::NewerFormat,
        "newer format",
    );
    refused(
        &zip_of(&[(MARKER, MARKER_JSON)]),
        &UnpackError::NotExport,
        "no settings file",
    );
    refused(b"not a zip", &UnpackError::NotExport, "not a zip");
    refused(
        &zip_of(&[(MARKER, MARKER_JSON), ("System/User.ini", USER)]),
        &UnpackError::NotExport,
        "no UnrealTournament.ini",
    );
    let (ok, _) = try_unpack(&zip_of(&[
        (MARKER, MARKER_JSON),
        ("System/UnrealTournament.ini", USER),
    ]));
    assert!(ok.is_ok());
}

#[test]
fn every_entry_an_export_never_has_refuses_the_whole_zip() {
    let pack_bytes = pack(&["Cross"], &[]);
    for (bad, bytes) in [
        ("../Textures/X.utx", pack_bytes.as_slice()),
        ("Textures/../../X.utx", pack_bytes.as_slice()),
        ("/System/UnrealTournament.ini", USER),
        ("C:/System/UnrealTournament.ini", USER),
        ("C:System/UnrealTournament.ini", USER),
        ("System\\UnrealTournament.ini", USER),
        ("Textures\\..\\X.utx", pack_bytes.as_slice()),
        ("system/user.ini", USER),
        ("System/Core.u", b"code".as_slice()),
        ("Textures/X.u", b"code".as_slice()),
        ("Sounds/X.utx", pack_bytes.as_slice()),
        ("Maps/CTF-X.unr", b"map".as_slice()),
        ("System/ACE.ini", USER),
        ("readme.txt", b"hi".as_slice()),
        ("Textures/sub/X.utx", pack_bytes.as_slice()),
        ("Textures/X y.utx", pack_bytes.as_slice()),
        ("Textures/CON.utx", pack_bytes.as_slice()),
        ("System//User.ini", USER),
    ] {
        refused(
            &zip_of(&[
                (MARKER, MARKER_JSON),
                ("System/User.ini", USER),
                (bad, bytes),
            ]),
            &UnpackError::Refused,
            bad,
        );
    }
}

#[test]
fn a_link_or_a_folder_entry_refuses_the_whole_zip() {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file(MARKER, SimpleFileOptions::default()).unwrap();
    w.write_all(MARKER_JSON).unwrap();
    w.start_file("System/User.ini", SimpleFileOptions::default())
        .unwrap();
    w.write_all(USER).unwrap();
    w.add_symlink(
        "Textures/X.utx",
        "/etc/passwd",
        SimpleFileOptions::default(),
    )
    .unwrap();
    refused(
        &w.finish().unwrap().into_inner(),
        &UnpackError::Refused,
        "link",
    );

    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file(MARKER, SimpleFileOptions::default()).unwrap();
    w.write_all(MARKER_JSON).unwrap();
    w.start_file("System/User.ini", SimpleFileOptions::default())
        .unwrap();
    w.write_all(USER).unwrap();
    w.add_directory("Textures/", SimpleFileOptions::default())
        .unwrap();
    refused(
        &w.finish().unwrap().into_inner(),
        &UnpackError::Refused,
        "folder",
    );
}

#[test]
fn too_many_or_too_large_entries_refuse_the_whole_zip() {
    let pack_bytes = pack(&["Cross"], &[]);
    let names: Vec<String> = (0..export::LIMITS.entries)
        .map(|i| format!("Textures/P{i}.utx"))
        .collect();
    let mut files: Vec<(&str, &[u8])> = vec![(MARKER, MARKER_JSON), ("System/User.ini", USER)];
    files.extend(names.iter().map(|n| (n.as_str(), pack_bytes.as_slice())));
    refused(&zip_of(&files), &UnpackError::TooLarge, "too many entries");

    let big = vec![b'a'; usize::try_from(super::read::MAX_FILE_BYTES).unwrap() + 1];
    refused(
        &zip_of(&[(MARKER, MARKER_JSON), ("System/User.ini", &big)]),
        &UnpackError::TooLarge,
        "settings file over 1 MB",
    );
}

// ---- the launcher's own unpack folders ------------------------------------------

#[test]
fn only_folders_with_the_launcher_s_mark_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    fs::create_dir(&base).unwrap();
    // Left over from an earlier run.
    let ours = base.join("0123abcd");
    fs::create_dir_all(ours.join("s.zip/System")).unwrap();
    fs::write(ours.join(MARK), "0123abcd").unwrap();
    // Not marked, marked for another name, or a mark that is a folder.
    let unmarked = base.join("player-folder");
    fs::create_dir_all(unmarked.join("System")).unwrap();
    let wrong = base.join("feedbeef");
    fs::create_dir(&wrong).unwrap();
    fs::write(wrong.join(MARK), "0123abcd").unwrap();
    let odd = base.join("cafe");
    fs::create_dir_all(odd.join(MARK)).unwrap();
    fs::write(base.join("a-file"), "x").unwrap();

    assert_eq!(unpack::sweep(&base).unwrap(), 1);
    assert!(!ours.exists());
    assert!(unmarked.join("System").is_dir());
    assert!(wrong.join(MARK).is_file());
    assert!(odd.join(MARK).is_dir());
    assert!(base.join("a-file").is_file());
    assert!(!unpack::discard(&base, &unmarked.join("System")).unwrap());
    assert!(unmarked.is_dir());
}

#[cfg(unix)]
#[test]
fn a_link_in_the_unpack_folder_is_never_followed() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    fs::create_dir(&base).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join(MARK), "linked").unwrap();
    std::os::unix::fs::symlink(&elsewhere, base.join("linked")).unwrap();
    assert_eq!(unpack::sweep(&base).unwrap(), 0);
    assert!(elsewhere.join(MARK).is_file());

    // A base that is a link is not unpacked into.
    let source = source_install();
    let zip_path = export_to(&source, dir.path(), "s.zip");
    let linked_base = dir.path().join("linked-base");
    std::os::unix::fs::symlink(&elsewhere, &linked_base).unwrap();
    assert!(unpack::unpack(&zip_path, &linked_base).is_err());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
}

// ---- picture settings from an export file -------------------------------------

use super::look::builds::Build;
use super::look::model::{Arch as BuildArch, Platform, Profile, Renderer};

/// A made-up 32-bit Direct3D 11 binary and its MD5 (as `look`'s tests use).
const BIN32: &[u8] = b"a 32-bit D3D11Drv.dll";
const MD5_32: &str = "02cf161ae19755a2231931e25347eedd";
const BIN64: &[u8] = b"a 64-bit D3D11Drv.dll";
const MD5_64: &str = "30ded5588cc94a76e903fa65531573aa";
const KNOWN: &str = "UT v469f - RC7";
const OTHER_KNOWN: &str = "UT v469e - RC2";

fn fake(bytes: &[u8], md5: &'static str, ident: &'static str, profile: Profile) -> Build {
    Build {
        renderer: Renderer::D3d11,
        file: "D3D11DRV.DLL",
        size: bytes.len() as u64,
        md5,
        ident,
        platform: Platform::Windows,
        arch: BuildArch::X86,
        profile,
    }
}

/// `f` with a build table of two known Direct3D 11 builds of different
/// formulas.
fn with_builds<T>(f: impl FnOnce() -> T) -> T {
    super::look::TEST_BUILDS.set(Some(vec![
        fake(BIN32, MD5_32, KNOWN, Profile::Rc7),
        fake(BIN64, MD5_64, OTHER_KNOWN, Profile::Rc7NoClampProof),
    ]));
    let out = f();
    super::look::TEST_BUILDS.set(None);
    out
}

/// [`source_install`] whose game uses Direct3D 11 with a look of its own,
/// next to that renderer's known binary.
fn picture_install() -> Fx {
    let fx = source_install();
    fs::write(
        fx.system().join("UnrealTournament.ini"),
        "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n\
         [WinDrv.WindowsClient]\r\nBrightness=0.700000\r\nUseRawHIDInput=True\r\n\r\n\
         [D3D11Drv.D3D11RenderDevice]\r\nLODBias=0.000000\r\nGammaOffset=0.300000\r\nBloom=True\r\nLightMode=OneXBlending\r\n",
    )
    .unwrap();
    one_renderer(&fx);
    fs::write(fx.system().join("D3D11Drv.dll"), BIN32).unwrap();
    fx
}

fn plan_indexed(old: &Path, target: &Fx, index: &crate::ut99::check::Index) -> Plan {
    let old = read_folder(old, &target.root).unwrap();
    let reserved = Reserved::new([]);
    plan::build(
        &old,
        &Target::load(&target.game()).unwrap(),
        &Context {
            index,
            reserved: Some(&reserved),
        },
    )
}

fn picture_rows(plan: &Plan) -> Vec<plan::Row> {
    plan.preview
        .groups
        .iter()
        .filter(|g| g.group == policy::Group::Picture)
        .flat_map(|g| g.rows.clone())
        .collect()
}

/// Rewrite the marker of the unpacked export at `folder` with `renderers`
/// (a JSON value) in place of what the export wrote.
fn set_renderers(folder: &Path, renderers: Option<serde_json::Value>) {
    let path = folder.join(MARKER);
    let mut marker: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let map = marker.as_object_mut().unwrap();
    match renderers {
        Some(v) => map.insert("renderers".into(), v),
        None => map.remove("renderers"),
    };
    fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
}

#[test]
fn picture_settings_come_over_from_an_export_as_from_the_folder() {
    with_builds(|| {
        let source = picture_install();
        let target = fixture();
        let out = tempfile::tempdir().unwrap();
        let zip_path = export_to(&source, out.path(), "backup.zip");
        let files = entries(&zip_path);
        assert!(files
            .keys()
            .all(|n| !n.to_ascii_lowercase().ends_with(".dll")));
        let marker: serde_json::Value = serde_json::from_slice(&files[MARKER]).unwrap();
        assert_eq!(
            marker["renderers"],
            serde_json::json!({ "D3D11Drv": KNOWN })
        );

        let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();
        let direct = plan_for(&source.game(), &target);
        let from_zip = plan_for(&folder, &target);
        assert!(!picture_rows(&direct).is_empty(), "the fixture has a look");
        // An export file brings only what differs: no unit this install's
        // Direct3D 11 already has the same, no setting this install doesn't
        // have and already reads as that value (in this fixture every entry
        // left out is one this install doesn't have). Every other entry, and
        // everything outside the picture settings, is the folder's.
        let folder_entries: Vec<plan::Entry> = picture_rows(&direct)
            .into_iter()
            .flat_map(|r| r.entries)
            .collect();
        let zip_entries: Vec<plan::Entry> = picture_rows(&from_zip)
            .into_iter()
            .flat_map(|r| r.entries)
            .collect();
        assert!(!zip_entries.is_empty());
        assert!(zip_entries.iter().all(|e| folder_entries.contains(e)));
        for e in &folder_entries {
            assert!(
                zip_entries.contains(e) || e.now.is_none(),
                "{} {}",
                e.section,
                e.key
            );
        }
        let others = |p: &Plan| {
            let mut v = p.preview.clone();
            v.groups.retain(|g| g.group != policy::Group::Picture);
            v
        };
        let mut same = others(&from_zip);
        same.source.clone_from(&direct.preview.source);
        same.digest.clone_from(&direct.preview.digest);
        assert_eq!(same, others(&direct));
    });
}

#[test]
fn a_marker_without_a_build_for_the_renderer_brings_no_picture_settings() {
    with_builds(|| {
        let source = picture_install();
        let target = fixture();
        let out = tempfile::tempdir().unwrap();
        let zip_path = export_to(&source, out.path(), "backup.zip");
        let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();
        let line = super::look::Skip::NoBinary.sentence(super::read::Source::Export);
        for (what, renderers) in [
            ("no renderers", None),
            ("empty label", Some(serde_json::json!({ "D3D11Drv": "" }))),
            ("blank label", Some(serde_json::json!({ "D3D11Drv": "  " }))),
            ("not text", Some(serde_json::json!({ "D3D11Drv": 7 }))),
            ("not a map", Some(serde_json::json!(["D3D11Drv", KNOWN]))),
            (
                "other renderer",
                Some(serde_json::json!({ "VulkanDrv": KNOWN })),
            ),
        ] {
            set_renderers(&folder, renderers);
            let plan = plan_for(&folder, &target);
            assert!(picture_rows(&plan).is_empty(), "{what}");
            assert!(
                plan.preview.kept.iter().any(|k| k == line),
                "{what}: {:?}",
                plan.preview.kept
            );
        }
    });
}

#[test]
fn a_wrong_build_in_the_marker_still_never_writes_a_setting_pg_fixes() {
    with_builds(|| {
        let source = picture_install();
        let target = fixture();
        let out = tempfile::tempdir().unwrap();
        let zip_path = export_to(&source, out.path(), "backup.zip");
        let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();
        // Another known build than the install's: read with its formulas.
        set_renderers(
            &folder,
            Some(serde_json::json!({ "D3D11Drv": OTHER_KNOWN })),
        );
        let mut index = index_of(&target);
        let plan = plan_indexed(&folder, &target, &index);
        let rows = picture_rows(&plan);
        assert!(!rows.is_empty());
        for e in rows.iter().flat_map(|r| &r.entries) {
            assert!(!crate::ut99::force::governs(
                crate::ut99::preset::SettingsFile::UnrealTournament,
                &e.section,
                &e.key
            ));
            assert!(!e.key.eq_ignore_ascii_case("LODBias"), "{}", e.key);
            assert!(
                !e.key.eq_ignore_ascii_case("MaxLogTextureSize"),
                "{}",
                e.key
            );
        }
        // A value PG checks keeps its unit out, whatever the marker says.
        let first = &rows[0];
        let e = &first.entries[0];
        index.checked.push(crate::ut99::check::Checked {
            file: crate::ut99::preset::SettingsFile::UnrealTournament,
            section: e.section.clone(),
            key: e.key.clone(),
            value: String::new(),
            comment: vec![],
            game_default: None,
        });
        let plan = plan_indexed(&folder, &target, &index);
        assert!(picture_rows(&plan).iter().all(|r| r.id != first.id));
        let kept = format!(
            "{} stays as it is here: PG keeps one of its settings fixed.",
            first.label
        );
        assert!(plan.preview.kept.contains(&kept), "{:?}", plan.preview.kept);
    });
}

// ---- wording for a file --------------------------------------------------------

#[test]
fn every_line_of_a_list_from_an_export_names_the_file() {
    with_builds(|| {
        let source = picture_install();
        // A crosshair whose pack is nowhere, and an IG+ file that can't be read.
        let user = fs::read_to_string(source.system().join("User.ini"))
            .unwrap()
            .replace(
                "CrossHairs[1]=Botpack.CHair2",
                "CrossHairs[1]=Nowhere.Cross",
            );
        fs::write(source.system().join("User.ini"), user).unwrap();
        let target = fixture();
        let out = tempfile::tempdir().unwrap();
        let zip_path = export_to(&source, out.path(), "backup.zip");
        let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();
        fs::write(
            folder.join("System/InstaGibPlus.ini"),
            b"[ClientSettings]\r\nbShowFPS=\0True\r\n",
        )
        .unwrap();
        // No build for the renderer: the picture settings stay, and say so.
        set_renderers(&folder, Some(serde_json::json!({ "D3D11Drv": "" })));
        let plan = plan_for(&folder, &target);
        let text = serde_json::to_string(&plan.preview).unwrap();
        assert!(!text.contains("folder you picked"), "{text}");
        assert!(!text.contains("from this install:"), "{text}");
        assert!(
            text.contains("InstaGibPlus.ini in the file you picked is left out"),
            "{text}"
        );
        assert!(
            text.contains("is in neither this install nor the file you picked"),
            "{text}"
        );
        assert!(text.contains("over from this file"), "{text}");

        // The same files picked as a folder say "folder".
        let direct = plan_for(&source.game(), &target);
        let text = serde_json::to_string(&direct.preview).unwrap();
        assert!(
            text.contains("is in neither this install nor the folder you picked"),
            "{text}"
        );
    });
}

// ---- what an export may hold ----------------------------------------------------

/// The size of every entry of the zip at `path` together, and how many.
fn zip_size(path: &Path) -> (u64, usize) {
    let files = entries(path);
    (files.values().map(|b| b.len() as u64).sum(), files.len())
}

#[test]
fn an_export_just_within_the_limits_imports_and_one_just_over_is_refused() {
    let source = source_install();
    let out = tempfile::tempdir().unwrap();
    // The same export, for its size. The marker's time is fixed so both
    // exports are the same size.
    let now = Utc::now();
    let first = out.path().join("first.zip");
    export::export(&source.root, &first, "1.2.3", now, gate()).unwrap();
    let (total, count) = zip_size(&first);

    let exact = export::Limits {
        total,
        entries: count,
        ..export::LIMITS
    };
    let dest = out.path().join("fits.zip");
    export::export_with(&source.root, &dest, ("1.2.3", now), gate(), exact).unwrap();
    let folder = unpack::unpack_with(&dest, &out.path().join("u"), exact).unwrap();
    let target = fixture();
    let plan = plan_for(&folder, &target);
    assert_eq!(plan.packs.len(), 2, "both packs come back");

    let dest = out.path().join("over.zip");
    let err = export::export_with(
        &source.root,
        &dest,
        ("1.2.3", now),
        gate(),
        export::Limits {
            total: total - 1,
            ..exact
        },
    )
    .unwrap_err();
    assert_eq!(err, ExportError::TooLarge);
    assert!(!dest.exists());
    let err = export::export_with(
        &source.root,
        &dest,
        ("1.2.3", now),
        gate(),
        export::Limits {
            entries: count - 1,
            ..exact
        },
    )
    .unwrap_err();
    assert_eq!(err, ExportError::TooMany);
    assert!(!dest.exists());
    // The import side holds the export to the same limits.
    let (result, _) = {
        let base = out.path().join("u2");
        let r = unpack::unpack_with(
            &first,
            &base,
            export::Limits {
                total: total - 1,
                ..exact
            },
        );
        (r, base)
    };
    assert_eq!(result.err(), Some(UnpackError::TooLarge));
}

#[test]
fn a_pack_larger_than_the_import_copies_is_left_out_and_named() {
    let source = source_install();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    let size = |p: &str| fs::metadata(source.game().join(p)).unwrap().len();
    let (big, small) = if size("Sounds/MySounds.uax") > size("Textures/MyXHair.utx") {
        ("Sounds/MySounds.uax", "Textures/MyXHair.utx")
    } else {
        ("Textures/MyXHair.utx", "Sounds/MySounds.uax")
    };
    assert!(size(small) < size(big));
    let limits = export::Limits {
        pack: size(big) - 1,
        ..export::LIMITS
    };
    let done =
        export::export_with(&source.root, &dest, ("1.2.3", Utc::now()), gate(), limits).unwrap();
    assert_eq!(done.left_out, [big]);
    assert!(!entries(&dest).contains_key(big));
    assert!(entries(&dest).contains_key(small));
}

#[test]
fn the_import_refuses_a_zip_over_128_mb_in_all() {
    let chunk = vec![0u8; 15 * 1024 * 1024];
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    w.start_file(MARKER, stored).unwrap();
    w.write_all(MARKER_JSON).unwrap();
    w.start_file("System/UnrealTournament.ini", stored).unwrap();
    w.write_all(USER).unwrap();
    // Nine packs of 15 MB: each within its own limit, 135 MB in all.
    for i in 0..9 {
        w.start_file(format!("Textures/P{i}.utx"), stored).unwrap();
        w.write_all(&chunk).unwrap();
    }
    let bytes = w.finish().unwrap().into_inner();
    let (result, empty) = try_unpack(&bytes);
    assert_eq!(result.err(), Some(UnpackError::TooLarge));
    assert!(empty);
}

// ---- key binds that carry a password -------------------------------------------

#[test]
fn key_binds_holding_a_password_are_left_out_of_the_export() {
    let source = fixture();
    one_renderer(&source);
    let secrets = [
        "hunter2bind",
        "pug123bind",
        "adm1nbind",
        "zz9bind",
        "chatsecretbind",
    ];
    held(&source);
    let user = format!(
        "[Engine.Input]\r\nF5=adminlogin {}\r\nF6=open 1.2.3.4:7777?password={}\r\nF7=Admin  Login {}\r\n\
         Aliases[20]=(Command=\"mutate setpassword {}\",Alias=al)\r\nF8=say gg wp\r\nF9=say my password is {}\r\n\
         Space=Jump\r\nAliases[0]=(Command=\"Button bFire | Fire\",Alias=Fire)\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
        secrets[0], secrets[1], secrets[2], secrets[3], secrets[4]
    );
    fs::write(source.system().join("User.ini"), &user).unwrap();
    let before = tree(&source.root);
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    let done = export::export(&source.root, &dest, "1.2.3", Utc::now(), gate()).unwrap();
    assert_eq!(tree(&source.root), before, "the game folder is unchanged");
    assert_eq!(done.binds, 5);

    let bytes = &entries(&dest)["System/User.ini"];
    let text = String::from_utf8_lossy(bytes);
    for secret in secrets {
        assert!(!text.contains(secret), "{secret}");
    }
    assert_eq!(
        text,
        "[Engine.Input]\r\nF8=say gg wp\r\nSpace=Jump\r\nAliases[0]=(Command=\"Button bFire | Fire\",Alias=Fire)\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nOpacity=10\r\n"
    );
}

// ---- the export passes PG's settings check first ---------------------------------

/// Set `key` = `value` in `section` of the install's `UnrealTournament.ini`
/// (adding the section when it has none).
fn set_game(fx: &Fx, section: &str, key: &str, value: &str) {
    let path = fx.system().join("UnrealTournament.ini");
    let mut doc = crate::ut99::ini::IniDoc::parse(&fs::read(&path).unwrap());
    doc.set(section, key, value).unwrap();
    fs::write(&path, doc.to_bytes()).unwrap();
}

fn refused_export(fx: &Fx, gate: export::Gate<'_>) -> String {
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    fs::write(&dest, b"older").unwrap();
    let before = tree(&fx.root);
    let err = export::export(&fx.root, &dest, "1.2.3", Utc::now(), gate).unwrap_err();
    assert_eq!(tree(&fx.root), before, "the game folder is unchanged");
    assert_eq!(
        fs::read(&dest).unwrap(),
        b"older",
        "nothing written at the name"
    );
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
    err.to_string()
}

fn remove_game(fx: &Fx, section: &str, key: &str) {
    let path = fx.system().join("UnrealTournament.ini");
    let mut doc = crate::ut99::ini::IniDoc::parse(&fs::read(&path).unwrap());
    doc.remove_where(|s, k, _| s.eq_ignore_ascii_case(section) && k.eq_ignore_ascii_case(key));
    fs::write(&path, doc.to_bytes()).unwrap();
}

#[test]
fn a_setting_whose_value_can_t_be_told_refuses_the_export() {
    // Present: passes.
    let source = source_install();
    export::ready(&source.root, gate()).unwrap();

    // Missing, and PG's settings list knows the game reads PG's value
    // without it: passes.
    remove_game(&source, "D3D11Drv.D3D11RenderDevice", "UseVSync");
    let known: Vec<crate::ut99::check::Checked> = PG_CHECKED
        .iter()
        .map(|c| crate::ut99::check::Checked {
            game_default: Some(c.value.clone()),
            ..c.clone()
        })
        .collect();
    let known_gate = export::Gate {
        checked: &known,
        client: crate::ut99::check::Client::Linux,
    };
    export::ready(&source.root, known_gate).unwrap();
    let out = tempfile::tempdir().unwrap();
    export::export(
        &source.root,
        &out.path().join("s.zip"),
        "1.2.3",
        Utc::now(),
        known_gate,
    )
    .unwrap();

    // Missing, and the list doesn't say what the game uses without it:
    // named, refused, nothing written.
    let err = refused_export(&source, gate());
    assert_eq!(
        err,
        "Your settings can't be fully checked, so they can't be exported: 1 setting PG checks is missing from your files, and PG's settings list doesn't say what the game uses without it (Direct3D 11: UseVSync). Restore PG settings under Advanced options puts PG's file back with it; your settings are saved as a backup first. Then click Export to ZIP again."
    );
    assert_eq!(
        export::ready(&source.root, gate()).unwrap_err().to_string(),
        err
    );

    // A setting the launcher keeps at PG's value, missing in a renderer's
    // section where the launcher adds no key: the renderer doesn't read it
    // (MaxLogTextureSize outside Direct3D 9, LODBias in ICBIND) or starts
    // it at PG's value itself (LODBias, 0 in every renderer that has it).
    // PG's own files lack those lines, and the export passes.
    let source = source_install();
    remove_game(&source, "OpenGLDrv.OpenGLRenderDevice", "MaxLogTextureSize");
    remove_game(&source, "D3D11Drv.D3D11RenderDevice", "MaxLogTextureSize");
    remove_game(&source, "ICBINDx11Drv.ICBINDx11RenderDevice", "LODBias");
    remove_game(&source, "D3D11Drv.D3D11RenderDevice", "LODBias");
    export::ready(&source.root, gate()).unwrap();
    let out = tempfile::tempdir().unwrap();
    export::export(
        &source.root,
        &out.path().join("s.zip"),
        "1.2.3",
        Utc::now(),
        gate(),
    )
    .unwrap();

    // No User.ini: refused, not exported without it.
    let source = source_install();
    fs::remove_file(source.system().join("User.ini")).unwrap();
    assert_eq!(
        refused_export(&source, gate()),
        "This install has no User.ini, so your settings can't be checked or exported. Start the game once and close it, so the game writes it, then click Export to ZIP again."
    );
}

/// An install the launcher made from PG's published preset passes the
/// export's check as it stands, and exports into a zip in a temporary
/// folder (the install is only read). Run with
/// `UT99_REAL_INSTALL=<install folder> UT99_SETTINGS_INDEX=<published
/// settings.json> UT99_PRESET_BUILD=<tag> cargo test -p ncp-host --features
/// ut99 a_real_install -- --ignored --nocapture`.
#[test]
#[ignore = "needs a launcher-made install and its build's published settings list"]
fn a_real_install_passes_the_export_check_and_exports() {
    let root = std::path::PathBuf::from(std::env::var("UT99_REAL_INSTALL").unwrap());
    let index = fs::read(std::env::var("UT99_SETTINGS_INDEX").unwrap()).unwrap();
    let tag = std::env::var("UT99_PRESET_BUILD").unwrap();
    let checked = crate::ut99::check::parse_index(&index, &tag, None)
        .unwrap()
        .checked;
    println!("{} checked settings", checked.len());
    let gate = export::Gate {
        checked: &checked,
        client: crate::ut99::check::Client::Windows,
    };
    export::ready(&root, gate).unwrap();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("settings.zip");
    let exported = export::export(&root, &dest, "1.2.3", Utc::now(), gate).unwrap();
    println!(
        "{} files, {} lines left out ({} key binds)",
        exported.files.len(),
        exported.secrets,
        exported.binds
    );
    let names: Vec<String> = entries(&dest).into_keys().collect();
    assert_eq!(names.len(), exported.files.len());
    assert!(names.iter().any(|n| n.ends_with("User.ini")), "{names:?}");
}

#[test]
fn a_flagged_setting_refuses_the_export_until_it_is_pg_s_value() {
    let source = source_install();
    set_game(&source, "D3D11Drv.D3D11RenderDevice", "UseVSync", "True");
    let err = refused_export(&source, gate());
    assert_eq!(
        err,
        "Your settings don't pass PG's settings check, so they can't be exported (1 setting: Direct3D 11: UseVSync). Click Use PG's value in the Settings check. Then click Export to ZIP again."
    );
    set_game(&source, "D3D11Drv.D3D11RenderDevice", "UseVSync", "False");
    let out = tempfile::tempdir().unwrap();
    export_to(&source, out.path(), "s.zip");
}

#[test]
fn a_renderer_not_in_use_is_checked_too_and_one_not_offered_is_not() {
    let source = source_install();
    // Direct3D 11 is in use and clean; OpenGL, offered, has vertical sync on.
    set_game(&source, "OpenGLDrv.OpenGLRenderDevice", "SwapInterval", "1");
    let files = crate::ut99::check::PlayerFiles::load(&source.system()).unwrap();
    assert!(
        crate::ut99::check::check(&PG_CHECKED, &files, crate::ut99::check::Client::Linux)
            .is_empty(),
        "the tab's own check still looks at the renderer in use only"
    );
    let err = refused_export(&source, gate());
    assert!(err.contains("(1 setting: OpenGL: SwapInterval)"), "{err}");
    assert!(err.contains("For a renderer you don't play with, choose it in Video & audio, click Use PG's value in the Settings check, then choose your renderer again."), "{err}");
    set_game(&source, "OpenGLDrv.OpenGLRenderDevice", "SwapInterval", "0");

    // A renderer the tab doesn't offer is never checked, even when the
    // settings list names it.
    let mut list = PG_CHECKED.clone();
    list.push(crate::ut99::check::Checked {
        file: crate::ut99::preset::SettingsFile::UnrealTournament,
        section: "GlideDrv.GlideRenderDevice".into(),
        key: "UseVSync".into(),
        value: "False".into(),
        comment: vec![],
        game_default: None,
    });
    set_game(&source, "GlideDrv.GlideRenderDevice", "UseVSync", "True");
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    export::export(
        &source.root,
        &dest,
        "1.2.3",
        Utc::now(),
        export::Gate {
            checked: &list,
            client: crate::ut99::check::Client::Linux,
        },
    )
    .unwrap();
}

#[test]
fn a_required_setting_off_refuses_the_export_and_is_not_fixed_by_it() {
    let source = source_install();
    set_game(&source, "D3D11Drv.D3D11RenderDevice", "LODBias", "2.000000");
    let err = refused_export(&source, gate());
    assert_eq!(
        err,
        "Your settings don't pass PG's settings check, so they can't be exported (1 setting: Direct3D 11: LODBias). With the game closed, click Check for updates: it sets the settings the launcher keeps at PG's value. Then click Export to ZIP again."
    );
}

/// A setting the launcher keeps at PG's value for low input lag, changed
/// outside the launcher after the last Play, refuses the export; nothing is
/// written to the destination or the game folder ([`refused_export`]).
#[test]
fn a_low_lag_setting_off_refuses_the_export_and_is_not_fixed_by_it() {
    let source = source_install();
    let path = source.system().join("InstaGibPlus.ini");
    let text = fs::read_to_string(&path).unwrap().replace(
        "bEnableLocationOffsetFix=False",
        "bEnableLocationOffsetFix=True",
    );
    fs::write(&path, &text).unwrap();
    let err = refused_export(&source, gate());
    assert_eq!(
        err,
        "Your settings don't pass PG's settings check, so they can't be exported (1 setting: bEnableLocationOffsetFix). With the game closed, click Check for updates: it sets the settings the launcher keeps at PG's value. Then click Export to ZIP again."
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn without_settings_to_check_the_export_is_refused() {
    let source = source_install();
    let err = refused_export(
        &source,
        export::Gate {
            checked: &[],
            client: crate::ut99::check::Client::Linux,
        },
    );
    assert_eq!(err, ExportError::NoCheck.to_string());
}

#[test]
fn the_export_checks_again_what_it_reads_after_the_click() {
    let source = source_install();
    // Clean when the button is clicked.
    export::ready(&source.root, gate()).unwrap();
    // Changed before the export reads the files: refused, nothing written.
    set_game(&source, "D3D11Drv.D3D11RenderDevice", "UseVSync", "True");
    let err = refused_export(&source, gate());
    assert!(err.contains("Direct3D 11: UseVSync"), "{err}");
    // The click-time check says so too.
    assert_eq!(
        export::ready(&source.root, gate()).unwrap_err().to_string(),
        err
    );
}

/// The Borderless fullscreen box never stops an export, ticked or not, and
/// the refusal names ICBIND by its name.
#[test]
fn the_screen_mode_does_not_stop_the_export() {
    use crate::ut99::tune;
    let source = source_install();
    let windows = export::Gate {
        client: crate::ut99::check::Client::Windows,
        ..gate()
    };
    set_game(&source, "WinDrv.WindowsClient", "StartupFullscreen", "True");
    for edits in [
        tune::borderless_edits(2560, 1440).to_vec(),
        tune::fullscreen_edits().to_vec(),
    ] {
        tune::apply_in_build(&source.system(), &edits).unwrap();
        export::ready(&source.root, windows).unwrap();
    }
    let icbind = "ICBINDx11Drv.ICBINDx11RenderDevice";
    let mut list = PG_CHECKED.clone();
    list.push(crate::ut99::check::Checked {
        section: icbind.into(),
        ..list[0].clone()
    });
    set_game(&source, icbind, "UseVSync", "True");
    let err = export::ready(
        &source.root,
        export::Gate {
            checked: &list,
            ..windows
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("(1 setting: ICBIND: UseVSync)"), "{err}");
}

#[test]
fn a_long_refusal_names_the_first_three_and_counts_the_rest() {
    let source = source_install();
    let mut list = PG_CHECKED.clone();
    // Twelve flags (two keys in six renderers; the first two are on the
    // tests' list already), Direct3D 9's required texture size limit and
    // Vulkan's low latency, which their sections lack.
    for key in ["UseVSync", "SwapInterval"] {
        for r in crate::ut99::tune::RENDERERS {
            list.push(crate::ut99::check::Checked {
                file: crate::ut99::preset::SettingsFile::UnrealTournament,
                section: r.id.into(),
                key: key.into(),
                value: "False".into(),
                comment: vec![],
                game_default: None,
            });
            set_game(&source, r.id, key, "True");
        }
    }
    let err = refused_export(
        &source,
        export::Gate {
            checked: &list,
            client: crate::ut99::check::Client::Linux,
        },
    );
    assert!(
        err.starts_with("Your settings don't pass PG's settings check, so they can't be exported (14 settings: Direct3D 11: UseVSync, OpenGL: SwapInterval, ICBIND: UseVSync, and 11 more)."),
        "{err}"
    );
}

#[test]
fn a_negative_lod_bias_is_kept_exported_and_comes_over_from_the_zip() {
    with_builds(|| {
        let source = picture_install();
        set_game(
            &source,
            "D3D11Drv.D3D11RenderDevice",
            "LODBias",
            "-1.000000",
        );
        // The launcher's own rule leaves it alone, and the export's check
        // takes it.
        held(&source);
        let files = crate::ut99::check::PlayerFiles::load(&source.system()).unwrap();
        assert!(crate::ut99::force::fixes(&files)
            .iter()
            .all(|f| f.rule.key != "LODBias"));
        export::ready(&source.root, gate()).unwrap();
        let out = tempfile::tempdir().unwrap();
        let zip_path = export_to(&source, out.path(), "backup.zip");
        let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();

        // Into this install itself: nothing to bring.
        let own = plan_for(&folder, &source);
        assert!(own.preview.rows().all(|r| r.id != super::look::lod::ID));

        // Into another install: every renderer that reads it gets it.
        let target = fixture();
        let plan = plan_for(&folder, &target);
        let lod = plan
            .preview
            .rows()
            .find(|r| r.id == super::look::lod::ID)
            .expect("a texture sharpness row");
        assert!(lod.ticked);
        assert_eq!(lod.entries.len(), 5);
        assert!(lod.entries.iter().all(|e| e.yours == "-1.000000"));
        assert!(lod
            .entries
            .iter()
            .all(|e| !e.section.starts_with("ICBINDx11Drv")));
    });
}

#[test]
fn an_export_from_an_unknown_build_says_so_and_stays_assumed_on_import() {
    with_builds(|| {
        let source = picture_install();
        // A build of Direct3D 11 the table doesn't know.
        fs::write(
            source.system().join("D3D11Drv.dll"),
            b"a newer D3D11Drv.dll",
        )
        .unwrap();
        let out = tempfile::tempdir().unwrap();
        let zip_path = export_to(&source, out.path(), "backup.zip");
        let marker: serde_json::Value =
            serde_json::from_slice(&entries(&zip_path)[MARKER]).unwrap();
        // Never the name of a known build.
        assert_eq!(
            marker["renderers"]["D3D11Drv"],
            super::look::UNKNOWN_WINDOWS
        );
        assert!(![KNOWN, OTHER_KNOWN]
            .iter()
            .any(|k| marker["renderers"]["D3D11Drv"] == *k));
        let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();

        // Into an install with a known build: read as that one, and said.
        let target = fixture();
        fs::write(target.system().join("D3D11Drv.dll"), BIN32).unwrap();
        let old = read_folder(&folder, &target.root).unwrap();
        let found = super::look::prepare_known(&old, &target.game())
            .found
            .unwrap();
        assert_eq!(found.matched, super::look::Matched::Assumed);
        assert_eq!(found.profile, Profile::Rc7);
        let plan = plan_for(&folder, &target);
        assert!(picture_rows(&plan)
            .iter()
            .any(|r| r.id == super::look::TONE));
        let notes: Vec<String> = plan
            .preview
            .groups
            .iter()
            .filter(|g| g.group == policy::Group::Picture)
            .flat_map(|g| g.notes.clone())
            .collect();
        assert!(notes.contains(
            &"The launcher doesn't know this version of Direct3D 11, so it read these settings the way your game here does. Check the picture in the game after importing."
                .to_string()
        ));

        // Into the install it came from: nothing to bring.
        assert!(picture_rows(&plan_for(&folder, &source)).is_empty());
    });
}

#[test]
fn a_marker_naming_a_build_this_launcher_doesn_t_know_is_read_as_the_build_here() {
    with_builds(|| {
        let source = picture_install();
        let out = tempfile::tempdir().unwrap();
        let zip_path = export_to(&source, out.path(), "backup.zip");
        let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();
        let target = fixture();
        fs::write(target.system().join("D3D11Drv.dll"), BIN32).unwrap();
        let line = "The launcher doesn't know this version of Direct3D 11, so it read these settings the way your game here does. Check the picture in the game after importing.".to_string();
        // A newer launcher's build label, and one made up: neither is in
        // this table.
        for label in ["UT v469f - RC9 - 64-bit", "UT v999 - made up"] {
            set_renderers(&folder, Some(serde_json::json!({ "D3D11Drv": label })));
            let old = read_folder(&folder, &target.root).unwrap();
            let found = super::look::prepare_known(&old, &target.game())
                .found
                .unwrap();
            assert_eq!(found.matched, super::look::Matched::Assumed, "{label}");
            // The system and formulas of the build installed here.
            assert_eq!(found.platform, Platform::Windows, "{label}");
            assert_eq!(found.profile, Profile::Rc7, "{label}");
            let plan = plan_for(&folder, &target);
            assert!(
                picture_rows(&plan)
                    .iter()
                    .any(|r| r.id == super::look::TONE),
                "{label}"
            );
            assert!(
                plan.preview
                    .groups
                    .iter()
                    .filter(|g| g.group == policy::Group::Picture)
                    .any(|g| g.notes.contains(&line)),
                "{label}"
            );
            // Into the install it came from: nothing to bring.
            assert!(
                picture_rows(&plan_for(&folder, &source)).is_empty(),
                "{label}"
            );
        }
    });
}
