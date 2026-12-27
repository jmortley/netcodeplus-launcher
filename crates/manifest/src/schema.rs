//! Manifest schema types.
//!
//! All types here are pure data — no I/O, no clock access. The only
//! moving part is the [`Sha256Digest`] wrapper, which carries its own
//! hex encoding/decoding.

use std::collections::HashMap;
use std::fmt;

use chrono::{DateTime, Utc};
use semver::{Version, VersionReq};
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;

/// Schema version this crate understands.
///
/// A manifest carrying any other [`Manifest::schema_version`] is
/// rejected by [`crate::Manifest::load_and_verify`].
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

/// Top-level signed manifest.
///
/// Always produced and consumed via
/// [`crate::Manifest::load_and_verify`]; constructing one in memory
/// (e.g. in tests) is also fine but skips signature checking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// On-wire schema version. Currently fixed at
    /// [`SUPPORTED_SCHEMA_VERSION`].
    pub schema_version: u32,

    /// Wall-clock time at which the publishing tool produced the
    /// manifest. Used for diagnostics; the launcher does not enforce
    /// `generated_at <= now`, since clock skew between publisher and
    /// client is normal.
    pub generated_at: DateTime<Utc>,

    /// Wall-clock time after which the manifest must not be acted
    /// upon, even if its signature is still cryptographically valid.
    /// This bounds the window during which an attacker who has
    /// captured a stale-but-signed manifest can replay it.
    pub expires_at: DateTime<Utc>,

    /// Monotonic publish counter: every newly published manifest carries
    /// a strictly higher value than the previous one. The launcher
    /// records the highest `sequence` it has ever accepted and rejects
    /// any manifest carrying a lower one. This closes the replay/downgrade
    /// window that `expires_at` alone leaves open — within the expiry
    /// window an active network attacker can otherwise serve an older,
    /// still-validly-signed manifest to force a downgrade.
    pub sequence: u64,

    /// Minimum launcher version required to interpret the manifest.
    /// A launcher older than this must refuse to apply the manifest
    /// and prompt the user to upgrade the launcher first.
    pub min_launcher_version: Version,

    /// Map from channel name (e.g. `"stable"`, `"testing"`) to channel
    /// contents. A launcher chooses one channel at runtime and ignores
    /// the others.
    pub channels: HashMap<String, Channel>,

    /// The latest launcher build, if the manifest advertises one. Top-level
    /// (one launcher for everyone), not per-channel. `None` (the default, for
    /// back-compat with manifests authored before launcher-update support)
    /// means "no launcher update info" and the launcher shows nothing.
    ///
    /// Drives self-update: the launcher compares its own version to
    /// [`LauncherEntry::version`] and, if older, surfaces an update banner. When
    /// the entry also carries [`LauncherEntry::sha256`] + [`LauncherEntry::
    /// size_bytes`], the launcher downloads the new exe itself, verifies it
    /// against that signed digest, and relaunches into it; otherwise it falls
    /// back to **notify-only** (a link to [`LauncherEntry::url`] the user fetches
    /// and runs themselves).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<LauncherEntry>,

    /// A full UT4 game installer for users who don't have the game yet.
    /// Top-level (one for everyone), `#[serde(default)]` → `None` for back-compat.
    /// Like a pak, the host is untrusted: integrity comes from
    /// [`GameInstaller::sha256`] in the signed manifest, verified after download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_installer: Option<GameInstaller>,

    /// The UT4 **editor** distribution (a plain zipped tree, no installer exe —
    /// the launcher extracts it and the user runs `UE4Editor.exe`). Same trust
    /// model and entry shape as [`Self::game_installer`]: third-party host
    /// (UT4Ever), integrity pinned by the signed digest. `#[serde(default)]` →
    /// `None`, so manifests authored before editor support — and launchers built
    /// before it — interoperate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_installer: Option<GameInstaller>,

    /// The UT4-OpenAL audio module (HRTF positional audio, by Main.exe): a zip
    /// whose `Win64/` tree overlays `<root>/Engine/Binaries/Win64/` plus nested
    /// per-sample-rate OpenAL Soft config zips. Hosted on a third-party GitHub
    /// release; integrity comes from the signed digest, exactly like a pak.
    /// `#[serde(default)]` → `None` for back-compat in both directions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openal: Option<GameInstaller>,

    /// Optional Convergence package. Installation is always explicitly opted in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convergence: Option<ConvergenceEntry>,

    /// The latest **Linux** launcher build — an AppImage. Counterpart to
    /// [`Self::launcher`] (which stays the Windows exe): each platform's build
    /// reads only its own entry, so a Linux launcher is never offered a Windows
    /// exe or vice versa. Same shape and trust model: when the entry carries
    /// [`LauncherEntry::sha256`] + [`LauncherEntry::size_bytes`], the Linux
    /// launcher downloads, verifies against the signed digest, and swaps the
    /// AppImage **in place** (Linux allows replacing a running file — no
    /// sibling-filename dance); without them, notify-only. `#[serde(default)]`
    /// → `None` for back-compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher_linux: Option<LauncherEntry>,

    /// Signed **editor-plugin** builds, keyed by plugin dir name (e.g.
    /// `"NetcodePlus"`, `"UTVehicles"`, `"MapForgeBridge"`). Distinct from the
    /// per-channel game [`Channel::plugin`]: these carry the *editor-target*
    /// binaries (`Binaries/Win64/UE4Editor-*.dll` + `UE4Editor.modules`) the
    /// launcher installs into a registered UT4 **editor** install. Top-level and
    /// channel-independent (editor installs are not on a game channel). Same
    /// trust model as [`Channel::plugin`] — each zip is verified against its
    /// [`EditorPluginEntry::sha256`]. `#[serde(default)]` → empty map, so
    /// pre-editor-plugin manifests and launchers interoperate both ways.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub editor_plugins: HashMap<String, EditorPluginEntry>,

    /// Signed **anti-cheat** modules, keyed by module id (today only
    /// `"ut4ac"`). Strictly **opt-in**: the launcher never downloads an entry
    /// without a locally recorded consent whose `consent_rev` matches (see
    /// `docs/ANTICHEAT-OPTIN-DESIGN.md`). Same additive back-compat rule as
    /// [`Self::editor_plugins`] — `#[serde(default)]` → empty map, so every
    /// manifest shipped so far parses and pre-feature launchers ignore the
    /// block entirely. Publishing the block is what activates the Add-ons
    /// card (the editor-plugins dormant-activation trick).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub anticheat: HashMap<String, AnticheatEntry>,

    /// Short notices for the Home tab, optionally limited to players linked to
    /// particular PUG communities (see [`Announcement::audience`]). Additive like
    /// the blocks above — `#[serde(default)]` → empty, so every manifest shipped
    /// so far parses, and pre-1.9 launchers ignore the key (nothing here derives
    /// `deny_unknown_fields`). The text lives in the signed manifest rather than
    /// in the launcher's public source, so a notice can change or disappear with
    /// the next publish.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub announcements: Vec<Announcement>,
}

/// A Home-tab notice carried by the signed [`Manifest`].
///
/// Rendered as plain text — escaped, with a blank line starting a new paragraph.
/// The signature makes it trustworthy, but the launcher still never interprets
/// it as markup. Dismissal is remembered per [`Self::id`], so keep an id stable
/// while editing a notice and use a new id for a genuinely new one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Announcement {
    /// Stable identifier; once dismissed, this id never shows again.
    pub id: String,
    pub title: String,
    pub body: String,
    /// PUG communities whose linked players see this notice: `"instagibnation"`,
    /// `"utpugs"`, `"unrealpugs"`. Empty = every player. A player qualifies when
    /// they have a launcher token for ANY listed community; a tag this launcher
    /// doesn't know never matches, so new tags are safe to publish.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audience: Vec<String>,
    /// Stop showing after this instant. `None` = until dismissed or removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

/// The latest launcher build advertised by a [`Manifest`].
///
/// Carries the new version, where to get it, and — when present — the integrity
/// material to verify a self-downloaded replacement:
///
/// - With [`Self::sha256`] **and** [`Self::size_bytes`], the launcher downloads
///   [`Self::url`] itself, enforces the size, verifies the SHA-256 against this
///   (signed) digest, and relaunches into the verified exe. Because the digest
///   lives inside the YubiKey-signed manifest, the signature transitively
///   protects the binary: a swapped or tampered exe fails the check.
/// - Without them (older manifests), the launcher falls back to **notify-only**:
///   it just surfaces a banner linking to [`Self::url`] for the user to download
///   and run themselves — the same trust path as their first install.
///
/// Both integrity fields are optional and `#[serde(default)]` so manifests
/// authored before the hash-pin hardening still parse (→ notify-only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherEntry {
    /// Latest launcher version. The launcher compares this to its own
    /// `CARGO_PKG_VERSION`; a strictly greater value means an update is
    /// available. Semver (the launcher itself is semver-versioned, unlike the
    /// integer-versioned plugin).
    pub version: Version,

    /// HTTPS URL to download the new launcher from. With [`Self::sha256`] set
    /// this should be the **direct exe asset** (the launcher streams + verifies
    /// it); without it, a human-facing release page the user opens in a browser.
    /// **Untrusted** when auto-updating — integrity comes from [`Self::sha256`].
    pub url: String,

    /// SHA-256 digest of the launcher exe bytes. When present (with
    /// [`Self::size_bytes`]) it enables verified self-update: a downloaded exe
    /// whose bytes do not produce this digest is rejected. `None` on older
    /// manifests → notify-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<Sha256Digest>,

    /// Declared size of the launcher exe in bytes; a download whose length
    /// differs is aborted before hashing. Pairs with [`Self::sha256`]; `None` on
    /// older manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// A full UT4 game installer advertised by a [`Manifest`], for users who don't
/// have the game yet. Top-level (one for everyone), not per-channel.
///
/// Distributed by a third party (UT4Ever) on a host the launcher does not
/// control, so — exactly like a pak — integrity comes from [`Self::sha256`] in
/// the signed manifest, never from TLS or the host's reputation. It is a large
/// (multi-GB) download: the launcher streams it with resume + progress, verifies
/// the full digest, and hands the verified file to the user (it never runs the
/// installer itself).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameInstaller {
    /// Display version (e.g. `"1.1.0"`). A free-form label — the third party's
    /// own versioning, not compared as semver.
    pub version: String,
    /// HTTPS URL to download from. **Untrusted** — integrity comes from
    /// [`Self::sha256`].
    pub url: String,
    /// SHA-256 digest of the installer file bytes; a download that does not
    /// produce this digest is rejected.
    pub sha256: Sha256Digest,
    /// Declared size in bytes; a download whose length differs is aborted.
    pub size_bytes: u64,
}

/// A Convergence ZIP, with separately pinned DLLs and approved pre-existing
/// overlay hashes. All fields must come from a verified signed manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConvergenceEntry {
    /// Display version; not used for comparison.
    pub version: String,
    /// Untrusted download location; verify the archive against the signed digest.
    pub url: String,
    /// SHA-256 of the entire ZIP.
    pub sha256: Sha256Digest,
    /// Exact ZIP length in bytes.
    pub size_bytes: u64,
    /// Base HTTPS URL for the optional voice ticket service. The launcher
    /// appends `/configuration` and `/enroll`; absent means voice enrollment is
    /// disabled for this offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_service_url: Option<String>,
    /// Signed relay hostname handed to the DLL for the managed voice session.
    /// Absent means this offer cannot launch managed voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_relay_host: Option<String>,
    /// Signed relay TCP port handed to the DLL for the managed voice session.
    /// Absent means this offer cannot launch managed voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_relay_port: Option<u16>,
    /// SHA-256 of the root-level `version.dll` in the ZIP.
    pub version_dll_sha256: Sha256Digest,
    /// SHA-256 of the root-level `vivoxsdk_x64.dll` in the ZIP.
    pub vivox_dll_sha256: Sha256Digest,
    /// Signed hashes of original Vivox DLLs allowed to be backed up and restored.
    /// An empty list disables installation rather than trusting local backup metadata.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_original_vivox_sha256: Vec<Sha256Digest>,
    /// Signed allowlist of older Convergence overlays that may already exist.
    /// The current artifact digest above is also accepted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_version_dll_sha256: Vec<Sha256Digest>,
}

/// One update channel inside a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    /// The paks belonging to this channel, keyed by stable internal
    /// id (e.g. `"ncutplus"`, `"elimplus"`).
    ///
    /// The id is what [`ManifestPak::depends_on`] entries refer to and
    /// what the launcher uses to track a logical pak across filename
    /// changes.
    pub paks: HashMap<String, ManifestPak>,

    /// The NetcodePlus plugin build for this channel, if the channel ships
    /// one. `None` (the default, for back-compat with manifests authored
    /// before plugin support) means the channel offers no plugin update and
    /// the launcher leaves any installed plugin untouched.
    ///
    /// The plugin is a *folder* (`.uplugin` + `Binaries/`), distributed as a
    /// zip and extracted into `<root>/UnrealTournament/Plugins/NetcodePlus/`,
    /// so it is modelled separately from the single-file [`ManifestPak`]s —
    /// notably it carries an integer [`PluginEntry::version`] rather than a
    /// semver one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginEntry>,
}

/// The NetcodePlus plugin build advertised by a [`Channel`].
///
/// Distributed as a zip of the plugin folder and verified against
/// [`Self::sha256`] before extraction — the download URL is **untrusted**,
/// integrity comes from the signed manifest. The update decision is
/// hash-based (install when the installed zip's digest differs from this
/// one), matching how paks are handled; [`Self::version`] is the human-facing
/// build number used for display and as a downgrade guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    /// Monotonic plugin build number (the project's single-incrementing
    /// version, e.g. `324` — matching the compile-time `NETCODE_PLUGIN_VERSION`
    /// the plugin uses for compatibility gating). Not semver: the plugin has
    /// always been versioned as one increasing integer.
    pub version: u32,

    /// HTTPS URL the plugin zip can be downloaded from.
    ///
    /// **Untrusted** — integrity comes from [`Self::sha256`] inside the signed
    /// manifest, never from TLS or the host's reputation.
    pub url: String,

    /// SHA-256 digest of the plugin **zip** bytes. The launcher refuses to
    /// extract a download whose bytes do not produce this digest, and treats a
    /// mismatch between this and the recorded installed digest as "update
    /// available".
    pub sha256: Sha256Digest,

    /// Declared size of the zip in bytes. A download whose length differs
    /// should be aborted before hashing (cheap resource-exhaustion guard).
    pub size_bytes: u64,

    /// Human-facing release notes for this build — an HTTPS page the launcher
    /// offers as a "what's new" link when it tells the user a plugin
    /// install/update is pending. Optional and `#[serde(default)]` in both
    /// directions: manifests authored without it parse to `None` (the UI falls
    /// back to the plugin's releases page), and launchers that predate the
    /// field ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
}

/// One signed **editor-plugin** build advertised by a [`Manifest`] (keyed by
/// plugin dir name in [`Manifest::editor_plugins`]).
///
/// Same shape and hash-based trust as [`PluginEntry`] — a zip of the plugin's
/// editor-target binaries (`<Plugin>.uplugin`, `Binaries/Win64/UE4Editor-*.dll`,
/// `UE4Editor.modules`), verified against [`Self::sha256`] before extraction, plus
/// the engine build the artifact was compiled against so the launcher can warn
/// (never block) when a registered editor install's engine differs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorPluginEntry {
    /// Monotonic build number (matches the plugin's own version, e.g. `327`).
    pub version: u32,

    /// HTTPS URL of the editor-plugin zip. **Untrusted** — integrity comes from
    /// [`Self::sha256`].
    pub url: String,

    /// SHA-256 of the editor-plugin **zip** bytes; extraction is refused on a
    /// mismatch, and a mismatch against the recorded installed digest = "update".
    pub sha256: Sha256Digest,

    /// Declared zip size in bytes; a download whose length differs is aborted.
    pub size_bytes: u64,

    /// Optional "what's new" HTTPS page, exactly like [`PluginEntry::notes_url`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,

    /// Engine `BuildId` this artifact was compiled against (read from its own
    /// `UE4Editor.modules` at package time). The launcher compares it to a
    /// registered editor install's engine BuildId and **warns** on a mismatch —
    /// never blocks, since 4.15 tolerates cross-build loads in practice. `None`
    /// if the packager did not stamp it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_build_id: Option<String>,

    /// Engine changelist companion to [`Self::engine_build_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_changelist: Option<u64>,
}

/// One signed **anti-cheat module** build advertised by a [`Manifest`]
/// (keyed by module id in [`Manifest::anticheat`]; today only `"ut4ac"`).
///
/// The artifact is a plugin-folder zip (`UT4AC.uplugin` + `Binaries/**`)
/// installed as a sibling UE4 plugin at
/// `<root>/UnrealTournament/Plugins/UT4AC/`; the engine's own plugin system
/// loads it when present and loads nothing when absent. Distribution trust is
/// the standard chain (sha256 + size pinned here, inside the signed manifest).
/// What makes this entry different is **consent**: [`Self::consent_rev`] names
/// the monitoring-scope revision the player agreed to, and the launcher pauses
/// updates and re-asks whenever the manifest's revision moves past the
/// recorded one. See `docs/ANTICHEAT-OPTIN-DESIGN.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnticheatEntry {
    /// Module version, e.g. `"1.0.9"` (the uplugin's `VersionName` without any
    /// dogfood suffix). Display + records; updates trigger on hash, not this.
    pub version: String,

    /// HTTPS URL of the module zip. **Untrusted** — integrity comes from
    /// [`Self::sha256`].
    pub url: String,

    /// SHA-256 of the module **zip** bytes; extraction is refused on mismatch,
    /// and a mismatch vs the recorded installed digest = "update available".
    pub sha256: Sha256Digest,

    /// Declared zip size in bytes; a download whose length differs is aborted.
    pub size_bytes: u64,

    /// Monotonic revision of the module's **monitoring scope**. Bumped when the
    /// module starts observing something new; a bump past the player's recorded
    /// consent pauses updates and returns the Add-ons card to review state.
    pub consent_rev: u32,

    /// Minimum NetcodePlus build this module version pairs with (one-way
    /// coupling — resolved TBD-3). The launcher refuses to install/update the
    /// module while the installed plugin build is older, showing "waiting for
    /// plugin update" instead.
    pub min_plugin_version: u32,

    /// One-line "what changed in the monitoring scope" note, surfaced on the
    /// review card when [`Self::consent_rev`] moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disclosure_note: Option<String>,

    /// Optional HTTPS page with the full versioned disclosure text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
}

/// A single pak entry within a [`Channel`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestPak {
    /// Semantic version of this pak release.
    pub version: Version,

    /// Filename written into the UT4 paks/plugins directory.
    pub pak_filename: String,

    /// HTTPS URL the pak bytes can be downloaded from.
    ///
    /// This URL is **untrusted** — integrity comes from
    /// [`Self::sha256`] inside the signed manifest, never from TLS or
    /// from the host's reputation.
    pub url: String,

    /// SHA-256 digest of the pak bytes.
    ///
    /// The launcher refuses to install a pak whose downloaded bytes
    /// do not produce this digest.
    pub sha256: Sha256Digest,

    /// Declared size in bytes.
    ///
    /// A download whose `Content-Length` (or observed body length)
    /// differs from this should be aborted before hashing — protects
    /// against trivial resource-exhaustion attempts that serve
    /// gigabytes for a pak meant to be megabytes.
    pub size_bytes: u64,

    /// Engine load order; higher numbers override lower at game
    /// runtime.
    pub load_order: u32,

    /// `true` ⇒ the launcher refuses to launch the game without this
    /// pak; `false` ⇒ the user can opt out.
    pub required: bool,

    /// Other paks (by stable id, within the same channel) this pak
    /// requires, with a [`semver::VersionReq`] constraint each.
    /// Empty when there are no inter-pak dependencies.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub depends_on: HashMap<String, VersionReq>,
}

/// Typed wrapper around a 32-byte SHA-256 digest.
///
/// Serialises as a 64-character lowercase hex string when emitted as
/// JSON, and refuses to deserialise from any string of the wrong
/// length or with non-hex characters. Round-tripping always
/// canonicalises to lowercase.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    /// Wrap a raw 32-byte digest.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the underlying bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Decode a 64-character hex string (upper or lower case) into a
    /// digest.
    ///
    /// # Errors
    ///
    /// - [`HexError::WrongLength`] if the input is not exactly 64
    ///   characters long.
    /// - [`HexError::InvalidHex`] if any character is not a valid hex
    ///   digit.
    pub fn from_hex(s: &str) -> Result<Self, HexError> {
        if s.len() != 64 {
            return Err(HexError::WrongLength { got: s.len() });
        }
        let mut out = [0u8; 32];
        hex::decode_to_slice(s, &mut out).map_err(|err| HexError::InvalidHex(err.to_string()))?;
        Ok(Self(out))
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Sha256Digest")
            .field(&self.to_string())
            .finish()
    }
}

impl Serialize for Sha256Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HexVisitor;
        impl Visitor<'_> for HexVisitor {
            type Value = Sha256Digest;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a 64-character hex SHA-256 digest")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Sha256Digest::from_hex(v).map_err(de::Error::custom)
            }
        }
        deserializer.deserialize_str(HexVisitor)
    }
}

/// Errors produced when parsing a hex SHA-256 string.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum HexError {
    /// The input was not exactly 64 characters long.
    #[error("expected 64 hex chars, got {got}")]
    WrongLength {
        /// The actual length of the offending input.
        got: usize,
    },
    /// One or more characters were not valid hex digits.
    #[error("invalid hex: {0}")]
    InvalidHex(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_hex_round_trip_lowercase() {
        let s = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let d = Sha256Digest::from_hex(s).unwrap();
        assert_eq!(d.to_string(), s);
    }

    #[test]
    fn from_hex_accepts_uppercase_and_canonicalises_to_lower() {
        let upper = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
        let lower = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let from_upper = Sha256Digest::from_hex(upper).unwrap();
        let from_lower = Sha256Digest::from_hex(lower).unwrap();
        assert_eq!(from_upper, from_lower);
        assert_eq!(from_upper.to_string(), lower);
    }

    #[test]
    fn from_hex_rejects_short_input() {
        assert_eq!(
            Sha256Digest::from_hex("abcd").unwrap_err(),
            HexError::WrongLength { got: 4 },
        );
    }

    #[test]
    fn from_hex_rejects_long_input() {
        let too_long = "a".repeat(65);
        assert_eq!(
            Sha256Digest::from_hex(&too_long).unwrap_err(),
            HexError::WrongLength { got: 65 },
        );
    }

    #[test]
    fn from_hex_rejects_non_hex_chars() {
        let bad = "z".repeat(64);
        assert!(matches!(
            Sha256Digest::from_hex(&bad).unwrap_err(),
            HexError::InvalidHex(_)
        ));
    }

    #[test]
    fn serde_round_trip() {
        let d = Sha256Digest::from_bytes([42u8; 32]);
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(
            json,
            "\"2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a\""
        );
        let parsed: Sha256Digest = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, d);
    }

    #[test]
    fn deserialize_rejects_wrong_length() {
        let json = "\"abcd\"";
        let err = serde_json::from_str::<Sha256Digest>(json).unwrap_err();
        assert!(err.to_string().contains("64"), "got: {err}");
    }

    #[test]
    fn deserialize_rejects_non_hex() {
        let json = format!("\"{}\"", "z".repeat(64));
        let err = serde_json::from_str::<Sha256Digest>(&json).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("hex"), "got: {err}");
    }

    #[test]
    fn debug_includes_hex() {
        let d = Sha256Digest::from_bytes([0u8; 32]);
        let s = format!("{d:?}");
        assert!(s.contains("00000000"), "got: {s}");
    }

    #[test]
    fn channel_without_plugin_field_parses() {
        // Back-compat: a channel authored before plugin support (no `plugin`
        // key) must deserialise with `plugin: None`.
        let json = r#"{ "paks": {} }"#;
        let ch: Channel = serde_json::from_str(json).unwrap();
        assert!(ch.plugin.is_none());
    }

    #[test]
    fn channel_with_plugin_round_trips_with_integer_version() {
        let json = r#"{
            "paks": {},
            "plugin": {
                "version": 324,
                "url": "https://example.invalid/NetcodePlus-324.zip",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 1048576
            }
        }"#;
        let ch: Channel = serde_json::from_str(json).unwrap();
        let plugin = ch.plugin.as_ref().expect("plugin entry present");
        assert_eq!(plugin.version, 324);
        assert_eq!(plugin.size_bytes, 1_048_576);

        // Round-trips back to JSON and re-parses identically.
        let reparsed: Channel = serde_json::from_str(&serde_json::to_string(&ch).unwrap()).unwrap();
        assert_eq!(reparsed, ch);
    }

    #[test]
    fn manifest_without_launcher_field_parses() {
        // Back-compat: a manifest authored before launcher-update support (no
        // top-level `launcher` key) must deserialise with `launcher: None`.
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-05-31T00:00:00Z",
            "expires_at": "2027-05-31T00:00:00Z",
            "sequence": 1,
            "min_launcher_version": "0.1.0",
            "channels": {}
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert!(m.launcher.is_none());
    }

    #[test]
    fn manifest_with_launcher_round_trips() {
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-05-31T00:00:00Z",
            "expires_at": "2027-05-31T00:00:00Z",
            "sequence": 2,
            "min_launcher_version": "0.1.0",
            "channels": {},
            "launcher": {
                "version": "0.2.0",
                "url": "https://github.com/jmortley/netcodeplus-launcher/releases/tag/v0.2.0"
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        let launcher = m.launcher.as_ref().expect("launcher entry present");
        assert_eq!(launcher.version, semver::Version::new(0, 2, 0));
        // Back-compat: a launcher entry without sha256/size_bytes parses with
        // both integrity fields absent → the launcher stays notify-only.
        assert!(launcher.sha256.is_none());
        assert!(launcher.size_bytes.is_none());
        let reparsed: Manifest = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(reparsed, m);
    }

    #[test]
    fn launcher_with_sha256_and_size_round_trips() {
        // The hash-pinned form: a launcher entry carrying the integrity material
        // that enables verified self-update. Must parse and round-trip.
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-05-31T00:00:00Z",
            "expires_at": "2027-05-31T00:00:00Z",
            "sequence": 3,
            "min_launcher_version": "0.1.0",
            "channels": {},
            "launcher": {
                "version": "1.4.1",
                "url": "https://example.invalid/UT4-Community-Launcher-1.4.1.exe",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 12345678
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        let launcher = m.launcher.as_ref().expect("launcher entry present");
        assert_eq!(launcher.version, semver::Version::new(1, 4, 1));
        assert_eq!(launcher.size_bytes, Some(12_345_678));
        assert_eq!(
            launcher.sha256.expect("digest present").to_string(),
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        let reparsed: Manifest = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(reparsed, m);
    }

    #[test]
    fn announcements_parse_and_default_to_empty() {
        // Absent key (every manifest before 1.9) -> empty list.
        let bare = r#"{
            "schema_version": 1,
            "generated_at": "2026-10-07T00:00:00Z",
            "expires_at": "2027-07-02T00:00:00Z",
            "sequence": 85,
            "min_launcher_version": "0.1.0",
            "channels": {}
        }"#;
        let m: Manifest = serde_json::from_str(bare).unwrap();
        assert!(m.announcements.is_empty());

        // Full and minimal entries; an unknown per-entry key is tolerated too.
        let with = r#"{
            "schema_version": 1,
            "generated_at": "2026-10-07T00:00:00Z",
            "expires_at": "2027-07-02T00:00:00Z",
            "sequence": 85,
            "min_launcher_version": "0.1.0",
            "channels": {},
            "announcements": [
                {"id": "a", "title": "T", "body": "B", "audience": ["instagibnation", "utpugs"],
                 "expires_at": "2026-12-31T00:00:00Z", "future_key": 1},
                {"id": "b", "title": "T2", "body": "B2"}
            ]
        }"#;
        let m: Manifest = serde_json::from_str(with).unwrap();
        assert_eq!(m.announcements.len(), 2);
        assert_eq!(
            m.announcements[0].audience,
            vec!["instagibnation", "utpugs"]
        );
        assert!(m.announcements[0].expires_at.is_some());
        assert!(m.announcements[1].audience.is_empty());
        assert!(m.announcements[1].expires_at.is_none());
    }

    #[test]
    fn manifest_without_editor_or_openal_parses() {
        // Back-compat: every manifest published before editor/OpenAL support
        // (no `editor_installer` / `openal` keys) must deserialise with both
        // `None` — and, symmetrically, 1.5.x launchers ignore the new keys
        // (serde's default tolerates unknown fields; nothing here derives
        // `deny_unknown_fields`).
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-07-02T00:00:00Z",
            "expires_at": "2027-07-02T00:00:00Z",
            "sequence": 35,
            "min_launcher_version": "0.1.0",
            "channels": {}
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert!(m.editor_installer.is_none());
        assert!(m.openal.is_none());
        assert!(m.launcher_linux.is_none());
    }

    #[test]
    fn manifest_with_linux_launcher_round_trips() {
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-07-02T00:00:00Z",
            "expires_at": "2027-07-02T00:00:00Z",
            "sequence": 37,
            "min_launcher_version": "0.1.0",
            "channels": {},
            "launcher_linux": {
                "version": "1.6.0",
                "url": "https://example.invalid/UT4-Community-Launcher-1.6.0.AppImage",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 91679551
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        let linux = m.launcher_linux.as_ref().expect("linux entry present");
        assert_eq!(linux.version, semver::Version::new(1, 6, 0));
        assert!(linux.sha256.is_some());
        // The Windows entry stays independent — absent here.
        assert!(m.launcher.is_none());
        let reparsed: Manifest = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(reparsed, m);
    }

    #[test]
    fn manifest_with_editor_and_openal_round_trips() {
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-07-02T00:00:00Z",
            "expires_at": "2027-07-02T00:00:00Z",
            "sequence": 36,
            "min_launcher_version": "0.1.0",
            "channels": {},
            "editor_installer": {
                "version": "2023-03-06",
                "url": "https://example.invalid/UnrealTournamentEditor.zip",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 33313033101
            },
            "openal": {
                "version": "2023-10-21",
                "url": "https://example.invalid/UT4-OpenAL.zip",
                "sha256": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                "size_bytes": 16878227
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        let editor = m.editor_installer.as_ref().expect("editor entry present");
        assert_eq!(editor.version, "2023-03-06");
        assert_eq!(editor.size_bytes, 33_313_033_101);
        let openal = m.openal.as_ref().expect("openal entry present");
        assert_eq!(openal.version, "2023-10-21");
        let reparsed: Manifest = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(reparsed, m);
    }

    #[test]
    fn plugin_notes_url_optional_and_round_trips() {
        // Back-compat: a plugin entry authored before `notes_url` parses with
        // `None` (this is every manifest published so far)…
        let without = r#"{
            "paks": {},
            "plugin": {
                "version": 327,
                "url": "https://example.invalid/NetcodePlus-327.zip",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 1
            }
        }"#;
        let ch: Channel = serde_json::from_str(without).unwrap();
        assert!(ch.plugin.unwrap().notes_url.is_none());

        // …and an entry carrying one round-trips.
        let with = r#"{
            "paks": {},
            "plugin": {
                "version": 328,
                "url": "https://example.invalid/NetcodePlus-328.zip",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 1,
                "notes_url": "https://example.invalid/notes/328"
            }
        }"#;
        let ch: Channel = serde_json::from_str(with).unwrap();
        assert_eq!(
            ch.plugin.as_ref().unwrap().notes_url.as_deref(),
            Some("https://example.invalid/notes/328")
        );
        let reparsed: Channel = serde_json::from_str(&serde_json::to_string(&ch).unwrap()).unwrap();
        assert_eq!(reparsed, ch);
    }

    #[test]
    fn manifest_without_editor_plugins_parses() {
        // Back-compat: no `editor_plugins` key → empty map (every manifest so far).
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-07-13T00:00:00Z",
            "expires_at": "2027-07-13T00:00:00Z",
            "sequence": 46,
            "min_launcher_version": "0.1.0",
            "channels": {}
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert!(m.editor_plugins.is_empty());
    }

    #[test]
    fn manifest_without_anticheat_parses() {
        // Back-compat: no `anticheat` key -> empty map (every manifest so far,
        // and every manifest until Phase 3 activation).
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-08-27T00:00:00Z",
            "expires_at": "2027-08-27T00:00:00Z",
            "sequence": 63,
            "min_launcher_version": "0.1.0",
            "channels": {}
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert!(m.anticheat.is_empty());
    }

    #[test]
    fn manifest_with_anticheat_round_trips() {
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-08-27T00:00:00Z",
            "expires_at": "2027-08-27T00:00:00Z",
            "sequence": 64,
            "min_launcher_version": "0.1.0",
            "channels": {},
            "anticheat": {
                "ut4ac": {
                    "version": "1.0.9",
                    "url": "https://example.invalid/UT4AC-1.0.9.zip",
                    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "size_bytes": 33542770,
                    "consent_rev": 1,
                    "min_plugin_version": 328,
                    "disclosure_note": "initial release"
                }
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        let ac = m.anticheat.get("ut4ac").expect("ut4ac entry present");
        assert_eq!(ac.version, "1.0.9");
        assert_eq!(ac.consent_rev, 1);
        assert_eq!(ac.min_plugin_version, 328);
        assert_eq!(ac.notes_url, None);
        let reparsed: Manifest = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(reparsed, m);
    }

    #[test]
    fn manifest_with_editor_plugins_round_trips() {
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-07-13T00:00:00Z",
            "expires_at": "2027-07-13T00:00:00Z",
            "sequence": 47,
            "min_launcher_version": "0.1.0",
            "channels": {},
            "editor_plugins": {
                "NetcodePlus": {
                    "version": 327,
                    "url": "https://example.invalid/NetcodePlus-editor-327.zip",
                    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "size_bytes": 6032896,
                    "engine_build_id": "cc4a0b0a-2c5d-4b59-8749-e3efbfe6620a",
                    "engine_changelist": 3525109
                },
                "MapForgeBridge": {
                    "version": 12,
                    "url": "https://example.invalid/MapForgeBridge-editor-12.zip",
                    "sha256": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                    "size_bytes": 341504
                }
            }
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.editor_plugins.len(), 2);
        let ncp = m
            .editor_plugins
            .get("NetcodePlus")
            .expect("NetcodePlus entry present");
        assert_eq!(ncp.version, 327);
        assert_eq!(ncp.engine_changelist, Some(3_525_109));
        assert_eq!(
            ncp.engine_build_id.as_deref(),
            Some("cc4a0b0a-2c5d-4b59-8749-e3efbfe6620a")
        );
        // An entry without the engine stamp / notes parses with those as None.
        let mfb = m
            .editor_plugins
            .get("MapForgeBridge")
            .expect("MapForgeBridge entry present");
        assert!(mfb.engine_build_id.is_none());
        assert!(mfb.engine_changelist.is_none());
        assert!(mfb.notes_url.is_none());

        let reparsed: Manifest = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(reparsed, m);
    }

    #[test]
    fn plugin_rejects_non_integer_version() {
        // The plugin version is a single incrementing integer, not semver — a
        // "2.0"-style string must be rejected.
        let json = r#"{
            "paks": {},
            "plugin": {
                "version": "2.0",
                "url": "https://example.invalid/x.zip",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 1
            }
        }"#;
        assert!(serde_json::from_str::<Channel>(json).is_err());
    }
}
