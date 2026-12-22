//! Hubs the launcher has recently seen in the master server's list.
//!
//! The Servers tab shows whatever the master server returns. When that list
//! cannot be fetched, comes back empty, or has lost some of its hubs, a player
//! has no way to reach a hub from the launcher. This module keeps a small local
//! record of the hubs seen in earlier lists, so the UI can offer the ones that
//! are not listed right now, labelled as not live.
//!
//! What is kept per hub: its address and port, its names, its trust level and
//! the few attributes a hub row needs. Player lists and player counts are never
//! stored. Nothing here talks to the network.
//!
//! The list itself is not trusted input. Anyone can register a server with the
//! master server, so every value is bounded, and when the record is full the
//! hubs the master server marked as trusted are kept ahead of the rest. That
//! trust level is set by the master server and cannot be chosen by whoever
//! registers a server.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tempfile::NamedTempFile;

/// File name of the record, kept beside the launcher's `state.json`.
pub const SEEN_HUBS_FILE: &str = "servers-seen.json";

/// How long a hub stays on offer after it was last listed.
pub const KEEP_SECS: u64 = 7 * 24 * 60 * 60;

/// Most hubs kept. A healthy list has a few dozen.
pub const MAX_HUBS: usize = 128;

/// Longest text value kept from an entry, in characters.
const MAX_TEXT_CHARS: usize = 128;

/// A record larger than this is ignored on load (it is never written that big).
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// A changed `last_seen` alone is only worth a write once it has moved this far.
const RESAVE_AFTER_SECS: u64 = 5 * 60;

const FORMAT_VERSION: u32 = 1;

/// The attributes a hub row and its Join button read: the name, the trust
/// level, the two that say it is a hub, and the flags (bit 1 means the hub asks
/// for a password, which the player types at Join; no password is ever in the
/// list). Everything else is dropped.
const KEPT_ATTRIBUTES: &[&str] = &[
    "UT_SERVERNAME_s",
    "UT_SERVERTRUSTLEVEL_i",
    "GAMEMODE_s",
    "MAPNAME_s",
    "UT_SERVERFLAGS_i",
];

/// The local record: one entry per hub, keyed by `address:port`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SeenHubs {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub hubs: BTreeMap<String, SeenHub>,
}

/// One remembered hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeenHub {
    /// Unix seconds of the last list this hub appeared in.
    pub last_seen: u64,
    /// The hub's list entry, cut down to what a hub row needs.
    pub entry: Value,
}

/// A remembered hub that is not in the current list, as handed to the UI.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecentHub {
    pub key: String,
    pub last_seen: u64,
    pub entry: Value,
}

/// Parse the master server's response. Anything but a JSON array counts as no
/// list at all.
pub fn parse_list(text: &str) -> Option<Vec<Value>> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(entries)) => Some(entries),
        _ => None,
    }
}

/// Whether an entry is a hub lobby. Mirrors `isLobby` in the frontend.
fn is_lobby(entry: &Value) -> bool {
    let attribute = |name: &str| {
        entry
            .get("attributes")
            .and_then(|a| a.get(name))
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    attribute("GAMEMODE_s")
        .to_ascii_lowercase()
        .contains("lobby")
        || attribute("MAPNAME_s") == "UT-Entry"
}

/// `address:port` for a hub with a real address, else `None`. Mirrors
/// `srvHasAddr` in the frontend, and also refuses anything that does not look
/// like a host name or an IP address.
fn hub_key(entry: &Value) -> Option<String> {
    let address = entry.get("serverAddress")?.as_str()?.trim();
    if address.is_empty() || address == "0.0.0.0" || address.chars().count() > MAX_TEXT_CHARS {
        return None;
    }
    if !address
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-'))
    {
        return None;
    }
    let port = entry.get("serverPort")?.as_u64()?;
    if port == 0 || port > u64::from(u16::MAX) {
        return None;
    }
    if !is_lobby(entry) {
        return None;
    }
    Some(format!("{address}:{port}"))
}

/// Whether the master server marked this hub as trusted (level 0 or 1).
fn is_trusted(entry: &Value) -> bool {
    matches!(
        entry
            .get("attributes")
            .and_then(|a| a.get("UT_SERVERTRUSTLEVEL_i"))
            .and_then(Value::as_i64),
        Some(0 | 1)
    )
}

fn bounded_text(text: &str) -> String {
    text.chars().take(MAX_TEXT_CHARS).collect()
}

/// A text, number or boolean value, with text bounded. Anything else is dropped.
fn bounded_scalar(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => Some(Value::String(bounded_text(text))),
        Value::Number(_) | Value::Bool(_) => Some(value.clone()),
        _ => None,
    }
}

/// Cut a list entry down to what a hub row needs. Player lists and counts are
/// left out on purpose.
fn slim(entry: &Value) -> Value {
    let mut kept = Map::new();
    for name in ["serverName", "ownerName", "serverAddress"] {
        if let Some(text) = entry.get(name).and_then(Value::as_str) {
            kept.insert(name.to_owned(), Value::String(bounded_text(text.trim())));
        }
    }
    if let Some(port) = entry.get("serverPort").and_then(Value::as_u64) {
        kept.insert("serverPort".to_owned(), Value::from(port));
    }
    let mut attributes = Map::new();
    if let Some(source) = entry.get("attributes").and_then(Value::as_object) {
        for name in KEPT_ATTRIBUTES {
            if let Some(value) = source.get(*name).and_then(bounded_scalar) {
                attributes.insert((*name).to_owned(), value);
            }
        }
    }
    kept.insert("attributes".to_owned(), Value::Object(attributes));
    Value::Object(kept)
}

fn age(now: u64, last_seen: u64) -> u64 {
    // A clock set backwards must not throw the record away.
    now.saturating_sub(last_seen)
}

/// Order for offering and for keeping: trusted first, then most recent, then by
/// key so the result is stable.
fn rank(seen: &SeenHubs) -> Vec<(&String, &SeenHub)> {
    let mut ranked: Vec<(&String, &SeenHub)> = seen.hubs.iter().collect();
    ranked.sort_by(|(key_a, a), (key_b, b)| {
        is_trusted(&b.entry)
            .cmp(&is_trusted(&a.entry))
            .then(b.last_seen.cmp(&a.last_seen))
            .then(key_a.cmp(key_b))
    });
    ranked
}

/// Add the hubs of a freshly fetched list to the record, then drop what is too
/// old and trim to [`MAX_HUBS`].
pub fn remember(seen: &mut SeenHubs, live: &[Value], now: u64) {
    seen.version = FORMAT_VERSION;
    for entry in live {
        if let Some(key) = hub_key(entry) {
            seen.hubs.insert(
                key,
                SeenHub {
                    last_seen: now,
                    entry: slim(entry),
                },
            );
        }
    }
    seen.hubs
        .retain(|_, hub| age(now, hub.last_seen) <= KEEP_SECS);
    if seen.hubs.len() > MAX_HUBS {
        let keep: BTreeSet<String> = rank(seen)
            .into_iter()
            .take(MAX_HUBS)
            .map(|(key, _)| key.clone())
            .collect();
        seen.hubs.retain(|key, _| keep.contains(key));
    }
}

/// The remembered hubs that are not in the current list. `live` is `None` when
/// there is no list at all, which offers every remembered hub.
pub fn missing(seen: &SeenHubs, live: Option<&[Value]>, now: u64) -> Vec<RecentHub> {
    let listed: BTreeSet<String> = live
        .unwrap_or_default()
        .iter()
        .filter_map(hub_key)
        .collect();
    rank(seen)
        .into_iter()
        .filter(|(key, hub)| !listed.contains(*key) && age(now, hub.last_seen) <= KEEP_SECS)
        .map(|(key, hub)| RecentHub {
            key: key.clone(),
            last_seen: hub.last_seen,
            entry: hub.entry.clone(),
        })
        .collect()
}

/// Whether `new` differs from `old` enough to be written: a hub came or went,
/// an entry changed, or a `last_seen` moved by [`RESAVE_AFTER_SECS`] or more.
/// This keeps a user pressing Refresh from rewriting the file every time.
fn worth_saving(old: &SeenHubs, new: &SeenHubs) -> bool {
    if old.version != new.version || old.hubs.len() != new.hubs.len() {
        return true;
    }
    new.hubs.iter().any(|(key, hub)| match old.hubs.get(key) {
        None => true,
        Some(before) => {
            before.entry != hub.entry
                || hub.last_seen.abs_diff(before.last_seen) >= RESAVE_AFTER_SECS
        }
    })
}

/// Read the record. A missing, oversized, unreadable or newer-format file is an
/// empty record: this is a convenience, never something to fail a launch over.
pub fn load(path: &Path) -> SeenHubs {
    let small_enough = std::fs::metadata(path).is_ok_and(|meta| meta.len() <= MAX_FILE_BYTES);
    if !small_enough {
        return SeenHubs::default();
    }
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SeenHubs>(&bytes).ok())
        .filter(|seen| seen.version == FORMAT_VERSION)
        .unwrap_or_default()
}

/// Write the record: a temporary file in the same folder, then a rename over
/// `path`, so a crash never leaves half a file.
pub fn save(path: &Path, seen: &SeenHubs) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the record path has no parent folder"))?;
    std::fs::create_dir_all(parent)?;
    let json = serde_json::to_vec(seen).map_err(std::io::Error::other)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(&json)?;
    tmp.as_file_mut().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// One step for the caller: fold a fetched list (if there is one) into the
/// record at `path`, and return the remembered hubs missing from that list.
///
/// `live` is `None` when the fetch failed or did not return a list. A failed
/// write is reported through the second value and never loses the answer.
pub fn record_and_find_missing(
    path: &Path,
    live: Option<&[Value]>,
    now: u64,
) -> (Vec<RecentHub>, Option<std::io::Error>) {
    let before = load(path);
    let mut seen = before.clone();
    let mut write_error = None;
    if let Some(entries) = live {
        remember(&mut seen, entries, now);
        if worth_saving(&before, &seen) {
            write_error = save(path, &seen).err();
        }
    }
    (missing(&seen, live, now), write_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_800_000_000;

    fn hub(address: &str, port: u64, name: &str, trust: i64) -> Value {
        json!({
            "serverName": "[DS]host-1",
            "ownerName": "[DS]host-1",
            "serverAddress": address,
            "serverPort": port,
            "totalPlayers": 12,
            "maxPublicPlayers": 200,
            "publicPlayers": ["0123456789abcdef0123456789abcdef"],
            "privatePlayers": ["fedcba9876543210fedcba9876543210"],
            "attributes": {
                "UT_SERVERNAME_s": name,
                "UT_SERVERTRUSTLEVEL_i": trust,
                "GAMEMODE_s": "/Script/UnrealTournament.UTLobbyGameMode",
                "MAPNAME_s": "UT-Entry",
                "UT_PLAYERONLINE_i": 12,
                "UT_SERVERMOTD_s": "welcome"
            }
        })
    }

    fn instance(address: &str, port: u64) -> Value {
        json!({
            "serverAddress": address,
            "serverPort": port,
            "attributes": {
                "UT_SERVERNAME_s": "a match",
                "GAMEMODE_s": "/Script/UnrealTournament.UTCTFGameMode",
                "MAPNAME_s": "CTF-Pistola"
            }
        })
    }

    fn keys(recent: &[RecentHub]) -> Vec<&str> {
        recent.iter().map(|hub| hub.key.as_str()).collect()
    }

    #[test]
    fn only_hubs_with_a_real_address_are_remembered() {
        let live = vec![
            hub("203.0.113.5", 7777, "Hub A", 1),
            instance("203.0.113.5", 8000),
            hub("0.0.0.0", 7777, "No address", 1),
            hub("203.0.113.6", 0, "No port", 1),
            hub("203.0.113.7", 70_000, "Bad port", 1),
            hub("", 7777, "Empty address", 1),
            hub("evil host/../x", 7777, "Odd address", 1),
            json!("not an object"),
        ];
        let mut seen = SeenHubs::default();
        remember(&mut seen, &live, NOW);
        assert_eq!(
            seen.hubs.keys().collect::<Vec<_>>(),
            vec!["203.0.113.5:7777"]
        );
    }

    #[test]
    fn a_map_named_ut_entry_counts_as_a_hub_like_the_frontend() {
        let mut entry = instance("203.0.113.9", 7777);
        entry["attributes"]["MAPNAME_s"] = json!("UT-Entry");
        let mut seen = SeenHubs::default();
        remember(&mut seen, &[entry], NOW);
        assert!(seen.hubs.contains_key("203.0.113.9:7777"));
    }

    #[test]
    fn players_and_counts_are_never_stored() {
        let mut seen = SeenHubs::default();
        remember(&mut seen, &[hub("203.0.113.5", 7777, "Hub A", 1)], NOW);
        let stored = serde_json::to_string(&seen).unwrap();
        for forbidden in [
            "publicPlayers",
            "privatePlayers",
            "0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210",
            "totalPlayers",
            "UT_PLAYERONLINE_i",
            "UT_SERVERMOTD_s",
        ] {
            assert!(!stored.contains(forbidden), "stored {forbidden}: {stored}");
        }
        // What a hub row needs is still there.
        let entry = &seen.hubs["203.0.113.5:7777"].entry;
        assert_eq!(entry["serverAddress"], "203.0.113.5");
        assert_eq!(entry["serverPort"], 7777);
        assert_eq!(entry["attributes"]["UT_SERVERNAME_s"], "Hub A");
        assert_eq!(entry["attributes"]["UT_SERVERTRUSTLEVEL_i"], 1);
    }

    #[test]
    fn long_text_is_cut_and_nested_values_are_dropped() {
        let mut entry = hub("203.0.113.5", 7777, &"x".repeat(5000), 1);
        // Still a hub through its map name, so the entry is kept.
        entry["attributes"]["GAMEMODE_s"] = json!({"nested": ["a", "b"]});
        entry["attributes"]["UT_HUBGUID_s"] = json!("0123456789ABCDEF0123456789ABCDEF");
        let mut seen = SeenHubs::default();
        remember(&mut seen, &[entry], NOW);
        let kept = &seen.hubs["203.0.113.5:7777"].entry["attributes"];
        assert_eq!(
            kept["UT_SERVERNAME_s"].as_str().unwrap().chars().count(),
            MAX_TEXT_CHARS
        );
        assert!(kept.get("GAMEMODE_s").is_none());
        // An attribute the hub row does not read is not kept either.
        assert!(kept.get("UT_HUBGUID_s").is_none());
    }

    #[test]
    fn missing_is_what_was_seen_and_is_not_listed_now() {
        let a = hub("203.0.113.5", 7777, "Hub A", 1);
        let b = hub("203.0.113.6", 7777, "Hub B", 1);
        let mut seen = SeenHubs::default();
        remember(&mut seen, &[a.clone(), b.clone()], NOW);

        // Everything listed: nothing to offer.
        assert!(missing(&seen, Some(&[a.clone(), b.clone()]), NOW + 60).is_empty());
        // One hub dropped out of the list.
        assert_eq!(
            keys(&missing(&seen, Some(std::slice::from_ref(&a)), NOW + 60)),
            vec!["203.0.113.6:7777"]
        );
        // The list came back empty.
        assert_eq!(missing(&seen, Some(&[]), NOW + 60).len(), 2);
        // No list at all.
        assert_eq!(missing(&seen, None, NOW + 60).len(), 2);
    }

    #[test]
    fn a_hub_is_dropped_after_the_keep_window_but_not_by_a_clock_set_back() {
        let mut seen = SeenHubs::default();
        remember(&mut seen, &[hub("203.0.113.5", 7777, "Hub A", 1)], NOW);

        // Still offered at the edge of the window, gone just past it.
        assert_eq!(missing(&seen, None, NOW + KEEP_SECS).len(), 1);
        assert!(missing(&seen, None, NOW + KEEP_SECS + 1).is_empty());

        // A later list without it prunes it from the record itself.
        let mut later = seen.clone();
        remember(&mut later, &[], NOW + KEEP_SECS + 1);
        assert!(later.hubs.is_empty());

        // The clock jumping backwards keeps it.
        let mut earlier = seen.clone();
        remember(&mut earlier, &[], NOW - 10 * KEEP_SECS);
        assert_eq!(earlier.hubs.len(), 1);
        assert_eq!(missing(&earlier, None, NOW - 10 * KEEP_SECS).len(), 1);
    }

    #[test]
    fn a_flood_of_untrusted_entries_cannot_push_trusted_hubs_out() {
        let mut seen = SeenHubs::default();
        // Three trusted hubs, seen an hour ago.
        let trusted: Vec<Value> = (1..=3)
            .map(|i| hub(&format!("203.0.113.{i}"), 7777, "Real hub", 1))
            .collect();
        remember(&mut seen, &trusted, NOW - 3600);

        // Now a list with nothing but junk, far more than the record holds.
        let junk: Vec<Value> = (0..(MAX_HUBS as u64 * 3))
            .map(|i| hub("198.51.100.7", 1000 + i, "junk", 2))
            .collect();
        remember(&mut seen, &junk, NOW);

        assert_eq!(seen.hubs.len(), MAX_HUBS);
        for i in 1..=3 {
            assert!(
                seen.hubs.contains_key(&format!("203.0.113.{i}:7777")),
                "trusted hub {i} was pushed out"
            );
        }
        // And trusted hubs are offered first.
        let offered = missing(&seen, None, NOW);
        assert!(offered[..3].iter().all(|hub| is_trusted(&hub.entry)));
    }

    #[test]
    fn an_entry_without_a_trust_level_is_not_treated_as_trusted() {
        let mut entry = hub("203.0.113.5", 7777, "Hub A", 1);
        entry["attributes"]
            .as_object_mut()
            .unwrap()
            .remove("UT_SERVERTRUSTLEVEL_i");
        assert!(!is_trusted(&slim(&entry)));
        assert!(!is_trusted(&slim(&hub("203.0.113.5", 7777, "Hub A", 2))));
        assert!(is_trusted(&slim(&hub("203.0.113.5", 7777, "Hub A", 0))));
    }

    #[test]
    fn only_a_json_array_is_a_list() {
        assert_eq!(parse_list("[]"), Some(vec![]));
        assert_eq!(parse_list("[{}]").map(|l| l.len()), Some(1));
        assert_eq!(parse_list("{\"errorCode\":\"x\"}"), None);
        assert_eq!(parse_list("<html>502</html>"), None);
        assert_eq!(parse_list(""), None);
    }

    #[test]
    fn the_record_survives_a_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(SEEN_HUBS_FILE);
        let mut seen = SeenHubs::default();
        remember(&mut seen, &[hub("203.0.113.5", 7777, "Hub A", 1)], NOW);
        save(&path, &seen).unwrap();
        assert_eq!(load(&path), seen);
    }

    #[test]
    fn a_missing_damaged_or_newer_record_loads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SEEN_HUBS_FILE);
        assert_eq!(load(&path), SeenHubs::default());

        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(load(&path), SeenHubs::default());

        std::fs::write(&path, br#"{"version":99,"hubs":{}}"#).unwrap();
        assert_eq!(load(&path), SeenHubs::default());
    }

    #[test]
    fn a_failed_fetch_offers_the_record_and_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SEEN_HUBS_FILE);
        let live = vec![
            hub("203.0.113.5", 7777, "Hub A", 1),
            hub("203.0.113.6", 7777, "Hub B", 2),
        ];

        // A good fetch records both and offers nothing.
        let (offered, error) = record_and_find_missing(&path, Some(&live), NOW);
        assert!(offered.is_empty());
        assert!(error.is_none());
        let written = std::fs::read(&path).unwrap();

        // A failed fetch an hour later offers both, trusted first, and writes nothing.
        let (offered, error) = record_and_find_missing(&path, None, NOW + 3600);
        assert_eq!(keys(&offered), vec!["203.0.113.5:7777", "203.0.113.6:7777"]);
        assert_eq!(offered[0].last_seen, NOW);
        assert!(error.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), written);

        // An empty list is a list: it offers both and still keeps them on record.
        let (offered, _) = record_and_find_missing(&path, Some(&[]), NOW + 7200);
        assert_eq!(offered.len(), 2);
        assert_eq!(load(&path).hubs.len(), 2);
    }

    #[test]
    fn a_refresh_moments_later_does_not_rewrite_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SEEN_HUBS_FILE);
        let live = vec![hub("203.0.113.5", 7777, "Hub A", 1)];
        record_and_find_missing(&path, Some(&live), NOW);
        assert_eq!(load(&path).hubs["203.0.113.5:7777"].last_seen, NOW);

        // Thirty seconds on: same list, no write, so the stored time is unchanged.
        record_and_find_missing(&path, Some(&live), NOW + 30);
        assert_eq!(load(&path).hubs["203.0.113.5:7777"].last_seen, NOW);

        // Past the threshold the time is refreshed.
        record_and_find_missing(&path, Some(&live), NOW + RESAVE_AFTER_SECS);
        assert_eq!(
            load(&path).hubs["203.0.113.5:7777"].last_seen,
            NOW + RESAVE_AFTER_SECS
        );

        // A renamed hub is written at once.
        let renamed = vec![hub("203.0.113.5", 7777, "Hub A (new name)", 1)];
        record_and_find_missing(&path, Some(&renamed), NOW + RESAVE_AFTER_SECS + 5);
        assert_eq!(
            load(&path).hubs["203.0.113.5:7777"].entry["attributes"]["UT_SERVERNAME_s"],
            "Hub A (new name)"
        );
    }

    #[test]
    fn a_write_that_cannot_happen_still_returns_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        // The parent "folder" is a file, so the record cannot be written.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let path = blocker.join(SEEN_HUBS_FILE);
        let live = vec![hub("203.0.113.5", 7777, "Hub A", 1)];
        let (offered, error) = record_and_find_missing(&path, Some(&live), NOW);
        assert!(offered.is_empty());
        assert!(error.is_some());
    }
}
