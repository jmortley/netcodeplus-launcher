//! [`SeasonRelease::load_and_verify`]: signatures, replay and the format.
//!
//! Every key here is made for the test that uses it. No publisher secrets are used.

use std::io::Cursor;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use fips205::slh_dsa_sha2_256s as slh;
use fips205::traits::{SerDes, Signer};
use minisign::KeyPair;
use minisign_verify::PublicKey;
use ncp_manifest::season::{Accepted, ProfileMigration, SeasonError, SeasonRelease, Target};
use ncp_manifest::{slh_dsa, Error, ManifestSignatures, SlhDsaPublicKey, TrustRoot};
use semver::Version;
use serde_json::{json, Value};

/// The samples the publisher's documentation shows.
const SAMPLE: &str = include_str!("fixtures/season-v1.json");
const PACKAGES: &str = include_str!("fixtures/season-v2.json");
const PATCH: &str = include_str!("fixtures/season-v3.json");
const CHANNEL: &str = "elim-s6";

struct Keys {
    minisign: KeyPair,
    slh: slh::PrivateKey,
    trust: TrustRoot,
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn fresh_keys() -> Keys {
    let pair = KeyPair::generate_unencrypted_keypair().expect("a key pair");
    let public = pair.pk.to_box().expect("a public key").to_string();
    let (slh_public, slh) = slh::try_keygen_with_rng(&mut rand_core::OsRng).expect("a key pair");
    Keys {
        minisign: pair,
        slh,
        trust: TrustRoot {
            minisign: PublicKey::decode(&public).expect("the public key reads back"),
            slh_dsa: vec![SlhDsaPublicKey::from_base64(&base64(&slh_public.into_bytes())).unwrap()],
        },
    }
}

/// One set of keys for the tests about the contents: making them takes a while.
fn keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(fresh_keys)
}

fn sign(bytes: &[u8], keys: &Keys) -> ManifestSignatures {
    let slh = keys
        .slh
        .try_sign_with_rng(&mut rand_core::OsRng, bytes, slh_dsa::CONTEXT, true)
        .expect("a signature");
    ManifestSignatures {
        minisig: minisign::sign(None, &keys.minisign.sk, Cursor::new(bytes), None, None)
            .expect("a signature")
            .into_string(),
        slh_dsa: format!("{}\n{}\n", slh_dsa::ALGORITHM, base64(&slh)),
    }
}

fn now() -> DateTime<Utc> {
    "2027-01-10T00:00:00Z".parse().unwrap()
}

fn load(
    bytes: &[u8],
    signatures: &ManifestSignatures,
    trust: &TrustRoot,
    accepted: Option<&Accepted>,
) -> Result<SeasonRelease, SeasonError> {
    let version = Version::new(2, 2, 0);
    SeasonRelease::load_and_verify(bytes, signatures, trust, CHANNEL, now(), &version, accepted)
}

/// `document`, correctly signed.
fn accept(document: &str, accepted: Option<&Accepted>) -> Result<SeasonRelease, SeasonError> {
    let bytes = document.as_bytes();
    load(bytes, &sign(bytes, keys()), &keys().trust, accepted)
}

/// The sample with `change` made to it.
fn changed(change: impl FnOnce(&mut Value)) -> String {
    let mut document: Value = serde_json::from_str(SAMPLE).unwrap();
    change(&mut document);
    document.to_string()
}

type Change = Box<dyn Fn(&mut Value)>;

#[test]
fn the_documented_sample_is_accepted() {
    let release = accept(SAMPLE, None).expect("the sample is valid");
    assert_eq!(release.manifest.channel, CHANNEL);
    assert_eq!(release.manifest.build_id, "s6-2027.01.04-1");
    assert_eq!(release.accepted().sequence, 1);
    let sizes: Vec<_> = release
        .objects()
        .into_iter()
        .map(|(_, size)| size)
        .collect();
    // More than fits in 32 bits.
    assert_eq!(sizes, [92_274_688, 6_442_450_944, 157_286_400]);
}

#[test]
fn both_signatures_over_the_exact_bytes_are_needed() {
    let keys = keys();
    let bytes = SAMPLE.as_bytes();
    let good = sign(bytes, keys);
    assert!(load(bytes, &good, &keys.trust, None).is_ok());

    let with = |minisig: &str, slh_dsa: &str| ManifestSignatures {
        minisig: minisig.into(),
        slh_dsa: slh_dsa.into(),
    };
    let other = fresh_keys();
    let foreign = sign(bytes, &other);
    for (what, signatures) in [
        ("no minisign", with("", &good.slh_dsa)),
        ("no SLH-DSA", with(&good.minisig, "")),
        (
            "another minisign key",
            with(&foreign.minisig, &good.slh_dsa),
        ),
        ("another SLH-DSA key", with(&good.minisig, &foreign.slh_dsa)),
        ("swapped", with(&good.slh_dsa, &good.minisig)),
        ("garbage", with("minisign", "slh-dsa-sha2-256s\nAAAA\n")),
    ] {
        let refused = load(bytes, &signatures, &keys.trust, None);
        assert!(matches!(refused, Err(SeasonError::Manifest(_))), "{what}");
    }

    // The same document with one space more is another document.
    let mut longer = bytes.to_vec();
    longer.push(b' ');
    assert!(load(&longer, &good, &keys.trust, None).is_err());

    // A build without an SLH-DSA key trusts nothing.
    let half = TrustRoot {
        minisign: keys.trust.minisign.clone(),
        slh_dsa: Vec::new(),
    };
    assert!(load(bytes, &good, &half, None).is_err());
}

#[test]
fn nothing_is_parsed_before_both_signatures_hold() {
    let keys = keys();
    let broken = b"{ not json";
    let signed = sign(broken, keys);
    // Correctly signed: now the parser may see it.
    let parsed = load(broken, &signed, &keys.trust, None);
    assert!(matches!(parsed, Err(SeasonError::Manifest(Error::Json(_)))));
    // With either signature bad it is a signature error, not a parse error.
    let other = sign(b"something else", keys);
    for signatures in [
        ManifestSignatures {
            minisig: other.minisig.clone(),
            slh_dsa: signed.slh_dsa.clone(),
        },
        ManifestSignatures {
            minisig: signed.minisig.clone(),
            slh_dsa: other.slh_dsa.clone(),
        },
    ] {
        let refused = load(broken, &signatures, &keys.trust, None);
        assert!(matches!(
            refused,
            Err(SeasonError::Manifest(
                Error::SignatureInvalid | Error::SlhDsaSignatureInvalid
            ))
        ));
    }
}

#[test]
fn an_older_or_reused_sequence_is_refused_and_the_same_bytes_are_not() {
    let numbered = |n: u64, build: &str| {
        changed(|d| {
            d["sequence"] = json!(n);
            d["build_id"] = json!(build);
        })
    };
    let first = accept(&numbered(7, "a"), None).unwrap().accepted();
    assert!(accept(&numbered(7, "a"), Some(&first)).is_ok());
    assert!(accept(&numbered(8, "a"), Some(&first)).is_ok());
    assert!(matches!(
        accept(&numbered(7, "b"), Some(&first)),
        Err(SeasonError::SequenceReused)
    ));
    assert!(matches!(
        accept(&numbered(6, "a"), Some(&first)),
        Err(SeasonError::Manifest(Error::SequenceTooOld { .. }))
    ));
}

#[test]
fn shared_publishers_do_not_make_the_two_manifests_interchangeable() {
    let keys = keys();
    let update = |bytes: &[u8], signatures: &ManifestSignatures| {
        ncp_manifest::Manifest::load_and_verify(
            bytes,
            signatures,
            &keys.trust,
            now(),
            &Version::new(2, 2, 0),
            0,
        )
    };
    let ordinary = br#"{
        "schema_version": 1,
        "sequence": 7,
        "generated_at": "2027-01-04T18:00:00Z",
        "expires_at": "2027-04-30T00:00:00Z",
        "min_launcher_version": "2.0.1",
        "channels": {"stable": {"paks": {}}}
    }"#;
    let proof = sign(ordinary, keys);
    update(ordinary, &proof).expect("a valid launcher update");
    assert!(matches!(
        load(ordinary, &proof, &keys.trust, None),
        Err(SeasonError::Manifest(Error::Json(_)))
    ));

    for bytes in [SAMPLE.as_bytes(), PACKAGES.as_bytes(), PATCH.as_bytes()] {
        let proof = sign(bytes, keys);
        load(bytes, &proof, &keys.trust, None).expect("a valid season release");
        assert!(matches!(update(bytes, &proof), Err(Error::Json(_))));
    }
}

#[test]
fn a_release_for_something_else_is_refused() {
    for (field, value) in [
        ("purpose", json!("ut4-launcher-update")),
        ("purpose", json!("UT4-SEASON-CLIENT")),
        ("channel", json!("elim-s7")),
        ("channel", json!("elim-s6 ")),
    ] {
        let refused = accept(&changed(|d| d[field] = value.clone()), None);
        assert!(
            matches!(refused, Err(SeasonError::NotForThis)),
            "{field} {value}"
        );
    }
}

#[test]
fn an_expired_or_too_new_release_is_refused() {
    let refused = |field: &str, value: Value| match accept(&changed(|d| d[field] = value), None)
        .unwrap_err()
    {
        SeasonError::Manifest(e) => e,
        other => panic!("{other}"),
    };
    assert!(matches!(
        refused("expires_at", json!("2027-01-10T00:00:00Z")),
        Error::Expired { .. }
    ));
    assert!(matches!(
        refused("min_launcher_version", json!("2.2.1")),
        Error::LauncherTooOld { .. }
    ));
    // Told apart from a broken document even with fields this one lacks.
    let newer = changed(|d| {
        d["schema_version"] = json!(4);
        d["something_new"] = json!({});
    });
    assert!(matches!(
        accept(&newer, None),
        Err(SeasonError::Manifest(Error::SchemaVersionUnsupported {
            got: 4,
            ..
        }))
    ));
}

#[test]
fn a_field_of_the_wrong_kind_or_an_unknown_one_is_refused() {
    let digest = "ab".repeat(32);
    let changes: Vec<(&str, Change)> = vec![
        ("a command", Box::new(|d| d["launch"] = json!("-log"))),
        (
            "an address",
            Box::new(|d| d["files"][0]["url"] = json!("https://x.test/")),
        ),
        (
            "arguments",
            Box::new(|d| d["files"][0]["args"] = json!(["x"])),
        ),
        (
            "no digest",
            Box::new(|d| {
                d["files"][0].as_object_mut().unwrap().remove("sha256");
            }),
        ),
        (
            "no size",
            Box::new(|d| {
                d["files"][0].as_object_mut().unwrap().remove("size_bytes");
            }),
        ),
        (
            "upper case digest",
            Box::new(move |d| {
                d["files"][0]["sha256"] = json!(digest.to_uppercase());
            }),
        ),
        (
            "short digest",
            Box::new(|d| d["files"][0]["sha256"] = json!("ab")),
        ),
        (
            "negative size",
            Box::new(|d| d["files"][0]["size_bytes"] = json!(-1)),
        ),
        (
            "fractional size",
            Box::new(|d| d["files"][0]["size_bytes"] = json!(1.5)),
        ),
        (
            "size as text",
            Box::new(|d| d["files"][0]["size_bytes"] = json!("1")),
        ),
        (
            "a time without a zone",
            Box::new(|d| d["expires_at"] = json!("2027-04-30T00:00:00")),
        ),
        (
            "compatibility as text",
            Box::new(|d| d["compatibility"] = json!("600")),
        ),
    ];
    for (what, change) in changes {
        let refused = accept(&changed(change), None);
        assert!(
            matches!(refused, Err(SeasonError::Manifest(Error::Json(_)))),
            "{what}: {refused:?}"
        );
    }
    // A field given twice, and anything after the document.
    let twice = SAMPLE.replacen("\"sequence\": 1", "\"sequence\": 1, \"sequence\": 9", 1);
    assert!(accept(&twice, None).is_err());
    assert!(accept(&format!("{SAMPLE}{SAMPLE}"), None).is_err());
}

#[test]
fn contents_that_break_a_rule_are_refused() {
    let digest = |fill: &str| fill.repeat(32);
    let file = |path: &str, fill: &str, size: u64| json!({ "path": path, "sha256": digest(fill), "size_bytes": size });
    let files = |files: Vec<Value>| changed(|d| d["files"] = json!(files));
    for (what, document) in [
        ("no files", files(vec![])),
        (
            "two sizes",
            files(vec![file("a", "11", 5), file("b", "11", 6)]),
        ),
        (
            "one path twice",
            files(vec![file("a", "11", 5), file("a", "11", 5)]),
        ),
        (
            "case",
            files(vec![file("a/B", "11", 5), file("a/b", "22", 5)]),
        ),
        ("up", files(vec![file("../a", "11", 5)])),
        ("backslash", files(vec![file("a\\b", "11", 5)])),
        ("drive", files(vec![file("C:/a", "11", 5)])),
        ("device", files(vec![file("a/NUL", "11", 5)])),
        ("short name", files(vec![file("PROGRA~1/a", "11", 5)])),
        (
            "too large",
            files(vec![file("a", "11", u64::MAX), file("b", "22", 2)]),
        ),
        ("sequence 0", changed(|d| d["sequence"] = json!(0))),
        ("build name", changed(|d| d["build_id"] = json!("-log s6"))),
        (
            "map set name",
            changed(|d| d["map_set"] = json!("a?game=x")),
        ),
        (
            "backwards",
            changed(|d| d["generated_at"] = json!("2027-05-01T00:00:00Z")),
        ),
    ] {
        let refused = accept(&document, None);
        assert!(
            matches!(refused, Err(SeasonError::Refused(_))),
            "{what}: {refused:?}"
        );
    }
}

#[test]
fn two_files_with_the_same_bytes_are_one_download() {
    let document = changed(|d| {
        let mut again = d["files"][1].clone();
        again["path"] = json!("Engine/copy.pak");
        d["files"].as_array_mut().unwrap().push(again);
    });
    let release = accept(&document, None).unwrap();
    assert_eq!(release.manifest.files.len(), 4);
    assert_eq!(release.objects().len(), 3);
}

#[test]
fn an_error_never_repeats_the_document() {
    let marker = "s6-private-marker";
    for document in [
        changed(|d| d["files"][0]["sha256"] = json!(marker)),
        changed(|d| d[marker] = json!(1)),
        changed(|d| d["channel"] = json!(marker)),
        changed(|d| d["files"][0]["path"] = json!(format!("../{marker}"))),
    ] {
        let refused = accept(&document, None).unwrap_err();
        assert!(!refused.to_string().contains(marker), "{refused}");
    }
}

// ---- Version 2: a game for each system ---------------------------------------

const WINDOWS: &str = "windows-x86_64";
const LINUX: &str = "linux-x86_64";

/// The version 2 sample with `change` made to it.
fn repacked(change: impl FnOnce(&mut Value)) -> String {
    let mut document: Value = serde_json::from_str(PACKAGES).unwrap();
    change(&mut document);
    document.to_string()
}

/// The sample with one file more for `target`, and the sizes to go with it.
fn with_file(target: &str, path: &str) -> String {
    repacked(|d| {
        let package = &mut d["targets"][target];
        let file = json!({ "path": path, "content_sha256": "bc".repeat(32), "unpacked_bytes": 10 });
        package["files"].as_array_mut().unwrap().push(file);
        for (size, more) in [("unpacked_size_bytes", 10), ("size_bytes", 1024)] {
            package[size] = json!(package[size].as_u64().unwrap() + more);
        }
    })
}

/// What the server gives links for, found the way the server finds it: every
/// object anywhere in the document with both names.
fn pinned(value: &Value, found: &mut Vec<(String, u64)>) {
    match value {
        Value::Object(fields) => {
            if let (Some(digest), Some(size)) = (fields.get("sha256"), fields.get("size_bytes")) {
                found.push((digest.as_str().unwrap().into(), size.as_u64().unwrap()));
            }
            fields.values().for_each(|value| pinned(value, found));
        }
        Value::Array(values) => values.iter().for_each(|value| pinned(value, found)),
        _ => {}
    }
}

#[test]
fn the_documented_packages_are_accepted() {
    let release = accept(PACKAGES, None).expect("the sample is valid");
    let install = release.manifest.install.as_ref().expect("packages");
    assert_eq!(install.profile_version, 329);
    assert_eq!(install.targets.len(), 2);
    for (target, files) in [(Target::Windows, 5), (Target::Linux, 6)] {
        let package = release.package(target).expect("a package");
        assert_eq!(package.files.len(), files);
        // More than fits in 32 bits.
        assert!(package.size_bytes > u64::from(u32::MAX));
    }
    // It is not a list of loose files as well.
    assert!(release.manifest.files.is_empty() && release.objects().is_empty());
    // And an older one is no package.
    let older = accept(SAMPLE, None).unwrap();
    assert!(older.manifest.install.is_none() && older.package(Target::Windows).is_none());
}

/// Links are only given out for the archives: a file in one that looked like a
/// download would be offered as one, and isn't on the server.
#[test]
fn only_the_two_archives_can_be_downloaded() {
    let document: Value = serde_json::from_str(PACKAGES).unwrap();
    let mut found = Vec::new();
    pinned(&document, &mut found);
    let archive = |target: &str| {
        let package = &document["targets"][target];
        let digest = package["sha256"].as_str().unwrap().to_string();
        (digest, package["size_bytes"].as_u64().unwrap())
    };
    found.sort();
    let mut expected = [archive(WINDOWS), archive(LINUX)];
    expected.sort();
    assert_eq!(found, expected);

    // A list that uses the names for its files is refused, so this stays so.
    for (from, to) in [
        ("content_sha256", "sha256"),
        ("unpacked_bytes", "size_bytes"),
    ] {
        assert!(accept(
            &PACKAGES.replace(&format!("\"{from}\""), &format!("\"{to}\"")),
            None
        )
        .is_err());
    }
}

#[test]
fn one_system_is_enough_for_a_release() {
    for (gone, there, target) in [
        (LINUX, WINDOWS, Target::Windows),
        (WINDOWS, LINUX, Target::Linux),
    ] {
        let document = repacked(|d| {
            d["targets"].as_object_mut().unwrap().remove(gone);
        });
        let release = accept(&document, None).expect(there);
        assert!(release.package(target).is_some());
        let packages = &release.manifest.install.as_ref().unwrap().targets;
        assert_eq!(packages.len(), 1);
    }
}

/// Nothing is guessed and nothing is skipped: a field or a system this launcher
/// doesn't know, one that is missing, or one of the other version's.
#[test]
fn packages_of_another_shape_are_refused() {
    let set = |path: &'static str, value: Value| -> Change {
        Box::new(move |d: &mut Value| *d.pointer_mut(path).unwrap() = value.clone())
    };
    let add = |path: &'static str, name: &'static str, value: Value| -> Change {
        Box::new(move |d: &mut Value| d.pointer_mut(path).unwrap()[name] = value.clone())
    };
    let drop = |path: &'static str, name: &'static str| -> Change {
        Box::new(move |d: &mut Value| {
            let there = d.pointer_mut(path).unwrap().as_object_mut().unwrap();
            assert!(there.remove(name).is_some());
        })
    };
    let first = "/targets/windows-x86_64/files/0";
    let changes: Vec<(&str, Change)> = vec![
        ("another system", add("/targets", "macos-arm64", json!({}))),
        ("null", set("/targets/linux-x86_64", Value::Null)),
        ("a list of systems", set("/targets", json!([]))),
        (
            "a file as a list",
            set(first, json!(["Play Season 6.cmd", "11".repeat(32), 4096])),
        ),
        ("no systems", drop("", "targets")),
        ("no profile", drop("", "profile_version")),
        ("loose files too", add("", "files", json!([]))),
        ("a command", add("", "launch", json!("cmd"))),
        (
            "arguments",
            add("/targets/windows-x86_64", "args", json!([])),
        ),
        (
            "an address",
            add("/targets/windows-x86_64", "url", json!("https://a")),
        ),
        ("a mode", add(first, "mode", json!("755"))),
        (
            "another archive",
            set("/targets/windows-x86_64/archive_format", json!("7z")),
        ),
        (
            "no format",
            drop("/targets/windows-x86_64", "archive_format"),
        ),
        ("no digest", drop(first, "content_sha256")),
        (
            "upper case",
            set(
                "/targets/windows-x86_64/files/0/content_sha256",
                json!("AB".repeat(32)),
            ),
        ),
        (
            "a short digest",
            set("/targets/linux-x86_64/sha256", json!("ab")),
        ),
        (
            "a negative size",
            set("/targets/windows-x86_64/files/0/unpacked_bytes", json!(-1)),
        ),
        (
            "a fraction",
            set("/targets/windows-x86_64/size_bytes", json!(1.5)),
        ),
    ];
    for (what, change) in changes {
        let refused = accept(&repacked(change), None);
        assert!(
            matches!(refused, Err(SeasonError::Manifest(Error::Json(_)))),
            "{what}: {refused:?}"
        );
    }
    // Twice under one name, which a map would take the last of.
    let twice = PACKAGES.replacen(LINUX, WINDOWS, 1);
    assert!(accept(&twice, None).is_err());
    // Under the version that has none, under any name.
    for name in ["targets", "install", "profile_version"] {
        assert!(
            accept(&changed(|d| d[name] = Value::Null), None).is_err(),
            "{name}"
        );
    }
    assert!(accept(&repacked(|d| d["schema_version"] = json!(1)), None).is_err());
    assert!(accept(&changed(|d| d["schema_version"] = json!(2)), None).is_err());
}

#[test]
fn packages_that_break_a_rule_are_refused() {
    fn number(d: &mut Value, path: &str, change: impl FnOnce(u64) -> u64) {
        let there = d.pointer_mut(path).unwrap();
        *there = json!(change(there.as_u64().unwrap()));
    }
    // Take a file out of a package, and its size with it.
    fn without(target: &str, path: &str) -> String {
        repacked(|d| {
            let files = d["targets"][target]["files"].as_array_mut().unwrap();
            let before = files.len();
            files.retain(|file| file["path"] != path);
            assert_eq!(files.len(), before - 1, "{path}");
            let sum: u64 = files
                .iter()
                .map(|f| f["unpacked_bytes"].as_u64().unwrap())
                .sum();
            d["targets"][target]["unpacked_size_bytes"] = json!(sum);
        })
    }
    let mut documents = vec![
        (
            "no profile number",
            repacked(|d| d["profile_version"] = json!(0)),
        ),
        (
            "a huge one",
            repacked(|d| d["profile_version"] = json!(1_000_000)),
        ),
        ("no system at all", repacked(|d| d["targets"] = json!({}))),
        (
            "a TAR for Windows",
            repacked(|d| d["targets"][WINDOWS]["archive_format"] = json!("tar")),
        ),
        (
            "a ZIP for Linux",
            repacked(|d| d["targets"][LINUX]["archive_format"] = json!("zip")),
        ),
        (
            "one archive for both",
            repacked(|d| d["targets"][LINUX]["sha256"] = d["targets"][WINDOWS]["sha256"].clone()),
        ),
        (
            "an empty archive",
            repacked(|d| d["targets"][WINDOWS]["size_bytes"] = json!(0)),
        ),
        (
            "one too large",
            repacked(|d| d["targets"][WINDOWS]["size_bytes"] = json!((1_u64 << 40) + 1)),
        ),
        (
            "no files",
            repacked(|d| d["targets"][WINDOWS]["files"] = json!([])),
        ),
        (
            "a wrong sum",
            repacked(|d| number(d, "/targets/windows-x86_64/unpacked_size_bytes", |n| n + 1)),
        ),
        (
            "a sum past every number",
            repacked(|d| {
                number(d, "/targets/windows-x86_64/files/0/unpacked_bytes", |_| {
                    u64::MAX
                })
            }),
        ),
        (
            "a TAR with no room for its headers",
            repacked(|d| {
                number(d, "/targets/linux-x86_64/size_bytes", |_| {
                    8_768_980_992 + 6 * 512 - 1
                })
            }),
        ),
        // The browser's file is in both packages.
        (
            "one content, two sizes",
            repacked(|d| {
                for path in [
                    "/files/2/unpacked_bytes",
                    "/unpacked_size_bytes",
                    "/size_bytes",
                ] {
                    number(d, &format!("/targets/linux-x86_64{path}"), |n| n + 1);
                }
            }),
        ),
        (
            "an empty program",
            repacked(|d| {
                number(d, "/targets/windows-x86_64/files/2/unpacked_bytes", |_| 0);
                number(d, "/targets/windows-x86_64/unpacked_size_bytes", |n| {
                    n - 92_004_352
                });
            }),
        ),
    ];
    for target in [Target::Windows, Target::Linux] {
        for path in target.paks().into_iter().chain([target.program()]) {
            documents.push((path, without(target.id(), path)));
        }
        for path in target.programs() {
            documents.push((path, without(target.id(), path)));
        }
        for path in [
            "UnrealTournament/Content/Paks/More.pak",
            "UnrealTournament/Plugins/A/Content/a.PAK",
            "Engine/Content/a.pak",
            "../a",
            "/a",
            "a//b",
            "a/./b",
            "a\\b",
            "C:/a",
            "a:b",
            "a/NUL.txt",
            "a/b.",
            "a/b ",
            "PLAYSE~1.CMD",
            "engine/Binaries/x",
            "Engine/Binaries",
            "Engine",
        ] {
            documents.push((path, with_file(target.id(), path)));
        }
    }
    for (what, document) in documents {
        let refused = accept(&document, None);
        assert!(
            matches!(refused, Err(SeasonError::Refused(_))),
            "{what}: {refused:?}"
        );
    }
    // The rule about the browser's own files, the other way round.
    for target in [WINDOWS, LINUX] {
        let path = "Engine/Binaries/ThirdParty/CEF3/Resources/more.pak";
        assert!(accept(&with_file(target, path), None).is_ok());
    }
}

// ---- Version 3: two files more for each system --------------------------------

/// The version 3 sample with `change` made to it.
fn patched(change: impl FnOnce(&mut Value)) -> String {
    let mut document: Value = serde_json::from_str(PATCH).unwrap();
    change(&mut document);
    document.to_string()
}

#[test]
fn the_documented_patch_is_accepted() {
    let release = accept(PATCH, None).expect("the sample is valid");
    let base = accept(PACKAGES, None).unwrap();
    // The packages are the ones of the release before, to the last value.
    for target in [Target::Windows, Target::Linux] {
        assert_eq!(release.package(target), base.package(target));
        let paths: Vec<_> = release.addons(target).iter().map(|f| &f.path[..]).collect();
        assert_eq!(paths, target.addons());
        let size: u64 = release.addons(target).iter().map(|f| f.size_bytes).sum();
        assert_eq!(size, 62_695);
        let installed = release.installed(target).unwrap();
        let package = base.package(target).unwrap();
        assert_eq!(installed.files.len(), package.files.len() + 2);
        assert!(installed.files.starts_with(&package.files));
        let more = installed.unpacked_size_bytes - package.unpacked_size_bytes;
        assert_eq!(more, 62_695);
        assert_eq!(base.installed(target).as_ref(), Some(package));
        // What the packages may have is still the same two.
        assert!(target.addons().iter().all(|p| !target.paks().contains(p)));
        assert!(base.addons(target).is_empty());
    }
    let patch = release.patch().expect("a patch");
    assert_eq!(patch.id, "s6-addons-1");
    assert_eq!(patch.profile_migration, ProfileMigration::ForceModels329V1);
    assert_eq!((patch.base.sequence, release.accepted().sequence), (2, 3));
    assert_eq!(patch.base.build_id, base.manifest.build_id);
    assert!(base.patch().is_none());
    // It isn't a list of loose files as well.
    assert!(release.manifest.files.is_empty() && release.objects().is_empty());
}

/// The server gives out links for exactly six things: no file of a package, and
/// not the list the patch was made for.
#[test]
fn only_the_archives_and_the_four_files_of_a_patch_can_be_downloaded() {
    let document: Value = serde_json::from_str(PATCH).unwrap();
    let mut found = Vec::new();
    pinned(&document, &mut found);
    found.sort();
    let release = accept(PATCH, None).unwrap();
    let mut expected: Vec<_> = [Target::Windows, Target::Linux]
        .into_iter()
        .flat_map(|target| {
            let package = release.package(target).unwrap();
            let addons = release.addons(target).iter();
            let addons = addons.map(|f| (f.sha256.to_string(), f.size_bytes));
            addons.chain([(package.sha256.to_string(), package.size_bytes)])
        })
        .collect();
    expected.sort();
    assert_eq!(found.len(), 6);
    assert_eq!(found, expected);
}

#[test]
fn a_patch_can_be_for_one_system() {
    for (gone, there, target) in [
        (LINUX, WINDOWS, Target::Windows),
        (WINDOWS, LINUX, Target::Linux),
    ] {
        let document = patched(|d| {
            for at in ["/targets", "/patch/targets"] {
                let systems = d.pointer_mut(at).unwrap().as_object_mut().unwrap();
                systems.remove(gone).unwrap();
            }
        });
        let release = accept(&document, None).expect(there);
        assert_eq!(release.addons(target).len(), 2);
    }
}

#[test]
fn a_patch_of_another_shape_is_refused() {
    let set = |path: &'static str, value: Value| -> Change {
        Box::new(move |d: &mut Value| *d.pointer_mut(path).unwrap() = value.clone())
    };
    let add = |path: &'static str, name: &'static str, value: Value| -> Change {
        Box::new(move |d: &mut Value| d.pointer_mut(path).unwrap()[name] = value.clone())
    };
    let drop = |path: &'static str, name: &'static str| -> Change {
        Box::new(move |d: &mut Value| {
            let there = d.pointer_mut(path).unwrap().as_object_mut().unwrap();
            assert!(there.remove(name).is_some());
        })
    };
    let windows = "/patch/targets/windows-x86_64";
    let first = "/patch/targets/windows-x86_64/0";
    let changes: Vec<(&str, Change)> = vec![
        ("no patch", drop("", "patch")),
        ("null", set("/patch", Value::Null)),
        ("a list", set("/patch", json!([]))),
        ("a command", add("/patch", "run", json!("cmd"))),
        ("settings", add("/patch", "ini", json!({"Mod.ini": "x"}))),
        (
            "another change",
            set("/patch/profile_migration", json!("allow-any-model")),
        ),
        (
            "a change as a list",
            set("/patch/profile_migration", json!(["force-models-329-v1"])),
        ),
        ("no change", drop("/patch", "profile_migration")),
        ("no name", drop("/patch", "id")),
        ("no base", drop("/patch", "base")),
        ("no base digest", drop("/patch/base", "manifest_sha256")),
        (
            "a base as a download",
            add("/patch/base", "sha256", json!("d4".repeat(32))),
        ),
        ("no systems", drop("/patch", "targets")),
        (
            "another system",
            add("/patch/targets", "macos-arm64", json!([])),
        ),
        ("a system that is null", set(windows, Value::Null)),
        ("a system as an object", set(windows, json!({}))),
        (
            "a file as a list",
            set(first, json!(["a", "a1".repeat(32), 1])),
        ),
        ("an address", add(first, "url", json!("https://a"))),
        ("a program", add(first, "args", json!([]))),
        ("no digest", drop(first, "sha256")),
        ("no size", drop(first, "size_bytes")),
        (
            "a package's names",
            add(first, "content_sha256", json!("a1".repeat(32))),
        ),
        (
            "upper case",
            set(
                "/patch/targets/windows-x86_64/0/sha256",
                json!("AB".repeat(32)),
            ),
        ),
        (
            "a negative size",
            set("/patch/targets/windows-x86_64/0/size_bytes", json!(-1)),
        ),
        (
            "a fraction",
            set("/patch/targets/windows-x86_64/0/size_bytes", json!(1.5)),
        ),
    ];
    for (what, change) in changes {
        let refused = accept(&patched(change), None);
        assert!(
            matches!(refused, Err(SeasonError::Manifest(Error::Json(_)))),
            "{what}: {refused:?}"
        );
    }
    // Twice under one name.
    for (from, to) in [
        ("\"id\": ", "\"id\": \"a\", \"id\": "),
        ("\"patch\": ", "\"patch\": {}, \"patch\": "),
        ("\"base\": ", "\"base\": {}, \"base\": "),
    ] {
        assert!(PATCH.contains(from));
        assert!(accept(&PATCH.replacen(from, to, 1), None).is_err(), "{to}");
    }
    let (before, after) = PATCH.split_once("\"targets\"").unwrap();
    let twice = format!("{before}\"targets\"{}", after.replacen(LINUX, WINDOWS, 1));
    assert!(accept(&twice, None).is_err());
    // Under a version that has none, and the other way round.
    for version in [1, 2] {
        assert!(accept(&patched(|d| d["schema_version"] = json!(version)), None).is_err());
    }
    assert!(accept(&repacked(|d| d["schema_version"] = json!(3)), None).is_err());
    let patch = patched(|_| {});
    let patch: Value = serde_json::from_str(&patch).unwrap();
    assert!(accept(&repacked(|d| d["patch"] = patch["patch"].clone()), None).is_err());
    assert!(accept(&changed(|d| d["patch"] = Value::Null), None).is_err());
}

#[test]
fn a_patch_that_breaks_a_rule_is_refused() {
    let paks = "UnrealTournament/Content/Paks/";
    let file = |path: &str, fill: &str| json!({ "path": path, "sha256": fill.repeat(32), "size_bytes": 5 });
    let mut documents = vec![
        (
            "no plain name",
            patched(|d| d["patch"]["id"] = json!("-log s6")),
        ),
        (
            "a base without one",
            patched(|d| d["patch"]["base"]["build_id"] = json!("a?game=x")),
        ),
        (
            "its own base",
            patched(|d| d["patch"]["base"]["sequence"] = json!(3)),
        ),
        (
            "a later base",
            patched(|d| d["patch"]["base"]["sequence"] = json!(4)),
        ),
        (
            "no base number",
            patched(|d| d["patch"]["base"]["sequence"] = json!(0)),
        ),
        (
            "another profile",
            patched(|d| d["profile_version"] = json!(330)),
        ),
        (
            "a system without files",
            patched(|d| {
                d["patch"]["targets"].as_object_mut().unwrap().remove(LINUX);
            }),
        ),
        (
            "files without a system",
            patched(|d| {
                d["targets"].as_object_mut().unwrap().remove(LINUX);
            }),
        ),
        (
            "one file for both",
            patched(|d| {
                let digest = d["patch"]["targets"][WINDOWS][0]["sha256"].clone();
                d["patch"]["targets"][LINUX][0]["sha256"] = digest;
            }),
        ),
        (
            "the files of the other system",
            patched(|d| {
                let files = d["patch"]["targets"].as_object_mut().unwrap();
                let windows = files.remove(WINDOWS).unwrap();
                let linux = files.insert(LINUX.into(), windows).unwrap();
                files.insert(WINDOWS.into(), linux);
            }),
        ),
        // A package that has one already, whatever its name looks like there.
        (
            "a file of the package",
            patched(|d| {
                let package = &mut d["targets"][WINDOWS];
                let path = format!("{paks}framecap427-windowsnoeditor.pak");
                let more = json!({ "path": path, "content_sha256": "bc".repeat(32), "unpacked_bytes": 10 });
                package["files"].as_array_mut().unwrap().push(more);
                for size in ["unpacked_size_bytes", "size_bytes"] {
                    package[size] = json!(package[size].as_u64().unwrap() + 10);
                }
            }),
        ),
    ];
    for target in [WINDOWS, LINUX] {
        for i in 0..2 {
            let digests = [
                archive_digest(WINDOWS),
                archive_digest(LINUX),
                content_digest(target, 0),
                content_digest(target, 3),
            ];
            for digest in digests {
                let twice = patched(|d| d["patch"]["targets"][target][i]["sha256"] = json!(digest));
                documents.push(("bytes of a package", twice));
            }
            for (what, size) in [("an empty file", 0), ("a large one", 16 * 1024 * 1024 + 1)] {
                let document =
                    patched(|d| d["patch"]["targets"][target][i]["size_bytes"] = json!(size));
                documents.push((what, document));
            }
            documents.push((
                "one missing",
                patched(|d| {
                    let files = &mut d["patch"]["targets"][target];
                    files.as_array_mut().unwrap().remove(i);
                }),
            ));
            for path in [
                "UnrealTournament/Content/Paks/More.pak",
                "UnrealTournament/Content/Paks/UnrealTournament-WindowsNoEditor.pak",
                "UnrealTournament/Content/Paks/framecap427-windowsnoeditor.pak",
                "UnrealTournament/Content/Paks/../Paks/FrameCap427-WindowsNoEditor.pak",
                "/UnrealTournament/Content/Paks/FrameCap427-WindowsNoEditor.pak",
                "UnrealTournament\\Content\\Paks\\FrameCap427-WindowsNoEditor.pak",
                "UnrealTournament/Saved/Paks/FrameCap427-WindowsNoEditor.pak",
                "UnrealTournament/Config/DefaultGame.ini",
                "C:/FrameCap427-WindowsNoEditor.pak",
            ] {
                let document = patched(|d| d["patch"]["targets"][target][i]["path"] = json!(path));
                documents.push((path, document));
            }
        }
        documents.push((
            "one twice",
            patched(|d| {
                let files = d["patch"]["targets"][target].as_array_mut().unwrap();
                files[1] = files[0].clone();
            }),
        ));
        documents.push((
            "a third",
            patched(|d| {
                let files = d["patch"]["targets"][target].as_array_mut().unwrap();
                files.push(file(&format!("{paks}StatSQL.pak"), "c7"));
            }),
        ));
        documents.push((
            "none",
            patched(|d| d["patch"]["targets"][target] = json!([])),
        ));
    }
    for (what, document) in documents {
        let refused = accept(&document, None);
        assert!(
            matches!(refused, Err(SeasonError::Refused(_))),
            "{what}: {refused:?}"
        );
    }
}

fn archive_digest(target: &str) -> Value {
    let document: Value = serde_json::from_str(PATCH).unwrap();
    document["targets"][target]["sha256"].clone()
}

fn content_digest(target: &str, file: usize) -> Value {
    let document: Value = serde_json::from_str(PATCH).unwrap();
    document["targets"][target]["files"][file]["content_sha256"].clone()
}

/// A launcher that can't put these files in place has to be told to update, and
/// not that the release is broken.
#[test]
fn an_older_launcher_hears_that_it_is_too_old() {
    let bytes = PATCH.as_bytes();
    let proof = sign(bytes, keys());
    let old = |version| {
        SeasonRelease::load_and_verify(bytes, &proof, &keys().trust, CHANNEL, now(), &version, None)
    };
    assert!(matches!(
        old(Version::new(2, 1, 0)),
        Err(SeasonError::Manifest(Error::LauncherTooOld { .. }))
    ));
    assert!(old(Version::new(2, 2, 0)).is_ok());
}

/// An installation is cleaned up by the list it came with, however old that is.
/// Its signatures and its contents still have to be right.
#[test]
fn a_kept_list_is_read_after_its_end_but_not_without_its_signatures() {
    let keys = keys();
    let old = repacked(|d| {
        d["generated_at"] = json!("2026-01-01T00:00:00Z");
        d["expires_at"] = json!("2026-02-01T00:00:00Z");
        d["min_launcher_version"] = json!("9.0.0");
    });
    assert!(accept(&old, None).is_err());
    let read = |document: &str, signatures: &ManifestSignatures, channel: &str| {
        SeasonRelease::read_kept(document.as_bytes(), signatures, &keys.trust, channel)
    };
    let good = sign(old.as_bytes(), keys);
    let kept = read(&old, &good, CHANNEL).expect("signed");
    assert!(kept.package(Target::Linux).is_some());
    assert!(read(&old, &good, "elim-s7").is_err());
    assert!(read(&old.replacen("Play.sh", "Plax.sh", 1), &good, CHANNEL).is_err());
    let foreign = sign(old.as_bytes(), &fresh_keys());
    assert!(read(&old, &foreign, CHANNEL).is_err());
    let broken = repacked(|d| d["targets"] = json!({}));
    assert!(read(&broken, &sign(broken.as_bytes(), keys), CHANNEL).is_err());
}
