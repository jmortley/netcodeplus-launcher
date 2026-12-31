use super::*;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use base64::Engine as _;
use chrono::{Duration, Utc};
use fips205::slh_dsa_sha2_256s as slh;
use fips205::traits::{SerDes, Signer};
use ncp_manifest::{
    ConvergenceInstallationEvidence, Manifest, ManifestSignatures, Sha256Digest, SlhDsaPublicKey,
    TrustRoot, SUPPORTED_SCHEMA_VERSION,
};
use semver::Version;
use zip::write::SimpleFileOptions;

const FACTORY: &[u8] = b"factory vivox";
const OLD_VERSION: &[u8] = b"approved prior version";
const NEW_VIVOX: &[u8] = b"installed vivox";
const NEW_VERSION: &[u8] = b"installed version";

fn sha(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_hex(&digest(bytes)).unwrap()
}

struct SignedFixture {
    archive: Vec<u8>,
    entry: ConvergenceEntry,
    evidence: ConvergenceInstallationEvidence,
    trust: TrustRoot,
}

fn fixture() -> &'static SignedFixture {
    static FIXTURE: OnceLock<SignedFixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("version.dll", options).unwrap();
        zip.write_all(NEW_VERSION).unwrap();
        zip.start_file("vivoxsdk_x64.dll", options).unwrap();
        zip.write_all(NEW_VIVOX).unwrap();
        let archive = zip.finish().unwrap().into_inner();
        let entry = ConvergenceEntry {
            version: "1.0.0".into(),
            url: "https://example.test/convergence.zip".into(),
            sha256: sha(&archive),
            size_bytes: archive.len() as u64,
            voice_service_url: None,
            voice_relay_host: None,
            voice_relay_port: None,
            version_dll_sha256: sha(NEW_VERSION),
            vivox_dll_sha256: sha(NEW_VIVOX),
            approved_original_vivox_sha256: vec![sha(FACTORY)],
            approved_version_dll_sha256: vec![sha(OLD_VERSION)],
        };
        let now = Utc::now();
        let manifest = Manifest {
            schema_version: SUPPORTED_SCHEMA_VERSION,
            generated_at: now - Duration::minutes(5),
            expires_at: now + Duration::days(7),
            sequence: 1,
            min_launcher_version: Version::parse("0.1.0").unwrap(),
            channels: HashMap::new(),
            launcher: None,
            game_installer: None,
            editor_installer: None,
            openal: None,
            convergence: Some(entry.clone()),
            launcher_linux: None,
            editor_plugins: HashMap::new(),
            anticheat: HashMap::new(),
            announcements: Vec::new(),
        };
        let json = serde_json::to_vec(&manifest).unwrap();
        let keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let minisign =
            minisign_verify::PublicKey::decode(&keys.pk.to_box().unwrap().to_string()).unwrap();
        let (public, secret) = slh::try_keygen_with_rng(&mut rand_core::OsRng).unwrap();
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let trust = TrustRoot {
            minisign,
            slh_dsa: vec![SlhDsaPublicKey::from_base64(&encode(&public.into_bytes())).unwrap()],
        };
        let signatures = ManifestSignatures {
            minisig: minisign::sign(None, &keys.sk, Cursor::new(&json), None, None)
                .unwrap()
                .into_string(),
            slh_dsa: format!(
                "{}\n{}\n",
                ncp_manifest::slh_dsa::ALGORITHM,
                encode(
                    &secret
                        .try_sign_with_rng(
                            &mut rand_core::OsRng,
                            &json,
                            ncp_manifest::slh_dsa::CONTEXT,
                            true
                        )
                        .unwrap()
                )
            ),
        };
        let launcher = Version::parse("1.0.0").unwrap();
        let verified =
            Manifest::load_and_verify(&json, &signatures, &trust, now, &launcher, 0).unwrap();
        let entry = verified.convergence.unwrap();
        let evidence =
            ConvergenceInstallationEvidence::capture(&json, &signatures, &trust, now, &launcher, 0)
                .unwrap();
        SignedFixture {
            archive,
            entry,
            evidence,
            trust,
        }
    })
}

struct Game(PathBuf);
impl Game {
    fn new(with_version: bool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(format!(
                "convergence-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        fs::create_dir(&root).unwrap();
        let game = Self(root);
        fs::create_dir_all(game.version().parent().unwrap()).unwrap();
        fs::create_dir_all(game.vivox().parent().unwrap()).unwrap();
        fs::write(
            game.version()
                .parent()
                .unwrap()
                .join("UE4-Win64-Shipping.exe"),
            b"game",
        )
        .unwrap();
        fs::write(game.vivox(), FACTORY).unwrap();
        if with_version {
            fs::write(game.version(), OLD_VERSION).unwrap();
        }
        fs::write(game.package(), &fixture().archive).unwrap();
        game
    }
    fn version(&self) -> PathBuf {
        self.0
            .join("Engine")
            .join("Binaries")
            .join("Win64")
            .join("version.dll")
    }
    fn vivox(&self) -> PathBuf {
        self.0
            .join("UnrealTournament")
            .join("Plugins")
            .join("NotForLicensees")
            .join("Vivox")
            .join("Binaries")
            .join("Win64")
            .join("vivoxsdk_x64.dll")
    }
    fn package(&self) -> PathBuf {
        self.0.join("package.zip")
    }
    fn backup(&self) -> PathBuf {
        self.0.join(BACKUP)
    }
    fn install(&self) {
        let f = fixture();
        install_with_evidence(
            &self.0,
            &self.package(),
            &f.entry,
            &f.evidence,
            &f.trust,
            true,
            || Ok(false),
        )
        .unwrap();
    }
    fn assert_original(&self, with_version: bool) {
        assert_eq!(fs::read(self.vivox()).unwrap(), FACTORY);
        if with_version {
            assert_eq!(fs::read(self.version()).unwrap(), OLD_VERSION);
        } else {
            assert!(!self.version().exists());
        }
        assert!(!original_path(&self.vivox()).exists());
        assert!(!original_path(&self.version()).exists());
        assert!(!self.backup().exists());
        assert!(!self.0.join(EVIDENCE_RECOVERY).exists());
    }
}
impl Drop for Game {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn evidence_round_trip_and_changed_current_offer() {
    let f = fixture();
    for with_version in [false, true] {
        let game = Game::new(with_version);
        assert!(!installed_current_with_evidence(&game.0, &f.entry, &f.trust).unwrap());
        game.install();
        assert_eq!(fs::read(game.vivox()).unwrap(), NEW_VIVOX);
        assert_eq!(fs::read(game.version()).unwrap(), NEW_VERSION);
        assert_eq!(
            fs::read(game.backup().join(EVIDENCE)).unwrap(),
            f.evidence.to_bytes().unwrap()
        );
        assert!(installed_current_with_evidence(&game.0, &f.entry, &f.trust).unwrap());
        let mut new_offer = f.entry.clone();
        new_offer.version = "2.0.0".into();
        assert!(matches!(
            installed_current_with_evidence(&game.0, &new_offer, &f.trust),
            Err(ConvergenceError::Conflict(_))
        ));
        assert!(restorable_with_evidence(&game.0, &f.trust).unwrap());
        restore_with_evidence(&game.0, &f.trust, || Ok(false)).unwrap();
        game.assert_original(with_version);
        assert!(!installed_current_with_evidence(&game.0, &f.entry, &f.trust).unwrap());
    }
}

#[test]
fn evidence_install_rejects_mismatched_offer_and_untrusted_evidence_without_changes() {
    let f = fixture();
    let game = Game::new(false);
    let mut other = f.entry.clone();
    other.version = "2.0.0".into();
    assert!(matches!(
        install_with_evidence(
            &game.0,
            &game.package(),
            &other,
            &f.evidence,
            &f.trust,
            true,
            || Ok(false)
        ),
        Err(ConvergenceError::Conflict(_))
    ));
    let mut untrusted = f.trust.clone();
    untrusted.slh_dsa.clear();
    assert!(matches!(
        install_with_evidence(
            &game.0,
            &game.package(),
            &f.entry,
            &f.evidence,
            &untrusted,
            true,
            || Ok(false)
        ),
        Err(ConvergenceError::Conflict(_))
    ));
    game.assert_original(false);
}

#[test]
fn evidence_or_backup_tampering_blocks_status_and_restore() {
    let f = fixture();
    for target in [EVIDENCE, ORIGINAL_VIVOX, RECORD] {
        let game = Game::new(false);
        game.install();
        let path = game.backup().join(target);
        let before = fs::read(&path).unwrap();
        fs::write(&path, b"tampered").unwrap();
        assert!(installed_current_with_evidence(&game.0, &f.entry, &f.trust).is_err());
        assert!(restore_with_evidence(&game.0, &f.trust, || Ok(false)).is_err());
        assert_eq!(fs::read(game.vivox()).unwrap(), NEW_VIVOX);
        assert_eq!(fs::read(game.version()).unwrap(), NEW_VERSION);
        assert_eq!(fs::read(&path).unwrap(), b"tampered");
        fs::write(path, before).unwrap();
        restore_with_evidence(&game.0, &f.trust, || Ok(false)).unwrap();
        game.assert_original(false);
    }
}

#[test]
fn unsupported_record_formats_cannot_authorize_status_or_restore() {
    let f = fixture();
    for (with_evidence, rejected) in [(false, 1), (true, 2)] {
        let game = Game::new(false);
        if with_evidence {
            game.install();
        } else {
            install(&game.0, &game.package(), &f.entry, true, || Ok(false)).unwrap();
        }
        let path = game.backup().join(RECORD);
        let original = fs::read(&path).unwrap();
        let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
        record["format"] = rejected.into();
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        if with_evidence {
            assert!(matches!(
                installed_current_with_evidence(&game.0, &f.entry, &f.trust),
                Err(ConvergenceError::Conflict(_))
            ));
            assert!(matches!(
                restore_with_evidence(&game.0, &f.trust, || Ok(false)),
                Err(ConvergenceError::Conflict(_))
            ));
        } else {
            assert!(matches!(
                installed(&game.0, &f.entry),
                Err(ConvergenceError::Conflict(_))
            ));
            assert!(matches!(
                restore(&game.0, &f.entry, || Ok(false)),
                Err(ConvergenceError::Conflict(_))
            ));
        }
        assert_eq!(fs::read(game.vivox()).unwrap(), NEW_VIVOX);
        assert_eq!(fs::read(game.version()).unwrap(), NEW_VERSION);
        fs::write(path, original).unwrap();
        if with_evidence {
            restore_with_evidence(&game.0, &f.trust, || Ok(false)).unwrap();
        } else {
            restore(&game.0, &f.entry, || Ok(false)).unwrap();
        }
        game.assert_original(false);
    }
}

#[test]
fn evidence_install_rolls_back_before_evidence_and_after_vivox() {
    let f = fixture();
    for with_version in [false, true] {
        for before in [true, false] {
            let game = Game::new(with_version);
            let bytes = f.evidence.to_bytes().unwrap();
            let fail = || Err(ConvergenceError::Conflict("injected failure".into()));
            let result = install_transaction(
                &game.0,
                &game.package(),
                &f.entry,
                true,
                || Ok(false),
                Some(&bytes),
                || {
                    if before {
                        assert!(game.backup().join(RECORD).exists());
                        assert!(!game.backup().join(EVIDENCE).exists());
                        assert_eq!(fs::read(game.vivox()).unwrap(), FACTORY);
                        fail()
                    } else {
                        Ok(())
                    }
                },
                || {
                    if before {
                        Ok(())
                    } else {
                        assert_eq!(fs::read(game.backup().join(EVIDENCE)).unwrap(), bytes);
                        assert_eq!(fs::read(game.vivox()).unwrap(), NEW_VIVOX);
                        assert_eq!(
                            fs::read(game.backup().join(ORIGINAL_VIVOX)).unwrap(),
                            FACTORY
                        );
                        if with_version {
                            assert_eq!(fs::read(game.version()).unwrap(), OLD_VERSION);
                        } else {
                            assert!(!game.version().exists());
                        }
                        fail()
                    }
                },
            );
            assert!(
                matches!(result, Err(ConvergenceError::Conflict(ref msg)) if msg == "injected failure")
            );
            game.assert_original(with_version);
        }
    }
}

#[test]
fn evidence_restore_rolls_back_after_vivox_and_can_be_retried() {
    let f = fixture();
    for with_version in [false, true] {
        let game = Game::new(with_version);
        game.install();
        let evidence = fs::read(game.backup().join(EVIDENCE)).unwrap();
        let result = restore_transaction(
            &game.0,
            None,
            Some(&f.trust),
            || Ok(false),
            || {
                assert_eq!(fs::read(game.vivox()).unwrap(), FACTORY);
                assert_eq!(
                    fs::read(game.backup().join(CURRENT_VIVOX)).unwrap(),
                    NEW_VIVOX
                );
                assert_eq!(fs::read(game.version()).unwrap(), NEW_VERSION);
                assert_eq!(fs::read(game.backup().join(EVIDENCE)).unwrap(), evidence);
                Err(ConvergenceError::Conflict("injected failure".into()))
            },
        );
        assert!(
            matches!(result, Err(ConvergenceError::Conflict(ref msg)) if msg == "injected failure")
        );
        assert_eq!(fs::read(game.vivox()).unwrap(), NEW_VIVOX);
        assert_eq!(fs::read(game.version()).unwrap(), NEW_VERSION);
        assert_eq!(fs::read(game.backup().join(EVIDENCE)).unwrap(), evidence);
        assert!(!game.backup().join(CURRENT_VIVOX).exists());
        assert!(installed_current_with_evidence(&game.0, &f.entry, &f.trust).unwrap());
        restore_with_evidence(&game.0, &f.trust, || Ok(false)).unwrap();
        game.assert_original(with_version);
    }
}

#[test]
fn modified_signed_evidence_is_rejected_even_when_record_hash_is_updated() {
    let f = fixture();
    let game = Game::new(false);
    game.install();
    let evidence_path = game.backup().join(EVIDENCE);
    let record_path = game.backup().join(RECORD);
    let mut envelope: serde_json::Value =
        serde_json::from_slice(&fs::read(&evidence_path).unwrap()).unwrap();
    let manifest = envelope["manifest_json"]
        .as_str()
        .unwrap()
        .replace("example.test", "example.invalid");
    envelope["manifest_json"] = manifest.into();
    let evidence = serde_json::to_vec(&envelope).unwrap();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["evidence_sha256"] = digest(&evidence).into();
    fs::write(&evidence_path, evidence).unwrap();
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(matches!(
        installed_current_with_evidence(&game.0, &f.entry, &f.trust),
        Err(ConvergenceError::Conflict(_))
    ));
    assert!(matches!(
        restore_with_evidence(&game.0, &f.trust, || Ok(false)),
        Err(ConvergenceError::Conflict(_))
    ));
    assert_eq!(fs::read(game.vivox()).unwrap(), NEW_VIVOX);
    assert_eq!(fs::read(game.version()).unwrap(), NEW_VERSION);
    assert!(game.backup().join(ORIGINAL_VIVOX).exists());
}

#[test]
fn install_rollback_failure_retains_evidence_and_modified_file() {
    let f = fixture();
    let game = Game::new(false);
    let bytes = f.evidence.to_bytes().unwrap();
    let result = install_transaction(
        &game.0,
        &game.package(),
        &f.entry,
        true,
        || Ok(false),
        Some(&bytes),
        || Ok(()),
        || {
            fs::write(game.vivox(), b"external change").unwrap();
            Err(ConvergenceError::Conflict("injected failure".into()))
        },
    );
    assert!(matches!(result, Err(ConvergenceError::Rollback { .. })));
    assert_eq!(fs::read(game.vivox()).unwrap(), b"external change");
    assert_eq!(fs::read(game.backup().join(EVIDENCE)).unwrap(), bytes);
    assert_eq!(
        fs::read(game.backup().join(ORIGINAL_VIVOX)).unwrap(),
        FACTORY
    );
    assert_eq!(fs::read(original_path(&game.vivox())).unwrap(), FACTORY);
}
