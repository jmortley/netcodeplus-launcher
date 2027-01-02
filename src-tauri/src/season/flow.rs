//! The sign-in itself, with everything it touches behind [`Env`] so the tests
//! can stand in for the server, the clock, the browser and the credential
//! store.
//!
//! Every sign-in, check and sign-out is numbered. A step may only change
//! anything while its number is still the latest one, so an answer that arrives
//! after the player cancelled or signed out has no effect. Two async locks do
//! the rest: `store` puts credential-store work in order, and `polling` keeps a
//! slow poll and the next attempt's from overlapping. The state itself is a
//! plain mutex that is never held across an await.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use tauri::async_runtime::Mutex as AsyncMutex;
use tokio::sync::watch;

use super::wire::{
    self, Call, ChannelToken, DeviceCode, Member, Notice, Poll, Reply, Start, Trouble, Whoami,
};

/// Longest wait between polls while the service is having trouble.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How long to stay away after being rate limited, when the server didn't say,
/// and the bounds on what it may say.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);
const HOLD_BOUNDS: (Duration, Duration) = (Duration::from_secs(5), Duration::from_secs(300));
/// The session's end is looked for at least this often: a sleeping PC may not
/// count the time it slept.
const WATCH_STEP: Duration = Duration::from_secs(30);

/// The credential store could not do what was asked. The cause stays in
/// `mod.rs`; the player is only told what it means for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StoreFailed;

/// The world outside the sign-in.
pub(super) trait Env: Send + Sync + 'static {
    fn send(&self, call: Call<'_>) -> impl Future<Output = Reply> + Send;
    /// Open [`wire::LINK_URL`] in the default browser. `false` if that failed.
    fn open_browser(&self) -> impl Future<Output = bool> + Send;
    fn sleep(&self, time: Duration) -> impl Future<Output = ()> + Send;
    /// Time since some fixed moment. Never goes back.
    fn monotonic(&self) -> Duration;
    fn utc(&self) -> DateTime<Utc>;
    fn load(&self) -> impl Future<Output = Result<Option<String>, StoreFailed>> + Send;
    fn save(&self, token: &ChannelToken) -> impl Future<Output = Result<(), StoreFailed>> + Send;
    /// Remove the saved session. Nothing saved counts as success.
    fn clear(&self) -> impl Future<Output = Result<(), StoreFailed>> + Send;
    /// Tell the webview to ask for the view again.
    fn changed(&self);
}

enum Phase {
    /// Nothing was looked at yet.
    New,
    Idle,
    Starting,
    Pairing {
        code: String,
        deadline: Duration,
        browser_failed: bool,
        trouble: bool,
    },
    /// Asking the server about a session. `saved`: it came from the store.
    Checking {
        saved: bool,
    },
    SignedIn {
        token: Arc<ChannelToken>,
        member: Member,
        until: Duration,
    },
    SigningOut,
}

impl Phase {
    /// A sign-in is running, up to the moment it unlocks. Checking a saved
    /// session is not one: that ends by itself, or with a sign-out.
    fn can_cancel(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Pairing { .. } | Self::Checking { saved: false }
        )
    }
}

/// A session the server could not be asked about. It unlocks nothing; the
/// player may have it checked again.
#[derive(Clone)]
struct Kept {
    token: Arc<ChannelToken>,
    saved: bool,
}

/// What a sign-out could not finish.
struct Unfinished {
    /// Known, and not confirmed to be over.
    token: Option<Arc<ChannelToken>>,
    /// It may still be running on the server.
    remote: bool,
    /// It may still be saved on this PC.
    local: bool,
}

impl Unfinished {
    /// Whether trying again could help. A session that could not be read and
    /// is now gone from this PC can only run out.
    fn can_finish(&self) -> bool {
        self.token.is_some() || self.local
    }
}

struct Inner {
    attempt: u64,
    revision: u64,
    phase: Phase,
    notice: Option<Notice>,
    kept: Option<Kept>,
    /// The store could not be read, so it is unknown whether a session is saved.
    unread: bool,
    unfinished: Option<Unfinished>,
    /// No new request before this moment ([`Env::monotonic`]).
    hold: Duration,
}

/// Work to run in the background after a `begin_*` call accepted it.
pub(super) enum Job {
    SignIn(u64),
    OpenBrowser(u64),
    Restore(u64),
    Check(u64, Arc<ChannelToken>, bool),
    SignOut(u64, Leaving),
}

/// What is known about the session that a sign-out is to end.
pub(super) enum Leaving {
    This(Arc<ChannelToken>),
    /// Whatever the store holds.
    Saved,
    /// Over on the server, or beyond reach there (`true`). This PC is left.
    Local(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewPhase {
    Loading,
    Idle,
    Starting,
    Pairing,
    Checking,
    SignedIn,
    SigningOut,
}

/// Everything the webview is told. The code is the one the player types into
/// the browser. The device code and the session never appear here.
///
/// `Debug` exists for the tests only: the code must not end up in a log.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Debug))]
pub struct View {
    /// Grows with every change, so the webview can drop an older view.
    pub revision: u64,
    pub phase: ViewPhase,
    pub code: Option<String>,
    pub code_seconds: Option<u64>,
    pub browser_failed: bool,
    /// The last poll failed. The attempt goes on.
    pub trouble: bool,
    pub title: Option<&'static str>,
    pub name: Option<String>,
    /// The name for the game. Only to be shown: what a start uses comes from
    /// the session itself ([`Season::while_signed_in`]).
    pub player_name: Option<String>,
    pub expires_at: Option<String>,
    pub session_seconds: Option<u64>,
    pub notice: Option<Notice>,
    /// An attempt is running that [`Season::cancel`] would stop.
    pub can_cancel: bool,
    /// There may be a saved session that has not been checked.
    pub can_retry: bool,
    /// Seconds until the launcher may ask the server again.
    pub hold_seconds: Option<u64>,
    /// The server did not confirm the sign-out.
    pub remote_left: bool,
    /// The saved session may still be on this PC.
    pub local_left: bool,
    /// Signing out again could finish it.
    pub can_finish: bool,
}

/// The verified session, as the downloads use it (`download`).
#[derive(Clone)]
pub(super) struct Session {
    /// The sign-in it belongs to. Never used again for another one.
    pub number: u64,
    pub token: Arc<ChannelToken>,
    pub left: Duration,
}

/// Why a session that is in use was not confirmed.
pub(super) enum Denied {
    /// The server no longer accepts it.
    Refused,
    Trouble(Trouble),
}

pub(super) struct Season<E> {
    pub(super) env: E,
    inner: Mutex<Inner>,
    /// The latest number, for whoever has to stop when it changes.
    turn: watch::Sender<u64>,
    store: AsyncMutex<()>,
    polling: AsyncMutex<()>,
}

/// Whole seconds, rounded up: a countdown shows 0 only when time is up.
fn seconds(time: Duration) -> u64 {
    u64::try_from(time.as_nanos().div_ceil(1_000_000_000)).unwrap_or(u64::MAX)
}

impl<E: Env> Season<E> {
    pub(super) fn new(env: E) -> Self {
        Self {
            env,
            inner: Mutex::new(Inner {
                attempt: 0,
                revision: 0,
                phase: Phase::New,
                notice: None,
                kept: None,
                unread: false,
                unfinished: None,
                hold: Duration::ZERO,
            }),
            turn: watch::Sender::new(0),
            store: AsyncMutex::new(()),
            polling: AsyncMutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self, attempt: u64) -> bool {
        self.lock().attempt == attempt
    }

    /// Change the state on behalf of `attempt`. `false`, and no change, when a
    /// later one has taken over.
    fn update(&self, attempt: u64, change: impl FnOnce(&mut Inner)) -> bool {
        {
            let mut inner = self.lock();
            if inner.attempt != attempt {
                return false;
            }
            change(&mut inner);
            inner.revision += 1;
        }
        self.env.changed();
        true
    }

    /// Take over from whatever is running, or `None` if `allowed` says no.
    fn begin<T>(&self, allowed: impl FnOnce(&mut Inner) -> Option<T>) -> Option<(u64, T)> {
        let mut inner = self.lock();
        let ready = allowed(&mut inner)?;
        inner.attempt += 1;
        inner.revision += 1;
        self.turn.send_replace(inner.attempt);
        Some((inner.attempt, ready))
    }

    /// How much longer a session is good for: the server's expiry by this PC's
    /// clock, or the time since it was checked, whichever ends first.
    fn left(&self, member: &Member, until: Duration) -> Duration {
        let by_clock = (member.expires_at - self.env.utc())
            .to_std()
            .unwrap_or(Duration::ZERO);
        by_clock.min(until.saturating_sub(self.env.monotonic()))
    }

    /// What to show now. A session whose time is up is locked right here, so no
    /// timer has to fire first.
    pub(super) fn view(&self) -> View {
        let now = self.env.monotonic();
        let mut inner = self.lock();
        if let Phase::SignedIn { member, until, .. } = &inner.phase {
            if self.left(member, *until).is_zero() {
                inner.phase = Phase::Idle;
                inner.notice = Some(Notice::SessionExpired);
                inner.revision += 1;
            }
        }
        let mut view = View {
            revision: inner.revision,
            phase: ViewPhase::Idle,
            code: None,
            code_seconds: None,
            browser_failed: false,
            trouble: false,
            title: None,
            name: None,
            player_name: None,
            expires_at: None,
            session_seconds: None,
            notice: None,
            can_cancel: inner.phase.can_cancel(),
            can_retry: false,
            hold_seconds: None,
            remote_left: false,
            local_left: false,
            can_finish: false,
        };
        match &inner.phase {
            Phase::New => view.phase = ViewPhase::Loading,
            Phase::Idle => {
                view.notice = inner.notice;
                view.can_retry = inner.kept.is_some() || inner.unread;
                view.hold_seconds =
                    Some(seconds(inner.hold.saturating_sub(now))).filter(|left| *left > 0);
                if let Some(unfinished) = &inner.unfinished {
                    view.remote_left = unfinished.remote;
                    view.local_left = unfinished.local;
                    view.can_finish = unfinished.can_finish();
                }
            }
            Phase::Starting => view.phase = ViewPhase::Starting,
            Phase::Pairing {
                code,
                deadline,
                browser_failed,
                trouble,
            } => {
                view.phase = ViewPhase::Pairing;
                view.code = Some(code.clone());
                view.code_seconds = Some(seconds(deadline.saturating_sub(now)));
                view.browser_failed = *browser_failed;
                view.trouble = *trouble;
            }
            Phase::Checking { .. } => view.phase = ViewPhase::Checking,
            Phase::SignedIn { member, until, .. } => {
                view.phase = ViewPhase::SignedIn;
                view.title = Some(wire::TITLE);
                view.name = Some(member.name.clone());
                view.player_name = member
                    .player_name
                    .as_ref()
                    .map(|name| name.as_str().to_string());
                view.expires_at =
                    Some(member.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true));
                view.session_seconds = Some(seconds(self.left(member, *until)));
            }
            Phase::SigningOut => view.phase = ViewPhase::SigningOut,
        }
        view
    }

    // ---- What the player can ask for -------------------------------------

    /// Look for a saved session, once per run. A reloaded page asks again and
    /// simply gets the current state.
    pub(super) fn begin_restore(&self) -> Option<Job> {
        self.begin(|inner| {
            matches!(inner.phase, Phase::New).then(|| inner.phase = Phase::Checking { saved: true })
        })
        .map(|(attempt, ())| Job::Restore(attempt))
    }

    pub(super) fn begin_sign_in(&self) -> Option<Job> {
        let now = self.env.monotonic();
        self.begin(|inner| {
            // There is one credential slot. Resolve an unchecked session before
            // starting another account so a failed check cannot discard it.
            let ready = matches!(inner.phase, Phase::Idle)
                && inner.hold <= now
                && inner.kept.is_none()
                && !inner.unread;
            ready.then(|| {
                inner.phase = Phase::Starting;
                inner.notice = None;
            })
        })
        .map(|(attempt, ())| Job::SignIn(attempt))
    }

    /// The same page again, for the same attempt.
    pub(super) fn begin_open_browser(&self) -> Option<Job> {
        let inner = self.lock();
        matches!(inner.phase, Phase::Pairing { .. }).then_some(Job::OpenBrowser(inner.attempt))
    }

    /// Check the session that could not be checked before.
    pub(super) fn begin_retry(&self) -> Option<Job> {
        let now = self.env.monotonic();
        let (attempt, kept) = self.begin(|inner| {
            if !matches!(inner.phase, Phase::Idle) || inner.hold > now {
                return None;
            }
            let kept = inner.kept.take();
            if kept.is_none() && !inner.unread {
                return None;
            }
            inner.phase = Phase::Checking {
                saved: kept.as_ref().is_none_or(|kept| kept.saved),
            };
            inner.notice = None;
            Some(kept)
        })?;
        Some(match kept {
            Some(kept) => Job::Check(attempt, kept.token, kept.saved),
            None => Job::Restore(attempt),
        })
    }

    /// Stop an attempt. Whatever is still on its way is dropped when it
    /// arrives; a session among it is revoked.
    pub(super) fn cancel(&self) {
        let _ = self.begin(|inner| {
            inner.phase.can_cancel().then(|| {
                inner.phase = Phase::Idle;
                inner.notice = None;
            })
        });
    }

    /// Lock at once, then end the session here and on the server. Asked again
    /// after an unfinished sign-out, it tries again.
    pub(super) fn begin_sign_out(&self) -> Option<Job> {
        let now = self.env.monotonic();
        self.begin(|inner| {
            let leaving = match &inner.phase {
                Phase::SignedIn { token, .. } => Leaving::This(token.clone()),
                Phase::Checking { saved: true } => Leaving::Saved,
                Phase::Idle => match (&inner.kept, &inner.unfinished) {
                    (Some(kept), _) => Leaving::This(kept.token.clone()),
                    (None, _) if inner.unread => Leaving::Saved,
                    (None, Some(left)) if left.can_finish() && inner.hold <= now => {
                        match &left.token {
                            Some(token) => Leaving::This(token.clone()),
                            None => Leaving::Local(left.remote),
                        }
                    }
                    _ => return None,
                },
                _ => return None,
            };
            inner.phase = Phase::SigningOut;
            inner.notice = None;
            Some(leaving)
        })
        .map(|(attempt, leaving)| Job::SignOut(attempt, leaving))
    }

    // ---- For the downloads --------------------------------------------------

    /// The session, while there is a verified one with time left.
    pub(super) fn session(&self) -> Option<Session> {
        let inner = self.lock();
        let Phase::SignedIn {
            token,
            member,
            until,
        } = &inner.phase
        else {
            return None;
        };
        let left = self.left(member, *until);
        (!left.is_zero()).then(|| Session {
            number: inner.attempt,
            token: token.clone(),
            left,
        })
    }

    /// Do `what` if session `number` is still the one signed in, with whom the
    /// server last said it belongs to. It can't end in between, so `what` must
    /// be quick.
    pub(super) fn while_signed_in<T>(
        &self,
        number: u64,
        what: impl FnOnce(&Member) -> T,
    ) -> Option<T> {
        let inner = self.lock();
        match &inner.phase {
            Phase::SignedIn { member, until, .. }
                if inner.attempt == number && !self.left(member, *until).is_zero() =>
            {
                Some(what(member))
            }
            _ => None,
        }
    }

    /// Changes whenever a sign-in or a sign-out starts. A session that runs out
    /// has to be timed ([`Session::left`]).
    pub(super) fn turns(&self) -> watch::Receiver<u64> {
        self.turn.subscribe()
    }

    /// Ask the server again whether `session` may be used.
    pub(super) async fn confirm(&self, session: &Session) -> Result<(), Denied> {
        let reply = self.env.send(Call::Whoami(&session.token)).await;
        let now = self.env.utc();
        let checked = match wire::read_whoami(&reply, now) {
            Whoami::Member(member) => member,
            Whoami::Refused => return Err(Denied::Refused),
            Whoami::Trouble(trouble) => return Err(Denied::Trouble(trouble)),
        };
        let mut inner = self.lock();
        let current = inner.attempt == session.number;
        if let Phase::SignedIn { member, until, .. } = &mut inner.phase {
            if current {
                let by_clock = (checked.expires_at - now).to_std().unwrap_or_default();
                *until = self.env.monotonic() + by_clock.min(wire::MAX_SESSION);
                if *member != checked {
                    *member = checked;
                    inner.revision += 1;
                    drop(inner);
                    self.env.changed();
                }
            }
        }
        Ok(())
    }

    /// The server refused session `number` while it was in use: lock at once
    /// and remove it here. A later sign-in is left alone.
    pub(super) async fn refuse(&self, number: u64) {
        let taken = self.begin(|inner| {
            let current = inner.attempt == number && matches!(inner.phase, Phase::SignedIn { .. });
            // As when a saved session turns out to be refused: a sign-out may
            // still take over.
            current.then(|| inner.phase = Phase::Checking { saved: true })
        });
        if let Some((attempt, ())) = taken {
            self.env.changed();
            self.forget(attempt, Some(Notice::SessionEnded)).await;
        }
    }

    // ---- The work ---------------------------------------------------------

    pub(super) async fn run(self: Arc<Self>, job: Job) {
        match job {
            Job::SignIn(attempt) => self.sign_in(attempt).await,
            Job::OpenBrowser(attempt) => self.show_browser(attempt).await,
            Job::Restore(attempt) => self.restore(attempt).await,
            Job::Check(attempt, token, saved) => self.check(attempt, token, saved).await,
            Job::SignOut(attempt, leaving) => self.sign_out(attempt, leaving).await,
        }
    }

    fn give_up(&self, attempt: u64, notice: Notice) -> bool {
        self.update(attempt, |inner| {
            inner.phase = Phase::Idle;
            inner.notice = Some(notice);
        })
    }

    /// The moment until which to leave the server alone, if it wants that.
    fn hold_for(&self, trouble: Trouble) -> Option<Duration> {
        let wait = match (trouble.wait, trouble.notice) {
            (None, Notice::RateLimited) => RATE_LIMIT_WAIT,
            (wait, _) => wait?,
        };
        Some(self.env.monotonic() + wait.clamp(HOLD_BOUNDS.0, HOLD_BOUNDS.1))
    }

    /// Stop for a problem that may pass, keeping `kept` for another try.
    fn pause(&self, attempt: u64, trouble: Trouble, kept: Option<Kept>) -> bool {
        let hold = self.hold_for(trouble);
        self.update(attempt, |inner| {
            inner.phase = Phase::Idle;
            inner.notice = Some(trouble.notice);
            inner.kept = kept.or(inner.kept.take());
            inner.hold = hold.unwrap_or(inner.hold);
        })
    }

    async fn sign_in(&self, attempt: u64) {
        // Counted from before the request, so the launcher never waits longer
        // than the server does.
        let began = self.env.monotonic();
        let pairing = match wire::read_start(&self.env.send(Call::Start).await) {
            Start::Ready(pairing) => pairing,
            Start::Closed => {
                self.give_up(attempt, Notice::Closed);
                return;
            }
            Start::Trouble(trouble) => {
                self.pause(attempt, trouble, None);
                return;
            }
        };
        let deadline = began + pairing.lifetime;
        let shown = self.update(attempt, |inner| {
            inner.phase = Phase::Pairing {
                code: pairing.user_code,
                deadline,
                browser_failed: false,
                trouble: false,
            };
        });
        if !shown {
            return;
        }
        self.show_browser(attempt).await;
        if let Some(token) = self
            .poll(attempt, &pairing.device, pairing.interval, deadline)
            .await
        {
            self.check(attempt, Arc::new(token), false).await;
        }
    }

    async fn show_browser(&self, attempt: u64) {
        if !self.current(attempt) {
            return;
        }
        let failed = !self.env.open_browser().await;
        self.update(attempt, |inner| {
            if let Phase::Pairing { browser_failed, .. } = &mut inner.phase {
                *browser_failed = failed;
            }
        });
    }

    /// Ask until the server has an answer or the time is up. Returns the
    /// session with the state already moved on to checking it.
    async fn poll(
        &self,
        attempt: u64,
        device: &DeviceCode,
        interval: Duration,
        deadline: Duration,
    ) -> Option<ChannelToken> {
        let mut wait = interval;
        loop {
            let left = deadline.saturating_sub(self.env.monotonic());
            self.env.sleep(wait.min(left)).await;
            // An attempt that was cancelled before this one may still have its
            // last poll on the way.
            let polling = self.polling.lock().await;
            if !self.current(attempt) {
                return None;
            }
            if self.env.monotonic() >= deadline {
                self.give_up(attempt, Notice::CodeExpired);
                return None;
            }
            let reply = self.env.send(Call::Poll(device)).await;
            drop(polling);

            let late = self.env.monotonic() >= deadline;
            match wire::read_poll(&reply, self.env.utc()) {
                Poll::Pending => {
                    wait = interval;
                    self.set_trouble(attempt, false);
                }
                Poll::Trouble(trouble) => {
                    wait = match (trouble.wait, trouble.notice) {
                        (Some(asked), _) => asked.clamp(interval, HOLD_BOUNDS.1),
                        (None, Notice::RateLimited) => MAX_BACKOFF.max(interval),
                        (None, _) => (wait * 2).min(MAX_BACKOFF).max(interval),
                    };
                    self.set_trouble(attempt, true);
                }
                Poll::Issued(token) if !late => {
                    if self.update(attempt, |inner| {
                        inner.phase = Phase::Checking { saved: false };
                    }) {
                        return Some(token);
                    }
                    self.revoke(&token).await;
                    return None;
                }
                Poll::Issued(token) => {
                    self.give_up(attempt, Notice::CodeExpired);
                    self.revoke(&token).await;
                    return None;
                }
                Poll::Unusable(token) => {
                    self.give_up(attempt, Notice::BadReply);
                    if let Some(token) = token {
                        self.revoke(&token).await;
                    }
                    return None;
                }
                Poll::NotCompleted => {
                    self.give_up(attempt, Notice::NotCompleted);
                    return None;
                }
                Poll::Gone => {
                    self.give_up(attempt, Notice::CodeExpired);
                    return None;
                }
                Poll::Closed => {
                    self.give_up(attempt, Notice::Closed);
                    return None;
                }
            }
        }
    }

    fn set_trouble(&self, attempt: u64, now: bool) {
        let differs = matches!(
            &self.lock().phase,
            Phase::Pairing { trouble, .. } if *trouble != now
        );
        if differs {
            self.update(attempt, |inner| {
                if let Phase::Pairing { trouble, .. } = &mut inner.phase {
                    *trouble = now;
                }
            });
        }
    }

    async fn restore(&self, attempt: u64) {
        let raw = {
            let _store = self.store.lock().await;
            if !self.current(attempt) {
                return;
            }
            self.env.load().await
        };
        match raw {
            Ok(None) => {
                self.update(attempt, |inner| {
                    inner.phase = Phase::Idle;
                    inner.unread = false;
                });
            }
            Ok(Some(raw)) => match ChannelToken::parse(&raw) {
                Some(token) => self.check(attempt, Arc::new(token), true).await,
                // Not something this launcher saved as a session.
                None => self.forget(attempt, None).await,
            },
            Err(StoreFailed) => {
                self.update(attempt, |inner| {
                    inner.phase = Phase::Idle;
                    inner.notice = Some(Notice::NotRead);
                    inner.unread = true;
                });
            }
        }
    }

    /// Ask the server whose session this is. Only its answer unlocks anything.
    async fn check(&self, attempt: u64, token: Arc<ChannelToken>, saved: bool) {
        let reply = if self.current(attempt) {
            self.env.send(Call::Whoami(&token)).await
        } else {
            None
        };
        let stays = match wire::read_whoami(&reply, self.env.utc()) {
            _ if !self.current(attempt) => false,
            Whoami::Member(member) if saved => {
                if self.enter(attempt, token.clone(), member) {
                    self.watch(attempt).await;
                }
                return;
            }
            Whoami::Member(member) => {
                self.save(attempt, token, member).await;
                return;
            }
            Whoami::Refused => {
                if saved {
                    self.forget(attempt, Some(Notice::SessionEnded)).await;
                } else {
                    self.give_up(attempt, Notice::SessionEnded);
                }
                return;
            }
            Whoami::Trouble(trouble) => {
                let kept = Kept {
                    token: token.clone(),
                    saved,
                };
                self.pause(attempt, trouble, Some(kept))
            }
        };
        // The player left. A sign-out ends a saved session itself; a new one
        // is known only here.
        if !stays && !saved {
            self.revoke(&token).await;
        }
    }

    /// Unlock.
    fn enter(&self, attempt: u64, token: Arc<ChannelToken>, member: Member) -> bool {
        let by_clock = (member.expires_at - self.env.utc())
            .to_std()
            .unwrap_or(Duration::ZERO);
        let until = self.env.monotonic() + by_clock.min(wire::MAX_SESSION);
        self.update(attempt, |inner| {
            inner.phase = Phase::SignedIn {
                token,
                member,
                until,
            };
            inner.notice = None;
            inner.kept = None;
            inner.unread = false;
            inner.unfinished = None;
        })
    }

    /// Save a new, verified session and unlock. If it cannot be saved, or the
    /// player cancels meanwhile, nothing of it stays behind.
    async fn save(&self, attempt: u64, token: Arc<ChannelToken>, member: Member) {
        let store = self.store.lock().await;
        if !self.current(attempt) {
            drop(store);
            self.revoke(&token).await;
            return;
        }
        let saved = self.env.save(&token).await.is_ok();
        if saved && self.enter(attempt, token.clone(), member) {
            drop(store);
            self.watch(attempt).await;
            return;
        }
        // Still under the lock, so this cannot remove a later sign-in's session.
        let cleared = self.env.clear().await.is_ok();
        if !cleared {
            // Until a 204 arrives the next launch might restore this session.
            // Only the credential on disk belongs to this cleanup. An attempt
            // started after Cancel may already have its own in-memory retry.
            let mut inner = self.lock();
            inner.unfinished = Some(Unfinished {
                token: Some(token.clone()),
                remote: true,
                local: true,
            });
            inner.revision += 1;
        }
        drop(store);
        if !self.give_up(attempt, Notice::NotSaved) && !cleared {
            self.env.changed();
        }
        let result = wire::read_logout(&self.env.send(Call::Logout(&token)).await);
        if !cleared {
            self.finish_cleanup(&token, result);
        }
    }

    /// A retry or a newer sign-in may have taken over during the request.
    fn finish_cleanup(&self, token: &Arc<ChannelToken>, result: Result<(), Trouble>) {
        let mut inner = self.lock();
        let Some(left) = &mut inner.unfinished else {
            return;
        };
        if !left
            .token
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, token))
        {
            return;
        }
        match result {
            Ok(()) => {
                left.remote = false;
                left.token = None;
            }
            Err(trouble) => {
                if let Some(hold) = self.hold_for(trouble) {
                    inner.hold = inner.hold.max(hold);
                }
            }
        }
        inner.revision += 1;
        drop(inner);
        self.env.changed();
    }

    /// Remove a saved session that is no longer any use.
    async fn forget(&self, attempt: u64, notice: Option<Notice>) {
        let store = self.store.lock().await;
        if !self.current(attempt) {
            return;
        }
        let cleared = self.env.clear().await.is_ok();
        drop(store);
        self.update(attempt, |inner| {
            inner.phase = Phase::Idle;
            inner.notice = notice;
            inner.kept = None;
            inner.unread = false;
            inner.unfinished = (!cleared).then_some(Unfinished {
                token: None,
                remote: false,
                local: true,
            });
        });
    }

    /// Wait for the session to end, then remove it from the store.
    async fn watch(&self, attempt: u64) {
        loop {
            let left = {
                let inner = self.lock();
                match &inner.phase {
                    _ if inner.attempt != attempt => return,
                    Phase::SignedIn { member, until, .. } => self.left(member, *until),
                    // `view` noticed first.
                    _ => Duration::ZERO,
                }
            };
            if left.is_zero() {
                break;
            }
            self.env.sleep(left.min(WATCH_STEP)).await;
        }
        // Hide it before the store is touched, which may take a moment.
        self.view();
        self.env.changed();
        self.forget(attempt, Some(Notice::SessionExpired)).await;
    }

    async fn sign_out(&self, attempt: u64, leaving: Leaving) {
        // This PC first: if the launcher is closed while the server is slow to
        // answer, the next start must not sign the player back in.
        let (token, mut remote, local) = {
            let _store = self.store.lock().await;
            let (token, remote) = match leaving {
                Leaving::This(token) => (Some(token), true),
                Leaving::Local(remote) => (None, remote),
                Leaving::Saved => match self.env.load().await {
                    Ok(raw) => {
                        let token = raw.as_deref().and_then(ChannelToken::parse).map(Arc::new);
                        let remote = token.is_some();
                        (token, remote)
                    }
                    Err(StoreFailed) => (None, true),
                },
            };
            (token, remote, self.env.clear().await.is_err())
        };
        let mut hold = None;
        if let Some(token) = &token {
            match wire::read_logout(&self.env.send(Call::Logout(token)).await) {
                Ok(()) => remote = false,
                Err(trouble) => hold = self.hold_for(trouble),
            }
        }
        self.update(attempt, |inner| {
            inner.phase = Phase::Idle;
            inner.notice = Some(Notice::SignedOut);
            inner.kept = None;
            inner.unread = false;
            inner.hold = hold.unwrap_or(inner.hold);
            inner.unfinished = (remote || local).then_some(Unfinished {
                token: token.filter(|_| remote),
                remote,
                local,
            });
        });
    }

    /// End a session nobody will use. Best effort: it runs out by itself.
    async fn revoke(&self, token: &ChannelToken) {
        let _ = self.env.send(Call::Logout(token)).await;
    }
}
