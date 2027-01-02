//! Signed inventory of a private season release.
//!
//! Season 6 shares the launcher's signing keys. It has its own signed purpose,
//! channel, schema and replay record. Both signatures cover the exact bytes
//! and are checked before parsing. The inventory contains no address, command
//! or launch option. Unknown fields are errors.
//!
//! There are three formats:
//!
//! - Version 1 lists loose files, each with its path, SHA-256 and size. They
//!   can be downloaded and checked, and that is all: nothing in it says how a
//!   game is put together, and nothing here guesses.
//! - Version 2 has one archive for each system ([`Target`]) and the list of
//!   everything in it. That can be installed. What a system's game is started
//!   with, which files have to be there and which of them may be run is not in
//!   the document: it is in [`Target`], in this program.
//! - Version 3 is version 2 with a [`SeasonPatch`]: two small files more for
//!   each system, which are in no archive. So whoever has the game of the
//!   release before only needs those. Where they go is in [`Target`], too.
//!
//! A download is kept under its digest, so no path from here decides where a
//! downloaded byte goes. The paths of version 2 do decide where an unpacked one
//! goes, below a folder the launcher made for it.
//!
//! Only what can be downloaded has the pair `sha256` and `size_bytes`: the
//! server gives out links for every such pair it finds, wherever it is in the
//! document. A file inside an archive has `content_sha256` and
//! `unpacked_bytes`.
//!
//! The formats are described for the publisher in `docs/SEASON-DOWNLOADS.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

use chrono::{DateTime, Utc};
use semver::Version;
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::error::Error;
use crate::schema::Sha256Digest;
use crate::{verify_signatures, Envelope, ManifestSignatures, TrustRoot};

/// The newest schema version of a [`SeasonManifest`] this crate understands.
/// Every one from 1 on is.
pub const SEASON_SCHEMA_VERSION: u32 = 3;
/// The version that lists loose files.
const FILES_VERSION: u32 = 1;
/// The version with archives alone.
const PACKAGES_VERSION: u32 = 2;

/// What [`SeasonManifest::purpose`] must say. Part of what is signed, so no
/// other document signed with the same keys can pass as an inventory.
pub const PURPOSE: &str = "ut4-season-client";

/// Longest path of a file, and the most bytes one release may list: far above
/// any real one, and small enough that no sum of sizes can overflow or lose
/// precision on its way to the page.
const MAX_PATH: usize = 240;
const MAX_TOTAL_BYTES: u64 = 1 << 40;
/// Longest [`SeasonManifest::build_id`] and [`SeasonManifest::map_set`].
const MAX_LABEL: usize = 64;
/// Highest [`SeasonPackages::profile_version`].
const MAX_PROFILE_VERSION: u32 = 999_999;
/// What a TAR adds to every file at least: its header.
const TAR_HEADER: u64 = 512;
/// The longest file of a [`SeasonPatch`]. What is larger belongs in a package.
const MAX_ADDON: u64 = 16 * 1024 * 1024;

/// Why an inventory was not accepted. Nothing in it repeats the document, so
/// it is safe to print.
#[derive(Debug, Error)]
pub enum SeasonError {
    /// A signature, the schema version, the expiry, the launcher version or
    /// the sequence: the checks every manifest gets.
    #[error("season inventory not accepted ({})", kind(.0))]
    Manifest(Error),
    /// Signed, but not a season inventory or not this season's.
    #[error("season inventory is for something else")]
    NotForThis,
    /// The sequence was used before, for other bytes.
    #[error("season inventory reuses a sequence number")]
    SequenceReused,
    /// The document breaks a rule of the format.
    #[error("season inventory refused: {0}")]
    Refused(&'static str),
}

/// [`Error`] by name only: its own text can quote the document.
fn kind(error: &Error) -> &'static str {
    match error {
        Error::SignatureMalformed(_) | Error::SignatureInvalid => "minisign signature",
        Error::SlhDsaSignatureMalformed(_)
        | Error::SlhDsaSignatureInvalid
        | Error::SlhDsaKeyMalformed => "SLH-DSA signature",
        Error::Json(_) => "not in the agreed format",
        Error::SchemaVersionUnsupported { .. } => "schema version",
        Error::Expired { .. } => "expired",
        Error::LauncherTooOld { .. } => "launcher too old",
        Error::SequenceTooOld { .. } => "older than one accepted before",
        _ => "other",
    }
}

/// The newest inventory this launcher ever accepted. The caller keeps it on
/// disk; it only ever moves forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accepted {
    /// Its sequence.
    pub sequence: u64,
    /// The SHA-256 of its exact bytes.
    pub manifest_sha256: Sha256Digest,
}

/// A system a release can be built for, by the name the document uses.
///
/// Everything about a package that isn't in the document is here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Target {
    /// 64-bit Windows.
    #[serde(rename = "windows-x86_64")]
    Windows,
    /// 64-bit Linux, run natively.
    #[serde(rename = "linux-x86_64")]
    Linux,
}

impl Target {
    /// Its name in the document, and of its folder in an installation.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Windows => "windows-x86_64",
            Self::Linux => "linux-x86_64",
        }
    }

    /// The archive its package comes in.
    #[must_use]
    pub fn format(self) -> ArchiveFormat {
        match self {
            Self::Windows => ArchiveFormat::Zip,
            Self::Linux => ArchiveFormat::Tar,
        }
    }

    /// The one folder everything in the archive is in.
    #[must_use]
    pub fn package_root(self) -> &'static str {
        match self {
            Self::Windows => "UT4-Season6",
            Self::Linux => "UT4-Season6-Linux",
        }
    }

    /// The game itself.
    #[must_use]
    pub fn program(self) -> &'static str {
        match self {
            Self::Windows => "UnrealTournament/Binaries/Win64/UnrealTournament-Win64-Shipping.exe",
            Self::Linux => "UnrealTournament/Binaries/Linux/UnrealTournament-Linux-Shipping",
        }
    }

    /// The game's own content: the base and the season's.
    #[must_use]
    pub fn paks(self) -> [&'static str; 2] {
        match self {
            Self::Windows => [
                "UnrealTournament/Content/Paks/UnrealTournament-WindowsNoEditor.pak",
                "UnrealTournament/Content/Paks/UnrealTournament-Season6-WindowsNoEditor.pak",
            ],
            Self::Linux => [
                "UnrealTournament/Content/Paks/UnrealTournament-LinuxNoEditor.pak",
                "UnrealTournament/Content/Paks/UnrealTournament-Season6-LinuxNoEditor.pak",
            ],
        }
    }

    /// What a patch adds to those, and nothing else. Neither does anything until
    /// a server asks for it, or a player who measures something.
    #[must_use]
    pub fn addons(self) -> [&'static str; 2] {
        match self {
            Self::Windows => [
                "UnrealTournament/Content/Paks/FrameCap427-WindowsNoEditor.pak",
                "UnrealTournament/Content/Paks/MutNoESP427-WindowsNoEditor.pak",
            ],
            Self::Linux => [
                "UnrealTournament/Content/Paks/FrameCap427-LinuxNoEditor.pak",
                "UnrealTournament/Content/Paks/MutNoESP427-LinuxNoEditor.pak",
            ],
        }
    }

    /// The files that have to be marked as programs. Windows has no such mark.
    #[must_use]
    pub fn programs(self) -> &'static [&'static str] {
        match self {
            Self::Windows => &[],
            Self::Linux => &[
                "Play.sh",
                "UnrealTournament/Binaries/Linux/UnrealTournament-Linux-Shipping",
                "Engine/Binaries/Linux/UnrealCEFSubProcess",
            ],
        }
    }

    /// Every file a package can't do without.
    fn required(self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.program())
            .chain(self.paks())
            .chain(self.programs().iter().copied())
    }
}

/// How a package is packed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveFormat {
    /// ZIP, with ZIP64 for what needs it.
    Zip,
    /// TAR without compression, with PAX records for what needs them.
    Tar,
}

/// Whether the game would load `path` as content of its own. The browser that
/// is part of the engine has files with the same ending; the game never reads
/// those.
fn is_game_pak(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.ends_with(".pak") && !path.starts_with("engine/binaries/")
}

/// A season release's inventory.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeasonManifest {
    /// Always [`PURPOSE`].
    pub purpose: String,
    /// The channel this is for, exactly.
    pub channel: String,
    /// At most [`SEASON_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Publish counter, from 1. Every publish has a higher one, also one that
    /// goes back to older files.
    pub sequence: u64,
    /// Names the build, for people.
    pub build_id: String,
    /// Which servers this client can play on: equal on both sides.
    pub compatibility: u32,
    /// Names the set of maps in it, for people.
    pub map_set: String,
    /// When it was made. Informational only.
    pub generated_at: DateTime<Utc>,
    /// Must not be acted on from this moment.
    pub expires_at: DateTime<Utc>,
    /// Oldest launcher that may act on it.
    pub min_launcher_version: Version,
    /// Version 1: every file of the release. Empty in the others.
    pub files: Vec<SeasonFile>,
    /// From version 2 on: what can be installed. A version 1 document never has
    /// it, also not under this name.
    #[serde(skip)]
    pub install: Option<SeasonPackages>,
}

/// The part of version 2 and 3 that version 1 doesn't have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonPackages {
    /// The number the game keeps its settings under. The package's own start
    /// script uses the same.
    pub profile_version: u32,
    /// One package for each system the release is for.
    pub targets: BTreeMap<Target, SeasonPackage>,
    /// Version 3: what comes on top.
    pub patch: Option<SeasonPatch>,
}

/// What version 3 adds to the packages of an earlier release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonPatch {
    /// Names it, for people.
    pub id: String,
    /// The release whose packages these are.
    pub base: PatchBase,
    /// What is to be done once to the player's settings.
    pub profile_migration: ProfileMigration,
    /// The files for each system, as many as [`Target::addons`] names.
    pub targets: BTreeMap<Target, Vec<SeasonFile>>,
}

/// The release a [`SeasonPatch`] was made for.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchBase {
    /// Its [`SeasonManifest::build_id`].
    pub build_id: String,
    /// Its sequence, lower than the patch's.
    pub sequence: u64,
    /// The SHA-256 of its exact bytes. Not called `sha256`: nobody downloads it.
    #[serde(deserialize_with = "lowercase_digest")]
    pub manifest_sha256: Sha256Digest,
}

/// A change to the player's settings that this launcher knows. What it does is
/// in the launcher. A release can only name one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileMigration {
    /// Seven more characters on the list of the ones that can be forced.
    #[serde(rename = "force-models-329-v1")]
    ForceModels329V1,
}

impl ProfileMigration {
    /// The one number of a profile it is for.
    #[must_use]
    pub fn profile_version(self) -> u32 {
        match self {
            Self::ForceModels329V1 => 329,
        }
    }
}

/// Version 2 as it is written, and version 3, which has a patch.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackagesDocument {
    purpose: String,
    channel: String,
    schema_version: u32,
    sequence: u64,
    build_id: String,
    compatibility: u32,
    map_set: String,
    generated_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    min_launcher_version: Version,
    profile_version: u32,
    targets: Object<Targets>,
    #[serde(default, deserialize_with = "not_null")]
    patch: Option<PatchDocument>,
}

/// [`SeasonPatch`] as it is written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchDocument {
    id: String,
    base: Object<PatchBase>,
    profile_migration: ProfileMigration,
    targets: Object<PatchTargets>,
}

/// Named fields, for the same reasons as [`Targets`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchTargets {
    #[serde(rename = "windows-x86_64", default, deserialize_with = "some_objects")]
    windows: Option<Vec<SeasonFile>>,
    #[serde(rename = "linux-x86_64", default, deserialize_with = "some_objects")]
    linux: Option<Vec<SeasonFile>>,
}

/// Named fields and not a map: a system that is there twice, or that this
/// launcher doesn't know, is an error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Targets {
    #[serde(rename = "windows-x86_64", default, deserialize_with = "not_null")]
    windows: Option<SeasonPackage>,
    #[serde(rename = "linux-x86_64", default, deserialize_with = "not_null")]
    linux: Option<SeasonPackage>,
}

fn not_null<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    from: D,
) -> Result<Option<T>, D::Error> {
    Object::deserialize(from).map(|object| Some(object.0))
}

fn objects<'de, T: Deserialize<'de>, D: Deserializer<'de>>(from: D) -> Result<Vec<T>, D::Error> {
    let files = Vec::<Object<T>>::deserialize(from)?;
    Ok(files.into_iter().map(|file| file.0).collect())
}

fn some_objects<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    from: D,
) -> Result<Option<Vec<T>>, D::Error> {
    objects(from).map(Some)
}

/// Whatever was named, by system.
fn by_target<T>(windows: Option<T>, linux: Option<T>) -> BTreeMap<Target, T> {
    [(Target::Windows, windows), (Target::Linux, linux)]
        .into_iter()
        .filter_map(|(target, there)| Some((target, there?)))
        .collect()
}

/// A JSON object with the fields of `T`. On its own, `T` could also be written
/// as a list of its values in the right order.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
                to.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, fields: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(fields)).map(Object)
            }
        }

        from.deserialize_map(Fields(PhantomData))
    }
}

impl From<PackagesDocument> for SeasonManifest {
    fn from(document: PackagesDocument) -> Self {
        let Object(Targets { windows, linux }) = document.targets;
        let patch = document.patch.map(|patch| SeasonPatch {
            id: patch.id,
            base: patch.base.0,
            profile_migration: patch.profile_migration,
            targets: by_target(patch.targets.0.windows, patch.targets.0.linux),
        });
        Self {
            purpose: document.purpose,
            channel: document.channel,
            schema_version: document.schema_version,
            sequence: document.sequence,
            build_id: document.build_id,
            compatibility: document.compatibility,
            map_set: document.map_set,
            generated_at: document.generated_at,
            expires_at: document.expires_at,
            min_launcher_version: document.min_launcher_version,
            files: Vec::new(),
            install: Some(SeasonPackages {
                profile_version: document.profile_version,
                targets: by_target(windows, linux),
                patch,
            }),
        }
    }
}

/// One system's game: an archive, and everything that is in it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeasonPackage {
    /// Always [`Target::format`].
    pub archive_format: ArchiveFormat,
    /// SHA-256 of the archive: 64 lowercase hex digits.
    #[serde(deserialize_with = "lowercase_digest")]
    pub sha256: Sha256Digest,
    /// Its length.
    pub size_bytes: u64,
    /// The length of all of `files` together.
    pub unpacked_size_bytes: u64,
    /// Every file in it, and none besides.
    #[serde(deserialize_with = "objects")]
    pub files: Vec<PackageFile>,
}

/// One file in a package.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageFile {
    /// Where it belongs, from [`Target::package_root`] on, with `/` between
    /// folders.
    pub path: String,
    /// SHA-256 of its bytes: 64 lowercase hex digits.
    #[serde(deserialize_with = "lowercase_digest")]
    pub content_sha256: Sha256Digest,
    /// Its length.
    pub unpacked_bytes: u64,
}

/// One file of a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeasonFile {
    /// Where it belongs in the game, with `/` between folders.
    pub path: String,
    /// SHA-256 of its bytes: 64 lowercase hex digits.
    #[serde(deserialize_with = "lowercase_digest")]
    pub sha256: Sha256Digest,
    /// Its length.
    pub size_bytes: u64,
}

/// The object's name on the server is the lowercase form, so the inventory has
/// one spelling too.
fn lowercase_digest<'de, D: Deserializer<'de>>(from: D) -> Result<Sha256Digest, D::Error> {
    let text = String::deserialize(from)?;
    Sha256Digest::from_hex(&text)
        .ok()
        .filter(|digest| digest.to_string() == text)
        .ok_or_else(|| D::Error::custom("a SHA-256 is 64 lowercase hex digits"))
}

/// The fields that say how to read the rest, readable in any schema version.
#[derive(Deserialize)]
struct Header {
    purpose: String,
    channel: String,
    schema_version: u32,
}

/// An inventory that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonRelease {
    /// What it says.
    pub manifest: SeasonManifest,
    /// The SHA-256 of its exact bytes.
    pub sha256: Sha256Digest,
}

impl SeasonRelease {
    /// Verify a signed inventory for `channel`. `accepted` is the newest one
    /// accepted before: the same bytes pass again, anything older or a second
    /// document with that sequence does not.
    ///
    /// Both signatures are checked over `json_bytes` before a byte is parsed.
    ///
    /// # Errors
    ///
    /// [`SeasonError`], by the first rule that is broken.
    pub fn load_and_verify(
        json_bytes: &[u8],
        signatures: &ManifestSignatures,
        trust_root: &TrustRoot,
        channel: &str,
        now: DateTime<Utc>,
        current_launcher_version: &Version,
        accepted: Option<&Accepted>,
    ) -> Result<Self, SeasonError> {
        let manifest = SeasonManifest::read(json_bytes, signatures, trust_root, channel)?;
        Envelope {
            schema_version: manifest.schema_version,
            // `read` knows all versions up to its own and refuses the rest.
            supported_schema_version: manifest.schema_version,
            expires_at: manifest.expires_at,
            min_launcher_version: &manifest.min_launcher_version,
            sequence: manifest.sequence,
        }
        .check(
            now,
            current_launcher_version,
            accepted.map_or(0, |accepted| accepted.sequence),
        )
        .map_err(SeasonError::Manifest)?;
        let sha256 = Sha256Digest::from_bytes(Sha256::digest(json_bytes).into());
        if accepted.is_some_and(|a| a.sequence == manifest.sequence && a.manifest_sha256 != sha256)
        {
            return Err(SeasonError::SequenceReused);
        }
        manifest.check_contents()?;
        Ok(Self { manifest, sha256 })
    }

    /// Read an inventory that was accepted before and kept with its signatures,
    /// to learn what an installation made from it consists of. It may have
    /// expired or been replaced since, so this never allows installing or
    /// starting anything.
    ///
    /// # Errors
    ///
    /// [`SeasonError`] when a signature or the contents are not right.
    pub fn read_kept(
        json_bytes: &[u8],
        signatures: &ManifestSignatures,
        trust_root: &TrustRoot,
        channel: &str,
    ) -> Result<Self, SeasonError> {
        let manifest = SeasonManifest::read(json_bytes, signatures, trust_root, channel)?;
        manifest.check_contents()?;
        let sha256 = Sha256Digest::from_bytes(Sha256::digest(json_bytes).into());
        Ok(Self { manifest, sha256 })
    }

    /// The package for `target`, if this release has one. Never for version 1.
    #[must_use]
    pub fn package(&self, target: Target) -> Option<&SeasonPackage> {
        self.manifest.install.as_ref()?.targets.get(&target)
    }

    /// What comes on top of the package for `target`, if this is a patch.
    #[must_use]
    pub fn addons(&self, target: Target) -> &[SeasonFile] {
        let patch = self.patch();
        patch
            .and_then(|patch| patch.targets.get(&target))
            .map_or(&[], Vec::as_slice)
    }

    /// The game for `target` as it is once it is installed: the package, and
    /// what comes on top. No archive has all of this if there is a patch.
    #[must_use]
    pub fn installed(&self, target: Target) -> Option<SeasonPackage> {
        let mut package = self.package(target)?.clone();
        for file in self.addons(target) {
            package.unpacked_size_bytes += file.size_bytes;
            package.files.push(PackageFile {
                path: file.path.clone(),
                content_sha256: file.sha256,
                unpacked_bytes: file.size_bytes,
            });
        }
        Some(package)
    }

    /// The patch, if this is one.
    #[must_use]
    pub fn patch(&self) -> Option<&SeasonPatch> {
        self.manifest.install.as_ref()?.patch.as_ref()
    }

    /// What to remember once this one is accepted.
    #[must_use]
    pub fn accepted(&self) -> Accepted {
        Accepted {
            sequence: self.manifest.sequence,
            manifest_sha256: self.sha256,
        }
    }

    /// Version 1: the distinct contents to have, in the order they are listed.
    /// Two files with the same bytes are one download. The others have none: there
    /// it is the archive of one [`Self::package`], and its [`Self::addons`].
    #[must_use]
    pub fn objects(&self) -> Vec<(Sha256Digest, u64)> {
        let mut seen = BTreeSet::new();
        self.manifest
            .files
            .iter()
            .filter(|file| seen.insert(*file.sha256.as_bytes()))
            .map(|file| (file.sha256, file.size_bytes))
            .collect()
    }
}

impl SeasonManifest {
    /// The document, once both signatures hold for its exact bytes.
    fn read(
        json_bytes: &[u8],
        signatures: &ManifestSignatures,
        trust_root: &TrustRoot,
        channel: &str,
    ) -> Result<Self, SeasonError> {
        verify_signatures(json_bytes, signatures, trust_root).map_err(SeasonError::Manifest)?;

        let json = |e: serde_json::Error| SeasonError::Manifest(Error::Json(e));
        // First, so a later schema is told apart from a broken document.
        let header: Header = serde_json::from_slice(json_bytes).map_err(json)?;
        if header.purpose != PURPOSE || header.channel != channel {
            return Err(SeasonError::NotForThis);
        }
        match header.schema_version {
            FILES_VERSION => serde_json::from_slice(json_bytes).map_err(json),
            PACKAGES_VERSION | SEASON_SCHEMA_VERSION => {
                let Object(document): Object<PackagesDocument> =
                    serde_json::from_slice(json_bytes).map_err(json)?;
                if document.patch.is_some() != (header.schema_version == SEASON_SCHEMA_VERSION) {
                    let why = "a patch is in version 3, and only there";
                    return Err(json(serde_json::Error::custom(why)));
                }
                Ok(document.into())
            }
            got => Err(SeasonError::Manifest(Error::SchemaVersionUnsupported {
                got,
                supported: SEASON_SCHEMA_VERSION,
            })),
        }
    }

    fn check_contents(&self) -> Result<(), SeasonError> {
        let refuse = |why| Err(SeasonError::Refused(why));
        if self.sequence == 0 {
            return refuse("the sequence starts at 1");
        }
        if !is_label(&self.build_id) || !is_label(&self.map_set) {
            return refuse("a build or map set name is not a plain name");
        }
        if self.generated_at >= self.expires_at {
            return refuse("it expires before it was made");
        }
        match &self.install {
            Some(install) => install.check(self.sequence),
            None => {
                let files = self.files.iter();
                check_files(
                    &mut BTreeMap::new(),
                    files.map(|file| (file.path.as_str(), &file.sha256, file.size_bytes)),
                )
                .map(|_| ())
            }
        }
    }
}

impl SeasonPackages {
    /// `sequence`: of the release these are in.
    fn check(&self, sequence: u64) -> Result<(), SeasonError> {
        let refuse = |why| Err(SeasonError::Refused(why));
        if !(1..=MAX_PROFILE_VERSION).contains(&self.profile_version) {
            return refuse("the profile version is out of range");
        }
        if self.targets.is_empty() {
            return refuse("it has no package for any system");
        }
        let mut archives = BTreeSet::new();
        // One digest has one size, whichever package it is in.
        let mut sizes = BTreeMap::new();
        for (target, package) in &self.targets {
            if package.archive_format != target.format() {
                return refuse("a package is packed the wrong way for its system");
            }
            if !archives.insert(*package.sha256.as_bytes()) {
                return refuse("two systems have the same archive");
            }
            if !(1..=MAX_TOTAL_BYTES).contains(&package.size_bytes) {
                return refuse("an archive has no size a release can have");
            }
            let files = package.files.iter();
            let total = check_files(
                &mut sizes,
                files.map(|file| {
                    (
                        file.path.as_str(),
                        &file.content_sha256,
                        file.unpacked_bytes,
                    )
                }),
            )?;
            if total != package.unpacked_size_bytes {
                return refuse("the files of a package do not add up to its size");
            }
            // The list is at most a few megabytes of text, so this can't be
            // more than there are numbers for.
            let headers = TAR_HEADER * package.files.len() as u64;
            if package.archive_format == ArchiveFormat::Tar && package.size_bytes < total + headers
            {
                return refuse("an archive is smaller than what is in it");
            }
            let listed = |path: &str| package.files.iter().find(|file| file.path == path);
            if target
                .required()
                .any(|path| listed(path).is_none_or(|file| file.unpacked_bytes == 0))
            {
                return refuse("a package lacks a file the game needs");
            }
            let extra = |file: &PackageFile| {
                is_game_pak(&file.path) && !target.paks().contains(&file.path.as_str())
            };
            if package.files.iter().any(extra) {
                return refuse("a package has game content of another kind");
            }
        }
        match &self.patch {
            Some(patch) => patch.check(self, sequence, archives, &sizes),
            None => Ok(()),
        }
    }
}

impl SeasonPatch {
    /// The rules for what comes on top of `packages`. `downloads` has the digests
    /// of their archives, and `contents` those of everything in them.
    fn check(
        &self,
        packages: &SeasonPackages,
        sequence: u64,
        mut downloads: BTreeSet<[u8; 32]>,
        contents: &BTreeMap<[u8; 32], u64>,
    ) -> Result<(), SeasonError> {
        let refuse = |why| Err(SeasonError::Refused(why));
        if !is_label(&self.id) || !is_label(&self.base.build_id) {
            return refuse("a patch or its base has no plain name");
        }
        if !(1..sequence).contains(&self.base.sequence) {
            return refuse("a patch is not newer than its base");
        }
        if self.profile_migration.profile_version() != packages.profile_version {
            return refuse("a patch changes the settings of another profile");
        }
        if !self.targets.keys().eq(packages.targets.keys()) {
            return refuse("a patch is for other systems than the packages");
        }
        for (target, files) in &self.targets {
            // All of them, each once, and by that no other ones.
            let listed = |path: &&str| files.iter().any(|file| file.path == *path);
            if files.len() != target.addons().len() || !target.addons().iter().all(listed) {
                return refuse("a patch does not have exactly the files it may have");
            }
            let mut paths = Paths::default();
            let package = packages.targets.get(target).into_iter();
            for file in package.flat_map(|package| &package.files) {
                paths.add(&file.path)?;
            }
            for file in files {
                paths.add(&file.path)?;
                if !(1..=MAX_ADDON).contains(&file.size_bytes) {
                    return refuse("a file of a patch has no size it can have");
                }
                let digest = file.sha256.as_bytes();
                // The server would give out a file of a package by its digest.
                if contents.contains_key(digest) || !downloads.insert(*digest) {
                    return refuse("a file of a patch is there already");
                }
            }
        }
        Ok(())
    }
}

/// The rules for every list of files, given as path, digest and size. Comes
/// back with the sum of the sizes. `sizes` has the size of every digest so far.
fn check_files<'a>(
    sizes: &mut BTreeMap<[u8; 32], u64>,
    files: impl ExactSizeIterator<Item = (&'a str, &'a Sha256Digest, u64)>,
) -> Result<u64, SeasonError> {
    let refuse = |why| Err(SeasonError::Refused(why));
    if files.len() == 0 {
        return refuse("it lists no files");
    }
    let mut paths = Paths::default();
    let mut total: u64 = 0;
    for (path, digest, size) in files {
        if *sizes.entry(*digest.as_bytes()).or_insert(size) != size {
            return refuse("one digest has two sizes");
        }
        paths.add(path)?;
        total = match total.checked_add(size) {
            Some(total) if total <= MAX_TOTAL_BYTES => total,
            _ => return refuse("it is larger than any release can be"),
        };
    }
    Ok(total)
}

/// A name for people: one word, nothing a command line, a page or a path could
/// read as more.
fn is_label(text: &str) -> bool {
    (1..=MAX_LABEL).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The files and folders listed so far, by the name Windows would find them
/// under.
#[derive(Default)]
struct Paths {
    files: BTreeSet<String>,
    /// With the spelling each was first listed with.
    folders: BTreeMap<String, String>,
}

impl Paths {
    fn add(&mut self, path: &str) -> Result<(), SeasonError> {
        let refuse = |why| Err(SeasonError::Refused(why));
        if path.len() > MAX_PATH || !path.split('/').all(is_plain_name) {
            return refuse("a path is not a plain relative path");
        }
        for (end, _) in path.match_indices('/') {
            let folder = &path[..end];
            let key = folder.to_ascii_lowercase();
            if self.files.contains(&key) {
                return refuse("a path is both a file and a folder");
            }
            if self.folders.entry(key).or_insert_with(|| folder.into()) != folder {
                return refuse("two folders differ only in upper and lower case");
            }
        }
        let key = path.to_ascii_lowercase();
        if self.folders.contains_key(&key) {
            return refuse("a path is both a file and a folder");
        }
        if !self.files.insert(key) {
            return refuse("two files have the same path");
        }
        Ok(())
    }
}

/// Whether `name` is one file or folder name that means the same on every
/// system, and exactly itself on Windows: no separator, stream, wildcard or
/// drive, no `.` or `..`, no device name, nothing Windows would trim, and no
/// 8.3 short name that could stand for another file. ASCII only, so upper and
/// lower case have one meaning.
fn is_plain_name(name: &str) -> bool {
    let plain = |b: u8| {
        (b.is_ascii_graphic() || b == b' ')
            && !matches!(
                b,
                b'/' | b'\\' | b':' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*'
            )
    };
    let bytes = name.as_bytes();
    !name.is_empty()
        && bytes.iter().copied().all(plain)
        && !name.starts_with(' ')
        && !name.ends_with([' ', '.'])
        && !bytes
            .windows(2)
            .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
        && !is_device_name(name)
}

/// `NUL`, `com1.txt` and the rest: names Windows gives to devices, with any
/// extension.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let stem = stem.to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_name_is_itself_on_windows() {
        for ok in [
            "UE4-Win64-Shipping.exe",
            "a",
            ".uplugin",
            "File (1).pak",
            "Command.txt",
            "COM10",
            "console.log",
            "~backup",
            "a~b",
            "x..y",
        ] {
            assert!(is_plain_name(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "...",
            "a.",
            "a ",
            " a",
            "a:b",
            "a:$DATA",
            r"a\b",
            "a*",
            "a?",
            "a|b",
            "a\"b",
            "<a>",
            "a\nb",
            "a\0b",
            "a\u{7f}",
            "é.pak",
            "a\u{202e}b",
            "PROGRA~1",
            "LONGNA~2.PAK",
            "NUL",
            "nul",
            "Nul.txt",
            "NUL .txt",
            "com1",
            "LPT9.pak",
            "CON.a.b",
            "CONOUT$",
        ] {
            assert!(!is_plain_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn paths_stay_inside_and_apart() {
        let add = |paths: &[&str]| {
            let mut all = Paths::default();
            paths.iter().try_for_each(|path| all.add(path))
        };
        assert!(add(&["a/b/c.pak", "a/b/d.pak", "a/e.pak", "f"]).is_ok());
        for bad in [
            &["/a"][..],
            &["a/"],
            &["a//b"],
            &["../a"],
            &["a/../b"],
            &["a/./b"],
            &["C:/a"],
            &["a", "a"],
            &["a/b.pak", "A/B.PAK"],
            &["a/B.pak", "a/b.pak"],
            &["Maps/a", "maps/b"],
            &["a", "a/b"],
            &["a/b", "a"],
            &["A/b", "a"],
        ] {
            assert!(add(bad).is_err(), "{bad:?}");
        }
        assert!(add(&[&"a".repeat(MAX_PATH)]).is_ok());
        assert!(add(&[&"a".repeat(MAX_PATH + 1)]).is_err());
    }

    #[test]
    fn a_label_is_one_word() {
        for ok in ["s6-2027.01.04-1", "maps_1", "7"] {
            assert!(is_label(ok), "{ok}");
        }
        for bad in ["", "-log", "a b", "a?b", "a/b", "é", &"a".repeat(65)] {
            assert!(!is_label(bad), "{bad}");
        }
    }
}
