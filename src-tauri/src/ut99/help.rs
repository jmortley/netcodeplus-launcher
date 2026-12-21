//! The UT99 tab's help view: download PG's help snapshot the signed manifest
//! names and hand the checked text to the webview.
//!
//! The text is HTML, but the webview never inserts it as HTML: `src/ut99-help.ts`
//! parses it into an inert document and rebuilds only plain elements from it.

use ncp_host::ut99::help::{self, HelpError};
use tauri::AppHandle;

use super::fetch_verify;

/// The verified help text, or `None` when the manifest names no help yet.
///
/// Fetches and verifies the manifest like every other UT99 command, then
/// downloads the help with a cap of the size the manifest names (never above
/// [`help::MAX_HELP_BYTES`]) and checks its SHA-256 before returning it.
#[tauri::command]
pub async fn ut99_help(app: AppHandle) -> Result<Option<String>, String> {
    let (manifest, _) = fetch_verify(&app).await?;
    let (entry, limit) = match help::download_limit(manifest.help.as_ref()) {
        Ok(found) => found,
        Err(HelpError::NotPublished) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let client = super::metadata_client(super::METADATA_TIMEOUT).map_err(|e| e.to_string())?;
    let bytes = match super::log::scope(ncp_net::fetch_bytes(&client, &entry.url, limit)).await {
        Ok(bytes) => bytes,
        Err(ncp_net::NetError::ResponseTooLarge { .. }) => {
            return Err(HelpError::TooLarge { max: limit }.to_string())
        }
        Err(e) => return Err(e.to_string()),
    };
    help::verify(entry, bytes)
        .map(Some)
        .map_err(|e| e.to_string())
}
