use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;

use ncp_host::convergence_install::{install, installed, restore, ConvergenceError};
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
        voice_service_url: None,
        voice_relay_host: None,
        voice_relay_port: None,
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

    install(game.path(), &package, &entry, true, || Ok(false)).unwrap();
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

    install(game.path(), &package, &entry, true, || Ok(false)).unwrap();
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
        install(game.path(), &package, &entry, false, || Ok(false)),
        Err(ConvergenceError::ConsentRequired)
    ));
    assert!(matches!(
        install(game.path(), &package, &entry, true, || Ok(true)),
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
    install(game.path(), &package, &entry, true, || Ok(false)).unwrap();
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
        install(game.path(), &package, &entry, true, || Ok(false)),
        Err(ConvergenceError::Package(_))
    ));
    assert!(!game.path().join(".ncp-convergence-backup").exists());
    assert_eq!(
        fs::read(vivox_dir(game.path()).join("vivoxsdk_x64.dll")).unwrap(),
        b"factory vivox"
    );
}
