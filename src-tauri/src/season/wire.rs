//! What is said to the sign-in service, and how its answers are read.
//!
//! Every address, method and header name is fixed here; nothing the server or
//! the webview says can change one. The readers are strict: anything that is
//! not exactly the expected answer leaves access locked.

use std::time::Duration;

use chrono::{DateTime, Utc};
use ncp_host::season::play::PlayerName;
use ncp_net::{StrictMethod, StrictResponse};
use serde::Serialize;
use serde_json::Value;

/// The one channel this build can unlock.
pub(super) const CHANNEL: &str = "elim-s6";
/// What the player sees once the server has confirmed them.
pub(super) const TITLE: &str = "Elimination Season 6";

/// The page the player signs in on. Opened as it is, never with a code added.
pub(super) const LINK_URL: &str = "https://ut4stats.com/api/season/link/";
const START_URL: &str = "https://ut4stats.com/api/season/start/";
const POLL_URL: &str = "https://ut4stats.com/api/season/poll/";
const LOGOUT_URL: &str = "https://ut4stats.com/api/season/logout/";
const WHOAMI_URL: &str = "https://ut4stats.com/api/test_channel/elim-s6/whoami/";

const DEVICE_HEADER: &str = "X-NCP-Device-Code";
pub(super) const TOKEN_HEADER: &str = "X-NCP-Channel-Token";

/// Longest an attempt may take, and the shortest wait between two polls,
/// whatever the server says.
pub(super) const MAX_ATTEMPT: Duration = Duration::from_secs(300);
pub(super) const MIN_INTERVAL: Duration = Duration::from_secs(5);
/// An interval longer than this is not a sensible answer.
const MAX_INTERVAL_SECS: u64 = 60;
/// Longest a session is trusted for on this PC, however far off its clock is.
pub(super) const MAX_SESSION: Duration = Duration::from_secs(8 * 60 * 60);
/// Longest roster name shown.
const MAX_NAME_CHARS: usize = 64;

/// The device code and the channel token have the same shape.
fn is_secret(raw: &str) -> bool {
    raw.len() == 43
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

macro_rules! secret {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq)]
        pub(super) struct $name(String);

        impl $name {
            pub(super) fn parse(raw: &str) -> Option<Self> {
                is_secret(raw).then(|| Self(raw.to_string()))
            }

            /// The value itself, for a request header or the credential store.
            pub(super) fn expose(&self) -> &str {
                &self.0
            }
        }

        // Never the value: a `{:?}` in a log line or an error must stay safe.
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($name), "(hidden)"))
            }
        }
    };
}

secret!(
    /// Proves that this launcher started the attempt. Kept in memory only.
    DeviceCode
);
secret!(
    /// The session itself. Kept in memory and in the OS credential store.
    ChannelToken
);

/// The four requests there are.
#[derive(Debug, Clone, Copy)]
pub(super) enum Call<'a> {
    Start,
    Poll(&'a DeviceCode),
    Whoami(&'a ChannelToken),
    Logout(&'a ChannelToken),
}

impl<'a> Call<'a> {
    pub(super) fn method(self) -> StrictMethod {
        match self {
            Call::Start | Call::Poll(_) | Call::Logout(_) => StrictMethod::Post,
            Call::Whoami(_) => StrictMethod::Get,
        }
    }

    pub(super) fn url(self) -> &'static str {
        match self {
            Call::Start => START_URL,
            Call::Poll(_) => POLL_URL,
            Call::Whoami(_) => WHOAMI_URL,
            Call::Logout(_) => LOGOUT_URL,
        }
    }

    pub(super) fn header(self) -> Option<(&'static str, &'a str)> {
        match self {
            Call::Start => None,
            Call::Poll(device) => Some((DEVICE_HEADER, device.expose())),
            Call::Whoami(token) | Call::Logout(token) => Some((TOKEN_HEADER, token.expose())),
        }
    }
}

/// A complete answer, or `None` when there was none (offline, timeout, an
/// oversized body).
pub(super) type Reply = Option<StrictResponse>;

/// Why the player is not signed in. The webview gets the name of the case and
/// has its own words for it, so nothing the server wrote is ever shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Notice {
    /// Sign-in is not open.
    Closed,
    /// The code ran out, or the server no longer knows it.
    CodeExpired,
    /// The attempt ended in the browser. It may have been cancelled, Discord
    /// may have failed, or the account may not be approved.
    NotCompleted,
    /// Too many requests from this connection.
    RateLimited,
    /// No answer, or one that says the service has a problem.
    Unavailable,
    /// An answer that is not what the service should send.
    BadReply,
    /// The session could not be saved on this PC, so it was not started.
    NotSaved,
    /// The saved session could not be read on this PC.
    NotRead,
    /// The server no longer accepts the session.
    SessionEnded,
    /// The session's time is up.
    SessionExpired,
    /// The player signed out.
    SignedOut,
}

/// A problem that may pass by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Trouble {
    pub notice: Notice,
    /// How long the server asked to be left alone, if it did.
    pub wait: Option<Duration>,
}

/// What an answer without a meaning of its own amounts to.
pub(super) fn trouble(reply: &Reply) -> Trouble {
    let Some(answer) = reply else {
        return Trouble {
            notice: Notice::Unavailable,
            wait: None,
        };
    };
    let notice = match answer.status {
        // The site's rate limiter answers with a plain 403 page.
        403 | 429 => Notice::RateLimited,
        200..=299 => Notice::BadReply,
        _ => Notice::Unavailable,
    };
    Trouble {
        notice,
        wait: answer.retry_after,
    }
}

pub(super) fn json(answer: &StrictResponse) -> Value {
    serde_json::from_slice(&answer.body).unwrap_or(Value::Null)
}

/// An expiry that has a time zone and has not passed.
fn future(value: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let at = DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
    let at = at.with_timezone(&Utc);
    (at > now).then_some(at)
}

/// A pairing the player can complete in the browser. Printable in tests only:
/// the code on the screen must not end up in a log either.
#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(super) struct Pairing {
    pub device: DeviceCode,
    pub user_code: String,
    pub interval: Duration,
    pub lifetime: Duration,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(super) enum Start {
    Ready(Pairing),
    Closed,
    Trouble(Trouble),
}

fn is_user_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    bytes.len() == 9
        && bytes.iter().enumerate().all(|(at, b)| match at {
            4 => *b == b'-',
            _ => b.is_ascii_uppercase() || b.is_ascii_digit(),
        })
}

fn pairing(body: &Value) -> Option<Pairing> {
    if body["verification_uri"].as_str()? != LINK_URL {
        return None;
    }
    let user_code = body["user_code"].as_str().filter(|c| is_user_code(c))?;
    let interval = body["interval"].as_u64()?;
    let lifetime = body["expires_in"].as_u64()?;
    if !(1..=MAX_INTERVAL_SECS).contains(&interval) || lifetime == 0 {
        return None;
    }
    Some(Pairing {
        device: DeviceCode::parse(body["device_code"].as_str()?)?,
        user_code: user_code.to_string(),
        interval: Duration::from_secs(interval).max(MIN_INTERVAL),
        lifetime: Duration::from_secs(lifetime).min(MAX_ATTEMPT),
    })
}

pub(super) fn read_start(reply: &Reply) -> Start {
    match reply {
        Some(answer) if answer.status == 200 => match pairing(&json(answer)) {
            Some(pairing) => Start::Ready(pairing),
            None => Start::Trouble(trouble(reply)),
        },
        Some(answer) if answer.status == 404 => Start::Closed,
        _ => Start::Trouble(trouble(reply)),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Poll {
    Pending,
    /// Signed in as far as the poll goes. Not verified yet.
    Issued(ChannelToken),
    /// A session was handed out, but not one this launcher can use. The token
    /// is there to be revoked, when it could be read at all.
    Unusable(Option<ChannelToken>),
    NotCompleted,
    Gone,
    Closed,
    Trouble(Trouble),
}

pub(super) fn read_poll(reply: &Reply, now: DateTime<Utc>) -> Poll {
    let Some(answer) = reply else {
        return Poll::Trouble(trouble(reply));
    };
    match answer.status {
        200 => {
            let body = json(answer);
            let token = body["channel_token"].as_str().and_then(ChannelToken::parse);
            let usable = body["channel"] == CHANNEL && future(&body["expires_at"], now).is_some();
            match token {
                Some(token) if usable => Poll::Issued(token),
                token => Poll::Unusable(token),
            }
        }
        202 if json(answer)["status"] == "pending" => Poll::Pending,
        401 => Poll::Gone,
        403 if json(answer)["error"] == "access_denied" => Poll::NotCompleted,
        404 => Poll::Closed,
        _ => Poll::Trouble(trouble(reply)),
    }
}

/// Who the server says is signed in, and until when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Member {
    /// What the organizers call them. Never a name for the game.
    pub name: String,
    /// The name the server suggests for the game, if it does.
    pub player_name: Option<PlayerName>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Whoami {
    Member(Member),
    /// The session is over. The server does not say why.
    Refused,
    Trouble(Trouble),
}

/// The roster name as plain text on one line. Control characters and the ones
/// that reorder text are dropped, so a name cannot disturb the words around it.
fn plain_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

fn member(body: &Value, now: DateTime<Utc>) -> Option<Member> {
    if body["channel"] != CHANNEL {
        return None;
    }
    Some(Member {
        name: plain_name(body["name"].as_str()?),
        // Older servers don't send one. Without it, or with one that isn't
        // exactly right, everything else goes on as before.
        player_name: body["player_name"].as_str().and_then(PlayerName::parse),
        expires_at: future(&body["expires_at"], now)?,
    })
}

pub(super) fn read_whoami(reply: &Reply, now: DateTime<Utc>) -> Whoami {
    match reply {
        Some(answer) if answer.status == 200 => match member(&json(answer), now) {
            Some(member) => Whoami::Member(member),
            None => Whoami::Trouble(trouble(reply)),
        },
        Some(answer) if answer.status == 401 => Whoami::Refused,
        _ => Whoami::Trouble(trouble(reply)),
    }
}

/// Only a 204 confirms that the server ended the session.
pub(super) fn read_logout(reply: &Reply) -> Result<(), Trouble> {
    match reply {
        Some(answer) if answer.status == 204 => Ok(()),
        _ => Err(trouble(reply)),
    }
}
