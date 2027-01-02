//! Signed manifest types and verification for the NetcodePlus launcher.
//!
//! This crate is deliberately I/O-free so it can be unit-tested
//! without mocks. Networking, the filesystem, and the system clock
//! are the caller's concern; this crate is handed bytes and asked to
//! either return a verified [`Manifest`] or a typed [`Error`].
//!
//! # Verification flow
//!
//! [`Manifest::load_and_verify`] is the installation entry point and follows
//! a strict signature-first order:
//!
//! 1. Decode the minisign `.minisig` blob.
//! 2. Verify both signatures over `json_bytes`: the minisign (Ed25519)
//!    one and the SLH-DSA one (see [`slh_dsa`]). **No JSON parsing
//!    happens until both succeed**, so a malformed payload paired with
//!    a tampered signature never reaches `serde_json`.
//! 3. Parse the JSON.
//! 4. Enforce schema version, freshness (`expires_at > now`),
//!    minimum-launcher, replay-protection (`sequence >= min_sequence`),
//!    and pak-filename-safety (no path traversal) invariants.

pub mod convergence_evidence;
mod error;
mod schema;
#[cfg(feature = "season")]
pub mod season;
pub mod slh_dsa;
#[cfg(feature = "ut2004")]
pub mod ut2004;
#[cfg(feature = "ut99")]
pub mod ut99;

use chrono::{DateTime, Utc};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use tracing::debug;

pub use crate::convergence_evidence::{
    ConvergenceInstallationEvidence, ConvergenceRestoreEvidence, MAX_CONVERGENCE_EVIDENCE_BYTES,
};
pub use crate::error::{Error, Result};
pub use crate::schema::{
    Announcement, AnticheatEntry, Channel, ConvergenceEntry, EditorPluginEntry, GameInstaller,
    HexError, LauncherEntry, Manifest, ManifestPak, PluginEntry, Sha256Digest,
    SUPPORTED_SCHEMA_VERSION,
};
pub use crate::slh_dsa::SlhDsaPublicKey;

/// The public keys a manifest must be signed with.
#[derive(Debug, Clone)]
pub struct TrustRoot {
    /// The minisign (Ed25519) key.
    pub minisign: PublicKey,
    /// The SLH-DSA keys. A valid signature from any **one** of them is
    /// enough, so a backup key can take over if the primary is lost. An empty
    /// list trusts nothing.
    pub slh_dsa: Vec<SlhDsaPublicKey>,
}

/// The text of a manifest's two detached signature files. Both are required.
#[derive(Debug, Clone)]
pub struct ManifestSignatures {
    /// `manifest.json.minisig`.
    pub minisig: String,
    /// `manifest.json.slhdsa`.
    pub slh_dsa: String,
}

impl Manifest {
    /// Verify a signed manifest and return the parsed value.
    ///
    /// Both `signatures` must verify against `trust_root`. The minisign
    /// one is the full text of a `.minisig` file (including the
    /// `untrusted comment` and `trusted comment` lines); hashed-mode
    /// signatures are required and legacy ones are rejected.
    ///
    /// # Errors
    ///
    /// - [`Error::SignatureMalformed`] if `signature_text` is not a
    ///   parseable minisign `.minisig` blob.
    /// - [`Error::SignatureInvalid`] if the signature parses but does
    ///   not verify against the minisign key.
    /// - [`Error::SlhDsaSignatureMalformed`] /
    ///   [`Error::SlhDsaSignatureInvalid`] for the same two failures of
    ///   the second signature.
    /// - [`Error::Json`] if the bytes verified but are not a valid
    ///   manifest JSON document.
    /// - [`Error::SchemaVersionUnsupported`] for unrecognised
    ///   `schema_version`.
    /// - [`Error::Expired`] if `expires_at <= now`.
    /// - [`Error::LauncherTooOld`] if a newer launcher is required.
    /// - [`Error::SequenceTooOld`] if `sequence < min_sequence`, i.e. an
    ///   older manifest replayed by an active attacker.
    /// - [`Error::UnsafePakFilename`] if any pak's `pak_filename` is not a
    ///   single flat filename safe to write into the install directory
    ///   (path-traversal guard).
    ///
    /// `min_sequence` is the highest manifest `sequence` the launcher has
    /// previously accepted (persist it across runs); pass `0` on first
    /// run to accept any sequence.
    pub fn load_and_verify(
        json_bytes: &[u8],
        signatures: &ManifestSignatures,
        trust_root: &TrustRoot,
        now: DateTime<Utc>,
        current_launcher_version: &Version,
        min_sequence: u64,
    ) -> Result<Self> {
        // 1. Decode and verify both signatures first. Any failure here
        //    short-circuits before serde_json sees a single byte.
        verify_signatures(json_bytes, signatures, trust_root)?;

        // 2. Parse the (now-trusted) JSON.
        let manifest: Manifest = serde_json::from_slice(json_bytes)?;

        // 3. Enforce invariants. Cheapest check first.
        Envelope {
            schema_version: manifest.schema_version,
            supported_schema_version: SUPPORTED_SCHEMA_VERSION,
            expires_at: manifest.expires_at,
            min_launcher_version: &manifest.min_launcher_version,
            sequence: manifest.sequence,
        }
        .check(now, current_launcher_version, min_sequence)?;

        // Path-traversal guard: the installer joins each `pak_filename` onto
        // the paks/plugins directory to place the downloaded bytes, so a name
        // containing a separator or `..` could escape the install tree. Enforce
        // this behind the signature — a mistaken or compromised signing run
        // must not be able to direct a write outside the game directory.
        for (channel_name, channel) in &manifest.channels {
            for (pak_id, pak) in &channel.paks {
                if !is_safe_pak_filename(&pak.pak_filename) {
                    return Err(Error::UnsafePakFilename {
                        channel: channel_name.clone(),
                        pak_id: pak_id.clone(),
                        filename: pak.pak_filename.clone(),
                    });
                }
            }
        }

        Ok(manifest)
    }
}

/// Verify both of a manifest's signatures over `json_bytes` against
/// `trust_root`: the minisign (Ed25519) one, pre-hashed only (legacy
/// signatures are refused), then the SLH-DSA one (see [`slh_dsa`]).
///
/// The first step for every manifest kind: nothing may parse the bytes until
/// this has returned `Ok`. Shared by every manifest kind (base, UT99,
/// Convergence historical evidence); historical evidence cannot weaken the
/// installation policy enforced by Manifest::load_and_verify.
pub(crate) fn verify_signatures(
    json_bytes: &[u8],
    signatures: &ManifestSignatures,
    trust_root: &TrustRoot,
) -> Result<()> {
    let signature = Signature::decode(&signatures.minisig)
        .map_err(|err| Error::SignatureMalformed(err.to_string()))?;
    trust_root
        .minisign
        .verify(json_bytes, &signature, false)
        .map_err(|_| Error::SignatureInvalid)?;
    slh_dsa::verify(json_bytes, &signatures.slh_dsa, &trust_root.slh_dsa)?;
    debug!(
        json_len = json_bytes.len(),
        "both manifest signatures verified"
    );
    Ok(())
}

/// The fields every manifest kind carries, and the invariants checked on them
/// once the signature has verified.
pub(crate) struct Envelope<'a> {
    pub(crate) schema_version: u32,
    pub(crate) supported_schema_version: u32,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) min_launcher_version: &'a Version,
    pub(crate) sequence: u64,
}

impl Envelope<'_> {
    /// Schema version, freshness, minimum launcher and replay sequence, in
    /// that order.
    pub(crate) fn check(
        &self,
        now: DateTime<Utc>,
        current_launcher_version: &Version,
        min_sequence: u64,
    ) -> Result<()> {
        if self.schema_version != self.supported_schema_version {
            return Err(Error::SchemaVersionUnsupported {
                got: self.schema_version,
                supported: self.supported_schema_version,
            });
        }
        if self.expires_at <= now {
            return Err(Error::Expired {
                expires_at: self.expires_at,
                now,
            });
        }
        if self.min_launcher_version > current_launcher_version {
            return Err(Error::LauncherTooOld {
                required: self.min_launcher_version.clone(),
                current: current_launcher_version.clone(),
            });
        }
        // Anti-replay / anti-downgrade: reject a manifest older than the
        // highest sequence we have already accepted, even though its
        // signature and `expires_at` still check out.
        if self.sequence < min_sequence {
            return Err(Error::SequenceTooOld {
                got: self.sequence,
                minimum: min_sequence,
            });
        }
        Ok(())
    }
}

/// Returns `true` only when `name` is a single, flat filename safe to join
/// onto the install directory: no path separators, no `.`/`..` traversal, no
/// drive/UNC prefix, and no reserved or control characters.
///
/// Checked with explicit character rules rather than [`std::path`] so the
/// verdict is identical regardless of the OS the launcher is built or run on —
/// a Linux build does not treat `\` or `:` as path-significant, but the Windows
/// client that consumes this manifest does, so `..\\evil` must be rejected on
/// both.
fn is_safe_pak_filename(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    // Separators (`/` `\`), the Windows drive/ADS colon, and the reserved
    // wildcard/redirection set. `is_control` additionally covers NUL and other
    // control bytes.
    const FORBIDDEN: &[char] = &['/', '\\', ':', '<', '>', '"', '|', '?', '*'];
    !name
        .chars()
        .any(|c| FORBIDDEN.contains(&c) || c.is_control())
}

#[cfg(test)]
mod tests {
    use super::is_safe_pak_filename;

    #[test]
    fn accepts_plain_filenames() {
        for ok in [
            "UTPlus-WindowsNoEditor.pak",
            "ncutplus.pak",
            "NetcodePlus_1.2.3.zip",
            "a.b.c.pak",
            "..leadingdots.pak",
        ] {
            assert!(is_safe_pak_filename(ok), "should accept {ok:?}");
        }
    }

    #[test]
    fn rejects_traversal_separators_and_reserved() {
        for bad in [
            "",
            ".",
            "..",
            "../evil.pak",
            "..\\evil.pak",
            "a/b.pak",
            "a\\b.pak",
            "/etc/cron.d/evil",
            "C:\\Windows\\System32\\evil.dll",
            "\\\\unc\\share\\x.pak",
            "evil.pak\0.png",
            "name:stream",
            "weird*.pak",
        ] {
            assert!(!is_safe_pak_filename(bad), "should reject {bad:?}");
        }
    }
}
