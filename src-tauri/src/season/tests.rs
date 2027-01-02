//! The sign-in against a scripted world: no network, no clock, no browser and
//! no OS credential store. A [`Rig`] answers each request from its script and
//! panics on one it was not told to expect. A hook runs while a step is under
//! way, which is how the overlaps are made to happen every time.
//!
//! Every view the webview could have seen is kept, and checked for private
//! values when the rig goes away.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use ncp_net::{StrictMethod, StrictResponse};
use serde_json::{json, Value};

use super::flow::{Env, Job, Season, StoreFailed, View, ViewPhase};
use super::wire::{
    self, read_poll, read_start, read_whoami, Call, ChannelToken, DeviceCode, Member, Notice, Poll,
    Reply, Start, Trouble, Whoami,
};
use super::{clear_in, load_from, KEYRING_USER, SIGNED_OUT};

const DEVICE: &str = "dddddddddddddddddddd-_ddddddddddddddddddddd";
const TOKEN: &str = "tttttttttttttttttttt-_ttttttttttttttttttttt";
const TOKEN_2: &str = "uuuuuuuuuuuuuuuuuuuu-_uuuuuuuuuuuuuuuuuuuuu";
/// What the server suggests for the game, and the full Discord name it was made
/// from, which nobody here needs.
const NICKNAME: &str = "quiet_fox_7b3f";
const HANDLE: &str = "quiet_fox_of_the_north";
/// Stands for anything the server might say in an error.
const SERVER_TEXT: &str = "traceback-from-the-server";
const HOUR: u64 = 3600;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn midnight() -> DateTime<Utc> {
    "2026-12-31T00:00:00Z".parse().expect("a time")
}

fn iso(after: u64) -> String {
    // As Django writes it: microseconds and a numeric offset.
    let at = midnight() + TimeDelta::seconds(i64::try_from(after).expect("fits"));
    at.format("%Y-%m-%dT%H:%M:%S.000001+00:00").to_string()
}

fn answer(status: u16, body: &Value) -> Reply {
    Some(StrictResponse {
        status,
        retry_after: None,
        body: body.to_string().into_bytes(),
    })
}

/// An HTML error page, as Django answers for a closed channel or a rate limit.
fn page(status: u16) -> Reply {
    Some(StrictResponse {
        status,
        retry_after: None,
        body: format!("<html>{SERVER_TEXT}</html>").into_bytes(),
    })
}

fn after(status: u16, wait: u64) -> Reply {
    page(status).map(|answer| StrictResponse {
        retry_after: Some(secs(wait)),
        ..answer
    })
}

fn start_body() -> Value {
    json!({
        "verification_uri": "https://ut4stats.com/api/season/link/",
        "user_code": "ABCD-2345",
        "device_code": DEVICE,
        "expires_in": 300,
        "interval": 5,
    })
}

fn started() -> Reply {
    answer(200, &start_body())
}

fn pending() -> Reply {
    answer(202, &json!({ "status": "pending" }))
}

fn issued(token: &str) -> Reply {
    let body = json!({ "channel": "elim-s6", "channel_token": token, "expires_at": iso(8 * HOUR) });
    answer(200, &body)
}

/// As an older server answers: without a name for the game.
fn me_before() -> Reply {
    let body = json!({ "channel": "elim-s6", "name": "Player One", "expires_at": iso(8 * HOUR) });
    answer(200, &body)
}

fn me() -> Reply {
    me_with(NICKNAME)
}

fn me_with(player_name: &str) -> Reply {
    let body = json!({
        "channel": "elim-s6",
        "name": "Player One",
        "expires_at": iso(8 * HOUR),
        "discord_username": HANDLE,
        "player_name": player_name,
    });
    answer(200, &body)
}

fn refused() -> Reply {
    answer(401, &json!({ "error": SERVER_TEXT }))
}

fn gone() -> Reply {
    Some(StrictResponse {
        status: 204,
        retry_after: None,
        body: Vec::new(),
    })
}

// ---- The scripted world --------------------------------------------------

type Work = Pin<Box<dyn Future<Output = ()> + Send>>;
type Hook = Box<dyn FnOnce(Arc<Season<Fake>>) -> Work + Send>;

#[derive(Default)]
struct World {
    time: Duration,
    /// How far the PC's clock is off.
    skew: TimeDelta,
    script: HashMap<&'static str, VecDeque<(Reply, Duration)>>,
    hooks: HashMap<&'static str, VecDeque<Hook>>,
    log: Vec<String>,
    stored: Option<String>,
    load_fails: bool,
    save_fails: bool,
    clear_fails: bool,
    browser_fails: bool,
    /// Let a session run out instead of stopping once it is signed in.
    run_out: bool,
    polls_now: usize,
    polls_at_once: usize,
    views: Vec<View>,
    season: Weak<Season<Fake>>,
}

struct Fake {
    world: Mutex<World>,
    parked: tokio::sync::Notify,
}

impl Fake {
    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn log(&self, what: &str) {
        let mut world = self.world();
        let line = format!("{what}@{}", world.time.as_secs());
        world.log.push(line);
    }

    async fn hook(&self, at: &'static str) {
        let (hook, season) = {
            let mut world = self.world();
            let hook = world.hooks.get_mut(at).and_then(VecDeque::pop_front);
            (hook, world.season.upgrade())
        };
        if let (Some(hook), Some(season)) = (hook, season) {
            hook(season).await;
        }
        tokio::task::yield_now().await;
    }
}

impl Env for Fake {
    async fn send(&self, call: Call<'_>) -> Reply {
        let kind = match call {
            Call::Start => "start",
            Call::Poll(device) => {
                assert_eq!(device.expose(), DEVICE);
                "poll"
            }
            Call::Whoami(_) => "whoami",
            Call::Logout(_) => "logout",
        };
        match call {
            Call::Whoami(token) | Call::Logout(token) if token.expose() == TOKEN_2 => {
                self.log(&format!("{kind}-2"));
            }
            _ => self.log(kind),
        }
        if kind == "poll" {
            let mut world = self.world();
            world.polls_now += 1;
            world.polls_at_once = world.polls_at_once.max(world.polls_now);
        }
        self.hook(kind).await;
        let mut world = self.world();
        if kind == "poll" {
            world.polls_now -= 1;
        }
        let next = world.script.get_mut(kind).and_then(VecDeque::pop_front);
        let (reply, takes) = next.unwrap_or_else(|| panic!("an unexpected {kind}"));
        world.time += takes;
        reply
    }

    async fn open_browser(&self) -> bool {
        self.log("browser");
        self.hook("browser").await;
        !self.world().browser_fails
    }

    async fn sleep(&self, time: Duration) {
        // Out of the lock first: the view asks this clock for the time.
        let (season, run_out) = {
            let world = self.world();
            (world.season.upgrade(), world.run_out)
        };
        let signed_in = season.is_some_and(|season| season.view().phase == ViewPhase::SignedIn);
        if signed_in && !run_out {
            self.parked.notify_one();
            std::future::pending::<()>().await;
        }
        self.world().time += time;
        self.hook("sleep").await;
    }

    fn monotonic(&self) -> Duration {
        self.world().time
    }

    fn utc(&self) -> DateTime<Utc> {
        let world = self.world();
        midnight() + TimeDelta::from_std(world.time).expect("fits") + world.skew
    }

    async fn load(&self) -> Result<Option<String>, StoreFailed> {
        self.log("load");
        self.hook("load").await;
        let world = self.world();
        if world.load_fails {
            return Err(StoreFailed);
        }
        Ok(world.stored.clone())
    }

    async fn save(&self, token: &ChannelToken) -> Result<(), StoreFailed> {
        self.log("save");
        if self.world().save_fails {
            return Err(StoreFailed);
        }
        self.world().stored = Some(token.expose().to_string());
        self.hook("save").await;
        Ok(())
    }

    async fn clear(&self) -> Result<(), StoreFailed> {
        self.log("clear");
        self.hook("clear").await;
        let mut world = self.world();
        if world.clear_fails {
            return Err(StoreFailed);
        }
        world.stored = None;
        Ok(())
    }

    fn changed(&self) {
        let season = self.world().season.upgrade();
        if let Some(season) = season {
            let view = season.view();
            self.world().views.push(view);
        }
    }
}

struct Rig {
    season: Arc<Season<Fake>>,
}

impl Rig {
    /// A launcher that has looked for a saved session and found none.
    async fn new() -> Self {
        let rig = Self::fresh(None);
        rig.run(rig.season.begin_restore()).await;
        rig.season.env.world().log.clear();
        rig
    }

    /// A launcher that was just started.
    fn fresh(stored: Option<&str>) -> Self {
        let season = Arc::new(Season::new(Fake {
            world: Mutex::new(World {
                stored: stored.map(str::to_string),
                ..World::default()
            }),
            parked: tokio::sync::Notify::new(),
        }));
        season.env.world().season = Arc::downgrade(&season);
        Self { season }
    }

    /// A launcher with a session signed in.
    async fn signed_in() -> Self {
        let rig = Self::fresh(Some(TOKEN));
        rig.expect("whoami", [me()]);
        rig.run(rig.season.begin_restore()).await;
        assert_eq!(rig.view().phase, ViewPhase::SignedIn);
        rig.season.env.world().log.clear();
        rig
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.season.env.world()
    }

    fn view(&self) -> View {
        self.season.view()
    }

    fn expect(&self, kind: &'static str, replies: impl IntoIterator<Item = Reply>) {
        for reply in replies {
            self.expect_slow(kind, reply, Duration::ZERO);
        }
    }

    fn expect_slow(&self, kind: &'static str, reply: Reply, takes: Duration) {
        let mut world = self.world();
        world
            .script
            .entry(kind)
            .or_default()
            .push_back((reply, takes));
    }

    /// Do `what` during the next step of this kind that has no hook yet.
    fn during<F>(
        &self,
        at: &'static str,
        what: impl FnOnce(Arc<Season<Fake>>) -> F + Send + 'static,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        let hook: Hook = Box::new(move |season| Box::pin(what(season)));
        self.world().hooks.entry(at).or_default().push_back(hook);
    }

    /// Run accepted work until it is done, or has signed the player in.
    async fn run(&self, job: Option<Job>) {
        run(&self.season, job).await;
    }

    async fn sign_in(&self) {
        self.run(self.season.begin_sign_in()).await;
    }

    fn log(&self) -> Vec<String> {
        self.world().log.clone()
    }

    fn stored(&self) -> Option<String> {
        self.world().stored.clone()
    }

    fn assert_idle(&self, notice: Option<Notice>) {
        let view = self.view();
        assert_eq!((view.phase, view.notice), (ViewPhase::Idle, notice));
        assert_locked(&view);
    }

    /// Every scripted answer was asked for.
    fn assert_script_used(&self) {
        let world = self.world();
        let left: Vec<_> = world.script.iter().filter(|(_, q)| !q.is_empty()).collect();
        assert!(left.is_empty(), "never asked for: {left:?}");
    }
}

async fn run(season: &Arc<Season<Fake>>, job: Option<Job>) {
    let job = job.expect("the work was accepted");
    tokio::select! {
        biased;
        () = season.clone().run(job) => {}
        () = season.env.parked.notified() => {}
    }
}

/// Nothing about the season shows.
fn assert_locked(view: &View) {
    assert_eq!(
        (
            view.title,
            &view.name,
            &view.player_name,
            &view.expires_at,
            view.session_seconds
        ),
        (None, &None, &None, &None, None)
    );
}

/// What the webview was given never holds a private value or the server's own
/// words, and the season shows only while the player is signed in.
impl Drop for Rig {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let mut views = std::mem::take(&mut self.world().views);
        views.push(self.view());
        for view in views {
            let sent = serde_json::to_string(&view).expect("JSON");
            for private in [DEVICE, TOKEN, TOKEN_2, SERVER_TEXT, HANDLE] {
                assert!(!sent.contains(private), "{sent}");
            }
            if view.phase != ViewPhase::SignedIn {
                assert_locked(&view);
            }
            assert_eq!(view.code.is_some(), view.phase == ViewPhase::Pairing);
        }
        assert!(self.world().polls_at_once <= 1, "two polls at once");
    }
}

// ---- The wire ------------------------------------------------------------

#[test]
fn the_requests_are_the_ones_agreed() {
    let device = DeviceCode::parse(DEVICE).expect("valid");
    let token = ChannelToken::parse(TOKEN).expect("valid");
    let said = |call: Call<'_>| {
        let (name, value) = call.header().unzip();
        (call.method(), call.url(), name, value.map(str::to_string))
    };
    let (get, post) = (StrictMethod::Get, StrictMethod::Post);
    let device_header = Some("X-NCP-Device-Code");
    let token_header = Some("X-NCP-Channel-Token");
    let token_value = Some(TOKEN.to_string());
    assert_eq!(
        said(Call::Start),
        (post, "https://ut4stats.com/api/season/start/", None, None)
    );
    assert_eq!(
        said(Call::Poll(&device)),
        (
            post,
            "https://ut4stats.com/api/season/poll/",
            device_header,
            Some(DEVICE.to_string())
        )
    );
    assert_eq!(
        said(Call::Whoami(&token)),
        (
            get,
            "https://ut4stats.com/api/test_channel/elim-s6/whoami/",
            token_header,
            token_value.clone()
        )
    );
    assert_eq!(
        said(Call::Logout(&token)),
        (
            post,
            "https://ut4stats.com/api/season/logout/",
            token_header,
            token_value
        )
    );
    assert_eq!(wire::LINK_URL, "https://ut4stats.com/api/season/link/");
}

#[test]
fn a_code_or_token_has_exactly_one_shape_and_is_never_printed() {
    assert_eq!(DEVICE.len(), 43);
    for bad in [
        String::new(),
        "t".repeat(42),
        "t".repeat(44),
        format!("{} ", "t".repeat(42)),
        format!("{}\n", "t".repeat(42)),
        format!("{}+", "t".repeat(42)),
        format!("{}é", "t".repeat(41)),
        SIGNED_OUT.to_string(),
    ] {
        assert!(ChannelToken::parse(&bad).is_none(), "{bad:?}");
        assert!(DeviceCode::parse(&bad).is_none(), "{bad:?}");
    }
    let token = ChannelToken::parse(TOKEN).expect("valid");
    let device = DeviceCode::parse(DEVICE).expect("valid");
    let printed = format!(
        "{token:?} {device:?} {:?} {:?} {:?}",
        Call::Whoami(&token),
        read_poll(&issued(TOKEN), midnight()),
        read_start(&started()),
    );
    assert!(!printed.contains(TOKEN) && !printed.contains(DEVICE));
}

const BAD: Trouble = Trouble {
    notice: Notice::BadReply,
    wait: None,
};

/// `body` with one field replaced, or removed when the value is null.
fn with(body: &Value, field: &str, value: Value) -> Value {
    let mut body = body.clone();
    if value.is_null() {
        body.as_object_mut().expect("an object").remove(field);
    } else {
        body[field] = value;
    }
    body
}

#[test]
fn a_start_is_only_accepted_as_agreed() {
    let Start::Ready(pairing) = read_start(&started()) else {
        panic!("a good start is accepted");
    };
    assert_eq!(pairing.device.expose(), DEVICE);
    assert_eq!(pairing.user_code, "ABCD-2345");
    assert_eq!((pairing.interval, pairing.lifetime), (secs(5), secs(300)));

    for (field, values) in [
        (
            "verification_uri",
            vec![
                json!(null),
                json!(7),
                json!("http://ut4stats.com/api/season/link/"),
                json!("https://ut4stats.com/api/season/link"),
                json!("https://ut4stats.com/api/season/link/?code=ABCD-2345"),
                json!("https://ut4stats.com.example.org/api/season/link/"),
                json!("https://ut4stats.com@example.org/api/season/link/"),
                json!("HTTPS://UT4STATS.COM/api/season/link/"),
                json!(" https://ut4stats.com/api/season/link/"),
                json!("file:///C:/Windows/System32/calc.exe"),
            ],
        ),
        (
            "user_code",
            vec![
                json!(null),
                json!(12_345_678),
                json!("ABCD2345"),
                json!("ABCD-234"),
                json!("abcd-2345"),
                json!("ABCD-<b>5"),
                json!("ABCD_2345"),
                json!("ABCD-234é"),
            ],
        ),
        (
            "device_code",
            vec![json!(null), json!("short"), json!("d".repeat(44))],
        ),
        (
            "interval",
            vec![
                json!(null),
                json!(0),
                json!(-5),
                json!(61),
                json!("5"),
                json!(5.5),
            ],
        ),
        (
            "expires_in",
            vec![json!(null), json!(0), json!(-1), json!("300")],
        ),
    ] {
        for value in values {
            let body = with(&start_body(), field, value.clone());
            assert_eq!(
                read_start(&answer(200, &body)),
                Start::Trouble(BAD),
                "{field} = {value}"
            );
        }
    }
    for body in ["", "[]", "null", "<html>", "{"] {
        let reply = Some(StrictResponse {
            status: 200,
            retry_after: None,
            body: body.into(),
        });
        assert_eq!(read_start(&reply), Start::Trouble(BAD), "{body}");
    }
    // Success is a 200 here, and nothing else.
    for status in [201, 202, 204] {
        assert_eq!(
            read_start(&answer(status, &start_body())),
            Start::Trouble(BAD)
        );
    }
}

#[test]
fn the_server_cannot_make_the_launcher_poll_faster_or_for_longer() {
    let ready = |interval: u64, lifetime: u64| {
        let body = with(&start_body(), "interval", json!(interval));
        match read_start(&answer(200, &with(&body, "expires_in", json!(lifetime)))) {
            Start::Ready(pairing) => (pairing.interval, pairing.lifetime),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(ready(1, 300), (secs(5), secs(300)));
    assert_eq!(ready(12, 120), (secs(12), secs(120)));
    assert_eq!(ready(5, 86_400), (secs(5), secs(300)));
}

#[test]
fn a_poll_answer_is_read_by_its_exact_status() {
    let now = midnight();
    let poll = |reply: &Reply| read_poll(reply, now);
    let trouble = |notice, wait| Poll::Trouble(Trouble { notice, wait });

    assert_eq!(poll(&pending()), Poll::Pending);
    assert_eq!(
        poll(&answer(202, &json!({ "status": "done" }))),
        trouble(Notice::BadReply, None)
    );
    // The same words with another status mean nothing.
    assert_eq!(
        poll(&answer(200, &json!({ "status": "pending" }))),
        Poll::Unusable(None)
    );
    assert_eq!(poll(&refused()), Poll::Gone);
    assert_eq!(poll(&page(404)), Poll::Closed);
    // Both are a 403: only the body tells a finished attempt from a rate limit.
    assert_eq!(
        poll(&answer(403, &json!({ "error": "access_denied" }))),
        Poll::NotCompleted
    );
    assert_eq!(poll(&page(403)), trouble(Notice::RateLimited, None));
    assert_eq!(
        poll(&after(429, 20)),
        trouble(Notice::RateLimited, Some(secs(20)))
    );
    for status in [204, 302, 307, 400, 405, 500, 502, 503] {
        assert!(matches!(poll(&page(status)), Poll::Trouble(_)), "{status}");
    }
    assert_eq!(poll(&None), trouble(Notice::Unavailable, None));
}

#[test]
fn a_session_is_only_accepted_for_this_channel_and_with_time_left() {
    let now = midnight();
    let token = || ChannelToken::parse(TOKEN).expect("valid");
    assert_eq!(read_poll(&issued(TOKEN), now), Poll::Issued(token()));
    let good = json!({ "channel": "elim-s6", "channel_token": TOKEN, "expires_at": iso(8 * HOUR) });
    for (field, value) in [
        ("channel", json!(null)),
        ("channel", json!("elim-s7")),
        ("channel", json!("ELIM-S6")),
        ("channel", json!(["elim-s6"])),
        ("expires_at", json!(null)),
        ("expires_at", json!(1_798_700_000)),
        ("expires_at", json!("2027-01-01T00:00:00")),
        ("expires_at", json!("2027-01-01")),
        ("expires_at", json!("2026-12-31T00:00:00+00:00")),
        ("expires_at", json!("2020-01-01T00:00:00Z")),
        ("expires_at", json!("tomorrow")),
    ] {
        // Still handed back, so it can be revoked.
        assert_eq!(
            read_poll(&answer(200, &with(&good, field, value.clone())), now),
            Poll::Unusable(Some(token())),
            "{field} = {value}"
        );
    }
    let short = with(&good, "channel_token", json!("short"));
    assert_eq!(read_poll(&answer(200, &short), now), Poll::Unusable(None));
}

#[test]
fn only_a_complete_whoami_counts() {
    let now = midnight();
    let good = json!({ "channel": "elim-s6", "name": "Player One", "expires_at": iso(HOUR) });
    let Whoami::Member(member) = read_whoami(&answer(200, &good), now) else {
        panic!("a good answer is accepted");
    };
    assert_eq!(member.name, "Player One");
    for (field, value) in [
        ("channel", json!(null)),
        ("channel", json!("other")),
        ("name", json!(null)),
        ("name", json!(7)),
        ("name", json!({ "a": 1 })),
        ("expires_at", json!(null)),
        ("expires_at", json!("2027-01-01T00:00:00")),
        ("expires_at", json!("2020-01-01T00:00:00Z")),
    ] {
        assert_eq!(
            read_whoami(&answer(200, &with(&good, field, value.clone())), now),
            Whoami::Trouble(BAD),
            "{field} = {value}"
        );
    }
    assert_eq!(read_whoami(&answer(202, &good), now), Whoami::Trouble(BAD));
    assert_eq!(read_whoami(&refused(), now), Whoami::Refused);
    for reply in [page(403), page(404), page(500), page(302), None] {
        assert!(matches!(read_whoami(&reply, now), Whoami::Trouble(_)));
    }
}

#[test]
fn a_roster_name_is_one_line_of_plain_text() {
    let named = |name: &str| {
        let body = json!({ "channel": "elim-s6", "name": name, "expires_at": iso(HOUR) });
        match read_whoami(&answer(200, &body), midnight()) {
            Whoami::Member(Member { name, .. }) => name,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(named("  Zoë 忍者  "), "Zoë 忍者");
    assert_eq!(named("a\nb\u{202e}c\u{200b}d\u{7}"), "abcd");
    assert_eq!(named(&"x".repeat(500)).len(), 64);
    // The page escapes it (tests/wire/season.test.ts).
    assert_eq!(named("<b>x</b>"), "<b>x</b>");
}

/// The name for the game is the server's, whole, or there is none. Whatever is
/// wrong with it, the player is signed in as before.
#[test]
fn a_name_for_the_game_is_optional_and_never_made_up() {
    let now = midnight();
    let body = json!({
        "channel": "elim-s6",
        "name": "Curated Label",
        "expires_at": iso(HOUR),
        // Would do as a name itself. That is not for the launcher to say.
        "discord_username": "quiet_fox",
    });
    let suggested = |body: &Value| {
        let read = read_whoami(&answer(200, body), now);
        let printed = format!("{read:?}");
        for private in ["quiet_fox", "long_nick"] {
            assert!(!printed.contains(private), "{printed}");
        }
        let Whoami::Member(member) = read else {
            panic!("signed in");
        };
        assert_eq!(member.name, "Curated Label");
        assert_eq!(
            member.expires_at,
            now + TimeDelta::seconds(3600) + TimeDelta::microseconds(1)
        );
        member.player_name.map(|name| name.as_str().to_string())
    };
    for (handle, name) in [
        ("quiet_fox", "quiet_fox"),
        ("quiet_fox.7", "quiet_fox.7"),
        ("sixteen.letters_", "sixteen.letters_"),
        ("long_nickname_in_discord", "long_nickna_ceed"),
        ("player", "player_cdb5"),
    ] {
        let body = with(&body, "discord_username", json!(handle));
        let body = with(&body, "player_name", json!(name));
        assert_eq!(suggested(&body).as_deref(), Some(name));
    }
    // An older server, and then everything else that isn't a name.
    assert_eq!(suggested(&body), None);
    for bad in [
        json!(null),
        json!(7),
        json!(true),
        json!(["quiet_fox"]),
        json!({ "name": "quiet_fox" }),
        json!(""),
        json!("a"),
        json!("long_nickname_in_discord"),
        json!("player"),
        json!("Quiet_Fox"),
        json!(" quiet_fox"),
        json!("quiet_fox\n"),
        json!("quiet\u{0}fox"),
        json!("quiet..fox"),
        json!("quiet_f\u{f6}x"),
        json!("quiet_fox\u{202e}"),
    ] {
        let mut body = body.clone();
        body["player_name"] = bad.clone();
        assert_eq!(suggested(&body), None, "{bad}");
    }
}

// ---- Signing in ----------------------------------------------------------

#[tokio::test]
async fn a_sign_in_waits_verifies_saves_and_then_unlocks() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", [pending(), pending(), issued(TOKEN)]);
    rig.expect("whoami", [me()]);
    rig.sign_in().await;

    assert_eq!(
        rig.log(),
        [
            "start@0",
            "browser@0",
            "poll@5",
            "poll@10",
            "poll@15",
            "whoami@15",
            "save@15"
        ]
    );
    assert_eq!(rig.stored().as_deref(), Some(TOKEN));
    let view = rig.view();
    assert_eq!(view.phase, ViewPhase::SignedIn);
    assert_eq!(view.title, Some("Elimination Season 6"));
    assert_eq!(view.name.as_deref(), Some("Player One"));
    assert_eq!(view.player_name.as_deref(), Some(NICKNAME));
    assert_eq!(view.expires_at.as_deref(), Some("2026-12-31T08:00:00Z"));
    assert_eq!(view.session_seconds, Some(8 * HOUR - 15 + 1));
    rig.assert_script_used();

    let phases: Vec<_> = rig.world().views.iter().map(|view| view.phase).collect();
    assert_eq!(
        phases,
        [
            ViewPhase::Idle,
            ViewPhase::Pairing,
            ViewPhase::Pairing,
            ViewPhase::Checking,
            ViewPhase::SignedIn
        ]
    );
}

#[tokio::test]
async fn a_second_click_does_not_start_a_second_attempt() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", [answer(403, &json!({ "error": "access_denied" }))]);
    let first = rig.season.begin_sign_in();
    assert!(rig.season.begin_sign_in().is_none());
    rig.during("sleep", |season| async move {
        assert!(season.begin_sign_in().is_none());
        assert!(season.begin_restore().is_none());
        assert!(season.begin_retry().is_none());
        assert!(season.begin_sign_out().is_none());
    });
    rig.run(first).await;
    rig.assert_idle(Some(Notice::NotCompleted));
    assert_eq!(rig.log(), ["start@0", "browser@0", "poll@5"]);
}

#[tokio::test]
async fn the_code_and_countdown_show_while_waiting() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", [pending(), refused()]);
    rig.during("poll", |season| async move {
        let view = season.view();
        assert_eq!(view.phase, ViewPhase::Pairing);
        assert_eq!(view.code.as_deref(), Some("ABCD-2345"));
        assert_eq!(view.code_seconds, Some(295));
        assert!(!view.browser_failed && !view.trouble);
    });
    rig.sign_in().await;
}

#[tokio::test]
async fn an_attempt_ends_with_the_code_and_not_a_poll_later() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", std::iter::repeat_with(pending).take(59));
    rig.sign_in().await;
    rig.assert_idle(Some(Notice::CodeExpired));
    rig.assert_script_used();
    assert_eq!(rig.log().last().map(String::as_str), Some("poll@295"));
    assert_eq!(rig.world().time, secs(300));
}

#[tokio::test]
async fn a_slow_start_does_not_make_the_attempt_longer() {
    let rig = Rig::new().await;
    rig.expect_slow("start", started(), secs(9));
    rig.expect("poll", std::iter::repeat_with(pending).take(58));
    rig.sign_in().await;
    rig.assert_idle(Some(Notice::CodeExpired));
    assert_eq!(rig.world().time, secs(300));
}

#[tokio::test]
async fn a_session_that_arrives_after_the_deadline_is_revoked() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", std::iter::repeat_with(pending).take(58));
    rig.expect_slow("poll", issued(TOKEN), secs(8));
    rig.expect("logout", [gone()]);
    rig.sign_in().await;
    rig.assert_idle(Some(Notice::CodeExpired));
    assert_eq!(rig.stored(), None);
    rig.assert_script_used();
}

#[tokio::test]
async fn every_way_an_attempt_can_end_has_its_own_notice_and_never_restarts() {
    let denied = || answer(403, &json!({ "error": "access_denied" }));
    for (reply, notice) in [
        (refused(), Notice::CodeExpired),
        (denied(), Notice::NotCompleted),
        (page(404), Notice::Closed),
        (answer(200, &json!({})), Notice::BadReply),
    ] {
        let rig = Rig::new().await;
        rig.expect("start", [started()]);
        rig.expect("poll", [pending(), reply]);
        rig.sign_in().await;
        rig.assert_idle(Some(notice));
        assert_eq!(rig.log(), ["start@0", "browser@0", "poll@5", "poll@10"]);
    }
}

#[tokio::test]
async fn a_start_that_fails_opens_no_browser() {
    let bad_uri = with(
        &start_body(),
        "verification_uri",
        json!("https://example.org/api/season/link/"),
    );
    for (reply, notice) in [
        (page(404), Notice::Closed),
        (None, Notice::Unavailable),
        (page(500), Notice::Unavailable),
        (page(302), Notice::Unavailable),
        (page(403), Notice::RateLimited),
        (after(429, 30), Notice::RateLimited),
        (answer(200, &bad_uri), Notice::BadReply),
    ] {
        let rig = Rig::new().await;
        rig.expect("start", [reply]);
        rig.sign_in().await;
        rig.assert_idle(Some(notice));
        assert_eq!(rig.log(), ["start@0"]);
        assert!(!rig.view().can_retry, "there is no session to check");
    }
}

#[tokio::test]
async fn a_passing_problem_slows_the_polls_down_but_does_not_end_the_attempt() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    // 10, 20 and 30 seconds of backing off, 30 for a bare rate limit, and what
    // the server asks for when it says.
    let answers = [
        None,
        page(502),
        page(302),
        page(403),
        after(429, 45),
        pending(),
        issued(TOKEN),
    ];
    rig.expect("poll", answers);
    rig.expect("whoami", [me()]);
    for trouble in [false, true, true, true, true, true, false] {
        rig.during("poll", move |season| async move {
            assert_eq!(season.view().trouble, trouble);
        });
    }
    rig.sign_in().await;
    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
    let polls: Vec<_> = rig
        .log()
        .into_iter()
        .filter(|line| line.starts_with("poll"))
        .collect();
    assert_eq!(
        polls,
        ["poll@5", "poll@15", "poll@35", "poll@65", "poll@95", "poll@140", "poll@145"]
    );
}

#[tokio::test]
async fn a_session_for_something_else_is_revoked_and_not_saved() {
    let body = json!({ "channel": "other", "channel_token": TOKEN, "expires_at": iso(HOUR) });
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", [answer(200, &body)]);
    rig.expect("logout", [gone()]);
    rig.sign_in().await;
    rig.assert_idle(Some(Notice::BadReply));
    assert_eq!(rig.log(), ["start@0", "browser@0", "poll@5", "logout@5"]);
}

#[tokio::test]
async fn a_new_session_that_cannot_be_checked_is_not_saved_until_it_is() {
    for reply in [
        None,
        page(503),
        page(403),
        answer(200, &json!({ "channel": "other" })),
    ] {
        let rig = Rig::new().await;
        rig.expect("start", [started()]);
        rig.expect("poll", [issued(TOKEN)]);
        rig.expect("whoami", [reply, me()]);
        rig.sign_in().await;
        assert_eq!(rig.view().phase, ViewPhase::Idle);
        assert!(rig.view().can_retry);
        assert_eq!(rig.stored(), None);

        rig.world().time += secs(60);
        rig.run(rig.season.begin_retry()).await;
        assert_eq!(rig.view().phase, ViewPhase::SignedIn);
        assert_eq!(rig.stored().as_deref(), Some(TOKEN));
        rig.assert_script_used();
    }
}

#[tokio::test]
async fn a_new_session_the_server_refuses_is_dropped() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", [issued(TOKEN)]);
    rig.expect("whoami", [refused()]);
    rig.sign_in().await;
    rig.assert_idle(Some(Notice::SessionEnded));
    assert!(!rig.view().can_retry);
    assert_eq!(rig.stored(), None);
}

#[tokio::test]
async fn a_session_that_cannot_be_saved_is_not_started() {
    let rig = Rig::new().await;
    rig.world().save_fails = true;
    rig.expect("start", [started()]);
    rig.expect("poll", [issued(TOKEN)]);
    rig.expect("whoami", [me()]);
    rig.expect("logout", [gone()]);
    rig.sign_in().await;
    rig.assert_idle(Some(Notice::NotSaved));
    assert!(!rig.view().can_retry && !rig.view().local_left);
    assert_eq!(rig.stored(), None);
    rig.assert_script_used();
}

#[tokio::test]
async fn rate_limiting_never_shortens_the_advertised_interval() {
    let rig = Rig::new().await;
    let mut body = start_body();
    body["interval"] = json!(45);
    rig.expect("start", [answer(200, &body)]);
    rig.expect("poll", [page(429), refused()]);
    rig.sign_in().await;
    assert_eq!(rig.log(), ["start@0", "browser@0", "poll@45", "poll@90"]);
}

#[tokio::test]
async fn a_rate_limit_is_respected_before_another_try() {
    for (reply, wait) in [
        (page(403), 60),
        (after(429, 20), 20),
        (after(429, 9999), 300),
    ] {
        let rig = Rig::new().await;
        rig.expect("start", [reply, page(404)]);
        rig.sign_in().await;
        assert_eq!(rig.view().hold_seconds, Some(wait));
        assert!(rig.season.begin_sign_in().is_none());
        rig.world().time += secs(wait - 1);
        assert!(rig.season.begin_sign_in().is_none());
        rig.world().time += secs(1);
        assert_eq!(rig.view().hold_seconds, None);
        rig.sign_in().await;
        rig.assert_idle(Some(Notice::Closed));
    }
}

#[tokio::test]
async fn the_browser_can_fail_and_be_opened_again_for_the_same_attempt() {
    let rig = Rig::new().await;
    rig.world().browser_fails = true;
    rig.expect("start", [started()]);
    rig.expect("poll", [pending(), refused()]);
    rig.during("poll", |season| async move {
        assert!(season.view().browser_failed);
        season.env.world().browser_fails = false;
        run(&season, season.begin_open_browser()).await;
        let view = season.view();
        assert!(!view.browser_failed);
        assert_eq!(view.code.as_deref(), Some("ABCD-2345"));
    });
    rig.sign_in().await;
    assert_eq!(
        rig.log(),
        ["start@0", "browser@0", "poll@5", "browser@5", "poll@10"]
    );
    assert!(
        rig.season.begin_open_browser().is_none(),
        "only while waiting"
    );
}

// ---- Cancelling ----------------------------------------------------------

#[tokio::test]
async fn a_cancelled_attempt_stops_wherever_it_was() {
    for (at, log) in [
        ("start", vec!["start@0"]),
        ("browser", vec!["start@0", "browser@0"]),
        ("sleep", vec!["start@0", "browser@0"]),
        ("poll", vec!["start@0", "browser@0", "poll@5"]),
    ] {
        let rig = Rig::new().await;
        rig.expect("start", [started()]);
        rig.expect("poll", [pending()]);
        rig.during(at, |season| async move {
            assert!(season.view().can_cancel);
            season.cancel();
            assert_eq!(season.view().phase, ViewPhase::Idle);
        });
        rig.sign_in().await;
        rig.assert_idle(None);
        assert_eq!(rig.log(), log, "cancelled during {at}");
    }
}

#[tokio::test]
async fn a_session_that_arrives_after_a_cancel_is_revoked_and_unlocks_nothing() {
    for (at, log) in [
        ("poll", vec!["poll@5", "logout@5"]),
        ("whoami", vec!["poll@5", "whoami@5", "logout@5"]),
        (
            "save",
            vec!["poll@5", "whoami@5", "save@5", "clear@5", "logout@5"],
        ),
    ] {
        let rig = Rig::new().await;
        rig.expect("start", [started()]);
        rig.expect("poll", [issued(TOKEN)]);
        rig.expect("whoami", [me()]);
        rig.expect("logout", [gone()]);
        rig.during(at, |season| async move { season.cancel() });
        rig.sign_in().await;
        rig.assert_idle(None);
        assert_eq!(rig.stored(), None, "cancelled during {at}");
        assert_eq!(rig.log()[2..], log, "cancelled during {at}");
        assert!(rig
            .world()
            .views
            .iter()
            .all(|view| view.phase != ViewPhase::SignedIn));
    }
}

#[tokio::test]
async fn a_cancel_that_leaves_something_on_this_pc_says_so() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", [issued(TOKEN)]);
    rig.expect("whoami", [me()]);
    rig.expect("logout", [gone()]);
    rig.world().clear_fails = true;
    rig.during("save", |season| async move { season.cancel() });
    rig.sign_in().await;
    assert!(rig.view().local_left);
    assert!(!rig.view().remote_left);

    rig.world().clear_fails = false;
    rig.run(rig.season.begin_sign_out()).await;
    assert!(!rig.view().local_left);
    assert_eq!(rig.stored(), None);
    rig.assert_script_used();
}

#[tokio::test]
async fn a_cancel_with_both_cleanup_failures_warns_and_can_be_retried() {
    let rig = Rig::new().await;
    rig.expect("start", [started()]);
    rig.expect("poll", [issued(TOKEN)]);
    rig.expect("whoami", [me()]);
    rig.expect("logout", [None, gone()]);
    rig.world().clear_fails = true;
    rig.during("save", |season| async move { season.cancel() });
    rig.sign_in().await;
    assert!(rig.view().local_left && rig.view().remote_left && rig.view().can_finish);
    rig.world().clear_fails = false;
    rig.run(rig.season.begin_sign_out()).await;
    assert!(!rig.view().remote_left && !rig.view().local_left);
    assert_eq!(rig.stored(), None);
    rig.assert_script_used();
}

#[tokio::test]
async fn cancelling_a_save_keeps_a_newer_attempts_pending_check() {
    let rig = Rig::new().await;
    rig.expect("start", [started(), started()]);
    rig.expect("poll", [issued(TOKEN), issued(TOKEN_2)]);
    rig.expect("whoami", [me(), page(503), me()]);
    rig.expect("logout", [gone()]);
    rig.during("save", |season| async move {
        season.cancel();
        run(&season, season.begin_sign_in()).await;
        assert!(season.view().can_retry);
    });
    rig.sign_in().await;
    assert!(rig.view().can_retry);
    rig.run(rig.season.begin_retry()).await;
    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
    assert_eq!(rig.stored().as_deref(), Some(TOKEN_2));
    rig.assert_script_used();
}

/// The first attempt's poll is still on its way when the second one starts.
/// They must not overlap, and the first one's session must not win.
#[tokio::test]
async fn a_late_answer_does_not_disturb_the_next_attempt() {
    let rig = Rig::new().await;
    rig.expect("start", [started(), started()]);
    rig.expect("poll", [issued(TOKEN), issued(TOKEN_2)]);
    rig.expect("whoami", [me()]);
    rig.expect("logout", [gone()]);
    let (send, second) = tokio::sync::oneshot::channel();
    rig.during("poll", |season| async move {
        season.cancel();
        let job = season.begin_sign_in();
        assert!(job.is_some());
        let running = tokio::spawn(async move { run(&season, job).await });
        // Long enough for the second attempt to want to poll.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert!(send.send(running).is_ok());
    });
    let first = rig.season.begin_sign_in().expect("accepted");
    rig.season.clone().run(first).await;
    second.await.expect("started").await.expect("finished");

    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
    assert_eq!(rig.stored().as_deref(), Some(TOKEN_2));
    let log = rig.log().join(" ");
    assert!(
        log.contains("logout@"),
        "the first session is revoked: {log}"
    );
    assert!(!log.contains("logout-2@"), "the second one is not: {log}");
    rig.assert_script_used();
}

/// The first attempt is cancelled while its session is being written, and the
/// second one gets as far as wanting to write its own.
#[tokio::test]
async fn cleaning_up_never_removes_a_newer_session() {
    let rig = Rig::new().await;
    rig.expect("start", [started(), started()]);
    rig.expect("poll", [issued(TOKEN), issued(TOKEN_2)]);
    rig.expect("whoami", [me(), me()]);
    rig.expect("logout", [gone()]);
    let (send, second) = tokio::sync::oneshot::channel();
    rig.during("save", |season| async move {
        season.cancel();
        let job = season.begin_sign_in();
        let running = tokio::spawn(async move { run(&season, job).await });
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert!(send.send(running).is_ok());
    });
    let first = rig.season.begin_sign_in().expect("accepted");
    rig.season.clone().run(first).await;
    second.await.expect("started").await.expect("finished");

    let log = rig.log();
    let steps: Vec<_> = log
        .iter()
        .filter_map(|line| line.split('@').next())
        .filter(|step| ["save", "clear", "logout", "logout-2"].contains(step))
        .collect();
    assert_eq!(steps[..2], ["save", "clear"], "{log:?}");
    assert!(steps.contains(&"logout") && !steps.contains(&"logout-2"));
    assert_eq!(rig.stored().as_deref(), Some(TOKEN_2));
    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
}

// ---- Restoring -----------------------------------------------------------

#[tokio::test]
async fn without_a_saved_session_nothing_is_asked() {
    let rig = Rig::fresh(None);
    assert_eq!(rig.view().phase, ViewPhase::Loading);
    rig.run(rig.season.begin_restore()).await;
    rig.assert_idle(None);
    assert_eq!(rig.log(), ["load@0"]);
    assert!(rig.season.begin_restore().is_none(), "once per run");
}

#[tokio::test]
async fn a_saved_session_is_checked_before_anything_shows() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("whoami", [me()]);
    rig.during("whoami", |season| async move {
        assert_eq!(season.view().phase, ViewPhase::Checking);
        assert_locked(&season.view());
        assert!(!season.view().can_cancel);
        season.cancel();
    });
    rig.run(rig.season.begin_restore()).await;
    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
    assert_eq!(rig.log(), ["load@0", "whoami@0"]);
    assert!(
        rig.season.begin_restore().is_none(),
        "a reloaded page changes nothing"
    );
    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
}

#[tokio::test]
async fn a_saved_session_the_server_refuses_is_removed() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("whoami", [refused()]);
    rig.run(rig.season.begin_restore()).await;
    rig.assert_idle(Some(Notice::SessionEnded));
    assert_eq!(rig.stored(), None);
    assert!(!rig.view().can_retry && !rig.view().local_left);

    let rig = Rig::fresh(Some(TOKEN));
    rig.world().clear_fails = true;
    rig.expect("whoami", [refused()]);
    rig.run(rig.season.begin_restore()).await;
    rig.assert_idle(Some(Notice::SessionEnded));
    assert!(rig.view().local_left, "it says that it could not");
}

#[tokio::test]
async fn a_saved_session_survives_a_problem_that_may_pass() {
    for (reply, notice) in [
        (None, Notice::Unavailable),
        (page(500), Notice::Unavailable),
        (page(404), Notice::Unavailable),
        (page(302), Notice::Unavailable),
        (page(403), Notice::RateLimited),
        (
            answer(200, &json!({ "channel": "other" })),
            Notice::BadReply,
        ),
    ] {
        let rig = Rig::fresh(Some(TOKEN));
        rig.expect("whoami", [reply, me()]);
        rig.run(rig.season.begin_restore()).await;
        rig.assert_idle(Some(notice));
        assert!(rig.view().can_retry);
        assert_eq!(rig.stored().as_deref(), Some(TOKEN));

        if notice == Notice::RateLimited {
            assert!(rig.season.begin_retry().is_none(), "not yet");
        }
        rig.world().time += secs(60);
        rig.run(rig.season.begin_retry()).await;
        assert_eq!(rig.view().phase, ViewPhase::SignedIn);
        assert!(!rig.log().contains(&"save@60".to_string()));
    }
}

#[tokio::test]
async fn an_unchecked_session_must_be_resolved_before_switching_accounts() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("whoami", [None]);
    rig.run(rig.season.begin_restore()).await;
    assert!(rig.season.begin_sign_in().is_none());
    rig.season.cancel();
    assert!(rig.view().can_retry);
    assert_eq!(rig.stored().as_deref(), Some(TOKEN));

    rig.expect("logout", [gone()]);
    rig.run(rig.season.begin_sign_out()).await;
    rig.expect("start", [started()]);
    rig.expect("poll", [issued(TOKEN_2)]);
    rig.expect("whoami", [me()]);
    rig.sign_in().await;
    assert_eq!(rig.stored().as_deref(), Some(TOKEN_2));
    rig.assert_script_used();
}

#[tokio::test]
async fn a_store_that_cannot_be_read_can_be_tried_again() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.world().load_fails = true;
    rig.run(rig.season.begin_restore()).await;
    rig.assert_idle(Some(Notice::NotRead));
    assert!(rig.view().can_retry);
    assert!(rig.season.begin_sign_in().is_none());
    rig.world().load_fails = false;
    rig.expect("whoami", [me()]);
    rig.run(rig.season.begin_retry()).await;
    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
}

#[tokio::test]
async fn something_else_in_the_store_is_never_sent() {
    for raw in ["", SIGNED_OUT, "not a session"] {
        let rig = Rig::fresh(Some(raw));
        rig.run(rig.season.begin_restore()).await;
        rig.assert_idle(None);
        assert_eq!(rig.stored(), None);
        assert_eq!(rig.log(), ["load@0", "clear@0"]);
    }
}

// ---- Signing out ---------------------------------------------------------

#[tokio::test]
async fn signing_out_locks_at_once_and_clears_this_pc_first() {
    let rig = Rig::signed_in().await;
    rig.expect("logout", [gone()]);
    let job = rig.season.begin_sign_out();
    assert_eq!(rig.view().phase, ViewPhase::SigningOut);
    assert_locked(&rig.view());
    assert!(rig.season.begin_sign_out().is_none(), "a second click");
    assert!(rig.season.begin_sign_in().is_none(), "not until it is done");
    rig.run(job).await;
    rig.assert_idle(Some(Notice::SignedOut));
    assert!(!rig.view().remote_left && !rig.view().local_left);
    assert_eq!(rig.log(), ["clear@0", "logout@0"]);
    assert_eq!(rig.stored(), None);
}

#[tokio::test]
async fn an_unconfirmed_sign_out_is_reported_and_can_be_finished() {
    for reply in [
        None,
        page(404),
        page(403),
        page(500),
        answer(200, &json!({})),
    ] {
        let rig = Rig::signed_in().await;
        rig.expect("logout", [reply, gone()]);
        rig.run(rig.season.begin_sign_out()).await;
        rig.assert_idle(Some(Notice::SignedOut));
        assert!(rig.view().remote_left && !rig.view().local_left);
        assert!(rig.view().can_finish);
        assert_eq!(rig.stored(), None, "this PC is cleared all the same");

        // A rate limit counts here too.
        if let Some(wait) = rig.view().hold_seconds {
            assert!(rig.season.begin_sign_out().is_none());
            rig.world().time += secs(wait);
        }
        rig.run(rig.season.begin_sign_out()).await;
        assert!(!rig.view().remote_left);
        assert!(
            rig.season.begin_sign_out().is_none(),
            "nothing left to finish"
        );
        rig.assert_script_used();
    }
}

#[tokio::test]
async fn a_sign_out_that_leaves_the_session_on_this_pc_says_so() {
    let rig = Rig::signed_in().await;
    rig.world().clear_fails = true;
    // Once: the server has confirmed it, so only this PC is tried again.
    rig.expect("logout", [gone()]);
    rig.run(rig.season.begin_sign_out()).await;
    rig.assert_idle(Some(Notice::SignedOut));
    assert!(rig.view().local_left && !rig.view().remote_left);
    // It stays signed out in this run, whatever is still saved.
    assert!(rig.season.begin_restore().is_none() && rig.season.begin_retry().is_none());

    rig.world().clear_fails = false;
    rig.run(rig.season.begin_sign_out()).await;
    assert!(!rig.view().local_left);
    assert_eq!(rig.stored(), None);
}

#[tokio::test]
async fn a_restore_that_finishes_after_signing_out_signs_nobody_in() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("whoami", [me()]);
    rig.expect("logout", [gone()]);
    rig.during("whoami", |season| async move {
        run(&season, season.begin_sign_out()).await;
        assert_eq!(season.view().phase, ViewPhase::Idle);
    });
    rig.run(rig.season.begin_restore()).await;
    rig.assert_idle(Some(Notice::SignedOut));
    assert_eq!(rig.stored(), None);
    assert!(rig
        .world()
        .views
        .iter()
        .all(|view| view.phase != ViewPhase::SignedIn));
    rig.assert_script_used();
}

/// The sign-out has to wait for the store, but the check is off at once.
#[tokio::test]
async fn signing_out_while_the_saved_session_is_read_skips_the_check() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("logout", [gone()]);
    let (send, second) = tokio::sync::oneshot::channel();
    rig.during("load", |season| async move {
        let job = season.begin_sign_out();
        let running = tokio::spawn(async move { run(&season, job).await });
        assert!(send.send(running).is_ok());
    });
    rig.run(rig.season.begin_restore()).await;
    second.await.expect("started").await.expect("finished");
    rig.assert_idle(Some(Notice::SignedOut));
    assert_eq!(rig.stored(), None);
    assert_eq!(rig.log(), ["load@0", "load@0", "clear@0", "logout@0"]);
}

#[tokio::test]
async fn an_unchecked_session_can_be_signed_out() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("whoami", [None]);
    rig.expect("logout", [gone()]);
    rig.run(rig.season.begin_restore()).await;
    rig.run(rig.season.begin_sign_out()).await;
    rig.assert_idle(Some(Notice::SignedOut));
    assert!(!rig.view().can_retry);
    assert_eq!(rig.stored(), None);

    // Unreadable: what may still be running on the server is unknown.
    let rig = Rig::fresh(Some(TOKEN));
    rig.world().load_fails = true;
    rig.run(rig.season.begin_restore()).await;
    rig.world().clear_fails = true;
    rig.run(rig.season.begin_sign_out()).await;
    assert!(rig.view().remote_left && rig.view().local_left);
    // Reading works again, but it still says what it cannot know.
    rig.world().load_fails = false;
    rig.world().clear_fails = false;
    rig.run(rig.season.begin_sign_out()).await;
    assert!(rig.view().remote_left && !rig.view().local_left);
    assert!(!rig.view().can_finish, "nothing left to try");
    assert!(rig.season.begin_sign_out().is_none());
}

// ---- The end of a session ------------------------------------------------

#[tokio::test]
async fn a_session_ends_by_itself_and_is_removed() {
    let rig = Rig::fresh(Some(TOKEN));
    rig.world().run_out = true;
    rig.expect("whoami", [me()]);
    rig.run(rig.season.begin_restore()).await;
    rig.assert_idle(Some(Notice::SessionExpired));
    assert_eq!(rig.stored(), None);
    let time = rig.world().time;
    assert!(
        (8 * HOUR..8 * HOUR + 30).contains(&time.as_secs()),
        "{time:?}"
    );
}

/// After a PC wakes up, the first look already finds the session over.
#[tokio::test]
async fn a_session_that_ran_out_while_the_pc_slept_never_shows() {
    let rig = Rig::signed_in().await;
    rig.world().skew = TimeDelta::hours(9);
    rig.assert_idle(Some(Notice::SessionExpired));
}

#[tokio::test]
async fn setting_the_clock_back_does_not_make_a_session_longer() {
    let rig = Rig::signed_in().await;
    rig.world().skew = TimeDelta::hours(-24);
    assert_eq!(rig.view().phase, ViewPhase::SignedIn);
    rig.world().time += secs(8 * HOUR + 1);
    rig.assert_idle(Some(Notice::SessionExpired));
}

#[tokio::test]
async fn no_session_is_trusted_for_longer_than_eight_hours() {
    let body = json!({ "channel": "elim-s6", "name": "P", "expires_at": iso(1000 * HOUR) });
    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("whoami", [answer(200, &body)]);
    rig.run(rig.season.begin_restore()).await;
    assert_eq!(rig.view().session_seconds, Some(8 * HOUR));
}

/// The name is what the server said last about this very session. It is gone
/// with the next answer that has none, and with the session.
#[tokio::test]
async fn the_name_for_the_game_is_the_one_from_the_last_answer() {
    let rig = Rig::signed_in().await;
    let session = rig.season.session().expect("signed in");
    let name = || rig.view().player_name;
    assert_eq!(name().as_deref(), Some(NICKNAME));
    for (reply, confirmed, shown) in [
        (me_with("other_fox"), true, Some("other_fox")),
        // No answer says nothing about the name.
        (page(503), false, Some("other_fox")),
        (me_before(), true, None),
        (me(), true, Some(NICKNAME)),
        (me_with("not a name"), true, None),
        (me(), true, Some(NICKNAME)),
    ] {
        let before = rig.world().views.len();
        let changes = name().as_deref() != shown;
        rig.expect("whoami", [reply]);
        assert_eq!(rig.season.confirm(&session).await.is_ok(), confirmed);
        assert_eq!(name().as_deref(), shown);
        assert_eq!(rig.world().views.len() > before, changes);
        assert_eq!(rig.view().name.as_deref(), Some("Player One"));
    }
    // Nothing but the session itself is saved.
    assert_eq!(rig.stored().as_deref(), Some(TOKEN));

    // They sign out while the server is asked. Its answer is too late.
    rig.expect("whoami", [me()]);
    rig.expect("logout", [gone()]);
    rig.during("whoami", |season| async move {
        let job = season.begin_sign_out().expect("signed in");
        season.run(job).await;
    });
    assert!(rig.season.confirm(&session).await.is_ok());
    rig.assert_idle(Some(Notice::SignedOut));

    // Somebody else signs in. What was begun for the first player finds neither
    // of the two, and a last answer about the first changes nothing.
    rig.expect("start", [started()]);
    rig.expect("poll", [issued(TOKEN_2)]);
    rig.expect("whoami", [me_with("second_fox"), me()]);
    rig.sign_in().await;
    let named = |number| {
        let name = |member: &Member| member.player_name.as_ref().map(|name| name.as_str().into());
        rig.season.while_signed_in(number, name)
    };
    let next = rig.season.session().expect("signed in").number;
    let second: Option<String> = Some("second_fox".into());
    assert_eq!((named(session.number), named(next)), (None, Some(second)));
    assert!(rig.season.confirm(&session).await.is_ok());
    assert_eq!(rig.view().player_name.as_deref(), Some("second_fox"));
    rig.assert_script_used();
}

// ---- The credential store ------------------------------------------------

/// keyring's own stand-in, handed over directly: the default store, and with
/// it the player's real one, is never touched.
fn mock_entry(errors: impl IntoIterator<Item = keyring::Error>) -> keyring::Entry {
    let entry =
        keyring::Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
    for error in errors {
        entry
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .expect("a mock")
            .set_error(error);
    }
    entry
}

fn broken() -> keyring::Error {
    keyring::Error::NoStorageAccess("mock".into())
}

#[test]
fn the_store_keeps_problems_apart_from_nothing_saved() {
    let entry = mock_entry([]);
    assert_eq!(load_from(&entry), Ok(None));
    assert_eq!(clear_in(&entry), Ok(()), "nothing saved is already cleared");
    entry.set_password(TOKEN).expect("saved");
    assert_eq!(load_from(&entry), Ok(Some(TOKEN.to_string())));
    assert_eq!(clear_in(&entry), Ok(()));
    assert_eq!(load_from(&entry), Ok(None));
    assert_eq!(load_from(&mock_entry([broken()])), Err(StoreFailed));
}

#[test]
fn a_session_that_cannot_be_deleted_is_overwritten() {
    let entry = mock_entry([]);
    entry.set_password(TOKEN).expect("saved");
    entry
        .get_credential()
        .downcast_ref::<keyring::mock::MockCredential>()
        .expect("a mock")
        .set_error(broken());
    assert_eq!(clear_in(&entry), Ok(()));
    let left = load_from(&entry).expect("readable").expect("something");
    assert_eq!(left, SIGNED_OUT);
    assert!(ChannelToken::parse(&left).is_none());
}

#[test]
fn the_ut4_sign_in_has_its_own_entry() {
    let auth = include_str!("../auth.rs");
    assert!(auth.contains("KEYRING_USER: &str = \"ut4-refresh-token\""));
    assert_ne!(KEYRING_USER, "ut4-refresh-token");
    assert!(!auth.contains(KEYRING_USER));
}

// ---- What the page is given ----------------------------------------------

/// The views the page is drawn from in `tests/wire/season.test.ts`, made by
/// the real states. With `NCP_WIRE_WRITE=1` the file is written instead of
/// compared.
#[tokio::test]
async fn the_views_the_page_is_tested_with_are_the_real_ones() {
    let mut views = serde_json::Map::new();
    let mut keep = |name: &str, view: View| {
        let mut view = serde_json::to_value(view).expect("JSON");
        view["revision"] = json!(1);
        views.insert(name.to_string(), view);
    };

    keep("loading", Rig::fresh(None).view());
    let rig = Rig::new().await;
    keep("idle", rig.view());

    let seen = Arc::new(Mutex::new(Vec::new()));
    rig.world().browser_fails = true;
    rig.expect("start", [started()]);
    rig.expect("poll", [None, issued(TOKEN)]);
    rig.expect("whoami", [me()]);
    for step in ["start", "browser", "poll", "poll", "whoami"] {
        let seen = seen.clone();
        rig.during(step, move |season| async move {
            seen.lock().expect("seen").push(season.view());
        });
    }
    rig.sign_in().await;
    let names = [
        "starting",
        "pairing",
        "browser_failed",
        "trouble",
        "checking",
    ];
    for (name, view) in names.into_iter().zip(seen.lock().expect("seen").drain(..)) {
        keep(name, view);
    }
    keep("signed_in", rig.view());
    rig.expect("logout", [None]);
    let job = rig.season.begin_sign_out();
    keep("signing_out", rig.view());
    rig.world().clear_fails = true;
    rig.run(job).await;
    keep("signed_out_unfinished", rig.view());

    let rig = Rig::new().await;
    rig.expect("start", [page(403)]);
    rig.sign_in().await;
    keep("rate_limited", rig.view());

    let rig = Rig::fresh(Some(TOKEN));
    rig.expect("whoami", [None]);
    rig.run(rig.season.begin_restore()).await;
    keep("not_checked", rig.view());

    let sent = Value::Object(views);
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tests/wire/season-views.json"
    );
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(&sent).expect("JSON") + "\n";
        std::fs::write(path, text).expect("write the fixture");
        return;
    }
    let fixture = std::fs::read_to_string(path).expect("read the fixture");
    assert_eq!(
        serde_json::from_str::<Value>(&fixture).expect("the fixture is JSON"),
        sent,
        "tests/wire/season-views.json is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it"
    );
}
