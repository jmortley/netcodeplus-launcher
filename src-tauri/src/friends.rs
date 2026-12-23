//! Friends and current-match data rendered in the launcher's existing Home UI.
//!
//! Match joins use the launcher's normal connect flow; this module never sends
//! keyboard input to the game or opens a separate window.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;

const FRIENDS_URL: &str = "https://master-ut4.timiimit.com/friends/api/public/friends";
const ACCOUNT_URL: &str = "https://master-ut4.timiimit.com/account/api/public/account";
const MATCH_PRESENCE_URL: &str =
    "https://master-ut4.timiimit.com/ut/api/matchmaking/session/matchMakingRequest";
const FRIENDS_RESPONSE_MAX: u64 = 512 * 1024;
const ACCOUNT_RESPONSE_MAX: u64 = 256 * 1024;
const MATCH_RESPONSE_MAX: u64 = 4 * 1024 * 1024;
const MAX_FRIENDS: usize = 1000;
const FRIEND_NAME_BATCH: usize = 50;
const MAX_MATCHES: usize = 1000;
const MAX_MATCH_PLAYERS: usize = 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FriendRecordWire {
    account_id: String,
    status: String,
    direction: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum FriendStatus {
    Accepted,
    Pending,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum FriendDirection {
    Inbound,
    Outbound,
}

#[derive(Serialize)]
pub struct FriendMatch {
    session_id: String,
    address: String,
    port: u16,
    allow_join_in_progress: bool,
    open_public_players: u32,
    open_private_players: u32,
}

#[derive(Serialize)]
pub struct LauncherFriend {
    account_id: String,
    display_name: String,
    status: FriendStatus,
    direction: FriendDirection,
    match_info: Option<FriendMatch>,
}

#[derive(Serialize)]
pub struct FriendsList {
    friends: Vec<LauncherFriend>,
    presence_error: Option<String>,
}

#[derive(Serialize)]
pub struct FriendMatchRegistration {
    address: String,
    port: u16,
}

struct FriendRecord {
    account_id: String,
    status: FriendStatus,
    direction: FriendDirection,
}

fn canonical_account_id(id: &str) -> Option<String> {
    (id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| id.to_ascii_lowercase())
}

fn parse_friends(body: &str, own_id: &str) -> Result<Vec<FriendRecord>, String> {
    let records: Vec<FriendRecordWire> =
        serde_json::from_str(body).map_err(|_| "Invalid friends response".to_string())?;
    if records.len() > MAX_FRIENDS {
        return Err("Too many friends in master-server response".into());
    }
    let mut seen = HashSet::new();
    records
        .into_iter()
        .map(|record| {
            let account_id = canonical_account_id(&record.account_id)
                .ok_or_else(|| "Invalid friend account ID".to_string())?;
            if account_id == own_id || !seen.insert(account_id.clone()) {
                return Err("Duplicate or self friend account ID".into());
            }
            let status = match record.status.as_str() {
                "ACCEPTED" => FriendStatus::Accepted,
                "PENDING" => FriendStatus::Pending,
                _ => return Err("Unknown friend relationship status".into()),
            };
            let direction = match record.direction.as_str() {
                "INBOUND" => FriendDirection::Inbound,
                "OUTBOUND" => FriendDirection::Outbound,
                _ => return Err("Unknown friend relationship direction".into()),
            };
            Ok(FriendRecord {
                account_id,
                status,
                direction,
            })
        })
        .collect()
}

fn parse_account_names(
    body: &str,
    requested: &[FriendRecord],
) -> Result<HashMap<String, String>, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AccountInfoWire {
        id: String,
        display_name: String,
    }

    let accounts: Vec<AccountInfoWire> =
        serde_json::from_str(body).map_err(|_| "Invalid account response".to_string())?;
    let expected: HashSet<&str> = requested
        .iter()
        .map(|record| record.account_id.as_str())
        .collect();
    let mut names = HashMap::new();
    for account in accounts {
        let id = canonical_account_id(&account.id)
            .ok_or_else(|| "Invalid account lookup ID".to_string())?;
        let name = account.display_name;
        if !expected.contains(id.as_str())
            || name.trim().is_empty()
            || name.len() > 256
            || name.chars().any(char::is_control)
            || names.insert(id, name).is_some()
        {
            return Err("Invalid or duplicate account lookup result".into());
        }
    }
    if names.len() != expected.len() {
        return Err("Missing friend display name".into());
    }
    Ok(names)
}

fn parse_match_presence(
    body: &str,
    accepted: &HashSet<String>,
) -> Result<HashMap<String, FriendMatch>, String> {
    let matches: Vec<serde_json::Value> =
        serde_json::from_str(body).map_err(|_| "Invalid match response".to_string())?;
    if matches.len() > MAX_MATCHES {
        return Err("Too many matches in master-server response".into());
    }
    let mut result = HashMap::new();
    for entry in matches {
        let mut matched = HashSet::new();
        for field in ["publicPlayers", "privatePlayers"] {
            let players = entry
                .get(field)
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "Invalid match player list".to_string())?;
            if players.len() > MAX_MATCH_PLAYERS {
                return Err("Too many match players".into());
            }
            for player in players {
                let id = player
                    .as_str()
                    .and_then(canonical_account_id)
                    .ok_or_else(|| "Invalid match player ID".to_string())?;
                if accepted.contains(&id) {
                    matched.insert(id);
                }
            }
        }
        if matched.is_empty() {
            continue;
        }
        let bad = || "Invalid friend match information".to_string();
        let session_id = entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .and_then(canonical_account_id)
            .ok_or_else(bad)?;
        let address: Ipv4Addr = entry
            .get("serverAddress")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(bad)?
            .parse()
            .map_err(|_| bad())?;
        if address.is_unspecified() || address.is_multicast() || address.is_broadcast() {
            return Err(bad());
        }
        let port = entry
            .get("serverPort")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| *value != 0)
            .ok_or_else(bad)?;
        let slots = |field: &str| {
            entry
                .get(field)
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(bad)
        };
        let open_public_players = slots("openPublicPlayers")?;
        let open_private_players = slots("openPrivatePlayers")?;
        let allow_join_in_progress = entry
            .get("allowJoinInProgress")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(bad)?;
        let game = FriendMatch {
            session_id,
            address: address.to_string(),
            port,
            allow_join_in_progress,
            open_public_players,
            open_private_players,
        };
        for id in matched {
            if result.insert(id, game_for_friend(&game)).is_some() {
                return Err("Friend appears in multiple matches".into());
            }
        }
    }
    Ok(result)
}

fn game_for_friend(game: &FriendMatch) -> FriendMatch {
    FriendMatch {
        session_id: game.session_id.clone(),
        address: game.address.clone(),
        port: game.port,
        allow_join_in_progress: game.allow_join_in_progress,
        open_public_players: game.open_public_players,
        open_private_players: game.open_private_players,
    }
}

fn validate_join(game: &FriendMatch) -> Result<(), String> {
    if !game.allow_join_in_progress {
        return Err("This match does not allow joining in progress".into());
    }
    if game.open_public_players == 0 && game.open_private_players == 0 {
        return Err("This match has no open slots".into());
    }
    Ok(())
}

async fn fetch_friend_records(
    client: &ncp_net::Client,
    own_id: &str,
    bearer: &str,
) -> Result<Vec<FriendRecord>, String> {
    let url = format!("{FRIENDS_URL}/{own_id}?includePending=true");
    let body = ncp_net::fetch_text_with_headers(
        client,
        &url,
        &[("authorization", bearer)],
        FRIENDS_RESPONSE_MAX,
    )
    .await
    .map_err(|error| format!("Could not fetch friends: {error}"))?;
    parse_friends(&body, own_id)
}

async fn fetch_account_names(
    client: &ncp_net::Client,
    records: &[FriendRecord],
    bearer: &str,
) -> Result<HashMap<String, String>, String> {
    let mut names = HashMap::new();
    for batch in records.chunks(FRIEND_NAME_BATCH) {
        let query = batch
            .iter()
            .map(|record| format!("accountId={}", record.account_id))
            .collect::<Vec<_>>()
            .join("&");
        let body = ncp_net::fetch_text_with_headers(
            client,
            &format!("{ACCOUNT_URL}?{query}"),
            &[("authorization", bearer)],
            ACCOUNT_RESPONSE_MAX,
        )
        .await
        .map_err(|error| format!("Could not fetch friend names: {error}"))?;
        names.extend(parse_account_names(&body, batch)?);
    }
    Ok(names)
}

async fn fetch_match_presence(
    client: &ncp_net::Client,
    accepted: &HashSet<String>,
) -> Result<HashMap<String, FriendMatch>, String> {
    if accepted.is_empty() {
        return Ok(HashMap::new());
    }
    let body =
        ncp_net::fetch_text_with_headers(client, MATCH_PRESENCE_URL, &[], MATCH_RESPONSE_MAX)
            .await
            .map_err(|error| format!("Could not fetch match presence: {error}"))?;
    parse_match_presence(&body, accepted)
}

async fn friend_data(
    app: &tauri::AppHandle,
) -> Result<(String, String, ncp_net::Client, Vec<FriendRecord>), String> {
    let (own_id, bearer) = crate::auth::refresh_friends_session(app).await?;
    let client = ncp_net::Client::credential_client().map_err(|error| error.to_string())?;
    let records = fetch_friend_records(&client, &own_id, &bearer).await?;
    Ok((own_id, bearer, client, records))
}

/// Fetch the signed-in user's accepted and pending friends for the existing UI.
/// Failure to retrieve live presence is returned separately; no friend is ever
/// labelled offline because the presence service could not be queried.
#[tauri::command]
pub async fn ut4_friends_list(app: tauri::AppHandle) -> Result<FriendsList, String> {
    let (_, bearer, client, records) = friend_data(&app).await?;
    let mut names = fetch_account_names(&client, &records, &bearer).await?;
    let accepted: HashSet<String> = records
        .iter()
        .filter(|record| record.status == FriendStatus::Accepted)
        .map(|record| record.account_id.clone())
        .collect();
    let presence = fetch_match_presence(&client, &accepted).await;
    let (mut matches, presence_error) = match presence {
        Ok(matches) => (matches, None),
        Err(error) => (HashMap::new(), Some(error)),
    };
    let friends = records
        .into_iter()
        .map(|record| {
            let display_name = names
                .remove(&record.account_id)
                .ok_or_else(|| "Missing friend display name".to_string())?;
            Ok(LauncherFriend {
                display_name,
                match_info: if record.status == FriendStatus::Accepted {
                    matches.remove(&record.account_id)
                } else {
                    None
                },
                account_id: record.account_id,
                status: record.status,
                direction: record.direction,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(FriendsList {
        friends,
        presence_error,
    })
}

/// Re-check the accepted friend and current match, register with that match, and
/// return its validated endpoint. The caller hands it to the launcher's regular
/// `-ncpconnect` flow; no console commands are typed into the game.
#[tauri::command]
pub async fn ut4_register_friend_match(
    app: tauri::AppHandle,
    friend_id: String,
) -> Result<FriendMatchRegistration, String> {
    let friend_id =
        canonical_account_id(&friend_id).ok_or_else(|| "Invalid friend account ID".to_string())?;
    let (own_id, bearer, client, records) = friend_data(&app).await?;
    if friend_id == own_id
        || !records
            .iter()
            .any(|record| record.account_id == friend_id && record.status == FriendStatus::Accepted)
    {
        return Err("The selected account is not an accepted friend".into());
    }
    let matches = fetch_match_presence(&client, &HashSet::from([friend_id.clone()])).await?;
    let game = matches
        .get(&friend_id)
        .ok_or_else(|| "No current match found for this friend".to_string())?;
    validate_join(game)?;
    let session_id = game.session_id.as_str();
    let url = format!(
        "https://master-ut4.timiimit.com/ut/api/matchmaking/session/{session_id}/join?accountId={own_id}"
    );
    ncp_net::post_form(&client, &url, &[("authorization", &bearer)], &[], 64 * 1024)
        .await
        .map_err(|error| format!("Could not confirm match registration: {error}"))?;
    Ok(FriendMatchRegistration {
        address: game.address.clone(),
        port: game.port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "00000000000000000000000000000001";
    const FRIEND: &str = "00000000000000000000000000000002";

    #[test]
    fn parses_accepted_and_pending_friends() {
        let body =
            format!(r#"[{{"accountId":"{FRIEND}","status":"ACCEPTED","direction":"OUTBOUND"}}]"#);
        let friends = parse_friends(&body, OWN).unwrap();
        assert_eq!(friends.len(), 1);
        assert_eq!(friends[0].account_id, FRIEND);
        assert_eq!(friends[0].status, FriendStatus::Accepted);
    }

    #[test]
    fn rejects_self_duplicate_and_malformed_friend_records() {
        let self_record =
            format!(r#"[{{"accountId":"{OWN}","status":"ACCEPTED","direction":"INBOUND"}}]"#);
        assert!(parse_friends(&self_record, OWN).is_err());
        let duplicate = format!(
            r#"[{{"accountId":"{FRIEND}","status":"PENDING","direction":"INBOUND"}},{{"accountId":"{FRIEND}","status":"PENDING","direction":"OUTBOUND"}}]"#
        );
        assert!(parse_friends(&duplicate, OWN).is_err());
        assert!(parse_friends(
            r#"[{"accountId":"bad","status":"ACCEPTED","direction":"INBOUND"}]"#,
            OWN
        )
        .is_err());
    }

    #[test]
    fn accepts_only_requested_safe_account_names() {
        let records = parse_friends(
            &format!(r#"[{{"accountId":"{FRIEND}","status":"ACCEPTED","direction":"OUTBOUND"}}]"#),
            OWN,
        )
        .unwrap();
        let names = parse_account_names(
            &format!(r#"[{{"id":"{FRIEND}","displayName":"Player One"}}]"#),
            &records,
        )
        .unwrap();
        assert_eq!(names[FRIEND], "Player One");
        assert!(parse_account_names(
            r#"[{"id":"00000000000000000000000000000003","displayName":"Other"}]"#,
            &records
        )
        .is_err());
    }

    #[test]
    fn validates_match_endpoint_and_join_rules() {
        let body = format!(
            r#"[{{"id":"00000000000000000000000000000003","publicPlayers":["{FRIEND}"],"privatePlayers":[],"serverAddress":"127.0.0.1","serverPort":7777,"openPublicPlayers":1,"openPrivatePlayers":0,"allowJoinInProgress":true}}]"#
        );
        let presence = parse_match_presence(&body, &HashSet::from([FRIEND.to_string()])).unwrap();
        let game = presence.get(FRIEND).unwrap();
        assert_eq!(game.session_id, "00000000000000000000000000000003");
        assert_eq!(game.address, "127.0.0.1");
        assert_eq!(game.port, 7777);
        assert!(validate_join(game).is_ok());

        let full = FriendMatch {
            session_id: "00000000000000000000000000000003".into(),
            address: "127.0.0.1".into(),
            port: 7777,
            allow_join_in_progress: true,
            open_public_players: 0,
            open_private_players: 0,
        };
        assert!(validate_join(&full).is_err());
        let closed = FriendMatch {
            allow_join_in_progress: false,
            ..full
        };
        assert!(validate_join(&closed).is_err());
    }
}
