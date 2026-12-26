//! Queuing with TAMPro, the UT2004 community's PUG bot, for those who want to
//! do it from the launcher; the rest of the tab works without it. Through the launcher PUG API the
//! other communities' bots speak (`commands.rs`): a POST per action, the
//! player's own token in the `launcher-token` header, JSON back.
//!
//! The token stays in Rust: it is read from the tab's state file for each
//! call, and the webview only learns whether there is one.

use tauri::AppHandle;

use super::{state_path, update_state};

/// TAMPro's launcher API, without a closing slash. Baked in like the other
/// bots' addresses, never taken from the webview. Empty hides the section.
const BASE: &str = "https://tampro.ut2k4.com/launcher";

/// The modes TAMPro runs, by the name its database gives them, and what the
/// player sees, in the order it is shown. Only these are ever sent.
pub(super) const MODES: &[(&str, &str)] = &[
    ("competitive", "Competitive TAM"),
    ("default", "TAM 4v4"),
    ("wipeout", "Wipeout"),
    ("3v3", "TAM 3v3"),
    ("2v2", "TAM 2v2"),
    ("1v1", "TAM 1v1"),
];

const MAX_ANSWER: u64 = 64 * 1024;

/// The API's address. A debug build may point it at a bot on this machine.
fn base() -> String {
    #[cfg(debug_assertions)]
    if let Ok(local) = std::env::var("NCP_TAMPRO_BASE") {
        return local;
    }
    BASE.to_string()
}

pub(super) fn configured() -> bool {
    !base().is_empty()
}

fn check_mode(mode: &str) -> Result<(), String> {
    if MODES.iter().any(|(id, _)| *id == mode) {
        Ok(())
    } else {
        Err(format!("unknown TAMPro mode '{mode}'"))
    }
}

async fn post(token: Option<&str>, op: &str, body: serde_json::Value) -> Result<String, String> {
    let base = base();
    if base.is_empty() {
        return Err("TAMPro isn't set up in this launcher build.".into());
    }
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let headers: Vec<(&str, &str)> = token.map(|t| ("launcher-token", t)).into_iter().collect();
    ncp_net::post_json(
        &client,
        &format!("{base}/{op}"),
        &headers,
        body.to_string(),
        MAX_ANSWER,
    )
    .await
    .map_err(|e| match e {
        ncp_net::NetError::HttpStatus { status: 401, .. } => {
            "TAMPro didn't recognize your launcher token. Run .launchertoken in the UT2004 Discord and paste the new one.".into()
        }
        ncp_net::NetError::HttpStatus { status: 429, .. } => {
            "Too many requests to TAMPro. Wait a few seconds.".into()
        }
        ncp_net::NetError::HttpStatus { status, .. } => {
            format!("TAMPro couldn't answer (HTTP {status}). Try again, or use Discord.")
        }
        _ => "Couldn't reach TAMPro. Try again, or use Discord.".to_string(),
    })
}

fn token(app: &AppHandle) -> Result<String, String> {
    ncp_host::ut2004::state::read(&state_path(app)?)
        .map_err(|e| e.to_string())?
        .tampro_token
        .ok_or_else(|| "Link your TAMPro launcher token first.".into())
}

/// Save the player's TAMPro token, or forget it with `None`.
#[tauri::command]
pub fn ut2004_set_token(app: AppHandle, token: Option<String>) -> Result<(), String> {
    let token = token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    // It goes into a request header: only what the bot issues.
    if token.as_ref().is_some_and(|t| {
        t.len() > 128
            || !t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
    }) {
        return Err("That doesn't look like a TAMPro launcher token.".into());
    }
    update_state(&app, |s| s.tampro_token = token).map(drop)
}

/// Join or leave the queue of `mode`.
#[tauri::command]
pub async fn ut2004_pug_action(
    app: AppHandle,
    action: String,
    mode: String,
) -> Result<String, String> {
    if !matches!(action.as_str(), "joinpug" | "leavepug") {
        return Err(format!("unknown action '{action}'"));
    }
    check_mode(&mode)?;
    let token = token(&app)?;
    let body = serde_json::json!({ "action": action, "mode": mode });
    post(Some(&token), "pug_action", body).await
}

/// The player's own PUG status: idle, queued, readycheck or starting.
#[tauri::command]
pub async fn ut2004_pug_status(app: AppHandle, mode: String) -> Result<String, String> {
    check_mode(&mode)?;
    let token = token(&app)?;
    post(
        Some(&token),
        "pug_status",
        serde_json::json!({ "mode": mode }),
    )
    .await
}

/// Ready up in the ready check the player is in.
#[tauri::command]
pub async fn ut2004_pug_ready(app: AppHandle) -> Result<String, String> {
    let token = token(&app)?;
    post(Some(&token), "ready", serde_json::json!({})).await
}

/// How full each queue is; needs no token.
#[tauri::command]
pub async fn ut2004_pug_queues() -> Result<String, String> {
    post(None, "queues", serde_json::json!({})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tampros_modes_are_sent() {
        assert!(check_mode("wipeout").is_ok());
        assert!(check_mode("ictf").is_err());
        assert!(BASE.is_empty() || (BASE.starts_with("https://") && !BASE.ends_with('/')));
    }
}
