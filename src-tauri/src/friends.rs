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
    trust_level: Option<i64>,
    password_required: bool,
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
    password_required: bool,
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
    let records: Vec<serde_json::Value> =
        serde_json::from_str(body).map_err(|_| "Invalid friends response".to_string())?;
    if records.len() > MAX_FRIENDS {
        return Err("Too many friends in master-server response".into());
    }
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    let mut friends = Vec::new();
    for value in records {
        let Ok(record) = serde_json::from_value::<FriendRecordWire>(value) else {
            eprintln!("Ignoring malformed friend record");
            continue;
        };
        let Some(account_id) = canonical_account_id(&record.account_id) else {
            eprintln!("Ignoring invalid friend account ID");
            continue;
        };
        if account_id == own_id {
            eprintln!("Ignoring self friend record");
            continue;
        }
        if !seen.insert(account_id.clone()) {
            eprintln!("Ignoring duplicate friend record");
            ambiguous.insert(account_id);
            continue;
        }
        let status = match record.status.as_str() {
            "ACCEPTED" => FriendStatus::Accepted,
            "PENDING" => FriendStatus::Pending,
            _ => {
                eprintln!("Ignoring friend with unknown relationship status");
                continue;
            }
        };
        let direction = match record.direction.as_str() {
            "INBOUND" => FriendDirection::Inbound,
            "OUTBOUND" => FriendDirection::Outbound,
            _ => {
                eprintln!("Ignoring friend with unknown relationship direction");
                continue;
            }
        };
        friends.push(FriendRecord {
            account_id,
            status,
            direction,
        });
    }
    friends.retain(|friend| !ambiguous.contains(&friend.account_id));
    Ok(friends)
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

    let accounts: Vec<serde_json::Value> =
        serde_json::from_str(body).map_err(|_| "Invalid account response".to_string())?;
    let expected: HashSet<&str> = requested
        .iter()
        .map(|record| record.account_id.as_str())
        .collect();
    let mut names = HashMap::new();
    let mut ambiguous = HashSet::new();
    for value in accounts {
        let Ok(account) = serde_json::from_value::<AccountInfoWire>(value) else {
            eprintln!("Ignoring malformed account lookup result");
            continue;
        };
        let Some(id) = canonical_account_id(&account.id) else {
            eprintln!("Ignoring invalid account lookup ID");
            continue;
        };
        let name = account.display_name;
        if !expected.contains(id.as_str())
            || name.trim().is_empty()
            || name.len() > 256
            || name.chars().any(char::is_control)
        {
            eprintln!("Ignoring invalid or unrequested account lookup result");
            continue;
        }
        if ambiguous.contains(&id) {
            continue;
        }
        if names.insert(id.clone(), name).is_some() {
            eprintln!("Ignoring duplicate account lookup result");
            names.remove(&id);
            ambiguous.insert(id);
        }
    }
    if names.len() != expected.len() {
        eprintln!("Some friend accounts could not be resolved");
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
    let mut ambiguous = HashSet::new();
    'listings: for entry in matches {
        let mut matched = HashSet::new();
        for field in ["publicPlayers", "privatePlayers"] {
            let Some(players) = entry.get(field).and_then(serde_json::Value::as_array) else {
                eprintln!("Ignoring match listing with invalid player list");
                continue 'listings;
            };
            if players.len() > MAX_MATCH_PLAYERS {
                eprintln!("Ignoring match listing with too many players");
                continue 'listings;
            }
            for player in players {
                let Some(id) = player.as_str().and_then(canonical_account_id) else {
                    eprintln!("Ignoring malformed player ID in match listing");
                    continue;
                };
                if accepted.contains(&id) {
                    matched.insert(id);
                }
            }
        }
        if matched.is_empty() {
            continue;
        }
        let parsed = (|| -> Result<FriendMatch, String> {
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
            let password_required = match entry
                .get("attributes")
                .and_then(|a| a.get("UT_SERVERFLAGS_i"))
            {
                Some(flags) => flags.as_i64().ok_or_else(bad)? & 1 != 0,
                None => false,
            };
            Ok(FriendMatch {
                session_id,
                address: address.to_string(),
                port,
                allow_join_in_progress,
                open_public_players,
                open_private_players,
                trust_level: entry
                    .get("attributes")
                    .and_then(|attributes| attributes.get("UT_SERVERTRUSTLEVEL_i"))
                    .and_then(serde_json::Value::as_i64),
                password_required,
            })
        })();
        let game = match parsed {
            Ok(game) => game,
            Err(error) => {
                eprintln!("Ignoring match listing: {error}");
                continue;
            }
        };
        for id in matched {
            if ambiguous.contains(&id) {
                continue;
            }
            if result.insert(id.clone(), game_for_friend(&game)).is_some() {
                result.remove(&id);
                ambiguous.insert(id);
                eprintln!("Ignoring ambiguous friend presence in multiple matches");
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
        trust_level: game.trust_level,
        password_required: game.password_required,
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
    let names = fetch_account_names(&client, &records, &bearer).await?;
    let accepted: HashSet<String> = records
        .iter()
        .filter(|record| record.status == FriendStatus::Accepted)
        .map(|record| record.account_id.clone())
        .collect();
    let presence = fetch_match_presence(&client, &accepted).await;
    let (matches, presence_error) = match presence {
        Ok(matches) => (matches, None),
        Err(error) => (HashMap::new(), Some(error)),
    };
    let friends = assemble_friends(records, names, matches);
    Ok(FriendsList {
        friends,
        presence_error,
    })
}

fn assemble_friends(
    records: Vec<FriendRecord>,
    mut names: HashMap<String, String>,
    mut matches: HashMap<String, FriendMatch>,
) -> Vec<LauncherFriend> {
    records
        .into_iter()
        .filter_map(|record| {
            let display_name = names.remove(&record.account_id)?;
            Some(LauncherFriend {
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
        .collect()
}

/// Re-fetch the accepted friend and server-reported match and return its
/// validated endpoint. The master server's join endpoint currently has no
/// effect; a successful response does not confirm eligibility or presence.
/// The caller uses the launcher's regular `-ncpconnect` flow.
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
        .map_err(|error| format!("Match registration request failed: {error}"))?;
    Ok(FriendMatchRegistration {
        address: game.address.clone(),
        port: game.port,
        password_required: game.password_required,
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
    fn skips_self_duplicate_and_malformed_friend_records() {
        let other = "00000000000000000000000000000004";
        let body = format!(
            r#"[{{"accountId":"{OWN}","status":"ACCEPTED","direction":"INBOUND"}},{{"accountId":"{FRIEND}","status":"PENDING","direction":"INBOUND"}},{{"accountId":"{FRIEND}","status":"ACCEPTED","direction":"OUTBOUND"}},{{"accountId":"bad","status":"ACCEPTED","direction":"INBOUND"}},{{"accountId":"{other}","status":"ACCEPTED","direction":"INBOUND"}},{{}}]"#
        );
        let friends = parse_friends(&body, OWN).unwrap();
        assert_eq!(friends.len(), 1);
        assert_eq!(friends[0].account_id, other);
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
        let names = parse_account_names(
            &format!(r#"[{{"id":"00000000000000000000000000000003","displayName":"Other"}},{{"id":"bad"}},{{"id":"{FRIEND}","displayName":"Player One"}}]"#),
            &records,
        ).unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names[FRIEND], "Player One");
        let duplicates = parse_account_names(
            &format!(
                r#"[{{"id":"{FRIEND}","displayName":"A"}},{{"id":"{FRIEND}","displayName":"B"}}]"#
            ),
            &records,
        )
        .unwrap();
        assert!(duplicates.is_empty());
    }

    #[test]
    fn missing_account_does_not_hide_resolved_friend() {
        let missing = "00000000000000000000000000000004";
        let records = parse_friends(&format!(r#"[{{"accountId":"{FRIEND}","status":"ACCEPTED","direction":"OUTBOUND"}},{{"accountId":"{missing}","status":"ACCEPTED","direction":"INBOUND"}}]"#), OWN).unwrap();
        let names = parse_account_names(
            &format!(r#"[{{"id":"{FRIEND}","displayName":"Player One"}}]"#),
            &records,
        )
        .unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names[FRIEND], "Player One");
        assert!(!names.contains_key(missing));
        let friends = assemble_friends(records, names, HashMap::new());
        assert_eq!(friends.len(), 1);
        assert_eq!(friends[0].account_id, FRIEND);
        assert_eq!(friends[0].display_name, "Player One");
    }

    #[test]
    fn malformed_players_and_duplicate_presence_do_not_hide_other_friends() {
        let other = "00000000000000000000000000000004";
        let listing = |id: &str, players: Vec<&str>, trust: i64| {
            serde_json::json!({
                "id": id, "publicPlayers": players, "privatePlayers": [],
                "serverAddress": "127.0.0.1", "serverPort": 7777,
                "openPublicPlayers": 1, "openPrivatePlayers": 0,
                "allowJoinInProgress": true, "attributes": {"UT_SERVERTRUSTLEVEL_i": trust}
            })
        };
        let body = serde_json::json!([
            listing(
                "00000000000000000000000000000005",
                vec![FRIEND, "bad", other],
                1
            ),
            listing("00000000000000000000000000000006", vec![FRIEND], 0),
            listing("00000000000000000000000000000007", vec![FRIEND], 0),
            {"publicPlayers": "not an array"},
            {"id": "invalid", "publicPlayers": [other], "privatePlayers": []}
        ])
        .to_string();
        let presence =
            parse_match_presence(&body, &HashSet::from([FRIEND.into(), other.into()])).unwrap();
        assert!(!presence.contains_key(FRIEND));
        assert_eq!(presence[other].trust_level, Some(1));
        assert_eq!(presence[other].port, 7777);
    }

    #[test]
    fn match_password_flag_is_interpreted_and_preserved() {
        for (flags, expected) in [(0, false), (1, true), (2, false), (3, true)] {
            let body = serde_json::json!([{
                "id": "00000000000000000000000000000003",
                "publicPlayers": [FRIEND], "privatePlayers": [],
                "serverAddress": "127.0.0.1", "serverPort": 7777,
                "openPublicPlayers": 1, "openPrivatePlayers": 0,
                "allowJoinInProgress": true, "attributes": {"UT_SERVERFLAGS_i": flags}
            }])
            .to_string();
            let presence =
                parse_match_presence(&body, &HashSet::from([FRIEND.to_string()])).unwrap();
            let game = &presence[FRIEND];
            assert_eq!(game.password_required, expected);
            let registration = FriendMatchRegistration {
                address: game.address.clone(),
                port: game.port,
                password_required: game.password_required,
            };
            assert_eq!(
                serde_json::to_value(registration).unwrap()["password_required"],
                expected
            );
        }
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
        assert!(!game.password_required);
        assert!(validate_join(game).is_ok());

        let mut malformed: serde_json::Value = serde_json::from_str(&body).unwrap();
        malformed[0]["attributes"] = serde_json::json!({"UT_SERVERFLAGS_i": "not a number"});
        assert!(
            parse_match_presence(&malformed.to_string(), &HashSet::from([FRIEND.to_string()]))
                .unwrap()
                .is_empty()
        );

        let full = FriendMatch {
            session_id: "00000000000000000000000000000003".into(),
            address: "127.0.0.1".into(),
            port: 7777,
            allow_join_in_progress: true,
            open_public_players: 0,
            open_private_players: 0,
            trust_level: None,
            password_required: false,
        };
        assert!(validate_join(&full).is_err());
        let closed = FriendMatch {
            allow_join_in_progress: false,
            ..full
        };
        assert!(validate_join(&closed).is_err());
    }
}
