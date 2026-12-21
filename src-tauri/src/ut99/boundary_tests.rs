//! Each change to the live game folder looks for the game and proves the
//! root right before it is made, after every long step (download, unpack,
//! hashing): here the game is "started", or the root changed, during that
//! step, and nothing in the game folder may change.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ncp_host::ut99::boundary::SlotHeld;
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::switch::game_dir;
use ncp_host::ut99::tune::PcSettings;
use ncp_host::ut99::verified;
use ncp_manifest::Sha256Digest;

/// The install slot of these tests.
pub(super) struct Slot;
impl SlotHeld for Slot {}

pub(super) fn record() -> BuildRecord {
    BuildRecord {
        tag: "v469f-rc7".to_string(),
        arch: ncp_manifest::ut99::Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([1; 32]),
        files: Default::default(),
        hashes: Default::default(),
        options: None,
        preset: None,
        clean_install: false,
        settings_from: None,
        placed: Default::default(),
    }
}

/// An install root holding a game the launcher built, with the player's
/// three settings files.
pub(super) fn installed(dir: &Path) -> PathBuf {
    let root = dir.join("UnrealTournament99");
    let system = game_dir(&root).join("System");
    fs::create_dir_all(&system).unwrap();
    record().save(&game_dir(&root)).unwrap();
    for name in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
        fs::write(system.join(name), format!("[Mine]\r\n{name}=1\r\n")).unwrap();
    }
    root
}

/// Every file under `dir` with its bytes, sorted.
pub(super) fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                out.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

/// The digest of the file at `path`.
pub(super) fn digest_of(path: &Path) -> Sha256Digest {
    match verified::open(path, &Sha256Digest::from_bytes([0; 32])).unwrap() {
        Ok(_) => Sha256Digest::from_bytes([0; 32]),
        Err(actual) => actual,
    }
}

pub(super) fn preset_zip(dir: &Path) -> (PathBuf, Sha256Digest) {
    let path = dir.join("preset.zip");
    let mut w = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (name, bytes) in [
        (
            "System/User.ini",
            &b"[Engine.Input]\r\nW=MoveForward\r\n"[..],
        ),
        ("System/UnrealTournament.ini", b"[Engine.Engine]\r\n"),
        ("System/InstaGibPlus.ini", b"[ClientSettings]\r\n"),
        ("Textures/PGCross.utx", b"utx bytes"),
    ] {
        w.start_file(name, opts).unwrap();
        w.write_all(bytes).unwrap();
    }
    w.finish().unwrap();
    let sha = digest_of(&path);
    (path, sha)
}

/// Whether the root holds the scratch folder of a settings reset: the
/// preset has been unpacked.
fn unpacked(root: &Path) -> bool {
    fs::read_dir(root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".preset-reset")
    })
}

#[test]
fn restore_pg_settings_looks_for_the_game_after_unpacking() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let plan =
        ncp_host::ut99::backup::Plan::new(chrono::Utc::now(), "20261219-120000", &|| 20, None);
    let dir = tempfile::tempdir().unwrap();
    let root = installed(dir.path());
    let (zip, sha) = preset_zip(dir.path());
    let before = snapshot(&game_dir(&root));
    // The game is started while the preset is unpacked.
    let probe = |r: &Path| unpacked(r);
    let err = super::install::reset_installed(
        &root,
        &Slot,
        &probe,
        (&zip, &sha),
        SettingsFile::User,
        &PcSettings::default(),
        Some(&plan),
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert!(err.starts_with("Close Unreal Tournament first"), "{err}");
    assert_eq!(snapshot(&game_dir(&root)), before);
    assert!(!unpacked(&root), "the scratch folder is gone");

    // Closed: the file is replaced after a backup.
    let probe = |_: &Path| false;
    super::install::reset_installed(
        &root,
        &Slot,
        &probe,
        (&zip, &sha),
        SettingsFile::User,
        &PcSettings::default(),
        Some(&plan),
        &mut |_| Ok(()),
    )
    .unwrap();
    let system = game_dir(&root).join("System");
    assert_eq!(
        fs::read(system.join("User.ini")).unwrap(),
        b"[Engine.Input]\r\nW=MoveForward\r\n"
    );
    assert_eq!(
        fs::read(
            ncp_host::ut99::backup::backups_dir(&root).join("20261219-120000/System/User.ini")
        )
        .unwrap(),
        b"[Mine]\r\nUser.ini=1\r\n"
    );
}
