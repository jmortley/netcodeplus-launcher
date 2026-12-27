//! UT4 master-server login.
//!
//! Lets the launcher own UT4 account login (and bypass UT4UU's in-game login
//! window) via the master server's Epic-style OAuth:
//!
//! 1. `grant_type=password` once to bootstrap a session.
//! 2. The refresh token is stored in the **OS credential store** (the only
//!    secret; never `state.json`, never the OneDrive-synced Documents tree).
//! 3. Each launch: `grant_type=refresh_token` for a fresh access token (and a
//!    rotated refresh token), then `GET oauth/exchange` for a one-shot exchange
//!    code, which is handed to the game via the stock Epic auth-handoff args
//!    `-AUTH_LOGIN=<user> -AUTH_PASSWORD=<code> -AUTH_TYPE=exchangecode`.
//!
//! Endpoints/clients/lifetimes verified against the timiimit/UT4MasterServer
//! source; the launch-arg convention confirmed by timiimit directly.

use serde::Serialize;

use crate::commands::state_path;

/// OAuth token endpoint on timiimit's master server (the same host the launcher
/// writes into Engine.ini's `[OnlineSubsystemMcp.*]` sections).
const TOKEN_URL: &str = "https://master-ut4.timiimit.com/account/api/oauth/token";
/// OAuth exchange-code endpoint (mints the one-shot code the game redeems).
const EXCHANGE_URL: &str = "https://master-ut4.timiimit.com/account/api/oauth/exchange";

/// HTTP Basic header for the stock UT4 "Launcher" OAuth client — the public
/// `id:secret` from `ClientIdentification.cs` (`34a02cf8…:daafbccc…`), which is
/// the client permitted to perform `password` grants. These are well-known UT4
/// constants shipped in the game, not a private secret.
const LAUNCHER_BASIC: &str =
    "Basic MzRhMDJjZjhmNDQxNGUyOWIxNTkyMTg3NmRhMzZmOWE6ZGFhZmJjY2M3Mzc3NDUwMzlkZmZlNTNkOTRmYzc2Y2Y=";

/// Credential-store coordinates for the one stored secret (the refresh token).
/// The launcher tracks a single UT4 account, so a fixed key is sufficient.
const KEYRING_SERVICE: &str = "netcodeplus-launcher";
const KEYRING_USER: &str = "ut4-refresh-token";

/// Cap on an OAuth response body. Token/exchange responses are tiny.
const RESP_MAX: u64 = 64 * 1024;

/// Error string the frontend matches on: the refresh token is gone or rejected
/// (expired/revoked), so the user must sign in with their password again.
const RELOGIN: &str = "RELOGIN_REQUIRED";

// Refresh tokens rotate on use. All credential mutations share this lock.
static SESSION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn lock_session() -> tokio::sync::MutexGuard<'static, ()> {
    SESSION_LOCK.lock().await
}

/// Longest one master-server session request may take. These requests run while
/// [`SESSION_LOCK`] is held, and the default client allows 30 minutes (it is
/// sized for downloads), so without this a stalled name lookup or friends
/// refresh would keep Play and PUG connects waiting behind it.
const SESSION_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The default client with [`SESSION_REQUEST_TIMEOUT`] as its request timeout.
fn session_client() -> Result<ncp_net::Client, ncp_net::NetError> {
    ncp_net::Client::with_config(ncp_net::ClientConfig {
        request_timeout: SESSION_REQUEST_TIMEOUT,
        ..ncp_net::ClientConfig::default()
    })
}

/// Subset of the OAuth token response we consume. Unknown fields are ignored.
#[derive(serde::Deserialize)]
struct TokenResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default, rename = "displayName")]
    display_name: String,
    /// Canonical account id (the master server's `account.ID`). Stable across
    /// email-vs-username logins; used as the game's `-epicuserid` launch arg so
    /// it boots straight into this account instead of the account picker.
    #[serde(default)]
    account_id: String,
}

/// The OAuth exchange response — carries the one-shot code in `code`.
#[derive(serde::Deserialize)]
struct ExchangeResponse {
    #[serde(default)]
    code: String,
}

/// UT4 account status surfaced to the webview.
#[derive(Serialize)]
pub struct Ut4Auth {
    /// Whether a refresh token is on file (i.e. the user is signed in).
    pub logged_in: bool,
    /// Account username (the `-AUTH_LOGIN` value), if signed in.
    pub username: Option<String>,
    /// Account display name for the UI, if signed in.
    pub display_name: Option<String>,
    /// Canonical account id — the player's UT4ID (Epic account GUID), the value
    /// players paste to link Discord bots and stats sites. `None` when signed out,
    /// or for a pre-account-id-capture session that must re-login once to capture
    /// it (see [`Ut4LaunchAuth::account_id`]).
    pub account_id: Option<String>,
    /// Set by [`ut4_login`] only when this sign-in replaced a *different* account
    /// that was already signed in: the display name of that previous account, so
    /// the UI can warn "now signed in as X (was Y)". `None` for a first sign-in, a
    /// same-account re-login, or [`ut4_auth_status`].
    #[serde(default)]
    pub switched_from: Option<String>,
}

/// What a launch needs to authenticate the game without the in-game window.
#[derive(Serialize)]
pub struct Ut4LaunchAuth {
    /// `-AUTH_LOGIN` value.
    pub username: String,
    /// One-shot `-AUTH_PASSWORD` value (used with `-AUTH_TYPE=exchangecode`).
    pub exchange_code: String,
    /// Canonical account id for the game's `-epicuserid` arg, so it boots into
    /// this account rather than showing the account picker. Empty when the
    /// stored session predates account-id capture (the user must re-login once);
    /// the frontend omits the arg when this is empty.
    pub account_id: String,
}

fn keyring_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|e| e.to_string())
}

fn store_refresh(token: &str) -> Result<(), String> {
    keyring_entry()?
        .set_password(token)
        .map_err(|e| e.to_string())
}

fn load_refresh() -> Result<Option<String>, String> {
    match keyring_entry()?.get_password() {
        Ok(t) => Ok(Some(t)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn clear_refresh() {
    if let Ok(entry) = keyring_entry() {
        // Ignore "no entry" / backend errors — logout is best-effort.
        let _ = entry.delete_credential();
    }
}

/// POST a form to the token endpoint with the Launcher client's Basic auth.
async fn post_token(form: &[(&str, &str)]) -> Result<String, ncp_net::NetError> {
    let client = session_client()?;
    post_token_with_client(&client, form).await
}

async fn post_token_with_client(
    client: &ncp_net::Client,
    form: &[(&str, &str)],
) -> Result<String, ncp_net::NetError> {
    ncp_net::post_form(
        client,
        TOKEN_URL,
        &[("authorization", LAUNCHER_BASIC)],
        form,
        RESP_MAX,
    )
    .await
}

/// Exchange an access token for a one-shot exchange code.
async fn mint_exchange(access_token: &str) -> Result<String, String> {
    let client = session_client().map_err(|e| e.to_string())?;
    let bearer = format!("Bearer {access_token}");
    let body = ncp_net::fetch_text_with_headers(
        &client,
        EXCHANGE_URL,
        &[("authorization", &bearer)],
        RESP_MAX,
    )
    .await
    .map_err(|e| e.to_string())?;
    let resp: ExchangeResponse =
        serde_json::from_str(&body).map_err(|e| format!("bad exchange response: {e}"))?;
    if resp.code.is_empty() {
        return Err("master server returned no exchange code".into());
    }
    Ok(resp.code)
}

/// Map a token-endpoint error to a friendly login-failure message, treating any
/// 4xx as bad credentials.
fn login_error(e: ncp_net::NetError) -> String {
    match e {
        ncp_net::NetError::HttpStatus { status, .. } if (400..500).contains(&status) => {
            "Login failed — check your username and password.".to_string()
        }
        other => other.to_string(),
    }
}

/// Sign in with a UT4 username + password (`password` grant). Stores only the
/// refresh token in the OS credential store; persists the (non-secret) username
/// and display name in `state.json`. The password is never persisted.
#[tauri::command]
pub async fn ut4_login(
    app: tauri::AppHandle,
    username: String,
    password: String,
) -> Result<Ut4Auth, String> {
    let username = username.trim().to_string();
    if username.is_empty() || password.is_empty() {
        return Err("Enter your UT4 username and password.".into());
    }

    let _session = SESSION_LOCK.lock().await;
    // Was a session already active? Captured before `store_refresh` overwrites
    // the keyring, so we can warn below about replacing a *different* account.
    let was_logged_in = load_refresh().unwrap_or(None).is_some();

    let body = post_token(&[
        ("grant_type", "password"),
        ("username", &username),
        ("password", &password),
    ])
    .await
    .map_err(login_error)?;

    let tok: TokenResponse =
        serde_json::from_str(&body).map_err(|e| format!("bad token response: {e}"))?;
    if tok.refresh_token.is_empty() {
        return Err("master server returned no refresh token".into());
    }
    store_refresh(&tok.refresh_token)?;

    let display = if tok.display_name.is_empty() {
        username.clone()
    } else {
        tok.display_name.clone()
    };

    let path = state_path(&app)?;
    let mut st = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();

    // The canonical account id for the `-epicuserid` launch arg. Empty if the
    // server omitted it; the launch path simply skips the arg then.
    let new_account_id = if tok.account_id.is_empty() {
        None
    } else {
        Some(tok.account_id.clone())
    };
    // A "switch" = a session was already active and this sign-in resolved to a
    // *different* account (compared by canonical id). The display name of the
    // replaced account drives the UI's "now signed in as X (was Y)" warning, so
    // an accidental login to the wrong account is caught before a launch writes
    // it into UT4's saved-account list. Needs both ids; an empty new id can't be
    // proven different, so it never warns. Read before we overwrite the fields.
    let switched_from = if was_logged_in
        && st.ut4_account_id.is_some()
        && new_account_id.is_some()
        && st.ut4_account_id != new_account_id
    {
        st.ut4_display_name
            .clone()
            .or_else(|| st.ut4_username.clone())
    } else {
        None
    };

    st.ut4_username = Some(username.clone());
    st.ut4_display_name = Some(display.clone());
    st.ut4_account_id = new_account_id;
    ncp_host::state::write(&path, &st).map_err(|e| e.to_string())?;

    Ok(Ut4Auth {
        logged_in: true,
        username: Some(username),
        display_name: Some(display),
        account_id: st.ut4_account_id.clone(),
        switched_from,
    })
}

/// Current UT4 login status (does a refresh token exist + the cached account
/// info). A credential-store error is treated as "signed out" so the UI degrades
/// gracefully rather than erroring on load.
#[tauri::command]
pub fn ut4_auth_status(app: tauri::AppHandle) -> Result<Ut4Auth, String> {
    let logged_in = load_refresh().unwrap_or(None).is_some();
    let st = ncp_host::state::read(&state_path(&app)?)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    Ok(Ut4Auth {
        logged_in,
        username: if logged_in { st.ut4_username } else { None },
        display_name: if logged_in { st.ut4_display_name } else { None },
        account_id: if logged_in { st.ut4_account_id } else { None },
        switched_from: None,
    })
}

/// Sign out: delete the stored refresh token and clear the cached account info.
#[tauri::command]
pub async fn ut4_logout(app: tauri::AppHandle) -> Result<(), String> {
    let _session = SESSION_LOCK.lock().await;
    clear_refresh();
    let path = state_path(&app)?;
    let mut st = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    st.ut4_username = None;
    st.ut4_display_name = None;
    st.ut4_account_id = None;
    ncp_host::state::write(&path, &st).map_err(|e| e.to_string())
}

/// Refresh the signed-in account for friends API calls without exposing the
/// refresh token to the friends module or the webview.
pub(crate) async fn refresh_friends_session(
    app: &tauri::AppHandle,
) -> Result<(String, String), String> {
    let _session = lock_session().await;
    let state = ncp_host::state::read(&state_path(app)?)
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let own_id = state
        .ut4_account_id
        .as_deref()
        .filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "A verified account ID is required; sign in again".to_string())?;
    let refresh = load_refresh()?.ok_or_else(|| RELOGIN.to_string())?;
    let client = ncp_net::Client::credential_client().map_err(|error| error.to_string())?;
    let body = post_token_with_client(
        &client,
        &[("grant_type", "refresh_token"), ("refresh_token", &refresh)],
    )
    .await
    .map_err(|error| match error {
        ncp_net::NetError::HttpStatus { status, .. } if (400..500).contains(&status) => {
            clear_refresh();
            RELOGIN.to_string()
        }
        other => other.to_string(),
    })?;
    let token: TokenResponse =
        serde_json::from_str(&body).map_err(|error| format!("bad token response: {error}"))?;
    if !token.refresh_token.is_empty() {
        store_refresh(&token.refresh_token)?;
    }
    let refreshed_id = token.account_id.as_str();
    let refreshed_id = (refreshed_id.len() == 32
        && refreshed_id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then(|| refreshed_id.to_ascii_lowercase())
    .ok_or_else(|| "Refreshed account ID is invalid; sign in again".to_string())?;
    if refreshed_id != own_id {
        return Err("Refreshed account does not match the signed-in account; sign in again".into());
    }
    if token.access_token.is_empty()
        || token.access_token.len() > 2048
        || !token
            .access_token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'-'))
    {
        return Err("Invalid access token in master-server response".into());
    }
    Ok((own_id, format!("Bearer {}", token.access_token)))
}

/// Produce fresh launch credentials: refresh the session (rotating + re-storing
/// the refresh token), then mint a one-shot exchange code. Returns the username
/// + code for the `-AUTH_*` launch args.
///
/// Returns the `RELOGIN_REQUIRED` error when there is no stored token or the
/// refresh is rejected (expired/revoked >~20 days) — the frontend then prompts
/// for the password and calls [`ut4_login`] before retrying the launch.
#[tauri::command]
pub async fn ut4_prepare_launch(app: tauri::AppHandle) -> Result<Ut4LaunchAuth, String> {
    let session = SESSION_LOCK.lock().await;
    let refresh = load_refresh()?.ok_or_else(|| RELOGIN.to_string())?;

    let body = post_token(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)])
        .await
        .map_err(|e| match e {
            ncp_net::NetError::HttpStatus { status, .. } if (400..500).contains(&status) => {
                // The server REJECTED this refresh token, so it is dead rather than
                // merely absent. Drop it now: `ut4_auth_status` derives `logged_in`
                // from token presence alone, so leaving it on file keeps the Home
                // card reporting "signed in as X" while every token-backed action
                // fails, and the next status poll overwrites any local correction.
                clear_refresh();
                RELOGIN.to_string()
            }
            other => other.to_string(),
        })?;

    let tok: TokenResponse =
        serde_json::from_str(&body).map_err(|e| format!("bad token response: {e}"))?;
    if tok.access_token.is_empty() {
        return Err(RELOGIN.to_string());
    }
    // Rotate the stored refresh token (best-effort — a stale one just forces a
    // re-login next time). A keyring error here must never stop a launch.
    if !tok.refresh_token.is_empty() {
        let _ = store_refresh(&tok.refresh_token);
    }
    // The refresh token is settled; minting the code does not touch it.
    drop(session);

    let exchange_code = mint_exchange(&tok.access_token).await?;

    let st = ncp_host::state::read(&state_path(&app)?)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let username = st.ut4_username.ok_or_else(|| RELOGIN.to_string())?;

    Ok(Ut4LaunchAuth {
        username,
        exchange_code,
        // Empty string when not captured (pre-account-id-capture session);
        // the frontend then omits `-epicuserid` rather than send it empty.
        account_id: st.ut4_account_id.unwrap_or_default(),
    })
}

#[cfg(any(windows, test))]
fn persist_voice_refresh(
    token: &str,
    store: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    if !token.is_empty() {
        store(token)
            .map_err(|_| "Could not save the refreshed UT4 session; sign in again.".to_string())?;
    }
    Ok(())
}

#[cfg(windows)]
async fn voice_refresh_access() -> Result<String, String> {
    let refresh = load_refresh()?.ok_or_else(|| RELOGIN.to_string())?;
    let body = post_token(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)])
        .await
        .map_err(|e| match e {
            ncp_net::NetError::HttpStatus { status, .. } if (400..500).contains(&status) => {
                clear_refresh();
                RELOGIN.to_string()
            }
            other => other.to_string(),
        })?;
    let tok: TokenResponse =
        serde_json::from_str(&body).map_err(|e| format!("bad token response: {e}"))?;
    if tok.access_token.is_empty() {
        return Err(RELOGIN.to_string());
    }
    persist_voice_refresh(&tok.refresh_token, store_refresh)?;
    let access_token = tok.access_token;
    drop(tok.refresh_token);
    drop(refresh);
    drop(body);
    Ok(access_token)
}

#[cfg(any(windows, test))]
async fn with_voice_session_lock<T>(operation: impl std::future::Future<Output = T>) -> T {
    let _session = lock_session().await;
    operation.await
}

/// Opt-in-only preparation. Unlike the public command, this consumes the access
/// token for enrollment before minting the game's exchange code. The returned
/// data does not contain a refresh token. Caller must also verify the installed
/// DLL against a signed offer before invoking this helper.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) async fn prepare_voice_launch(
    app: &tauri::AppHandle,
    service_url: &str,
) -> Result<
    (
        Ut4LaunchAuth,
        Result<[u8; crate::voice_session::BLOB_LENGTH], crate::voice_session::EnrollmentError>,
    ),
    String,
> {
    if !crate::voice_session::service_configuration_verified(service_url).await? {
        return Err("voice service configuration is not verified".into());
    }
    let service_url = service_url.to_string();
    with_voice_session_lock(async move {
        let st = ncp_host::state::read(&state_path(app)?)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let username = st.ut4_username.ok_or_else(|| RELOGIN.to_string())?;
        let account_id = st.ut4_account_id.unwrap_or_default();
        let account = crate::voice_session::decode_hex::<16>(&account_id);
        let (exchange_code, credentials) = crate::voice_session::prepare_with_refresh(
            voice_refresh_access,
            |access| async move { mint_exchange(&access).await },
            |code| async move {
                let account =
                    account.ok_or(crate::voice_session::EnrollmentError::AccountUnavailable)?;
                crate::voice_session::enroll(&service_url, &code, &account).await
            },
        )
        .await?;
        Ok((
            Ut4LaunchAuth {
                username,
                exchange_code,
                account_id,
            },
            credentials,
        ))
    })
    .await
}

/// Whether the NetcodePlus build installed at `root` accepts the exchange code
/// through the environment instead of `-AUTH_PASSWORD`.
///
/// The frontend asks this per launch and only withholds the command-line
/// argument when the answer is `true`, so a player on an older plugin still logs
/// in exactly as before. See [`ncp_host::plugin_supports_env_auth`] for why this
/// is a probe of the installed binary and not a version comparison.
#[tauri::command]
pub fn ut4_env_auth_supported(root: String) -> bool {
    ncp_host::plugin_supports_env_auth(std::path::Path::new(&root))
}

/// Public account endpoint — resolves account IDs to display names. Auth-gated
/// (needs a bearer), so it only works for a signed-in user.
const ACCOUNT_URL: &str = "https://master-ut4.timiimit.com/account/api/public/account";
/// Cap on the account-lookup response body (display names are tiny; even a full
/// 32-player match is a few KB).
const ACCOUNT_RESP_MAX: u64 = 256 * 1024;
/// Most account IDs to resolve in one call (a match maxes out well under this).
const MAX_ACCOUNT_IDS: usize = 64;

/// One account from the lookup response (unknown fields ignored).
#[derive(serde::Deserialize)]
struct AccountInfo {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "displayName")]
    display_name: String,
}

/// A resolved player (account id + display name) for the server-browser roster.
#[derive(Serialize)]
pub struct PlayerName {
    pub id: String,
    pub name: String,
}

/// Resolve UT4 account IDs to display names using the signed-in user's session.
///
/// The public account endpoint is auth-gated, so this needs a logged-in user: it
/// refreshes the access token (rotating the stored refresh token) and batch-looks
/// up the ids. IDs are sanitised to alphanumeric (account ids are hex) so a
/// webview value can't inject extra query parameters.
///
/// # Errors
/// `RELOGIN_REQUIRED` when there is no/expired session; otherwise a stringified
/// network/parse error.
#[tauri::command]
pub async fn resolve_player_names(ids: Vec<String>) -> Result<Vec<PlayerName>, String> {
    let safe_ids: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| {
            !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .take(MAX_ACCOUNT_IDS)
        .collect();
    if safe_ids.is_empty() {
        return Ok(Vec::new());
    }

    let session = SESSION_LOCK.lock().await;
    let refresh = load_refresh()?.ok_or_else(|| RELOGIN.to_string())?;
    let body = post_token(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)])
        .await
        .map_err(|e| match e {
            ncp_net::NetError::HttpStatus { status, .. } if (400..500).contains(&status) => {
                // The server REJECTED this refresh token, so it is dead rather than
                // merely absent. Drop it now: `ut4_auth_status` derives `logged_in`
                // from token presence alone, so leaving it on file keeps the Home
                // card reporting "signed in as X" while every token-backed action
                // fails, and the next status poll overwrites any local correction.
                clear_refresh();
                RELOGIN.to_string()
            }
            other => other.to_string(),
        })?;
    let tok: TokenResponse =
        serde_json::from_str(&body).map_err(|e| format!("bad token response: {e}"))?;
    if tok.access_token.is_empty() {
        return Err(RELOGIN.to_string());
    }
    if !tok.refresh_token.is_empty() {
        let _ = store_refresh(&tok.refresh_token);
    }
    // The lookup below needs only the access token, so it must not hold up a launch.
    drop(session);

    let mut url = String::from(ACCOUNT_URL);
    for (i, id) in safe_ids.iter().enumerate() {
        url.push(if i == 0 { '?' } else { '&' });
        url.push_str("accountId=");
        url.push_str(id);
    }

    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let bearer = format!("Bearer {}", tok.access_token);
    let resp = ncp_net::fetch_text_with_headers(
        &client,
        &url,
        &[("authorization", &bearer)],
        ACCOUNT_RESP_MAX,
    )
    .await
    .map_err(|e| e.to_string())?;
    let infos: Vec<AccountInfo> =
        serde_json::from_str(&resp).map_err(|e| format!("bad account response: {e}"))?;
    Ok(infos
        .into_iter()
        .filter(|a| !a.id.is_empty())
        .map(|a| PlayerName {
            id: a.id,
            name: a.display_name,
        })
        .collect())
}

#[cfg(test)]
mod voice_session_lock_tests {
    use super::{lock_session, persist_voice_refresh, with_voice_session_lock};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn concurrent_voice_and_pr30_friends_refresh_serialize_rotation() {
        let stored = AtomicUsize::new(0);
        let server = AtomicUsize::new(0);
        let rotate = || async {
            let token = stored.load(Ordering::SeqCst);
            tokio::task::yield_now().await;
            assert_eq!(
                server.fetch_add(1, Ordering::SeqCst),
                token,
                "stale refresh token used"
            );
            stored.store(token + 1, Ordering::SeqCst);
        };
        for _ in 0..50 {
            let voice = with_voice_session_lock(rotate());
            // PR #30's refresh_friends_session acquires this exact SESSION_LOCK
            // before loading, rotating, and storing its token.
            let friends = async {
                let _session = lock_session().await;
                rotate().await;
            };
            tokio::join!(voice, friends);
        }
        assert_eq!(stored.load(Ordering::SeqCst), 100);
        assert_eq!(server.load(Ordering::SeqCst), 100);
    }

    #[test]
    fn failed_refresh_store_is_reported_without_secret() {
        let result = persist_voice_refresh("synthetic-secret", |_| {
            Err("sensitive backend details".into())
        });
        let error = result.unwrap_err();
        assert!(error.contains("Could not save"));
        assert!(!error.contains("synthetic-secret"));
        assert!(!error.contains("sensitive backend details"));
        let mut called = false;
        persist_voice_refresh("", |_| {
            called = true;
            Ok(())
        })
        .unwrap();
        assert!(!called);
    }
}

#[cfg(test)]
mod session_tests {
    use super::SESSION_LOCK;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn concurrent_session_refreshes_serialize_token_rotation() {
        let stored = AtomicUsize::new(0);
        let server = AtomicUsize::new(0);
        let refresh = || async {
            let _session = SESSION_LOCK.lock().await;
            let token = stored.load(Ordering::SeqCst);
            tokio::task::yield_now().await;
            assert_eq!(server.fetch_add(1, Ordering::SeqCst), token);
            stored.store(token + 1, Ordering::SeqCst);
        };
        tokio::join!(refresh(), refresh());
        assert_eq!(stored.load(Ordering::SeqCst), 2);
        assert_eq!(server.load(Ordering::SeqCst), 2);
    }
}
