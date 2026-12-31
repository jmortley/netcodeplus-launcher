//! Signed historical evidence, not installation or download authorization.
//!
//! Capture is strictly verified at installation time. Later verification ignores
//! freshness, launcher-version and sequence policy only for restoration, and
//! exposes no verified manifest. Evidence authenticates a signed offer; it does
//! not prove that an installation happened or that local backups are genuine.
//! Callers must independently check backup hashes against the returned entry,
//! retain evidence durably, and use current strict manifest verification for
//! every install/download. No filesystem or restoration operations live here.

use std::io::{self, Write};

use chrono::{DateTime, Utc};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::{ConvergenceEntry, Error, Manifest, ManifestSignatures, Result, TrustRoot};

/// Maximum encoded evidence size (1 MiB), enforced before deserialization and
/// during serialization. Callers reading files must also bound their reads.
pub const MAX_CONVERGENCE_EVIDENCE_BYTES: usize = 1024 * 1024;

/// Exact manifest JSON and both detached signature texts retained for restoration.
///
/// Private contents cannot be used as a general verified [`Manifest`]. Loading
/// evidence does not authenticate it; always call [`Self::verify_for_restore`].
/// There is intentionally no `Deserialize` implementation or manifest accessor.
#[derive(Debug, Clone)]
pub struct ConvergenceInstallationEvidence {
    wire: EvidenceWire,
}

/// Authenticated historical Convergence offer, strictly for restoration.
///
/// This opaque type is not installation/download authorization. It has no
/// `Deref`, implicit conversion, serialization, or public constructor, so it
/// cannot accidentally be passed where a raw [`ConvergenceEntry`] is required.
///
/// Type-safety limitation: APIs accepting raw entries still cannot enforce
/// freshness. A caller can explicitly borrow and clone the entry below; that
/// must never authorize installation/download. Such operations always require
/// current [`Manifest::load_and_verify`] policy checks.
///
/// ```compile_fail
/// use ncp_manifest::{ConvergenceEntry, ConvergenceRestoreEvidence};
/// fn requires_install_entry(_: &ConvergenceEntry) {}
/// fn historical_is_not_install_authority(evidence: &ConvergenceRestoreEvidence) {
///     requires_install_entry(evidence);
/// }
/// ```
#[derive(Debug, Clone)]
pub struct ConvergenceRestoreEvidence {
    entry: ConvergenceEntry,
}

impl ConvergenceRestoreEvidence {
    /// Read-only historical entry for checking restoration hashes/allowlists.
    /// Never use this borrowed entry (or a clone) to install or download.
    pub fn entry_for_restore(&self) -> &ConvergenceEntry {
        &self.entry
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceWire {
    manifest_json: String,
    minisig: String,
    slh_dsa: String,
}

impl ConvergenceInstallationEvidence {
    /// Retain exact signed bytes only after normal, strict installation checks.
    ///
    /// This does not install anything. The caller must persist the result as part
    /// of its installation transaction. Expired/replayed manifests cannot be
    /// captured, and a missing Convergence offer is rejected.
    pub fn capture(
        json_bytes: &[u8],
        signatures: &ManifestSignatures,
        trust_root: &TrustRoot,
        now: DateTime<Utc>,
        current_launcher_version: &Version,
        min_sequence: u64,
    ) -> Result<Self> {
        let size = json_bytes
            .len()
            .checked_add(signatures.minisig.len())
            .and_then(|n| n.checked_add(signatures.slh_dsa.len()))
            .ok_or(Error::ConvergenceEvidenceTooLarge)?;
        if size > MAX_CONVERGENCE_EVIDENCE_BYTES {
            return Err(Error::ConvergenceEvidenceTooLarge);
        }
        let manifest = Manifest::load_and_verify(
            json_bytes,
            signatures,
            trust_root,
            now,
            current_launcher_version,
            min_sequence,
        )?;
        if manifest.convergence.is_none() {
            return Err(Error::ConvergenceOfferMissing);
        }
        let evidence = Self {
            wire: EvidenceWire {
                // Successful JSON parsing above guarantees UTF-8, but retain the
                // exact document rather than reserializing the parsed manifest.
                manifest_json: std::str::from_utf8(json_bytes)
                    .map_err(|_| Error::ConvergenceEvidenceEncoding)?
                    .to_owned(),
                minisig: signatures.minisig.clone(),
                slh_dsa: signatures.slh_dsa.clone(),
            },
        };
        evidence.to_bytes()?;
        Ok(evidence)
    }

    /// Encode for durable storage, with a hard limit on serialized size.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut writer = BoundedWriter(Vec::new());
        serde_json::to_writer(&mut writer, &self.wire)
            .map_err(|_| Error::ConvergenceEvidenceTooLarge)?;
        Ok(writer.0)
    }

    /// Load bounded, untrusted evidence. No signature verification occurs here.
    /// Missing/duplicate/unknown fields and malformed envelopes are rejected.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CONVERGENCE_EVIDENCE_BYTES {
            return Err(Error::ConvergenceEvidenceTooLarge);
        }
        Ok(Self {
            wire: serde_json::from_slice(bytes)?,
        })
    }

    /// Authenticate historical evidence and return only the restoration offer.
    ///
    /// Both signatures must pass the same trust-root verification as normal
    /// manifests, before parsing. Supported schema and safe pak filenames remain
    /// required. Expiry, minimum launcher version and sequence are deliberately
    /// irrelevant to historical restoration. The returned restore-only offer MUST NOT be
    /// used to authorize installation or downloading, even if its URL exists.
    /// The caller supplies trusted keys, never keys taken from the evidence.
    pub fn verify_for_restore(&self, trust_root: &TrustRoot) -> Result<ConvergenceRestoreEvidence> {
        let signatures = ManifestSignatures {
            minisig: self.wire.minisig.clone(),
            slh_dsa: self.wire.slh_dsa.clone(),
        };
        crate::verify_signatures(self.wire.manifest_json.as_bytes(), &signatures, trust_root)?;
        let manifest: Manifest = serde_json::from_str(&self.wire.manifest_json)?;
        if manifest.schema_version != crate::SUPPORTED_SCHEMA_VERSION {
            return Err(Error::SchemaVersionUnsupported {
                got: manifest.schema_version,
                supported: crate::SUPPORTED_SCHEMA_VERSION,
            });
        }
        for (channel_name, channel) in &manifest.channels {
            for (pak_id, pak) in &channel.paks {
                if !crate::is_safe_pak_filename(&pak.pak_filename) {
                    return Err(Error::UnsafePakFilename {
                        channel: channel_name.clone(),
                        pak_id: pak_id.clone(),
                        filename: pak.pak_filename.clone(),
                    });
                }
            }
        }
        manifest
            .convergence
            .map(|entry| ConvergenceRestoreEvidence { entry })
            .ok_or(Error::ConvergenceOfferMissing)
    }
}

struct BoundedWriter(Vec<u8>);

impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_CONVERGENCE_EVIDENCE_BYTES - self.0.len() {
            return Err(io::Error::other("Convergence evidence exceeds size limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
