//! Compiled-in trust root: the public keys every update manifest must be
//! signed with.
//!
//! A manifest needs **two** signatures: one from the minisign (Ed25519) key and
//! one from an SLH-DSA key. Ed25519 rests on a 256-bit elliptic curve, a class
//! the NSA told vendors to move away from in December 2026. SLH-DSA rests only
//! on SHA-2. Requiring both means an update channel takeover needs both keys.
//!
//! # The minisign key
//!
//! The matching **private** key never touches a build server or this repo. It
//! lives encrypted on disk, and its passphrase is derived from a YubiKey
//! challenge-response credential (see the project's signing ceremony notes), so
//! signing requires physical possession of a provisioned YubiKey. Rotating this
//! key is a breaking change: every already-installed launcher trusts only the
//! value baked in here, so a rotation requires shipping a new launcher build.
//!
//! This is the minisign public key in raw base64 form (the value `rsign`/
//! `minisign` print after `-P`, i.e. the second line of `netcodeplus.pub`
//! without the `untrusted comment:` header). [`minisign_verify::PublicKey::
//! from_base64`] parses exactly this form.
//!
//! # The SLH-DSA keys
//!
//! Made and used with `tools/manifest-slhdsa.mjs`; the values here are the
//! contents of its `.pub` files. The first is the everyday key. The second is a
//! backup whose secret half is kept offline under a different passphrase: either
//! one is accepted, so losing the first does not strand every installed
//! launcher.

use minisign_verify::PublicKey;
use ncp_manifest::{SlhDsaPublicKey, TrustRoot};

/// The launcher's root signing public key (minisign / Ed25519, base64).
///
/// Generated 2026-05-31 via the YubiKey-backed signing ceremony.
pub const PUBLIC_KEY_B64: &str = "RWSBsJd2OGt1NABcQTevaMe6jyptpP+DaGtAVVJwXSG2rkw7UIruxj/y";

/// The SLH-DSA public keys (base64): the everyday key, then the offline backup.
///
/// Generated 2026-12-16. An empty list would make the launcher refuse every
/// manifest, and [`tests::has_an_everyday_and_a_backup_slh_dsa_key`] keeps a
/// build like that from being released.
pub const SLH_DSA_PUBLIC_KEYS_B64: &[&str] = &[
    "5dYcNyAk26Dv000mo/qyJhMZQz3ewvzWiHVYo6Q9w7UrVT2A4JS+cEVnriAVwDQyFC1CCzXDFBxSkoQ0wrX+wA==",
    "ZurlpfQHBSSEuXQcFUZQ3Jot3GrDsrAmB1DvaRDJQvR/SAbZAnPzlcp8b0kZIW0ToWhY9cZ8l+ATmnDMFXSJOw==",
];

/// Everything a manifest must verify against.
pub fn trust_root() -> TrustRoot {
    TrustRoot {
        minisign: public_key(),
        slh_dsa: SLH_DSA_PUBLIC_KEYS_B64
            .iter()
            .map(|key| {
                SlhDsaPublicKey::from_base64(key)
                    .expect("compiled-in SLH-DSA public key must be valid base64")
            })
            .collect(),
    }
}

/// Parse the compiled-in minisign public key.
///
/// Infallible in practice: the input is a compile-time constant validated by
/// [`trust_root_parses`], so a failure here means the constant was edited to an
/// invalid value and is caught by that test before shipping.
fn public_key() -> PublicKey {
    PublicKey::from_base64(PUBLIC_KEY_B64)
        .expect("compiled-in trust-root public key must be valid base64 minisign key")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The compiled-in key must parse as a minisign public key, so a bad edit
    /// to the constant fails CI rather than the field.
    #[test]
    fn trust_root_parses() {
        let _ = trust_root();
    }

    #[test]
    fn has_an_everyday_and_a_backup_slh_dsa_key() {
        assert_eq!(
            SLH_DSA_PUBLIC_KEYS_B64.len(),
            2,
            "generate the keys with tools/manifest-slhdsa.mjs first"
        );
        assert_ne!(SLH_DSA_PUBLIC_KEYS_B64[0], SLH_DSA_PUBLIC_KEYS_B64[1]);
    }
}
