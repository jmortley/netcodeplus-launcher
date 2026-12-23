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
const LAUNCHER_BASIC: &str = "Basic MzRhMDJjZjhmNDQxNGUyOWIxNTkyMTg3NmRhMzZmOWE6ZGFhZmJjY2M3Mzc3NDUwMzlkZmZlNTNkOTRmYzc2Y2Y=";

/// Credential-store coordinates for the one stored secret (the refresh token).
/// The launcher tracks a single UT4 account, so a fixed key is sufficient.
const KEYRING_SERVICE: &str = "netcodeplus-launcher";
const KEYRING_USER: &str = "ut4-refresh-token";
const VOICE_SESSION_USER: &str = "ut4-voice-session-id";

/// Cap on an OAuth response body. Token/exchange responses are tiny.
const RESP_MAX: u64 = 64 * 1024;

/// Error string the frontend matches on: the refresh token is gone or rejected
/// (expired/revoked), so the user must sign in with their password again.
const RELOGIN: &str = "RELOGIN_REQUIRED";

// A refresh token is rotated on use; serialize all participating launcher
// processes as well as operations within this process.
async fn lock_session(
    app: &tauri::AppHandle,
) -> Result<crate::session_lock::SessionLockGuard, String> {
    let path = state_path(app)?.with_file_name("session.lock");
    crate::session_lock::acquire(path).await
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
    /// Voice renewal identity, present only for a voice-enabled launch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_session_id: Option<String>,
    /// Voice ticket expiry in Unix seconds, present only for a voice launch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_expires_at: Option<u64>,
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

fn clear_refresh() -> Result<(), String> {
    match keyring_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(format!(
            "could not remove the stored account session: {error}"
        )),
    }
}

// Access only while holding session.lock, including on sign-in and sign-out.
fn voice_session_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, VOICE_SESSION_USER)
        .map_err(|error| format!("could not open the voice session identity: {error}"))
}

fn load_voice_session() -> Result<Option<String>, String> {
    match voice_session_entry()?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(format!(
            "could not read the voice session identity: {error}"
        )),
    }
}

fn clear_voice_session() -> Result<(), String> {
    match voice_session_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(format!("could not invalidate the voice session: {error}")),
    }
}

fn current_or_new_voice_session() -> Result<String, String> {
    if let Some(value) = load_voice_session()? {
        validate_voice_session(&value, Some(&value))?;
        return Ok(value);
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|error| format!("could not create the voice session identity: {error}"))?;
    let value = uuid::Builder::from_random_bytes(random)
        .into_uuid()
        .to_string();
    voice_session_entry()?
        .set_password(&value)
        .map_err(|error| format!("could not save the voice session identity: {error}"))?;
    Ok(value)
}

fn validate_voice_session(expected: &str, current: Option<&str>) -> Result<(), String> {
    if uuid::Uuid::parse_str(expected).is_err() || current != Some(expected) {
        return Err("The account session changed; voice renewal stopped.".into());
    }
    Ok(())
}

fn refresh_error(error: ncp_net::NetError) -> String {
    match error {
        ncp_net::NetError::HttpStatus { status, .. } if (400..500).contains(&status) => {
            match clear_refresh() {
                Ok(()) => RELOGIN.to_string(),
                Err(error) => format!("The account session was rejected and {error}"),
            }
        }
        other => other.to_string(),
    }
}

/// POST a form to the token endpoint with the Launcher client's Basic auth.
async fn post_token(form: &[(&str, &str)]) -> Result<String, ncp_net::NetError> {
    let client = ncp_net::Client::credential_client()?;
    ncp_net::post_form(
        &client,
        TOKEN_URL,
        &[("authorization", LAUNCHER_BASIC)],
        form,
        RESP_MAX,
    )
    .await
}

/// Exchange an access token for a one-shot exchange code.
async fn mint_exchange(access_token: &str) -> Result<String, String> {
    let client = ncp_net::Client::credential_client().map_err(|e| e.to_string())?;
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
    let _session = lock_session(&app).await?;

    // Keep the previous token until the account metadata is successfully saved.
    let previous_refresh = load_refresh()?;
    let was_logged_in = previous_refresh.is_some();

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
    // Invalidate prior workers even if persisting the new login later fails.
    clear_voice_session()?;
    persist_login(
        || store_refresh(&tok.refresh_token),
        || ncp_host::state::write(&path, &st).map_err(|e| e.to_string()),
        || match previous_refresh.as_deref() {
            Some(token) => store_refresh(token),
            None => clear_refresh(),
        },
    )?;

    Ok(Ut4Auth {
        logged_in: true,
        username: Some(username),
        display_name: Some(display),
        account_id: st.ut4_account_id.clone(),
        switched_from,
    })
}

fn persist_login(
    store: impl FnOnce() -> Result<(), String>,
    write: impl FnOnce() -> Result<(), String>,
    rollback: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    store()?;
    if let Err(error) = write() {
        return match rollback() {
            Ok(()) => Err(format!(
                "could not save account details: {error}; previous session restored"
            )),
            Err(rollback) => Err(format!(
                "could not save account details: {error}; could not restore previous session: {rollback}. Sign in again"
            )),
        };
    }
    Ok(())
}

/// Current UT4 login status (does a refresh token exist + the cached account
/// info). A credential-store error is treated as "signed out" so the UI degrades
/// gracefully rather than erroring on load.
#[tauri::command]
pub async fn ut4_auth_status(app: tauri::AppHandle) -> Result<Ut4Auth, String> {
    let _session = lock_session(&app).await?;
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
    let _session = lock_session(&app).await?;
    let path = state_path(&app)?;
    let mut st = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    clear_voice_session()?;
    clear_refresh()?;
    st.ut4_username = None;
    st.ut4_display_name = None;
    st.ut4_account_id = None;
    ncp_host::state::write(&path, &st).map_err(|e| e.to_string())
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
    prepare_launch(&app, false).await
}

/// Enroll voice for the selected account before minting the game's exchange code.
#[tauri::command]
pub async fn ut4_prepare_voice_launch(app: tauri::AppHandle) -> Result<Ut4LaunchAuth, String> {
    prepare_launch(&app, true).await
}

async fn refresh_session_token() -> Result<TokenResponse, String> {
    let refresh = load_refresh()?.ok_or_else(|| RELOGIN.to_string())?;
    let body = post_token(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)])
        .await
        .map_err(refresh_error)?;
    let tok: TokenResponse =
        serde_json::from_str(&body).map_err(|e| format!("bad token response: {e}"))?;
    if tok.access_token.is_empty() {
        return Err(RELOGIN.to_string());
    }
    if !tok.refresh_token.is_empty() {
        store_refresh(&tok.refresh_token)
            .map_err(|e| format!("could not save the refreshed account session: {e}"))?;
    }
    Ok(tok)
}

fn verify_current_voice_account(path: &std::path::Path, expected: &str) -> Result<(), String> {
    let current = ncp_host::state::read(path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let account = current.ut4_account_id.as_deref().ok_or_else(|| {
        "The active account changed during voice setup. Sign in and try again.".to_string()
    })?;
    verify_voice_account(expected, account)
}

async fn enroll_current_voice(
    path: &std::path::Path,
    expected: &str,
    tok: &TokenResponse,
) -> Result<crate::convergence::VoiceEnrollment, String> {
    verify_voice_account(expected, &tok.account_id)?;
    verify_current_voice_account(path, expected)?;
    crate::convergence::prepare_voice_configuration()?;
    let enrollment_code = mint_exchange(&tok.access_token).await?;
    let expires_at = crate::convergence::enroll_voice_ticket(&enrollment_code, expected).await?;
    verify_current_voice_account(path, expected)?;
    Ok(expires_at)
}

#[derive(Debug)]
pub(crate) enum VoiceSessionError {
    Ended(String),
    Unavailable(String),
}

impl VoiceSessionError {
    fn into_message(self) -> String {
        match self {
            Self::Ended(message) | Self::Unavailable(message) => message,
        }
    }
}

fn check_voice_session_locked(
    path: &std::path::Path,
    account_id: &str,
    session_id: &str,
) -> Result<(), VoiceSessionError> {
    let current = ncp_host::state::read(path)
        .map_err(|error| VoiceSessionError::Unavailable(error.to_string()))?
        .unwrap_or_default();
    let account = current.ut4_account_id.as_deref().ok_or_else(|| {
        VoiceSessionError::Ended(
            "The active account changed during voice setup. Sign in and try again.".into(),
        )
    })?;
    verify_voice_account(account_id, account).map_err(VoiceSessionError::Ended)?;
    let session = load_voice_session().map_err(VoiceSessionError::Unavailable)?;
    validate_voice_session(session_id, session.as_deref()).map_err(VoiceSessionError::Ended)?;
    if load_refresh()
        .map_err(VoiceSessionError::Unavailable)?
        .is_none()
    {
        return Err(VoiceSessionError::Ended(
            "The account session ended; voice renewal stopped.".into(),
        ));
    }
    Ok(())
}

/// Read-only check, serialized with account changes; it does not refresh tokens.
pub(crate) async fn check_voice_session(
    path: &std::path::Path,
    account_id: &str,
    session_id: &str,
) -> Result<(), VoiceSessionError> {
    let _session = crate::session_lock::acquire_with_timeout(
        path.with_file_name("session.lock"),
        std::time::Duration::from_secs(1),
    )
    .await
    .map_err(VoiceSessionError::Unavailable)?;
    check_voice_session_locked(path, account_id, session_id)
}

/// Renew only voice credentials for the account and session that launched the
/// game. Serialize refresh-token rotation; never mint a game exchange code.
pub(crate) async fn renew_voice_ticket(
    path: &std::path::Path,
    account_id: &str,
    session_id: &str,
) -> Result<u64, String> {
    let _session = crate::session_lock::acquire(path.with_file_name("session.lock")).await?;
    check_voice_session_locked(path, account_id, session_id)
        .map_err(VoiceSessionError::into_message)?;
    let tok = refresh_session_token().await?;
    enroll_current_voice(path, account_id, &tok)
        .await
        .map(|enrollment| enrollment.expires_at)
}

async fn prepare_launch(app: &tauri::AppHandle, voice: bool) -> Result<Ut4LaunchAuth, String> {
    let _session = lock_session(app).await?;
    let tok = refresh_session_token().await?;
    let path = state_path(app)?;
    let st = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let username = st.ut4_username.ok_or_else(|| RELOGIN.to_string())?;
    let (voice_session_id, voice_expires_at) = if voice {
        let account_id = st.ut4_account_id.as_deref().ok_or_else(|| {
            "Convergence requires a verified account ID. Sign in again before launching."
                .to_string()
        })?;
        let enrollment = enroll_current_voice(&path, account_id, &tok).await?;
        (
            Some(current_or_new_voice_session()?),
            Some(enrollment.expires_at),
        )
    } else {
        (None, None)
    };
    let exchange_code = mint_exchange(&tok.access_token).await?;

    Ok(Ut4LaunchAuth {
        username,
        exchange_code,
        // Empty string when not captured (pre-account-id-capture session);
        // the frontend then omits `-epicuserid` rather than send it empty.
        account_id: st.ut4_account_id.unwrap_or_default(),
        voice_session_id,
        voice_expires_at,
    })
}

fn verify_voice_account(expected: &str, actual: &str) -> Result<(), String> {
    if expected.len() != 32
        || !expected.bytes().all(|b| b.is_ascii_hexdigit())
        || actual.len() != 32
        || !actual.bytes().all(|b| b.is_ascii_hexdigit())
        || !expected.eq_ignore_ascii_case(actual)
    {
        return Err(
            "The active account could not be verified. Sign in again before launching voice."
                .into(),
        );
    }
    Ok(())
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
pub async fn resolve_player_names(
    app: tauri::AppHandle,
    ids: Vec<String>,
) -> Result<Vec<PlayerName>, String> {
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

    let _session = lock_session(&app).await?;
    let refresh = load_refresh()?.ok_or_else(|| RELOGIN.to_string())?;
    let body = post_token(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)])
        .await
        .map_err(refresh_error)?;
    let tok: TokenResponse =
        serde_json::from_str(&body).map_err(|e| format!("bad token response: {e}"))?;
    if tok.access_token.is_empty() {
        return Err(RELOGIN.to_string());
    }
    if !tok.refresh_token.is_empty() {
        store_refresh(&tok.refresh_token)
            .map_err(|e| format!("could not save the refreshed account session: {e}"))?;
    }

    let mut url = String::from(ACCOUNT_URL);
    for (i, id) in safe_ids.iter().enumerate() {
        url.push(if i == 0 { '?' } else { '&' });
        url.push_str("accountId=");
        url.push_str(id);
    }

    let client = ncp_net::Client::credential_client().map_err(|e| e.to_string())?;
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

const FRIENDS_URL: &str = "https://master-ut4.timiimit.com/friends/api/public/friends";
const MATCH_PRESENCE_URL: &str =
    "https://master-ut4.timiimit.com/ut/api/matchmaking/session/matchMakingRequest";
const FRIENDS_RESPONSE_MAX: u64 = 512 * 1024;
const MATCH_RESPONSE_MAX: u64 = 4 * 1024 * 1024;
const MAX_FRIENDS: usize = 1000;
const FRIEND_NAME_BATCH: usize = 50;
const MAX_MATCHES: usize = 1000;
const MAX_MATCH_PLAYERS: usize = 1024;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct FriendRecord {
    account_id: String,
    status: FriendStatus,
    direction: FriendDirection,
}

#[derive(Clone, Copy, serde::Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum FriendStatus {
    Accepted,
    Pending,
}

#[derive(Clone, Copy, serde::Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum FriendDirection {
    Inbound,
    Outbound,
}

#[derive(Serialize)]
struct FriendMatch {
    session_id: String,
    address: String,
    port: u16,
    open_public_players: u32,
    open_private_players: u32,
    allow_join_in_progress: bool,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum FriendPresence {
    InMatch { game: FriendMatch },
    Unknown,
    Unavailable,
    NotApplicable,
}

#[derive(Serialize)]
pub struct LauncherFriend {
    account_id: String,
    display_name: String,
    status: FriendStatus,
    direction: FriendDirection,
    presence: FriendPresence,
}

#[derive(Serialize)]
pub struct FriendsList {
    friends: Vec<LauncherFriend>,
    // None means the lookup succeeded or there were no accepted friends.
    presence_error: Option<String>,
}

fn canonical_account_id(id: &str) -> Option<String> {
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_ascii_lowercase())
}

fn parse_friends(body: &str, own_id: &str) -> Result<Vec<FriendRecord>, String> {
    let mut records: Vec<FriendRecord> =
        serde_json::from_str(body).map_err(|_| "Invalid friends response".to_string())?;
    if records.len() > MAX_FRIENDS {
        return Err("Too many friends in master-server response".into());
    }
    let mut seen = std::collections::HashSet::new();
    for record in &mut records {
        record.account_id = canonical_account_id(&record.account_id)
            .ok_or_else(|| "Invalid friend account ID".to_string())?;
        if record.account_id == own_id || !seen.insert(record.account_id.clone()) {
            return Err("Duplicate or self friend account ID".into());
        }
    }
    Ok(records)
}

fn parse_friend_names(
    body: &str,
    requested: &[FriendRecord],
) -> Result<std::collections::HashMap<String, String>, String> {
    let accounts: Vec<AccountInfo> =
        serde_json::from_str(body).map_err(|_| "Invalid account response".to_string())?;
    let expected: std::collections::HashSet<&str> =
        requested.iter().map(|r| r.account_id.as_str()).collect();
    let mut names = std::collections::HashMap::new();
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
    accepted: &std::collections::HashSet<String>,
) -> Result<std::collections::HashMap<String, FriendMatch>, String> {
    let matches: Vec<serde_json::Value> =
        serde_json::from_str(body).map_err(|_| "Invalid match response".to_string())?;
    if matches.len() > MAX_MATCHES {
        return Err("Too many matches in master-server response".into());
    }
    let mut result = std::collections::HashMap::new();
    for entry in matches {
        let mut matched = std::collections::HashSet::new();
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
        let address: std::net::Ipv4Addr = entry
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
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(bad)?;
        let slots = |field: &str| {
            entry
                .get(field)
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(bad)
        };
        let open_public_players = slots("openPublicPlayers")?;
        let open_private_players = slots("openPrivatePlayers")?;
        let allow_join_in_progress = entry
            .get("allowJoinInProgress")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(bad)?;
        for id in matched {
            let game = FriendMatch {
                session_id: session_id.clone(),
                address: address.to_string(),
                port,
                open_public_players,
                open_private_players,
                allow_join_in_progress,
            };
            if result.insert(id, game).is_some() {
                return Err("Friend appears in multiple matches".into());
            }
        }
    }
    Ok(result)
}

fn verify_friends_session(own_id: &str, token: &TokenResponse) -> Result<(), String> {
    let refreshed_id = canonical_account_id(&token.account_id)
        .ok_or_else(|| "Refreshed account ID is invalid; sign in again".to_string())?;
    if own_id != refreshed_id {
        return Err("Refreshed account does not match the signed-in account; sign in again".into());
    }
    if token.access_token.is_empty()
        || token.access_token.len() > 2048
        || !token
            .access_token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
    {
        return Err("Invalid access token in master-server response".into());
    }
    Ok(())
}

fn require_friends_opt_in(state: &ncp_host::state::LauncherState) -> Result<(), String> {
    if !state.convergence_voice_enabled || !state.convergence_friends_enabled {
        return Err(
            "Enable Convergence voice and friends list before using friends features".into(),
        );
    }
    Ok(())
}

pub(crate) fn read_friends_opt_in(app: &tauri::AppHandle) -> Result<(), String> {
    let state = ncp_host::state::read(&state_path(app)?)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    require_friends_opt_in(&state)
}

// Call while holding the session lock, which protects the rotating refresh token.
async fn friends_session(app: &tauri::AppHandle) -> Result<(String, String), String> {
    let state = ncp_host::state::read(&state_path(app)?)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    require_friends_opt_in(&state)?;
    let own_id = state
        .ut4_account_id
        .as_deref()
        .and_then(canonical_account_id)
        .ok_or_else(|| "A verified account ID is required; sign in again".to_string())?;
    let token = refresh_session_token().await?;
    verify_friends_session(&own_id, &token)?;
    Ok((own_id, format!("Bearer {}", token.access_token)))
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
    .map_err(|e| format!("Could not fetch friends: {e}"))?;
    parse_friends(&body, own_id)
}

async fn fetch_friend_matches(
    client: &ncp_net::Client,
    accepted: &std::collections::HashSet<String>,
) -> Result<std::collections::HashMap<String, FriendMatch>, String> {
    let body =
        ncp_net::fetch_text_with_headers(client, MATCH_PRESENCE_URL, &[], MATCH_RESPONSE_MAX)
            .await
            .map_err(|e| format!("Could not fetch match presence: {e}"))?;
    parse_match_presence(&body, accepted)
}

/// Fetch accepted and pending friends using the launcher's existing account.
/// Presence is best-effort: an unmatched friend is unknown, never offline.
#[tauri::command]
pub async fn ut4_friends_list(app: tauri::AppHandle) -> Result<FriendsList, String> {
    read_friends_opt_in(&app)?;
    let client = ncp_net::Client::credential_client().map_err(|e| e.to_string())?;
    let (records, mut names) = {
        let _session = lock_session(&app).await?;
        let (own_id, bearer) = friends_session(&app).await?;
        let records = fetch_friend_records(&client, &own_id, &bearer).await?;
        let mut names = std::collections::HashMap::new();
        for batch in records.chunks(FRIEND_NAME_BATCH) {
            let query = batch
                .iter()
                .map(|r| format!("accountId={}", r.account_id))
                .collect::<Vec<_>>()
                .join("&");
            let url = format!("{ACCOUNT_URL}?{query}");
            let body = ncp_net::fetch_text_with_headers(
                &client,
                &url,
                &[("authorization", &bearer)],
                ACCOUNT_RESP_MAX,
            )
            .await
            .map_err(|e| format!("Could not fetch friend names: {e}"))?;
            names.extend(parse_friend_names(&body, batch)?);
        }
        (records, names)
    };
    let accepted: std::collections::HashSet<String> = records
        .iter()
        .filter(|r| r.status == FriendStatus::Accepted)
        .map(|r| r.account_id.clone())
        .collect();
    let presence = if accepted.is_empty() {
        Ok(std::collections::HashMap::new())
    } else {
        fetch_friend_matches(&client, &accepted).await
    };
    let (mut matches, presence_error) = match presence {
        Ok(matches) => (matches, None),
        Err(error) => (std::collections::HashMap::new(), Some(error)),
    };
    let friends = records
        .into_iter()
        .map(|record| {
            let presence = if record.status == FriendStatus::Pending {
                FriendPresence::NotApplicable
            } else if presence_error.is_some() {
                FriendPresence::Unavailable
            } else if let Some(game) = matches.remove(&record.account_id) {
                FriendPresence::InMatch { game }
            } else {
                FriendPresence::Unknown
            };
            LauncherFriend {
                display_name: names.remove(&record.account_id).expect("validated names"),
                account_id: record.account_id,
                status: record.status,
                direction: record.direction,
                presence,
            }
        })
        .collect();
    Ok(FriendsList {
        friends,
        presence_error,
    })
}

#[derive(Serialize)]
pub struct FriendMatchRegistration {
    friend_id: String,
    address: String,
    port: u16,
}

// Keep the selection and registration ordering testable without a live account.
async fn register_friend_match_with<F, FF, M, MF, P, PF>(
    friend_id: String,
    fetch_friends: F,
    fetch_matches: M,
    post_join: P,
) -> Result<FriendMatchRegistration, String>
where
    F: FnOnce() -> FF,
    FF: std::future::Future<Output = Result<Vec<FriendRecord>, String>>,
    M: FnOnce() -> MF,
    MF: std::future::Future<
        Output = Result<std::collections::HashMap<String, FriendMatch>, String>,
    >,
    P: FnOnce(String) -> PF,
    PF: std::future::Future<Output = Result<(), String>>,
{
    let records = fetch_friends().await?;
    if !records
        .iter()
        .any(|r| r.account_id == friend_id && r.status == FriendStatus::Accepted)
    {
        return Err("The selected account is not an accepted friend".into());
    }
    let mut matches = fetch_matches().await?;
    let game = matches.remove(&friend_id).ok_or_else(|| {
        "No current match found for this friend; presence may be incomplete".to_string()
    })?;
    if !game.allow_join_in_progress {
        return Err("This match does not allow joining in progress".into());
    }
    if game.open_public_players == 0 && game.open_private_players == 0 {
        return Err("This match has no open slots".into());
    }
    post_join(game.session_id).await?;
    Ok(FriendMatchRegistration {
        friend_id,
        address: game.address,
        port: game.port,
    })
}

async fn checked_friend_post<C, F>(check: C, post: F) -> Result<(), String>
where
    C: FnOnce() -> Result<(), String>,
    F: std::future::Future<Output = Result<(), String>>,
{
    check()?;
    post.await
}

/// Register the signed-in player in an accepted friend's current match.
/// A successful registration is not itself a game handoff or a guarantee of entry.
#[tauri::command]
pub async fn ut4_register_friend_match(
    app: tauri::AppHandle,
    friend_id: String,
) -> Result<FriendMatchRegistration, String> {
    register_friend_match_checked(app, friend_id, || Ok(())).await
}

pub(crate) async fn register_friend_match_checked<F>(
    app: tauri::AppHandle,
    friend_id: String,
    precheck: F,
) -> Result<FriendMatchRegistration, String>
where
    F: FnOnce() -> Result<(), String> + Send,
{
    read_friends_opt_in(&app)?;
    let friend_id =
        canonical_account_id(&friend_id).ok_or_else(|| "Invalid friend account ID".to_string())?;
    let client = ncp_net::Client::credential_client().map_err(|e| e.to_string())?;
    let _session = lock_session(&app).await?;
    let (own_id, bearer) = friends_session(&app).await?;
    if friend_id == own_id {
        return Err("Cannot join your own account as a friend".into());
    }
    let accepted = std::collections::HashSet::from([friend_id.clone()]);
    register_friend_match_with(
        friend_id,
        || fetch_friend_records(&client, &own_id, &bearer),
        || fetch_friend_matches(&client, &accepted),
        |session_id| {
            let client = &client;
            let own_id = &own_id;
            let bearer = &bearer;
            checked_friend_post(precheck, async move {
                let url = format!("https://master-ut4.timiimit.com/ut/api/matchmaking/session/{session_id}/join?accountId={own_id}");
                ncp_net::post_form(client, &url, &[("authorization", bearer)], &[], RESP_MAX)
                    .await
                    .map_err(|e| format!("Could not confirm match registration (it may have succeeded): {e}"))?;
                Ok(())
            })
        },
    ).await
}
