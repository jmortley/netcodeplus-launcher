//! Season 6 and launcher updates share the launcher's publisher keys.
//! The signed purpose, channel and schema identify a season inventory. Its
//! sequence is tracked independently of updates.

use ncp_manifest::TrustRoot;

use crate::trust_root;

/// Use the same Ed25519 key and the same daily and backup SLH-DSA keys as
/// updates. A build missing either kind of key must keep downloads disabled.
pub(super) fn trust_root() -> Option<TrustRoot> {
    if trust_root::PUBLIC_KEY_B64.is_empty() || trust_root::SLH_DSA_PUBLIC_KEYS_B64.is_empty() {
        return None;
    }
    Some(trust_root::trust_root())
}

#[cfg(test)]
mod tests {
    #[test]
    fn season_uses_the_launcher_publisher() {
        let season = super::trust_root().expect("the season can verify releases");
        let updates = crate::trust_root::trust_root();
        assert_eq!(season.minisign, updates.minisign);
        assert_eq!(season.slh_dsa.len(), updates.slh_dsa.len());
    }
}
