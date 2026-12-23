//! The Servers tab's list, plus the hubs seen before that it does not have.
//!
//! [`crate::commands::list_servers`] returns the master server's list or an
//! error and nothing else, so a list that failed to load, or came back without
//! its hubs, left the tab with nothing to offer. This command wraps it. Every
//! good list is folded into a small local record of hubs
//! ([`ncp_host::servers_seen`]), and the answer carries the remembered hubs that
//! the current list lacks. A failed fetch is an answer too (`error` is set and
//! `live` is not), so the tab can still show those hubs and a Refresh button.
//!
//! The record is a convenience. Nothing here can fail the list: if the record
//! cannot be read or written, the list is returned as it is.

use std::time::{SystemTime, UNIX_EPOCH};

use ncp_host::servers_seen::{self, RecentHub, SEEN_HUBS_FILE};
use serde::Serialize;
use serde_json::Value;

/// What the frontend gets for one refresh of the server list.
#[derive(Debug, Serialize)]
pub struct ServerListing {
    /// The master server's raw `GameServer[]` JSON. `None` when the fetch
    /// failed or the answer was not a list.
    pub live: Option<String>,
    /// Why there is no list, when there is none.
    pub error: Option<String>,
    /// Hubs seen in earlier lists that are not in this one, trusted first.
    pub recent: Vec<RecentHub>,
    /// Set when the local record could not be used. The list is unaffected.
    pub record_error: Option<String>,
}

/// Split a fetch result into the raw list, its parsed entries, and the reason
/// there is no list. An answer that is not a JSON array (an error object, a
/// proxy's HTML page) counts as no list.
fn sort_out(
    fetched: Result<String, String>,
) -> (Option<String>, Option<Vec<Value>>, Option<String>) {
    match fetched {
        Err(error) => (None, None, Some(error)),
        Ok(text) => match servers_seen::parse_list(&text) {
            Some(entries) => (Some(text), Some(entries), None),
            None => (
                None,
                None,
                Some("the master server did not return a server list".to_owned()),
            ),
        },
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Fetch the server list and say which hubs seen earlier are missing from it.
/// Never fails: see [`ServerListing`].
#[tauri::command]
pub async fn list_servers_with_recent(app: tauri::AppHandle) -> ServerListing {
    let (live, entries, error) = sort_out(crate::commands::list_servers().await);

    // The record lives beside state.json, in its own file, so it never takes
    // part in state.json's read-modify-write.
    let record = match crate::commands::state_path(&app) {
        Ok(state) => state.with_file_name(SEEN_HUBS_FILE),
        Err(reason) => {
            return ServerListing {
                live,
                error,
                recent: Vec::new(),
                record_error: Some(reason),
            }
        }
    };

    let now = unix_now();
    let folded = tauri::async_runtime::spawn_blocking(move || {
        servers_seen::record_and_find_missing(&record, entries.as_deref(), now)
    })
    .await;
    let (recent, record_error) = match folded {
        Ok((recent, write_error)) => (recent, write_error.map(|e| e.to_string())),
        Err(join_error) => (Vec::new(), Some(join_error.to_string())),
    };
    ServerListing {
        live,
        error,
        recent,
        record_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_passed_through_untouched_with_its_entries() {
        let text = r#"[{"serverAddress":"203.0.113.5","serverPort":7777}]"#.to_owned();
        let (live, entries, error) = sort_out(Ok(text.clone()));
        assert_eq!(live.as_deref(), Some(text.as_str()));
        assert_eq!(entries.map(|e| e.len()), Some(1));
        assert_eq!(error, None);
    }

    #[test]
    fn an_empty_list_is_still_a_list() {
        let (live, entries, error) = sort_out(Ok("[]".to_owned()));
        assert_eq!(live.as_deref(), Some("[]"));
        assert_eq!(entries, Some(Vec::new()));
        assert_eq!(error, None);
    }

    #[test]
    fn a_failed_fetch_keeps_its_reason_and_has_no_list() {
        let (live, entries, error) = sort_out(Err("HTTP 500".to_owned()));
        assert_eq!(live, None);
        assert_eq!(entries, None);
        assert_eq!(error.as_deref(), Some("HTTP 500"));
    }

    #[test]
    fn an_answer_that_is_not_a_list_counts_as_no_list() {
        for body in [
            r#"{"errorCode":"errors.com.epicgames"}"#,
            "<html>502</html>",
            "",
        ] {
            let (live, entries, error) = sort_out(Ok(body.to_owned()));
            assert_eq!(live, None, "{body}");
            assert_eq!(entries, None, "{body}");
            assert!(error.is_some(), "{body}");
        }
    }
}
