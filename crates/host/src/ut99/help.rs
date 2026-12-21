//! PG's help for the UT99 tab: a snapshot of the plain HTML of the website's
//! `/launcher` page, named by the signed manifest's `help` entry.
//!
//! The file is downloaded from an untrusted host like every other one; the
//! digest the manifest signs is what makes it trusted. This module decides how
//! much may be downloaded and checks what arrived. The tab never inserts the
//! text as HTML: it rebuilds plain elements from it (`src/ut99-help.ts`).

use ncp_manifest::ut99::Artifact;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// The most the launcher downloads for the help, whatever the manifest says.
/// The page is text and tables, about 100 KB in December 2026.
pub const MAX_HELP_BYTES: u64 = 2 * 1024 * 1024;

/// Why the help cannot be shown.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HelpError {
    /// The manifest names no help (none published yet, or a manifest signed
    /// before the help existed).
    #[error("no help is published yet")]
    NotPublished,

    /// The manifest names a larger file than [`MAX_HELP_BYTES`], or the host
    /// sent more than the manifest names.
    #[error("the help is larger than {max} bytes")]
    TooLarge {
        /// The most that was allowed.
        max: u64,
    },

    /// The download is shorter than the manifest says.
    #[error("the help download has {actual} bytes, the signed manifest says {expected}")]
    SizeMismatch {
        /// The size the manifest names.
        expected: u64,
        /// The size that arrived.
        actual: u64,
    },

    /// The download is not the file the manifest signs.
    #[error("the help download does not match the signed manifest")]
    DigestMismatch,

    /// The file matches its digest but is not UTF-8 text.
    #[error("the help is not text")]
    NotText,
}

/// The help entry to download and the most bytes to accept for it: the size
/// the manifest names, refused outright above [`MAX_HELP_BYTES`].
///
/// # Errors
///
/// [`HelpError::NotPublished`] without an entry, [`HelpError::TooLarge`] for
/// an entry over the limit.
pub fn download_limit(help: Option<&Artifact>) -> Result<(&Artifact, u64), HelpError> {
    let help = help.ok_or(HelpError::NotPublished)?;
    if help.size_bytes > MAX_HELP_BYTES {
        return Err(HelpError::TooLarge {
            max: MAX_HELP_BYTES,
        });
    }
    Ok((help, help.size_bytes))
}

/// Check downloaded bytes against the signed entry and return them as text.
///
/// # Errors
///
/// [`HelpError::TooLarge`] / [`HelpError::SizeMismatch`] for a body of
/// another length than the entry's, [`HelpError::DigestMismatch`] for other
/// bytes, [`HelpError::NotText`] for bytes that are not UTF-8.
pub fn verify(help: &Artifact, bytes: Vec<u8>) -> Result<String, HelpError> {
    let actual = bytes.len() as u64;
    if actual > help.size_bytes {
        return Err(HelpError::TooLarge {
            max: help.size_bytes,
        });
    }
    if actual != help.size_bytes {
        return Err(HelpError::SizeMismatch {
            expected: help.size_bytes,
            actual,
        });
    }
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    if &digest != help.sha256.as_bytes() {
        return Err(HelpError::DigestMismatch);
    }
    String::from_utf8(bytes).map_err(|_| HelpError::NotText)
}

#[cfg(test)]
mod tests {
    use ncp_manifest::Sha256Digest;

    use super::*;

    fn entry(body: &[u8]) -> Artifact {
        Artifact {
            url: "https://launcher.ut.banko.gg/ut99/help/0000000000000000.html".to_string(),
            sha256: Sha256Digest::from_bytes(Sha256::digest(body).into()),
            size_bytes: body.len() as u64,
        }
    }

    #[test]
    fn matching_bytes_come_back_as_text() {
        let body = "<h2 id=\"a\">Hello</h2><p>é</p>".as_bytes();
        let help = entry(body);
        let (named, limit) = download_limit(Some(&help)).unwrap();
        assert_eq!(limit, body.len() as u64);
        assert_eq!(
            verify(named, body.to_vec()).unwrap(),
            "<h2 id=\"a\">Hello</h2><p>é</p>"
        );
    }

    #[test]
    fn no_entry_is_not_published() {
        assert_eq!(download_limit(None), Err(HelpError::NotPublished));
    }

    #[test]
    fn an_entry_over_the_limit_is_refused_before_download() {
        let mut help = entry(b"x");
        help.size_bytes = MAX_HELP_BYTES + 1;
        assert_eq!(
            download_limit(Some(&help)),
            Err(HelpError::TooLarge {
                max: MAX_HELP_BYTES
            })
        );
        help.size_bytes = MAX_HELP_BYTES;
        assert_eq!(download_limit(Some(&help)).unwrap().1, MAX_HELP_BYTES);
    }

    #[test]
    fn a_longer_body_is_too_large() {
        let help = entry(b"<p>a</p>");
        assert_eq!(
            verify(&help, b"<p>a</p><script>".to_vec()),
            Err(HelpError::TooLarge { max: 8 })
        );
    }

    #[test]
    fn a_shorter_body_is_a_size_mismatch() {
        let help = entry(b"<p>a</p>");
        assert_eq!(
            verify(&help, b"<p>a</p".to_vec()),
            Err(HelpError::SizeMismatch {
                expected: 8,
                actual: 7
            })
        );
    }

    #[test]
    fn other_bytes_of_the_same_length_are_a_digest_mismatch() {
        let help = entry(b"<p>a</p>");
        assert_eq!(
            verify(&help, b"<p>b</p>".to_vec()),
            Err(HelpError::DigestMismatch)
        );
    }

    #[test]
    fn bytes_that_match_but_are_not_utf8_are_not_text() {
        let body = [0xff, 0xfe, 0x00];
        assert_eq!(
            verify(&entry(&body), body.to_vec()),
            Err(HelpError::NotText)
        );
    }
}
