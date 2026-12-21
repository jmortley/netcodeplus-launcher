//! Integration tests for [`ncp_manifest::ut99::Ut99Manifest`]: verification
//! and build selection.
//!
//! The UT99 manifest carries the same two signatures as the UT4 one, checked
//! by the same code: minisign (Ed25519, pre-hashed) and SLH-DSA-SHA2-256s with
//! the launcher's context string. Both must pass before the JSON is parsed.

use std::io::Cursor;

use chrono::{DateTime, Duration, Utc};
use fips205::slh_dsa_sha2_256s as slh;
use fips205::traits::{SerDes, Signer};
use minisign::{sign, KeyPair, PublicKeyBox, SignatureBox};
use minisign_verify::PublicKey;
use ncp_manifest::ut99::{Arch, Artifact, BaseGame, Build, Ut99Manifest, UT99_SCHEMA_VERSION};
use ncp_manifest::{slh_dsa, Error, ManifestSignatures, Sha256Digest, SlhDsaPublicKey, TrustRoot};
use semver::Version;

// ---------- helpers --------------------------------------------------

struct TestKeys {
    keypair: KeyPair,
    slh_secret: slh::PrivateKey,
    trust: TrustRoot,
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn fresh_slh_keys() -> (SlhDsaPublicKey, slh::PrivateKey) {
    let (public, secret) =
        slh::try_keygen_with_rng(&mut rand_core::OsRng).expect("slh-dsa keygen should not fail");
    let public = SlhDsaPublicKey::from_base64(&base64(&public.into_bytes())).unwrap();
    (public, secret)
}

fn fresh_keys() -> TestKeys {
    let kp = KeyPair::generate_unencrypted_keypair().expect("keypair generation should not fail");
    let pk_box: PublicKeyBox = kp.pk.to_box().expect("pk to box");
    let minisign =
        PublicKey::decode(&pk_box.to_string()).expect("pubkey roundtrip should not fail");
    let (slh_public, slh_secret) = fresh_slh_keys();
    TestKeys {
        keypair: kp,
        slh_secret,
        trust: TrustRoot {
            minisign,
            slh_dsa: vec![slh_public],
        },
    }
}

fn minisign_blob(data: &[u8], keys: &TestKeys) -> String {
    let sig_box: SignatureBox = sign(None, &keys.keypair.sk, Cursor::new(data), None, None)
        .expect("signing should not fail");
    sig_box.into_string()
}

fn slh_blob(data: &[u8], secret: &slh::PrivateKey) -> String {
    let sig = secret
        .try_sign_with_rng(&mut rand_core::OsRng, data, slh_dsa::CONTEXT, true)
        .expect("slh-dsa signing should not fail");
    format!("{}\n{}\n", slh_dsa::ALGORITHM, base64(&sig))
}

/// Both signatures, as a correct publish carries them.
fn sign_blob(data: &[u8], keys: &TestKeys) -> ManifestSignatures {
    ManifestSignatures {
        minisig: minisign_blob(data, keys),
        slh_dsa: slh_blob(data, &keys.slh_secret),
    }
}

fn current_launcher() -> Version {
    Version::parse("1.0.0").expect("static version literal parses")
}

fn artifact(name: &str, fill: u8) -> Artifact {
    Artifact {
        url: format!("https://example.test/{name}"),
        sha256: Sha256Digest::from_bytes([fill; 32]),
        size_bytes: 1_000 + u64::from(fill),
    }
}

/// The shape of the real thing: a final release that only exists in 32-bit and
/// a release candidate that ships both.
fn sample_manifest(now: DateTime<Utc>) -> Ut99Manifest {
    Ut99Manifest {
        schema_version: UT99_SCHEMA_VERSION,
        generated_at: now - Duration::minutes(5),
        expires_at: now + Duration::days(30),
        sequence: 1,
        min_launcher_version: Version::parse("0.1.0").unwrap(),
        base_game: BaseGame {
            urls: vec![
                "https://mirror-a.example.test/UT_GOTY_CD1.ISO".to_string(),
                "https://mirror-b.example.test/UT_GOTY_CD1.ISO".to_string(),
            ],
            sha256: Sha256Digest::from_bytes([9; 32]),
            size_bytes: 649_633_792,
        },
        stable: Build {
            tag: "v469e".to_string(),
            windows_amd64: None,
            windows_x86: Some(artifact("469e-x86.zip", 1)),
            preset: None,
            preset_settings: None,
            windows_amd64_tree: None,
            windows_x86_tree: None,
        },
        testing: Some(Build {
            tag: "v469f-rc7".to_string(),
            windows_amd64: Some(artifact("469f-amd64.zip", 2)),
            windows_x86: Some(artifact("469f-x86.zip", 3)),
            preset: None,
            preset_settings: None,
            windows_amd64_tree: None,
            windows_x86_tree: None,
        }),
        vc_redist_amd64: None,
        vc_runtime_files_amd64: None,
        help: None,
        content: None,
    }
}

fn verify(manifest: &Ut99Manifest, now: DateTime<Utc>) -> Result<Ut99Manifest, Error> {
    let keys = fresh_keys();
    let json = serde_json::to_vec(manifest).unwrap();
    let sig = sign_blob(&json, &keys);
    Ut99Manifest::load_and_verify(&json, &sig, &keys.trust, now, &current_launcher(), 0)
}

// ---------- verification ---------------------------------------------

#[test]
fn valid_manifest_round_trips() {
    let now = Utc::now();
    let manifest = sample_manifest(now);
    assert_eq!(verify(&manifest, now).expect("should verify"), manifest);
}

#[test]
fn tampered_bytes_are_rejected_before_parsing() {
    let now = Utc::now();
    let keys = fresh_keys();
    let json = serde_json::to_vec(&sample_manifest(now)).unwrap();
    let sig = sign_blob(&json, &keys);
    // Not even JSON any more: the signature check must reject it first.
    let tampered = b"not json at all";
    let err =
        Ut99Manifest::load_and_verify(tampered, &sig, &keys.trust, now, &current_launcher(), 0)
            .unwrap_err();
    assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
}

#[test]
fn a_manifest_signed_by_another_key_is_rejected() {
    // The UT4 key must not be able to publish UT99 content, nor the reverse:
    // each manifest verifies only against its own key.
    let now = Utc::now();
    let (ours, theirs) = (fresh_keys(), fresh_keys());
    let json = serde_json::to_vec(&sample_manifest(now)).unwrap();
    let sig = sign_blob(&json, &theirs);
    let err = Ut99Manifest::load_and_verify(&json, &sig, &ours.trust, now, &current_launcher(), 0)
        .unwrap_err();
    assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
}

#[test]
fn expired_manifest_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.expires_at = now;
    assert!(matches!(verify(&manifest, now), Err(Error::Expired { .. })));
}

#[test]
fn unsupported_schema_version_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.schema_version = UT99_SCHEMA_VERSION + 1;
    assert!(matches!(
        verify(&manifest, now),
        Err(Error::SchemaVersionUnsupported { .. })
    ));
}

#[test]
fn manifest_needing_a_newer_launcher_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.min_launcher_version = Version::parse("9.0.0").unwrap();
    assert!(matches!(
        verify(&manifest, now),
        Err(Error::LauncherTooOld { .. })
    ));
}

#[test]
fn replayed_older_sequence_is_rejected_and_equal_is_accepted() {
    let now = Utc::now();
    let keys = fresh_keys();
    let mut manifest = sample_manifest(now);
    manifest.sequence = 4;
    let json = serde_json::to_vec(&manifest).unwrap();
    let sig = sign_blob(&json, &keys);
    let load = |floor| {
        Ut99Manifest::load_and_verify(&json, &sig, &keys.trust, now, &current_launcher(), floor)
    };
    assert!(load(4).is_ok());
    assert!(matches!(
        load(5),
        Err(Error::SequenceTooOld { got: 4, minimum: 5 })
    ));
}

#[test]
fn plain_http_download_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.testing.as_mut().unwrap().windows_amd64 = Some(Artifact {
        url: "http://example.test/469f-amd64.zip".to_string(),
        ..artifact("x", 2)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "testing.windows_amd64"),
        "got {err:?}"
    );

    let mut manifest = sample_manifest(now);
    manifest.base_game.urls[1] = "http://mirror-b.example.test/UT_GOTY_CD1.ISO".to_string();
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "base_game"),
        "got {err:?}"
    );
}

#[test]
fn base_game_without_a_mirror_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.base_game.urls.clear();
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::NoArtifact { what } if what == "base_game"),
        "got {err:?}"
    );
}

#[test]
fn build_without_any_archive_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.stable.windows_x86 = None;
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::NoArtifact { what } if what == "stable"),
        "got {err:?}"
    );
}

/// A testing build with the stable build's tag: the launcher looks builds up
/// by tag (stable first), so both entries must name the same files.
fn same_tag_as_stable(now: DateTime<Utc>) -> Ut99Manifest {
    let mut manifest = sample_manifest(now);
    manifest.stable = Build {
        tag: "v469f-rc8".to_string(),
        windows_amd64: Some(artifact("469f-amd64.zip", 2)),
        windows_x86: Some(artifact("469f-x86.zip", 3)),
        preset: Some(artifact("preset.zip", 4)),
        preset_settings: Some(artifact("settings.json", 5)),
        windows_amd64_tree: Some(artifact("tree-amd64.json", 6)),
        windows_x86_tree: Some(artifact("tree-x86.json", 7)),
    };
    manifest.testing = Some(manifest.stable.clone());
    manifest
}

fn assert_ambiguous(manifest: &Ut99Manifest, now: DateTime<Utc>, context: &str) {
    let err = verify(manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::AmbiguousBuild { tag } if tag == "v469f-rc8"),
        "{context}: got {err:?}"
    );
}

#[test]
fn one_tag_under_both_channels_with_the_same_files_is_accepted() {
    let now = Utc::now();
    let manifest = same_tag_as_stable(now);
    assert_eq!(verify(&manifest, now).unwrap(), manifest);
    // The same archive from another mirror is the same archive.
    let mut mirrored = same_tag_as_stable(now);
    let testing = mirrored.testing.as_mut().unwrap();
    testing.windows_amd64.as_mut().unwrap().url =
        "https://mirror.example.test/469f-amd64.zip".into();
    assert_eq!(verify(&mirrored, now).unwrap(), mirrored);
}

#[test]
fn different_tags_with_different_files_are_accepted() {
    let now = Utc::now();
    let mut manifest = same_tag_as_stable(now);
    let testing = manifest.testing.as_mut().unwrap();
    testing.tag = "v469f-rc9".to_string();
    testing.windows_amd64 = Some(artifact("469f-rc9-amd64.zip", 20));
    testing.windows_amd64_tree = None;
    assert_eq!(verify(&manifest, now).unwrap(), manifest);
}

#[test]
fn one_tag_under_both_channels_with_another_archive_is_refused() {
    let now = Utc::now();
    let mut manifest = same_tag_as_stable(now);
    manifest.testing.as_mut().unwrap().windows_amd64 = Some(artifact("other-amd64.zip", 20));
    assert_ambiguous(&manifest, now, "another 64-bit archive");
    let mut manifest = same_tag_as_stable(now);
    manifest.testing.as_mut().unwrap().windows_x86 = None;
    assert_ambiguous(&manifest, now, "no 32-bit archive in testing");
    let mut manifest = same_tag_as_stable(now);
    manifest
        .testing
        .as_mut()
        .unwrap()
        .windows_x86
        .as_mut()
        .unwrap()
        .size_bytes += 1;
    assert_ambiguous(&manifest, now, "another size");
}

#[test]
fn one_tag_under_both_channels_with_another_file_list_is_refused() {
    let now = Utc::now();
    let mut manifest = same_tag_as_stable(now);
    manifest.stable.windows_amd64_tree = None;
    assert_ambiguous(&manifest, now, "stable without the file list");
    let mut manifest = same_tag_as_stable(now);
    manifest.testing.as_mut().unwrap().windows_x86_tree = Some(artifact("tree-x86.json", 21));
    assert_ambiguous(&manifest, now, "another file list digest");
    let mut manifest = same_tag_as_stable(now);
    manifest
        .testing
        .as_mut()
        .unwrap()
        .windows_x86_tree
        .as_mut()
        .unwrap()
        .url = "https://example.test/elsewhere.json".into();
    assert_ambiguous(&manifest, now, "the file list elsewhere");
}

#[test]
fn one_tag_under_both_channels_with_another_preset_is_refused() {
    let now = Utc::now();
    let mut manifest = same_tag_as_stable(now);
    manifest.testing.as_mut().unwrap().preset = Some(artifact("preset.zip", 22));
    assert_ambiguous(&manifest, now, "another preset");
    let mut manifest = same_tag_as_stable(now);
    manifest.testing.as_mut().unwrap().preset_settings = None;
    assert_ambiguous(&manifest, now, "no settings index in testing");
}

#[test]
fn manifest_without_testing_and_with_unknown_fields_parses() {
    // A later launcher may add blocks (mods, announcements) and architectures;
    // this one must keep reading the manifest and ignore what it does not know.
    let now = Utc::now();
    let keys = fresh_keys();
    let mut value = serde_json::to_value(sample_manifest(now)).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("testing");
    object.insert("mods".to_string(), serde_json::json!({"aimtrainer": {}}));
    object["stable"]["linux_amd64"] = serde_json::json!({"url": "https://example.test/x"});
    let json = serde_json::to_vec(&value).unwrap();
    let sig = sign_blob(&json, &keys);
    let loaded =
        Ut99Manifest::load_and_verify(&json, &sig, &keys.trust, now, &current_launcher(), 0)
            .expect("should verify");
    assert_eq!(loaded.testing, None);
    assert_eq!(loaded.stable.tag, "v469e");
}

#[test]
fn manifest_without_the_runtime_installer_has_none() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("vc_redist_amd64").is_none());
    assert_eq!(
        verify(&sample_manifest(now), now).unwrap().vc_redist_amd64,
        None
    );
}

#[test]
fn manifest_with_the_runtime_installer_carries_it() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.vc_redist_amd64 = Some(artifact("VC_redist.x64.exe", 4));
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(
        loaded.vc_redist_amd64,
        Some(artifact("VC_redist.x64.exe", 4))
    );
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        json["vc_redist_amd64"]["url"],
        "https://example.test/VC_redist.x64.exe"
    );
}

#[test]
fn runtime_installer_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.vc_redist_amd64 = Some(Artifact {
        url: "http://example.test/VC_redist.x64.exe".to_string(),
        ..artifact("x", 4)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "vc_redist_amd64"),
        "got {err:?}"
    );
}

#[test]
fn runtime_files_zip_parses_and_its_absence_too() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("vc_runtime_files_amd64").is_none());
    assert_eq!(
        verify(&sample_manifest(now), now)
            .unwrap()
            .vc_runtime_files_amd64,
        None
    );

    let mut manifest = sample_manifest(now);
    manifest.vc_runtime_files_amd64 = Some(artifact("vc-runtime-14.44.35211-amd64.zip", 5));
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(
        loaded.vc_runtime_files_amd64,
        Some(artifact("vc-runtime-14.44.35211-amd64.zip", 5))
    );
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        json["vc_runtime_files_amd64"]["sha256"],
        Sha256Digest::from_bytes([5; 32]).to_string()
    );
}

#[test]
fn runtime_files_zip_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.vc_runtime_files_amd64 = Some(Artifact {
        url: "http://example.test/vc-runtime.zip".to_string(),
        ..artifact("x", 5)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "vc_runtime_files_amd64"),
        "got {err:?}"
    );
}

/// A field a launcher does not know yet is ignored, so a manifest that names
/// something new still works for launchers released before it.
#[test]
fn a_field_this_launcher_does_not_know_is_ignored() {
    let now = Utc::now();
    let mut json = serde_json::to_value(sample_manifest(now)).unwrap();
    json["something_added_later"] = serde_json::json!({ "url": "https://example.test/x" });
    let bytes = serde_json::to_vec(&json).unwrap();
    let keys = fresh_keys();
    let sig = sign_blob(&bytes, &keys);
    let loaded =
        Ut99Manifest::load_and_verify(&bytes, &sig, &keys.trust, now, &current_launcher(), 0)
            .expect("should verify");
    assert_eq!(loaded, sample_manifest(now));
}

#[test]
fn manifest_without_a_preset_has_none() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json["stable"].get("preset").is_none());
    let loaded = verify(&sample_manifest(now), now).unwrap();
    assert_eq!(loaded.stable.preset, None);
    assert_eq!(loaded.testing.unwrap().preset, None);
}

#[test]
fn manifest_with_a_preset_carries_it_per_build() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    let preset = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/preset/v469f-rc7/0505050505050505.zip".to_string(),
        ..artifact("preset", 5)
    };
    manifest.testing.as_mut().unwrap().preset = Some(preset.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.stable.preset, None);
    assert_eq!(
        loaded.testing.as_ref().unwrap().preset,
        Some(preset.clone())
    );
    // The same preset serves both architectures of the build.
    for allow_64bit in [true, false] {
        let chosen = loaded.select_build(true, allow_64bit).unwrap();
        assert_eq!(chosen.build.preset.as_ref(), Some(&preset));
    }
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["testing"]["preset"]["url"], preset.url.as_str());
    assert_eq!(json["testing"]["preset"]["size_bytes"], 1_005);
}

#[test]
fn preset_digest_in_upper_case_hex_is_accepted() {
    let now = Utc::now();
    let keys = fresh_keys();
    let mut value = serde_json::to_value(sample_manifest(now)).unwrap();
    value["stable"]["preset"] = serde_json::json!({
        "url": "https://launcher.ut.banko.gg/ut99/preset/v469e/ABCDEF0123456789.zip",
        "sha256": "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789",
        "size_bytes": 4096
    });
    let json = serde_json::to_vec(&value).unwrap();
    let sig = sign_blob(&json, &keys);
    let loaded =
        Ut99Manifest::load_and_verify(&json, &sig, &keys.trust, now, &current_launcher(), 0)
            .expect("should verify");
    let preset = loaded.stable.preset.unwrap();
    assert_eq!(
        preset.sha256.to_string(),
        "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
    );
    assert_eq!(preset.size_bytes, 4096);
}

#[test]
fn preset_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.stable.preset = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/preset/v469e/x.zip".to_string(),
        ..artifact("x", 5)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "stable.preset"),
        "got {err:?}"
    );
}

#[test]
fn manifest_with_a_settings_index_carries_it_per_build() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    let index = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/preset/v469f-rc7/0606060606060606.settings.json"
            .to_string(),
        ..artifact("index", 6)
    };
    manifest.testing.as_mut().unwrap().preset_settings = Some(index.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.stable.preset_settings, None);
    assert_eq!(
        loaded
            .build_by_tag("v469f-rc7")
            .and_then(|b| b.preset_settings.as_ref()),
        Some(&index)
    );
    assert_eq!(loaded.build_by_tag("v469e").unwrap().tag, "v469e");
    assert_eq!(loaded.build_by_tag("v469f-rc8"), None);
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        json["testing"]["preset_settings"]["url"],
        index.url.as_str()
    );
    assert!(json["stable"].get("preset_settings").is_none());
}

#[test]
fn settings_index_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.testing.as_mut().unwrap().preset_settings = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/preset/v469f-rc7/x.settings.json".to_string(),
        ..artifact("x", 6)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "testing.preset_settings"),
        "got {err:?}"
    );
}

#[test]
fn help_parses_and_its_absence_too() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("help").is_none());
    assert_eq!(verify(&sample_manifest(now), now).unwrap().help, None);

    let mut manifest = sample_manifest(now);
    let help = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/help/0606060606060606.html".to_string(),
        ..artifact("help", 6)
    };
    manifest.help = Some(help.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.help, Some(help.clone()));
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["help"]["url"], help.url.as_str());
    assert_eq!(json["help"]["size_bytes"], 1_006);
}

#[test]
fn help_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.help = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/help/x.html".to_string(),
        ..artifact("x", 6)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "help"),
        "got {err:?}"
    );
}

#[test]
fn content_parses_and_its_absence_too() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("content").is_none());
    assert_eq!(verify(&sample_manifest(now), now).unwrap().content, None);

    let mut manifest = sample_manifest(now);
    let content = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/content/index/0707070707070707.json".to_string(),
        ..artifact("content", 7)
    };
    manifest.content = Some(content.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.content, Some(content.clone()));
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["content"]["url"], content.url.as_str());
}

#[test]
fn content_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.content = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/content/index/x.json".to_string(),
        ..artifact("x", 7)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "content"),
        "got {err:?}"
    );
}

#[test]
fn tree_lists_parse_per_build_and_architecture_and_their_absence_too() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json["testing"].get("windows_amd64_tree").is_none());
    let loaded = verify(&sample_manifest(now), now).unwrap();
    assert_eq!(loaded.testing.unwrap().tree(Arch::WindowsAmd64), None);

    let mut manifest = sample_manifest(now);
    let tree = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/tree/v469f-rc7/windows_amd64/0808080808080808.json"
            .to_string(),
        ..artifact("tree", 8)
    };
    manifest.testing.as_mut().unwrap().windows_amd64_tree = Some(tree.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    let testing = loaded.build_by_tag("v469f-rc7").unwrap();
    assert_eq!(testing.tree(Arch::WindowsAmd64), Some(&tree));
    assert_eq!(testing.tree(Arch::WindowsX86), None);
    assert_eq!(loaded.stable.tree(Arch::WindowsX86), None);
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        json["testing"]["windows_amd64_tree"]["url"],
        tree.url.as_str()
    );
}

#[test]
fn tree_list_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.stable.windows_x86_tree = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/tree/v469e/windows_x86/x.json".to_string(),
        ..artifact("x", 8)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "stable.windows_x86_tree"),
        "got {err:?}"
    );
}

#[test]
fn the_patch_offered_is_found_only_by_its_tag_architecture_and_digest() {
    let manifest = sample_manifest(Utc::now());
    let rc7 = artifact("469f-amd64.zip", 2);
    assert_eq!(
        manifest.patch_offered("v469f-rc7", Arch::WindowsAmd64, &rc7.sha256),
        Some(&rc7)
    );
    // Another architecture, another tag or another digest is not it.
    assert_eq!(
        manifest.patch_offered("v469f-rc7", Arch::WindowsX86, &rc7.sha256),
        None
    );
    assert_eq!(
        manifest.patch_offered("v469e", Arch::WindowsAmd64, &rc7.sha256),
        None
    );
    assert_eq!(
        manifest.patch_offered(
            "v469f-rc7",
            Arch::WindowsAmd64,
            &Sha256Digest::from_bytes([7; 32])
        ),
        None
    );
}

// ---------- build selection ------------------------------------------

#[test]
fn testing_on_a_64bit_machine_gets_the_64bit_candidate() {
    let manifest = sample_manifest(Utc::now());
    let chosen = manifest.select_build(true, true).unwrap();
    assert_eq!(chosen.build.tag, "v469f-rc7");
    assert_eq!(chosen.arch, Arch::WindowsAmd64);
    assert_eq!(chosen.artifact.url, "https://example.test/469f-amd64.zip");
}

#[test]
fn testing_without_64bit_falls_back_to_the_32bit_candidate() {
    let manifest = sample_manifest(Utc::now());
    let chosen = manifest.select_build(true, false).unwrap();
    assert_eq!(chosen.build.tag, "v469f-rc7");
    assert_eq!(chosen.arch, Arch::WindowsX86);
}

#[test]
fn stable_that_only_ships_32bit_is_installed_on_a_64bit_machine() {
    let manifest = sample_manifest(Utc::now());
    let chosen = manifest.select_build(false, true).unwrap();
    assert_eq!(chosen.build.tag, "v469e");
    assert_eq!(chosen.arch, Arch::WindowsX86);
}

#[test]
fn testing_choice_gets_stable_when_no_candidate_is_published() {
    let mut manifest = sample_manifest(Utc::now());
    manifest.testing = None;
    let chosen = manifest.select_build(true, true).unwrap();
    assert_eq!(chosen.build.tag, "v469e");
}

#[test]
fn a_64bit_only_release_offers_nothing_to_a_32bit_only_machine() {
    let mut manifest = sample_manifest(Utc::now());
    manifest.testing.as_mut().unwrap().windows_x86 = None;
    assert_eq!(manifest.select_build(true, false), None);
}

// ---------- both signatures are required ------------------------------

/// Verify `json` with `sigs` against `trust`, expecting failure.
fn rejected(json: &[u8], sigs: &ManifestSignatures, trust: &TrustRoot) -> Error {
    Ut99Manifest::load_and_verify(json, sigs, trust, Utc::now(), &current_launcher(), 0)
        .unwrap_err()
}

/// The sample manifest, both its signatures and the keys that made them.
fn signed_sample() -> (TestKeys, Vec<u8>, ManifestSignatures) {
    let keys = fresh_keys();
    let json = serde_json::to_vec(&sample_manifest(Utc::now())).unwrap();
    let sigs = sign_blob(&json, &keys);
    (keys, json, sigs)
}

#[test]
fn a_valid_ed25519_signature_with_the_slh_dsa_one_missing_is_refused() {
    let (keys, json, good) = signed_sample();
    for missing in ["", "\n", "\r\n"] {
        let sigs = ManifestSignatures {
            slh_dsa: missing.to_string(),
            ..good.clone()
        };
        let err = rejected(&json, &sigs, &keys.trust);
        assert!(
            matches!(err, Error::SlhDsaSignatureMalformed(_)),
            "{missing:?}: {err:?}"
        );
    }
}

#[test]
fn a_valid_ed25519_signature_with_a_malformed_slh_dsa_one_is_refused() {
    let (keys, json, good) = signed_sample();
    let encoded = good.slh_dsa.lines().nth(1).unwrap().to_string();
    let tag = slh_dsa::ALGORITHM;
    for bad in [
        encoded.clone(),                                       // no algorithm line
        format!("{tag}\n"),                                    // no signature
        format!("{tag}\n{}\n", &encoded[..encoded.len() / 2]), // truncated
        format!("{tag}\nnot base64!\n"),
        format!("{tag}\n{encoded}\n{encoded}\n"), // trailing content
        good.minisig.clone(),                     // the other signature's file
    ] {
        let sigs = ManifestSignatures {
            slh_dsa: bad.clone(),
            ..good.clone()
        };
        let err = rejected(&json, &sigs, &keys.trust);
        assert!(
            matches!(err, Error::SlhDsaSignatureMalformed(_)),
            "{:?}: {err:?}",
            &bad[..bad.len().min(40)]
        );
    }
}

#[test]
fn a_valid_ed25519_signature_with_an_slh_dsa_one_by_another_key_is_refused() {
    let (keys, json, good) = signed_sample();
    let (_, stranger) = fresh_slh_keys();
    let sigs = ManifestSignatures {
        slh_dsa: slh_blob(&json, &stranger),
        ..good
    };
    let err = rejected(&json, &sigs, &keys.trust);
    assert!(matches!(err, Error::SlhDsaSignatureInvalid), "{err:?}");
}

#[test]
fn a_valid_slh_dsa_signature_with_the_ed25519_one_missing_is_refused() {
    let (keys, json, good) = signed_sample();
    for missing in ["", "\n", "\r\n"] {
        let sigs = ManifestSignatures {
            minisig: missing.to_string(),
            ..good.clone()
        };
        let err = rejected(&json, &sigs, &keys.trust);
        assert!(
            matches!(err, Error::SignatureMalformed(_)),
            "{missing:?}: {err:?}"
        );
    }
}

#[test]
fn a_valid_slh_dsa_signature_with_a_malformed_ed25519_one_is_refused() {
    let (keys, json, good) = signed_sample();
    // untrusted comment, signature, trusted comment, global signature
    let lines: Vec<&str> = good.minisig.lines().collect();
    assert_eq!(lines.len(), 4, "{:?}", good.minisig);
    let half = &lines[1][..lines[1].len() / 2];
    for bad in [
        format!("{}\n{}\n", lines[0], lines[1]), // no trusted comment
        format!("{}\n{half}\n{}\n{}\n", lines[0], lines[2], lines[3]), // truncated
        format!("{}\n{}\ncomment: x\n{}\n", lines[0], lines[1], lines[3]), // not a trusted comment
        "not a minisign signature".to_string(),
        good.slh_dsa.clone(), // the other signature's file
    ] {
        let sigs = ManifestSignatures {
            minisig: bad.clone(),
            ..good.clone()
        };
        let err = rejected(&json, &sigs, &keys.trust);
        assert!(
            matches!(err, Error::SignatureMalformed(_)),
            "{:?}: {err:?}",
            &bad[..bad.len().min(40)]
        );
    }
}

#[test]
fn a_valid_slh_dsa_signature_with_an_ed25519_one_by_another_key_is_refused() {
    let (keys, json, good) = signed_sample();
    let sigs = ManifestSignatures {
        minisig: minisign_blob(&json, &fresh_keys()),
        ..good
    };
    let err = rejected(&json, &sigs, &keys.trust);
    assert!(matches!(err, Error::SignatureInvalid), "{err:?}");
}

#[test]
fn a_changed_trusted_comment_is_refused() {
    // The trusted comment is signed too (minisign's global signature). The
    // line break keeps the match off "untrusted comment: ", which holds the
    // same text.
    let (keys, json, good) = signed_sample();
    let changed = good
        .minisig
        .replacen("\ntrusted comment: ", "\ntrusted comment: changed ", 1);
    assert_ne!(changed, good.minisig);
    let sigs = ManifestSignatures {
        minisig: changed,
        ..good
    };
    let err = rejected(&json, &sigs, &keys.trust);
    assert!(matches!(err, Error::SignatureInvalid), "{err:?}");
}

#[test]
fn each_signature_valid_but_over_different_bytes_is_refused() {
    // Two real manifests by the same keys; the pair mixes one signature of
    // each. Whichever document is presented, one of its signatures is for the
    // other, and that one must fail.
    let keys = fresh_keys();
    let now = Utc::now();
    let first = serde_json::to_vec(&sample_manifest(now)).unwrap();
    let mut next = sample_manifest(now);
    next.sequence += 1;
    let second = serde_json::to_vec(&next).unwrap();
    let mixed = ManifestSignatures {
        minisig: minisign_blob(&first, &keys),
        slh_dsa: slh_blob(&second, &keys.slh_secret),
    };

    let err = rejected(&first, &mixed, &keys.trust);
    assert!(matches!(err, Error::SlhDsaSignatureInvalid), "{err:?}");
    let err = rejected(&second, &mixed, &keys.trust);
    assert!(matches!(err, Error::SignatureInvalid), "{err:?}");
}

// ---------- signed by FragMath's publish script ------------------------

/// A manifest signed the way FragMath's publish script signs the real one:
/// `minisign -S` with an Ed25519 key, and OpenSSL for the SLH-DSA signature.
/// The helpers above sign with other libraries, so this checked-in fixture is
/// what proves the two sides agree on algorithms, context string and file
/// formats. Made with throwaway keys whose secret halves were deleted.
/// `manifest.json.legacy.minisig` is a legacy (not pre-hashed) signature of the
/// same bytes by the same Ed25519 key.
mod publisher_fixture {
    use super::*;

    const MANIFEST: &[u8] = include_bytes!("fixtures/ut99-signed-by-publisher/manifest.json");
    const MINISIG: &str = include_str!("fixtures/ut99-signed-by-publisher/manifest.json.minisig");
    const LEGACY_MINISIG: &str =
        include_str!("fixtures/ut99-signed-by-publisher/manifest.json.legacy.minisig");
    const SLH_DSA: &str = include_str!("fixtures/ut99-signed-by-publisher/manifest.json.slhdsa");
    const MINISIGN_PUB: &str = include_str!("fixtures/ut99-signed-by-publisher/minisign.pub");
    const SLH_DSA_PUB: &str = include_str!("fixtures/ut99-signed-by-publisher/slhdsa.pub");

    fn fixture_trust() -> TrustRoot {
        TrustRoot {
            minisign: PublicKey::decode(MINISIGN_PUB).expect("fixture minisign key parses"),
            slh_dsa: vec![SlhDsaPublicKey::from_base64(SLH_DSA_PUB.trim())
                .expect("fixture SLH-DSA key parses")],
        }
    }

    fn fixture_signatures() -> ManifestSignatures {
        ManifestSignatures {
            minisig: MINISIG.to_string(),
            slh_dsa: SLH_DSA.to_string(),
        }
    }

    fn load(
        json: &[u8],
        sigs: &ManifestSignatures,
        trust: &TrustRoot,
    ) -> Result<Ut99Manifest, Error> {
        // Inside the fixture's validity window, so the test does not age out,
        // and the launcher version the fixture asks for.
        let now = "2026-12-20T00:00:00Z".parse().unwrap();
        Ut99Manifest::load_and_verify(json, sigs, trust, now, &Version::new(1, 9, 1), 0)
    }

    #[test]
    fn a_manifest_signed_by_the_publish_script_verifies() {
        let manifest =
            load(MANIFEST, &fixture_signatures(), &fixture_trust()).expect("should verify");
        assert_eq!(manifest.sequence, 12);
        assert_eq!(manifest.stable.tag, "v469f-rc7");
        assert!(manifest.help.is_some());
        assert_eq!(manifest.content.expect("names content").size_bytes, 87_792);
    }

    #[test]
    fn one_changed_byte_is_refused() {
        let mut tampered = MANIFEST.to_vec();
        let at = tampered.iter().position(|&b| b == b'9').unwrap();
        tampered[at] = b'8';
        let err = load(&tampered, &fixture_signatures(), &fixture_trust()).unwrap_err();
        assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
    }

    #[test]
    fn a_legacy_ed25519_signature_by_the_right_key_is_refused() {
        let sigs = ManifestSignatures {
            minisig: LEGACY_MINISIG.to_string(),
            ..fixture_signatures()
        };
        let err = load(MANIFEST, &sigs, &fixture_trust()).unwrap_err();
        assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
    }

    #[test]
    fn neither_fixture_key_is_enough_alone() {
        let mut other_slh_dsa = fixture_trust();
        other_slh_dsa.slh_dsa = vec![fresh_slh_keys().0];
        let err = load(MANIFEST, &fixture_signatures(), &other_slh_dsa).unwrap_err();
        assert!(matches!(err, Error::SlhDsaSignatureInvalid), "got {err:?}");

        let other_minisign = TrustRoot {
            minisign: fresh_keys().trust.minisign,
            ..fixture_trust()
        };
        let err = load(MANIFEST, &fixture_signatures(), &other_minisign).unwrap_err();
        assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
    }
}
