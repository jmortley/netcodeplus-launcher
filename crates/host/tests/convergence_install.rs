use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;

use ncp_host::convergence_install::{
    install, installed, restore, ConvergenceError, ADJACENT_BACKUP_MISMATCH_MARKER,
};
use ncp_manifest::{ConvergenceEntry, Sha256Digest};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

fn digest(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_hex(&format!("{:x}", Sha256::digest(bytes))).unwrap()
}

fn write_package(path: &Path, version: &[u8], vivox: &[u8]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("version.dll", options).unwrap();
    writer.write_all(version).unwrap();
    writer.start_file("vivoxsdk_x64.dll", options).unwrap();
    writer.write_all(vivox).unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    fs::write(path, &bytes).unwrap();
    bytes
}

fn game_tree() -> TempDir {
    let root = TempDir::new().unwrap();
    let binaries = root.path().join("Engine/Binaries/Win64");
    let vivox = root
        .path()
        .join("UnrealTournament/Plugins/NotForLicensees/Vivox/Binaries/Win64");
    fs::create_dir_all(&binaries).unwrap();
    fs::create_dir_all(&vivox).unwrap();
    fs::write(binaries.join("UE4-Win64-Shipping.exe"), b"test game").unwrap();
    fs::write(vivox.join("vivoxsdk_x64.dll"), b"factory vivox").unwrap();
    root
}

fn entry(root: &Path, approved_versions: Vec<Sha256Digest>) -> ConvergenceEntry {
    let version = b"Convergence version dll";
    let vivox = b"Convergence Vivox dll";
    let archive = write_package(&root.join("package.zip"), version, vivox);
    ConvergenceEntry {
        version: "1.0.0".into(),
        url: "https://example.invalid/convergence.zip".into(),
        sha256: digest(&archive),
        size_bytes: archive.len() as u64,
        version_dll_sha256: digest(version),
        vivox_dll_sha256: digest(vivox),
        approved_original_vivox_sha256: vec![digest(b"factory vivox")],
        approved_version_dll_sha256: approved_versions,
    }
}

fn binaries(root: &Path) -> std::path::PathBuf {
    root.join("Engine/Binaries/Win64")
}

fn vivox_dir(root: &Path) -> std::path::PathBuf {
    root.join("UnrealTournament/Plugins/NotForLicensees/Vivox/Binaries/Win64")
}

#[test]
fn install_and_restore_returns_original_files_and_removes_new_version_dll() {
    let game = game_tree();
    let entry = entry(game.path(), Vec::new());
    let package = game.path().join("package.zip");

    install(game.path(), &package, &entry, true, false, || Ok(false)).unwrap();
    assert!(installed(game.path(), &entry).unwrap());
    assert_eq!(
        fs::read(binaries(game.path()).join("version.dll")).unwrap(),
        b"Convergence version dll"
    );
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"Convergence Vivox dll"
    );

    restore(game.path(), &entry, || Ok(false)).unwrap();
    assert!(!installed(game.path(), &entry).unwrap());
    assert!(!binaries(game.path()).join("version.dll").exists());
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"factory vivox"
    );
    assert!(!game.path().join(".ncp-convergence-backup").exists());
}

#[test]
fn install_preserves_and_restores_an_allowlisted_existing_version_dll() {
    let game = game_tree();
    let previous_version = b"previous approved version dll";
    fs::write(binaries(game.path()).join("version.dll"), previous_version).unwrap();
    let entry = entry(game.path(), vec![digest(previous_version)]);
    let package = game.path().join("package.zip");

    install(game.path(), &package, &entry, true, false, || Ok(false)).unwrap();
    restore(game.path(), &entry, || Ok(false)).unwrap();

    assert_eq!(
        fs::read(binaries(game.path()).join("version.dll")).unwrap(),
        previous_version
    );
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"factory vivox"
    );
}

#[test]
fn declined_consent_and_running_game_do_not_change_game_files() {
    let game = game_tree();
    let entry = entry(game.path(), Vec::new());
    let package = game.path().join("package.zip");

    assert!(matches!(
        install(game.path(), &package, &entry, false, false, || Ok(false)),
        Err(ConvergenceError::ConsentRequired)
    ));
    assert!(matches!(
        install(game.path(), &package, &entry, true, false, || Ok(true)),
        Err(ConvergenceError::GameRunning)
    ));
    assert!(!binaries(game.path()).join("version.dll").exists());
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"factory vivox"
    );
    assert!(!game.path().join(".ncp-convergence-backup").exists());
}

#[test]
fn restore_refuses_modified_installed_dll_and_retains_backup() {
    let game = game_tree();
    let entry = entry(game.path(), Vec::new());
    let package = game.path().join("package.zip");
    install(game.path(), &package, &entry, true, false, || Ok(false)).unwrap();
    fs::write(
        binaries(game.path()).join("version.dll"),
        b"modified after installation",
    )
    .unwrap();

    assert!(matches!(
        restore(game.path(), &entry, || Ok(false)),
        Err(ConvergenceError::Conflict(_))
    ));
    assert!(game.path().join(".ncp-convergence-backup").exists());
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"Convergence Vivox dll"
    );
}

#[test]
fn invalid_archive_does_not_create_backup_or_replace_game_files() {
    let game = game_tree();
    let entry = entry(game.path(), Vec::new());
    let package = game.path().join("package.zip");
    fs::write(&package, b"not the signed package").unwrap();

    assert!(matches!(
        install(game.path(), &package, &entry, true, false, || Ok(false)),
        Err(ConvergenceError::Package(_))
    ));
    assert!(!game.path().join(".ncp-convergence-backup").exists());
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"factory vivox"
    );
}

#[test]
fn install_reuses_an_adjacent_backup_matching_the_approved_allowlist() {
    // A different approved build happens to be the one already backed up
    // next to the live DLL (e.g. a prior, still-signed Convergence version).
    // Installing a new approved version must reuse it rather than refuse the
    // whole install, since the backup is still known-good.
    let game = game_tree();
    let entry = entry(game.path(), Vec::new());
    let package = game.path().join("package.zip");
    let previously_approved_original = b"an older approved factory vivox";
    fs::write(
        format!(
            "{}.original",
            vivox_dir(game.path()).join("vivoxsdk_x64.dll").display()
        ),
        previously_approved_original,
    )
    .unwrap();
    let mut entry = entry;
    entry
        .approved_original_vivox_sha256
        .push(digest(previously_approved_original));

    install(game.path(), &package, &entry, true, false, || Ok(false)).unwrap();
    assert!(installed(game.path(), &entry).unwrap());

    restore(game.path(), &entry, || Ok(false)).unwrap();
    // The live file is restored from the launcher's own internal backup copy
    // (always an exact match for this install), independent of whatever the
    // reused adjacent backup happened to contain.
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"factory vivox"
    );
    // The adjacent backup is itself an approved artifact, so a successful
    // restore clears it along with the rest of the backup state rather than
    // leaving it behind as stale recovery material.
    assert!(!Path::new(&format!(
        "{}.original",
        vivox_dir(game.path()).join("vivoxsdk_x64.dll").display()
    ))
    .exists());
}

#[test]
fn install_reports_a_mismatched_adjacent_backup_without_resolving_it() {
    let game = game_tree();
    let entry = entry(game.path(), Vec::new());
    let package = game.path().join("package.zip");
    fs::write(
        format!(
            "{}.original",
            vivox_dir(game.path()).join("vivoxsdk_x64.dll").display()
        ),
        b"some unrelated file that happens to sit next to the DLL",
    )
    .unwrap();

    let result = install(game.path(), &package, &entry, true, false, || Ok(false));
    match result {
        Err(ConvergenceError::Conflict(message)) => {
            assert!(message.contains(ADJACENT_BACKUP_MISMATCH_MARKER));
        }
        other => panic!("expected a reported adjacent-backup mismatch, got {other:?}"),
    }
    assert!(!game.path().join(".ncp-convergence-backup").exists());
    assert!(!binaries(game.path()).join("version.dll").exists());
}

#[test]
fn install_quarantines_a_mismatched_adjacent_backup_once_resolution_is_requested() {
    let game = game_tree();
    let entry = entry(game.path(), Vec::new());
    let package = game.path().join("package.zip");
    let adjacent = format!(
        "{}.original",
        vivox_dir(game.path()).join("vivoxsdk_x64.dll").display()
    );
    let stale_contents = b"some unrelated file that happens to sit next to the DLL";
    fs::write(&adjacent, stale_contents).unwrap();

    install(game.path(), &package, &entry, true, true, || Ok(false)).unwrap();
    assert!(installed(game.path(), &entry).unwrap());
    // The mismatched file is preserved under a quarantine name rather than
    // silently deleted, and a fresh backup of the real original now exists.
    assert_eq!(fs::read(&adjacent).unwrap(), b"factory vivox");
    let quarantine_hash = digest(stale_contents).to_string();
    assert_eq!(
        fs::read(format!("{adjacent}.previous-{quarantine_hash}")).unwrap(),
        stale_contents
    );

    restore(game.path(), &entry, || Ok(false)).unwrap();
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"factory vivox"
    );
}
