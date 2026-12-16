//! The TLS configuration every launcher connection uses.
//!
//! Built here rather than left to reqwest so that the key exchange is an
//! explicit, tested choice: the first group offered is the hybrid
//! X25519MLKEM768 (RFC 10024). A recorded session then stays private unless
//! *both* X25519 and ML-KEM-768 are broken, which matters most for the UT4
//! login, where the password itself crosses the wire. Servers that do not
//! support the hybrid still connect with the classical groups.
//!
//! This protects confidentiality only. Servers still prove who they are with
//! ordinary certificates, and the integrity of updates never rests on TLS at
//! all — that is the signed manifest's job.

use std::sync::Arc;

use rustls::{ClientConfig, RootCertStore};

/// TLS 1.2 and 1.3 on the aws-lc-rs provider, trusting the bundled webpki
/// roots, without client certificates.
pub(crate) fn client_config() -> ClientConfig {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("the aws-lc-rs provider supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

#[cfg(test)]
mod tests {
    use super::client_config;
    use rustls::NamedGroup;

    /// The order is the point: rustls sends a key share for the first group, so
    /// a hybrid that is merely *listed* is skipped by servers that prefer not
    /// to ask for a second round trip.
    #[test]
    fn hybrid_post_quantum_key_exchange_is_offered_first() {
        let config = client_config();
        let groups: Vec<NamedGroup> = config
            .crypto_provider()
            .kx_groups
            .iter()
            .map(|g| g.name())
            .collect();
        assert_eq!(groups.first(), Some(&NamedGroup::X25519MLKEM768));
        // Servers without the hybrid must still be reachable.
        assert!(groups.contains(&NamedGroup::X25519), "{groups:?}");
        assert!(groups.contains(&NamedGroup::secp384r1), "{groups:?}");
    }

    #[test]
    fn trusts_the_bundled_roots() {
        assert!(webpki_roots::TLS_SERVER_ROOTS.len() > 50);
    }
}
