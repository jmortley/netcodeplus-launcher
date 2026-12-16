//! The manifest's second, post-quantum signature: SLH-DSA-SHA2-256s (FIPS 205).
//!
//! Every manifest carries two independent signatures and must pass both. The
//! minisign one is Ed25519, which rests on a 256-bit elliptic curve. This one
//! rests only on SHA-2, so a forger has to break two unrelated problems, and a
//! mistake in this newer code cannot make verification weaker than minisign
//! alone.
//!
//! # File format
//!
//! Two lines of text: the algorithm name, then the base64 signature.
//!
//! ```text
//! slh-dsa-sha2-256s
//! <base64 of 29,792 bytes>
//! ```
//!
//! The signature is "pure" SLH-DSA over the exact manifest bytes with
//! [`CONTEXT`] as its context string, so a signature this key ever makes over
//! something else can never pass as a manifest.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use fips205::slh_dsa_sha2_256s as scheme;
use fips205::traits::{SerDes, Verifier};

use crate::error::{Error, Result};

/// First line of the signature file.
pub const ALGORITHM: &str = "slh-dsa-sha2-256s";

/// SLH-DSA context string. Part of what is signed; the signing tool must use
/// the same value.
pub const CONTEXT: &[u8] = b"ncp-launcher-manifest-v1";

/// An SLH-DSA-SHA2-256s public key.
#[derive(Clone)]
pub struct SlhDsaPublicKey(scheme::PublicKey);

impl SlhDsaPublicKey {
    /// Parse the base64 of the raw 64-byte public key, as the signing tool
    /// prints it.
    ///
    /// # Errors
    ///
    /// [`Error::SlhDsaKeyMalformed`] if it is not base64 of exactly 64 bytes.
    pub fn from_base64(text: &str) -> Result<Self> {
        let bytes: [u8; scheme::PK_LEN] = STANDARD
            .decode(text)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or(Error::SlhDsaKeyMalformed)?;
        scheme::PublicKey::try_from_bytes(bytes)
            .map(Self)
            .map_err(|_| Error::SlhDsaKeyMalformed)
    }
}

impl std::fmt::Debug for SlhDsaPublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SlhDsaPublicKey(..)")
    }
}

/// Check `signature_text` over `message` against any one of `trusted`.
///
/// An empty `trusted` list verifies nothing: it is an error, never a pass.
pub(crate) fn verify(
    message: &[u8],
    signature_text: &str,
    trusted: &[SlhDsaPublicKey],
) -> Result<()> {
    let mut lines = signature_text.lines().map(str::trim);
    match lines.next() {
        Some(ALGORITHM) => {}
        _ => {
            return Err(Error::SlhDsaSignatureMalformed(format!(
                "expected `{ALGORITHM}` on the first line"
            )))
        }
    }
    let encoded = lines.next().unwrap_or_default();
    if lines.any(|rest| !rest.is_empty()) {
        return Err(Error::SlhDsaSignatureMalformed(
            "unexpected extra lines".to_string(),
        ));
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|e| Error::SlhDsaSignatureMalformed(e.to_string()))?;
    let got = bytes.len();
    // Boxed: 29 KB is a lot to put on a worker thread's stack.
    let signature: Box<[u8; scheme::SIG_LEN]> =
        bytes.into_boxed_slice().try_into().map_err(|_| {
            Error::SlhDsaSignatureMalformed(format!(
                "expected {} bytes, got {got}",
                scheme::SIG_LEN
            ))
        })?;

    if trusted
        .iter()
        .any(|key| key.0.verify(message, &signature, CONTEXT))
    {
        Ok(())
    } else {
        Err(Error::SlhDsaSignatureInvalid)
    }
}
