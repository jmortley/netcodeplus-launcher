//! Private season access: sign in with Discord through ut4stats.
//!
//! Only in builds made with the `season` feature, which no release has. The
//! feature decides whether the section exists, never who may use it: that is
//! the server's answer, asked for on every sign-in and every restore.
//!
//! The launcher never talks to Discord and holds no Discord secret. It asks
//! ut4stats for a pairing, shows the short code, opens the fixed sign-in page
//! in the player's own browser and polls until the server hands out a session.
//! This is separate from the UT4 account (`auth.rs`) and from Discord Rich
//! Presence (`presence.rs`).
//!
//! - [`wire`]: the fixed addresses and how each answer is read.
//! - [`flow`]: the states, and what happens when things overlap.
//! - [`download`]: the season's files, for a player who is signed in. They are
//!   checked against [`keys`].
//! - here: the real network, clock, browser and credential store, and the
//!   commands. Each command returns the state at once and leaves the work to a
//!   background task, which says `season-changed` when there is news. That
//!   event carries nothing.
//!
//! Nothing in this module logs.

pub mod download;
mod flow;
mod keys;
#[cfg(test)]
mod tests;
mod wire;

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use ncp_net::{RangedClient, StrictClient};
use tauri::async_runtime::{spawn, spawn_blocking};
use tauri::{AppHandle, Emitter, Manager, State};

use flow::{Env, Job, Season, StoreFailed, View};
use wire::{Call, ChannelToken, Reply};

/// Where the session is kept. The service is the launcher's own; the entry is
/// this season's, so the UT4 sign-in's (`auth.rs`) is never touched.
const KEYRING_SERVICE: &str = "netcodeplus-launcher";
const KEYRING_USER: &str = "elim-s6-channel-token";
/// Written over a session that cannot be deleted. Not a valid session.
const SIGNED_OUT: &str = "signed-out";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Every answer is a few hundred bytes of JSON.
const MAX_ANSWER: u64 = 16 * 1024;

/// The launcher as the sign-in sees it.
struct Launcher {
    app: AppHandle,
    /// `None` when the client could not be built; every request then fails.
    client: Option<StrictClient>,
    /// The same rules with more time, for what the downloads ask ut4stats.
    files: Option<StrictClient>,
    /// For the storage alone. It is never given the session.
    storage: Option<RangedClient>,
    began: Instant,
}

/// The one sign-in of this run, as Tauri keeps it for the commands.
pub struct Shared(Arc<Season<Launcher>>);

fn entry() -> Result<keyring::Entry, StoreFailed> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|_| StoreFailed)
}

fn load_from(entry: &keyring::Entry) -> Result<Option<String>, StoreFailed> {
    match entry.get_password() {
        Ok(raw) => Ok(Some(raw)),
        Err(keyring::Error::NoEntry) => Ok(None),
        // Something is there, but it is no session: let the caller remove it.
        Err(keyring::Error::BadEncoding(_)) => Ok(Some(String::new())),
        Err(_) => Err(StoreFailed),
    }
}

fn clear_in(entry: &keyring::Entry) -> Result<(), StoreFailed> {
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        // It could not be deleted, but without the session in it, it cannot
        // sign anybody in either.
        Err(_) => entry.set_password(SIGNED_OUT).map_err(|_| StoreFailed),
    }
}

/// Run credential-store work off the async threads: the OS may take its time.
async fn store<T: Send + 'static>(
    work: impl FnOnce(&keyring::Entry) -> Result<T, StoreFailed> + Send + 'static,
) -> Result<T, StoreFailed> {
    spawn_blocking(move || work(&entry()?))
        .await
        .unwrap_or(Err(StoreFailed))
}

impl Env for Launcher {
    async fn send(&self, call: Call<'_>) -> Reply {
        let headers: Vec<_> = call.header().into_iter().collect();
        self.client
            .as_ref()?
            .send(call.method(), call.url(), &headers, MAX_ANSWER)
            .await
            .ok()
    }

    async fn open_browser(&self) -> bool {
        use tauri_plugin_opener::OpenerExt;
        let app = self.app.clone();
        spawn_blocking(move || app.opener().open_url(wire::LINK_URL, None::<&str>).is_ok())
            .await
            .unwrap_or(false)
    }

    async fn sleep(&self, time: Duration) {
        tokio::time::sleep(time).await;
    }

    fn monotonic(&self) -> Duration {
        self.began.elapsed()
    }

    fn utc(&self) -> DateTime<Utc> {
        Utc::now()
    }

    async fn load(&self) -> Result<Option<String>, StoreFailed> {
        store(load_from).await
    }

    async fn save(&self, token: &ChannelToken) -> Result<(), StoreFailed> {
        let token = token.clone();
        store(move |entry| entry.set_password(token.expose()).map_err(|_| StoreFailed)).await
    }

    async fn clear(&self) -> Result<(), StoreFailed> {
        store(clear_in).await
    }

    fn changed(&self) {
        let _ = self.app.emit("season-changed", ());
    }
}

/// Called once from the app's setup. Asks the network nothing.
pub fn init(app: &AppHandle) {
    let launcher = Launcher {
        app: app.clone(),
        client: StrictClient::new(CONNECT_TIMEOUT, REQUEST_TIMEOUT).ok(),
        files: StrictClient::new(CONNECT_TIMEOUT, download::ASK_TIMEOUT).ok(),
        storage: download::storage_client(),
        began: Instant::now(),
    };
    let season = Arc::new(Season::new(launcher));
    download::init(app, season.clone());
    app.manage(Shared(season));
}

/// Start the accepted work, if any, and say how things stand.
fn go(season: &Arc<Season<Launcher>>, job: Option<Job>) -> View {
    if let Some(job) = job {
        spawn(season.clone().run(job));
    }
    season.view()
}

/// The current state. Never asks the network.
#[tauri::command]
pub fn season_status(season: State<'_, Shared>) -> View {
    season.0.view()
}

/// Look for a saved session and have the server check it. Only the first call
/// does anything, and without a saved session it asks the network nothing.
#[tauri::command]
pub fn season_restore(season: State<'_, Shared>) -> View {
    go(&season.0, season.0.begin_restore())
}

/// Start a sign-in. Does nothing while another one is running.
#[tauri::command]
pub fn season_sign_in(season: State<'_, Shared>) -> View {
    go(&season.0, season.0.begin_sign_in())
}

/// Open the sign-in page again for the attempt that is running.
#[tauri::command]
pub fn season_open_browser(season: State<'_, Shared>) -> View {
    go(&season.0, season.0.begin_open_browser())
}

/// Give up on the attempt that is running.
#[tauri::command]
pub fn season_cancel(season: State<'_, Shared>) -> View {
    season.0.cancel();
    season.0.view()
}

/// Check the session again that could not be checked before.
#[tauri::command]
pub fn season_retry(season: State<'_, Shared>) -> View {
    go(&season.0, season.0.begin_retry())
}

/// Sign out, or finish a sign-out that could not be completed.
#[tauri::command]
pub fn season_sign_out(season: State<'_, Shared>) -> View {
    go(&season.0, season.0.begin_sign_out())
}
