//! HTTPS fetch + streaming SHA-256 verification for the NetcodePlus
//! launcher.
//!
//! Four narrow concerns:
//!
//! - [`fetch_text`] / [`fetch_bytes`]: bounded full-buffer GET for
//!   small responses (the signed manifest and its `.minisig`).
//! - [`download`]: streaming GET that hashes as it goes, refuses
//!   bodies larger than the manifest's declared size, and atomically
//!   replaces the destination on success.
//! - [`StrictClient`]: control requests that need the exact status, HTTPS
//!   only, and never follow a redirect.
//! - [`RangedClient`]: one stored object through a link that is itself a
//!   secret, from any byte on.
//!
//! Network trust comes from rustls-tls + a bundled webpki root list
//! (set in [`Client::new`]); content trust comes from the signed
//! manifest, not from TLS, the URL, or the server.

mod client;
mod download;
mod error;
mod fetch;
mod ranged;
mod strict;
mod tls;

pub use crate::client::{Client, ClientConfig};
pub use crate::download::{download, download_resumable, hash_file, DownloadOutcome};
pub use crate::error::{NetError, Result};
pub use crate::fetch::{
    fetch_bytes, fetch_text, fetch_text_conditional, fetch_text_with_headers, post_form, post_json,
    Conditional, DEFAULT_MAX_MANIFEST_BYTES,
};
pub use crate::ranged::{
    ranged_start, RangedBody, RangedClient, RangedHead, RangedLost, RangedRefusal,
};
pub use crate::strict::{StrictClient, StrictMethod, StrictResponse};
