//! The downloads against a scripted ut4stats and a scripted storage: no
//! network, no real clock and no credential store. The files are real, in a
//! temporary folder, and so are the signatures, by keys made for this run.
//!
//! The servers answer by address, as the real ones do, and panic on one they
//! don't have. A test changes what they say, breaks a transfer at a byte, or
//! runs a hook while a request is under way.
//!
//! Every view the page could have seen and every stored file is searched for
//! private values when a rig goes away. What the network libraries log is
//! tested where they are used, in `ncp-net`.
//!
//! The releases here are the older kind, loose files that are only downloaded.
//! [`install`] has the ones with a game.

mod install;
mod settings;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, TimeDelta, Utc};
use fips205::slh_dsa_sha2_256s as slh;
use fips205::traits::{SerDes, Signer};
use minisign::KeyPair;
use minisign_verify::PublicKey;
use ncp_host::season::play::{NotStarted, Plan, PlayerName, Started};
use ncp_host::season::unpack::UnpackError;
use ncp_host::vault::{Partial, Vault, VaultError};
use ncp_manifest::season::Target;
use ncp_manifest::{slh_dsa, Sha256Digest, SlhDsaPublicKey, TrustRoot};
use ncp_net::{NetError, RangedHead, RangedLost, StrictMethod, StrictResponse};
use semver::Version;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;
use tokio::time::Instant;

use super::super::flow::{self, Env, Season, StoreFailed, ViewPhase};
use super::super::wire::{self as access, Call, ChannelToken, Reply};
use super::job::{End, Job};
use super::reply;
use super::state::{Body, DownloadPhase, DownloadView, Downloads, Place, Rules, Stage, World};
use super::wire::{read_link, Ask, Denied, File, Link, Notice, Trouble};

const DEVICE: &str = "dddddddddddddddddddd-_ddddddddddddddddddddd";
const TOKEN: &str = "tttttttttttttttttttt-_ttttttttttttttttttttt";
const TOKEN_2: &str = "uuuuuuuuuuuuuuuuuuuu-_uuuuuuuuuuuuuuuuuuuuu";
/// What ut4stats suggests to the first player for the game.
const NICKNAME: &str = "quiet_fox.7";
/// Stands for anything a server might say in an error.
const SERVER_TEXT: &str = "traceback-from-the-server";
const STORAGE: &str =
    "https://c4b0226e4f0ae342a91b10def20394c1.r2.cloudflarestorage.com/ut4-elim-s6/objects/";
/// In every link of the scripted broker, followed by a number.
const SIGNATURE: &str = "5ec7e75167a7";
const HOUR: u64 = 3600;
const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn midnight() -> DateTime<Utc> {
    "2027-01-10T00:00:00Z".parse().expect("a time")
}

fn answer(status: u16, body: &Value) -> Reply {
    file(status, body.to_string().into_bytes())
}

fn file(status: u16, body: Vec<u8>) -> Reply {
    Some(StrictResponse {
        status,
        retry_after: None,
        body,
    })
}

fn page(status: u16) -> Reply {
    file(status, format!("<html>{SERVER_TEXT}</html>").into_bytes())
}

fn after(status: u16, wait: u64) -> Reply {
    page(status).map(|answer| StrictResponse {
        retry_after: Some(secs(wait)),
        ..answer
    })
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- Releases --------------------------------------------------------------

struct Keys {
    minisign: KeyPair,
    slh: slh::PrivateKey,
    slh_public: String,
    minisign_public: String,
}

fn fresh_keys() -> Keys {
    let pair = KeyPair::generate_unencrypted_keypair().expect("a key pair");
    let (public, slh) = slh::try_keygen_with_rng(&mut rand_core::OsRng).expect("a key pair");
    Keys {
        minisign_public: pair.pk.to_box().expect("a public key").to_string(),
        minisign: pair,
        slh,
        slh_public: base64::engine::general_purpose::STANDARD.encode(public.into_bytes()),
    }
}

/// The keys of the pretended publisher.
fn keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(fresh_keys)
}

fn trust(keys: &Keys) -> TrustRoot {
    TrustRoot {
        minisign: PublicKey::decode(&keys.minisign_public).expect("a public key"),
        slh_dsa: vec![SlhDsaPublicKey::from_base64(&keys.slh_public).expect("a public key")],
    }
}

/// The three files as they are published. `None`: not there.
#[derive(Clone)]
struct Published {
    manifest: Option<Vec<u8>>,
    minisig: Option<Vec<u8>>,
    slh_dsa: Option<Vec<u8>>,
}

/// `document` as this run's publisher publishes it. A signature takes a while,
/// so each document gets one.
fn publish(document: &Value) -> Published {
    static MADE: Mutex<BTreeMap<String, Published>> = Mutex::new(BTreeMap::new());
    let mut made = lock(&MADE);
    let sign = || sign(document, keys());
    made.entry(document.to_string())
        .or_insert_with(sign)
        .clone()
}

fn sign(document: &Value, keys: &Keys) -> Published {
    let bytes = document.to_string().into_bytes();
    let minisig = minisign::sign(None, &keys.minisign.sk, Cursor::new(&bytes), None, None)
        .expect("a signature")
        .into_string();
    let slh = keys
        .slh
        .try_sign_with_rng(&mut rand_core::OsRng, &bytes, slh_dsa::CONTEXT, true)
        .expect("a signature");
    let slh = base64::engine::general_purpose::STANDARD.encode(slh);
    Published {
        manifest: Some(bytes),
        minisig: Some(minisig.into_bytes()),
        slh_dsa: Some(format!("{}\n{slh}\n", slh_dsa::ALGORITHM).into_bytes()),
    }
}

fn digest(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(bytes).into())
}

/// Bytes that don't compress into a pattern a wrong offset would also fit:
/// every 64 KiB start with their own number.
fn content(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let block: Vec<u8> = (0..64 * KIB)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[3]
        })
        .collect();
    let mut all = block.repeat(len.div_ceil(block.len()));
    for (n, start) in (0..all.len()).step_by(block.len()).enumerate() {
        all[start..start + 8].copy_from_slice(&n.to_le_bytes());
    }
    all.truncate(len);
    all
}

type Files = Vec<(&'static str, Vec<u8>)>;

const BASE: &str = "UnrealTournament/Content/Paks/base.pak";
const SEASON: &str = "UnrealTournament/Content/Paks/season.pak";

/// As the season's will be: a large part that stays, a smaller one that
/// changes, and small files, two of them alike and one of them empty.
fn first_files() -> Files {
    vec![
        (
            "UnrealTournament/Binaries/Win64/Game.exe",
            content(1, 300 * KIB),
        ),
        (BASE, content(2, 5 * MIB)),
        (SEASON, content(3, 2 * MIB + 17)),
        ("UnrealTournament/Config/A.ini", b"[Same]\r\n".to_vec()),
        ("UnrealTournament/Config/B.ini", b"[Same]\r\n".to_vec()),
        ("UnrealTournament/Config/Empty.ini", Vec::new()),
    ]
}

/// The same with one small change in the season's own file.
fn second_files() -> Files {
    let mut files = first_files();
    files[2].1[1_000_000] ^= 1;
    files
}

fn document(sequence: u64, files: &Files) -> Value {
    let list: Vec<_> = files
        .iter()
        .map(|(path, bytes)| {
            json!({ "path": path, "sha256": digest(bytes), "size_bytes": bytes.len() })
        })
        .collect();
    json!({
        "purpose": "ut4-season-client",
        "channel": "elim-s6",
        "schema_version": 1,
        "sequence": sequence,
        "build_id": format!("s6-test-{sequence}"),
        "compatibility": 600,
        "map_set": "s6-maps-1",
        "generated_at": "2027-01-04T18:00:00Z",
        "expires_at": "2027-04-30T00:00:00Z",
        "min_launcher_version": "2.0.1",
        "files": list,
    })
}

fn size_of(files: &Files) -> u64 {
    let mut seen = BTreeSet::new();
    files
        .iter()
        .filter(|(_, bytes)| seen.insert(digest(bytes).to_string()))
        .map(|(_, bytes)| bytes.len() as u64)
        .sum()
}

// ---- The scripted world ----------------------------------------------------

/// What happens to one storage answer instead of a good one.
#[derive(Debug, Clone, Copy)]
enum Fault {
    Lost,
    Status(u16),
    /// The connection breaks after that many bytes.
    Cut(usize),
    /// The body ends there as if that were all of it.
    Short(usize),
    /// Silence after that many bytes, until the client gives up on it.
    Stall(usize),
    /// Silence for good. The `hang` hook runs first.
    Hang(usize),
    /// `200` and everything, whatever was asked for.
    Everything,
    /// The same, and it breaks after that many bytes.
    Again(usize),
    /// `206` with this `Content-Range`.
    Range(&'static str),
    Encoded,
    /// The right length and one wrong byte.
    Wrong,
    /// More than there should be, without saying how much.
    TooLong,
}

/// A new folder, under the name the launcher resolves it to. The system's own for
/// temporary files can be a short one (`RUNNER~1`), and what is compared with it
/// here would be another.
fn temp_folder() -> tempfile::TempDir {
    let real = fs::canonicalize(std::env::temp_dir()).expect("a folder");
    let text = real.to_str().expect("text");
    let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
    tempfile::tempdir_in(plain).expect("a folder")
}

type Hook = Box<dyn FnOnce(&Arc<Downloads<Fake>>) + Send>;

#[derive(Default)]
struct State {
    /// Sessions ut4stats knows, with the name behind each.
    players: HashMap<String, &'static str>,
    /// What it says of them besides, as name for the game. An older ut4stats
    /// says nothing.
    suggests: HashMap<String, Value>,
    /// The session the next sign-in gets.
    issue: Option<&'static str>,
    stored: Option<String>,
    published: Option<Published>,
    objects: HashMap<String, Vec<u8>>,
    /// Answers to give instead of the right one, by kind of request.
    say: HashMap<&'static str, VecDeque<Reply>>,
    hooks: HashMap<&'static str, VecDeque<Hook>>,
    faults: VecDeque<Fault>,
    /// The links given out: for which object, and until when.
    links: Vec<(String, Duration)>,
    /// How long a link works, and how long it says it does.
    link_life: u64,
    link_says: Option<u64>,
    /// What was asked for, and when.
    log: Vec<(String, Duration)>,
    room: Option<u64>,
    /// Drives of their own, by folder: a number and the room.
    drives: Vec<(PathBuf, u64, Option<u64>)>,
    /// After that many more pieces the drive fails.
    drive: Option<(u32, VaultError)>,
    /// The same while the game is unpacked or read back.
    unpack: Option<(u32, UnpackError)>,
    /// What the player picks, one after the other. Then nothing any more.
    picks: VecDeque<PathBuf>,
    /// The folders a game runs from.
    running: Vec<PathBuf>,
    /// Classic UT4 runs.
    classic_runs: bool,
    /// The games that were started, with the name suggested to each, and how
    /// the next ones go.
    played: Vec<(Plan, Option<PlayerName>)>,
    starts: VecDeque<Result<Started, NotStarted>>,
    /// The PC slept that long, which only its clock noticed.
    slept: TimeDelta,
    views: Vec<String>,
    downloads: Weak<Downloads<Fake>>,
}

struct Shared {
    began: Instant,
    classic_saved: PathBuf,
    state: Mutex<State>,
}

#[derive(Clone)]
struct Fake(Arc<Shared>);

impl Fake {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0.state)
    }

    fn time(&self) -> Duration {
        self.0.began.elapsed()
    }

    /// Note a request, run its hook, and see whether there is another answer
    /// for it than the usual one.
    async fn asked(&self, kind: &'static str, what: String) -> Option<Reply> {
        let now = self.time();
        self.state().log.push((what, now));
        self.hook(kind);
        tokio::task::yield_now().await;
        self.state().say.get_mut(kind)?.pop_front()
    }

    fn hook(&self, at: &'static str) {
        let (hook, downloads) = {
            let mut state = self.state();
            let hook = state.hooks.get_mut(at).and_then(VecDeque::pop_front);
            (hook, state.downloads.upgrade())
        };
        if let (Some(hook), Some(downloads)) = (hook, downloads) {
            hook(&downloads);
        }
    }

    fn whoami(&self, token: &str) -> Reply {
        let state = self.state();
        match state.players.get(token) {
            Some(name) => {
                let mut body = json!({
                    "channel": "elim-s6",
                    "name": name,
                    "expires_at": midnight() + TimeDelta::hours(8),
                });
                if let Some(suggested) = state.suggests.get(token) {
                    body["player_name"] = suggested.clone();
                }
                answer(200, &body)
            }
            None => answer(401, &json!({ "error": SERVER_TEXT })),
        }
    }

    fn look(&self) {
        let downloads = self.state().downloads.upgrade();
        if let Some(downloads) = downloads {
            let view = serde_json::to_string(&downloads.view()).expect("a view");
            self.state().views.push(view);
        }
    }
}

impl Env for Fake {
    async fn send(&self, call: Call<'_>) -> Reply {
        assert!(!call.url().contains("cloudflare"));
        match call {
            Call::Start => answer(
                200,
                &json!({
                    "verification_uri": access::LINK_URL,
                    "user_code": "ABCD-2345",
                    "device_code": DEVICE,
                    "expires_in": 300,
                    "interval": 5,
                }),
            ),
            Call::Poll(_) => {
                let token = self.state().issue.expect("a session to give out");
                let expires_at = midnight() + TimeDelta::hours(8);
                answer(
                    200,
                    &json!({
                        "channel": "elim-s6",
                        "channel_token": token,
                        "expires_at": expires_at,
                    }),
                )
            }
            Call::Whoami(token) => match self.asked("whoami", "whoami".into()).await {
                Some(reply) => reply,
                None => self.whoami(token.expose()),
            },
            Call::Logout(token) => {
                let _ = self.asked("logout", "logout".into()).await;
                self.state().players.remove(token.expose());
                file(204, Vec::new())
            }
        }
    }

    async fn open_browser(&self) -> bool {
        true
    }

    async fn sleep(&self, time: Duration) {
        tokio::time::sleep(time).await;
    }

    fn monotonic(&self) -> Duration {
        self.time()
    }

    fn utc(&self) -> DateTime<Utc> {
        midnight() + TimeDelta::from_std(self.time()).expect("fits") + self.state().slept
    }

    async fn load(&self) -> Result<Option<String>, StoreFailed> {
        Ok(self.state().stored.clone())
    }

    async fn save(&self, token: &ChannelToken) -> Result<(), StoreFailed> {
        self.state().stored = Some(token.expose().to_string());
        Ok(())
    }

    async fn clear(&self) -> Result<(), StoreFailed> {
        self.state().stored = None;
        Ok(())
    }

    fn changed(&self) {
        self.look();
    }
}

impl World for Fake {
    type Body = FakeBody;

    async fn ask(&self, ask: Ask<'_>) -> Reply {
        const CHANNEL: &str = "https://ut4stats.com/api/test_channel/elim-s6/";
        const BROKER: &str = "https://ut4stats.com/api/season/download/";
        let url = ask.url();
        let (name, token) = ask.header();
        assert_eq!(name, "X-NCP-Channel-Token");
        if let Some(name) = url.strip_prefix(CHANNEL) {
            assert_eq!(ask.method(), StrictMethod::Get);
            let kind = match name {
                "manifest.json" => "manifest",
                "manifest.json.minisig" => "minisig",
                "manifest.json.slhdsa" => "slhdsa",
                _ => panic!("no such file: {name}"),
            };
            if let Some(reply) = self.asked(kind, kind.into()).await {
                return reply;
            }
            let state = self.state();
            if !state.players.contains_key(token) {
                return answer(401, &json!({ "error": SERVER_TEXT }));
            }
            let published = state.published.clone();
            let bytes = published.and_then(|published| match kind {
                "manifest" => published.manifest,
                "minisig" => published.minisig,
                _ => published.slh_dsa,
            });
            return bytes.map_or_else(|| page(404), |bytes| file(200, bytes));
        }

        let digest = url
            .strip_prefix(BROKER)
            .and_then(|rest| rest.strip_suffix('/'));
        let digest = digest.unwrap_or_else(|| panic!("no such address: {url}"));
        assert_eq!(ask.method(), StrictMethod::Post);
        if let Some(reply) = self.asked("link", format!("link {}", &digest[..8])).await {
            return reply;
        }
        let now = self.time();
        let mut state = self.state();
        if !state.players.contains_key(token) {
            return answer(401, &json!({ "error": SERVER_TEXT }));
        }
        let Some(size) = state.objects.get(digest).map(Vec::len) else {
            return page(404);
        };
        let until = now + secs(state.link_life);
        state.links.push((digest.to_string(), until));
        let says = state.link_says.unwrap_or(state.link_life);
        let number = state.links.len();
        answer(
            200,
            &json!({
                "url": link_url(digest, number),
                "sha256": digest,
                "size_bytes": size,
                "expires_in": says,
            }),
        )
    }

    async fn open(&self, link: &Link, from: u64) -> Result<(RangedHead, FakeBody), RangedLost> {
        let (name, number) = link
            .expose()
            .strip_prefix(STORAGE)
            .and_then(|rest| rest[3..].split_once("?X-Amz-Expires=900&X-Amz-Signature="))
            .and_then(|(name, signature)| {
                Some((
                    name,
                    signature.strip_prefix(SIGNATURE)?.parse::<usize>().ok()?,
                ))
            })
            .expect("an address of the storage");
        let _ = self
            .asked("get", format!("get {} {from} by {number}", &name[..8]))
            .await;
        let now = self.time();
        let mut state = self.state();
        let (known, until) = state.links[number - 1].clone();
        assert_eq!(known, name);
        let mut body = FakeBody {
            fake: self.clone(),
            data: Vec::new(),
            then: Then::End,
        };
        let head = |status, range: Option<String>, length| RangedHead {
            status,
            content_range: range,
            content_length: length,
            encoded: false,
            retry_after: None,
        };
        let fault = state.faults.pop_front();
        if now >= until && !matches!(fault, Some(Fault::Lost)) {
            return Ok((head(403, None, None), body));
        }
        let object = state.objects.get(name).cloned().unwrap_or_default();
        let total = object.len() as u64;
        let start = if matches!(fault, Some(Fault::Everything | Fault::Again(_))) {
            0
        } else {
            from
        };
        body.data = object[usize::try_from(start).expect("fits").min(object.len())..].to_vec();
        let mut found = if start == 0 {
            head(200, None, Some(total))
        } else {
            let range = format!("bytes {start}-{}/{total}", total - 1);
            head(206, Some(range), Some(total - start))
        };
        let stop = |body: &mut FakeBody, at: usize, then| {
            body.data.truncate(at);
            body.then = then;
        };
        match fault {
            None | Some(Fault::Everything) => {}
            Some(Fault::Lost) => return Err(RangedLost),
            Some(Fault::Status(status)) => {
                body.data = SERVER_TEXT.as_bytes().to_vec();
                found = head(status, None, None);
            }
            Some(Fault::Cut(at) | Fault::Again(at)) => stop(&mut body, at, Then::Break),
            Some(Fault::Short(at)) => {
                found.content_length = None;
                stop(&mut body, at, Then::End);
            }
            Some(Fault::Stall(at)) => stop(&mut body, at, Then::Stall),
            Some(Fault::Hang(at)) => stop(&mut body, at, Then::Hang),
            Some(Fault::Range(range)) => {
                found = head(206, Some(range.to_string()), None);
            }
            Some(Fault::Encoded) => found.encoded = true,
            Some(Fault::Wrong) => body.data[0] ^= 1,
            Some(Fault::TooLong) => {
                found.content_length = None;
                body.data.push(0);
            }
        }
        Ok((found, body))
    }

    fn free_space(&self, folder: &Path) -> Option<u64> {
        let state = self.state();
        let own = state.drives.iter().find(|own| folder.starts_with(&own.0));
        own.map_or(state.room, |own| own.2)
    }

    fn drive(&self, folder: &Path) -> Option<u64> {
        let state = self.state();
        let own = state.drives.iter().find(|own| folder.starts_with(&own.0));
        Some(own.map_or(0, |own| own.1))
    }

    fn unpacking(&self, _: u64) -> Result<(), UnpackError> {
        self.hook("unpack");
        if let Some((left, error)) = &mut self.state().unpack {
            if *left == 0 {
                return Err(*error);
            }
            *left -= 1;
        }
        Ok(())
    }

    async fn pick_folder(&self, _: Option<PathBuf>) -> Option<PathBuf> {
        let _ = self.asked("pick", "pick".into()).await;
        self.state().picks.pop_front()
    }

    fn classic_saved(&self) -> Option<PathBuf> {
        Some(self.0.classic_saved.clone())
    }

    fn is_running(&self, game: &Path) -> bool {
        self.hook("running");
        self.state().running.iter().any(|folder| folder == game)
    }

    fn classic_is_running(&self) -> bool {
        self.hook("classic running");
        self.state().classic_runs
    }

    fn start_game(&self, plan: &Plan, name: Option<&PlayerName>) -> Result<Started, NotStarted> {
        let mut state = self.state();
        state.played.push((plan.clone(), name.cloned()));
        let how = state.starts.pop_front();
        how.unwrap_or(Ok(Started { no_vulkan: false }))
    }

    fn append(&self, partial: &mut Partial, bytes: &[u8]) -> Result<(), VaultError> {
        if let Some((left, error)) = &mut self.state().drive {
            if *left == 0 {
                return Err(*error);
            }
            *left -= 1;
        }
        partial.append(bytes)
    }

    fn progressed(&self) {
        self.hook("told");
        self.look();
    }
}

enum Then {
    End,
    Break,
    Stall,
    Hang,
}

struct FakeBody {
    fake: Fake,
    data: Vec<u8>,
    then: Then,
}

impl Body for FakeBody {
    async fn next(&mut self, buffer: &mut Vec<u8>) -> Result<bool, RangedLost> {
        // 64 KiB every 10 ms.
        tokio::time::sleep(Duration::from_millis(10)).await;
        if !self.data.is_empty() {
            self.fake.hook("piece");
            let piece = self.data.len().min(64 * KIB);
            buffer.extend(self.data.drain(..piece));
            return Ok(true);
        }
        match self.then {
            Then::End => Ok(false),
            Then::Break => Err(RangedLost),
            Then::Stall => {
                tokio::time::sleep(secs(30)).await;
                Err(RangedLost)
            }
            Then::Hang => {
                self.fake.hook("hang");
                std::future::pending().await
            }
        }
    }
}

fn link_url(digest: &str, number: usize) -> String {
    let folder = &digest[..2];
    format!("{STORAGE}{folder}/{digest}?X-Amz-Expires=900&X-Amz-Signature={SIGNATURE}{number}")
}

// ---- The rig ---------------------------------------------------------------

struct Rig {
    fake: Fake,
    downloads: Arc<Downloads<Fake>>,
    dir: Arc<TempDir>,
    /// The system this PC pretends to have.
    target: Option<Target>,
}

/// Everything in `folder`, by path from it.
fn tree(folder: &Path) -> HashMap<String, Vec<u8>> {
    fn walk(root: &Path, folder: &Path, found: &mut HashMap<String, Vec<u8>>) {
        for entry in fs::read_dir(folder).into_iter().flatten() {
            let path = entry.expect("readable").path();
            if path.is_dir() {
                walk(root, &path, found);
            } else if path.file_name().is_some_and(|name| name != "lock") {
                let name = path.strip_prefix(root).expect("below");
                let name = name.to_str().expect("text").replace('\\', "/");
                found.insert(name, fs::read(&path).expect("readable"));
            }
        }
    }
    let mut found = HashMap::new();
    walk(folder, folder, &mut found);
    found
}

impl Rig {
    /// Signed in, with the first release published.
    async fn new() -> Self {
        let rig = Self::empty().await;
        rig.publish(1, &first_files());
        rig
    }

    async fn empty() -> Self {
        Self::on(Some(Target::Windows)).await
    }

    async fn on(target: Option<Target>) -> Self {
        let state = State {
            players: HashMap::from([(TOKEN.to_string(), "Player One")]),
            suggests: HashMap::from([(TOKEN.to_string(), json!(NICKNAME))]),
            stored: Some(TOKEN.to_string()),
            link_life: 900,
            room: Some(1 << 40),
            ..State::default()
        };
        let dir = Arc::new(temp_folder());
        Self::start_launcher(state, dir, Some(trust(keys())), target).await
    }

    async fn start_launcher(
        state: State,
        dir: Arc<TempDir>,
        keys: Option<TrustRoot>,
        target: Option<Target>,
    ) -> Self {
        let fake = Fake(Arc::new(Shared {
            began: Instant::now(),
            classic_saved: dir.path().join("home/Documents/UnrealTournament/Saved"),
            state: Mutex::new(state),
        }));
        let season = Arc::new(Season::new(fake.clone()));
        let at = |name: &str| dir.path().join(name);
        fs::create_dir_all(at("home")).expect("a folder");
        let place = Place {
            vault: Vault::new(&at("local"), "season"),
            record: at("settings").join("accepted.json"),
            chosen: at("settings").join("install.json"),
            prefs: at("settings").join("prefs.json"),
            usual: Some((at("home"), "Programs".into())),
            profiles: Some(at("profiles")),
            keep_out: vec![at("local"), at("settings"), at("profiles")],
        };
        let rules = Rules {
            keys,
            version: Version::new(2, 0, 1),
            target,
        };
        let downloads = Arc::new(Downloads::new(season, Some(place), rules));
        fake.state().downloads = Arc::downgrade(&downloads);
        let rig = Self {
            fake,
            downloads,
            dir,
            target,
        };
        let season = rig.season();
        if let Some(job) = season.begin_restore() {
            tokio::spawn(season.run(job));
        }
        rig.signed_in().await;
        rig.forget_log();
        rig
    }

    /// The launcher is closed, and later started again.
    async fn restart(self) -> Self {
        let state = std::mem::take(&mut *self.fake.state());
        let (dir, target) = (self.dir.clone(), self.target);
        drop(self);
        Self::start_launcher(state, dir, Some(trust(keys())), target).await
    }

    fn season(&self) -> Arc<Season<Fake>> {
        self.downloads.season.clone()
    }

    async fn signed_in(&self) {
        while self.season().view().phase != ViewPhase::SignedIn {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn publish(&self, sequence: u64, files: &Files) {
        self.publish_document(&document(sequence, files), files);
    }

    fn publish_document(&self, document: &Value, files: &Files) {
        let published = publish(document);
        let mut state = self.fake.state();
        for (_, bytes) in files {
            state
                .objects
                .insert(digest(bytes).to_string(), bytes.clone());
        }
        state.published = Some(published);
    }

    fn say(&self, kind: &'static str, reply: Reply) {
        let mut state = self.fake.state();
        state.say.entry(kind).or_default().push_back(reply);
    }

    fn fault(&self, fault: Fault) {
        self.fake.state().faults.push_back(fault);
    }

    fn hook(&self, at: &'static str, hook: impl FnOnce(&Arc<Downloads<Fake>>) + Send + 'static) {
        let mut state = self.fake.state();
        state.hooks.entry(at).or_default().push_back(Box::new(hook));
    }

    fn view(&self) -> DownloadView {
        self.fake.look();
        self.downloads.view()
    }

    async fn press(&self, job: Option<Job>) -> DownloadView {
        let job = job.expect("the button can be pressed");
        self.downloads.clone().run(job).await;
        self.view()
    }

    async fn check(&self) -> DownloadView {
        self.press(self.downloads.begin_check()).await
    }

    async fn start(&self) -> DownloadView {
        self.press(self.downloads.begin_start()).await
    }

    async fn cancel(&self) -> DownloadView {
        self.press(self.downloads.begin_cancel()).await
    }

    /// Check and download, and expect it to end well.
    async fn complete(&self) {
        assert_eq!(self.check().await.phase, DownloadPhase::Ready);
        let view = self.start().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Verified, None));
    }

    fn forget_log(&self) {
        self.fake.state().log.clear();
    }

    fn log(&self) -> Vec<String> {
        let state = self.fake.state();
        state.log.iter().map(|(what, _)| what.clone()).collect()
    }

    /// The requests that are about files.
    fn transfers(&self) -> Vec<String> {
        let about_files = |what: &String| what.starts_with("link") || what.starts_with("get");
        self.log().into_iter().filter(about_files).collect()
    }

    fn links(&self) -> usize {
        self.log()
            .iter()
            .filter(|what| what.starts_with("link"))
            .count()
    }

    fn vault(&self) -> PathBuf {
        self.dir.path().join("local").join("season")
    }

    fn stored(&self) -> HashMap<String, Vec<u8>> {
        tree(&self.vault())
    }

    fn partial(&self, bytes: &[u8]) -> PathBuf {
        self.vault().join("partial").join(digest(bytes).to_string())
    }

    fn object(&self, bytes: &[u8]) -> PathBuf {
        self.vault().join("objects").join(digest(bytes).to_string())
    }

    /// Every file of `files` is complete.
    fn has_all(&self, files: &Files) -> bool {
        files
            .iter()
            .all(|(_, bytes)| fs::read(self.object(bytes)).is_ok_and(|found| found == *bytes))
    }

    /// The sequence of the last release that was verified.
    fn verified(&self) -> Option<u64> {
        let record = fs::read(self.vault().join("verified.json")).ok()?;
        let record: Value = serde_json::from_slice(&record).expect("JSON");
        let name = record["manifest_sha256"].as_str().expect("a digest");
        for ending in ["json", "json.minisig", "json.slhdsa"] {
            assert!(self
                .vault()
                .join(format!("releases/{name}.{ending}"))
                .exists());
        }
        record["sequence"].as_u64()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let private = [
            TOKEN,
            TOKEN_2,
            SIGNATURE,
            "cloudflarestorage",
            SERVER_TEXT,
            "X-Amz",
            // It is in the sign-in's view, and in the game's environment.
            NICKNAME,
        ];
        let state = self.fake.state();
        for text in &state.views {
            for value in private {
                assert!(!text.contains(value), "{value} was shown: {text}");
            }
        }
        // The page never learns a digest or a place either, but for the folder
        // of the game and the files that are in its way.
        for text in &state.views {
            let mut view: Value = serde_json::from_str(text).expect("JSON");
            let view = view.as_object_mut().expect("an object");
            view.remove("folder");
            view.remove("details");
            view.remove("more");
            let text = &Value::Object(view.clone()).to_string();
            for name in state.objects.keys() {
                assert!(!text.contains(name.as_str()), "{text}");
            }
            assert!(!text.contains(".pak") && !text.contains("local"), "{text}");
        }
        for (name, bytes) in tree(self.dir.path()) {
            // The pretended game files hold nothing, and there is a lot of them.
            if state
                .objects
                .values()
                .any(|object| object.starts_with(&bytes))
            {
                continue;
            }
            for value in private {
                let value = value.as_bytes();
                let found = bytes.windows(value.len()).any(|part| part == value);
                assert!(!found, "{name} holds a private value");
            }
        }
    }
}

fn short(bytes: &[u8]) -> String {
    digest(bytes).to_string()[..8].to_string()
}

// ---- The way it should go ----------------------------------------------------

#[tokio::test(start_paused = true)]
async fn check_download_verify() {
    let rig = Rig::new().await;
    let files = first_files();
    let view = rig.view();
    assert_eq!((view.phase, view.build), (DownloadPhase::Idle, None));
    assert!(view.can_check && !view.can_start && !view.can_pause && !view.can_cancel);

    let view = rig.check().await;
    assert_eq!(view.phase, DownloadPhase::Ready);
    assert_eq!(view.build.as_deref(), Some("s6-test-1"));
    assert_eq!(view.maps.as_deref(), Some("s6-maps-1"));
    assert_eq!(view.total_bytes, size_of(&files));
    assert_eq!((view.need_bytes, view.have_bytes), (view.total_bytes, 0));
    assert!(view.can_check && view.can_start && !view.can_cancel);
    let questions = ["whoami", "manifest", "minisig", "slhdsa"];
    assert_eq!(rig.log(), questions);

    rig.forget_log();
    let view = rig.start().await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Verified, None));
    assert_eq!(
        (view.need_bytes, view.have_bytes),
        (view.total_bytes, view.total_bytes)
    );
    assert!(view.can_check && !view.can_start && !view.can_cancel);

    // Asked again before and after, and one link for each content that has any
    // bytes, right before it is used.
    let log = rig.log();
    assert_eq!(log[..4], questions);
    assert_eq!(log[log.len() - 4..], questions);
    let expected: Vec<_> = [0, 1, 2, 3]
        .iter()
        .enumerate()
        .flat_map(|(n, file)| {
            let name = short(&files[*file].1);
            [format!("link {name}"), format!("get {name} 0 by {}", n + 1)]
        })
        .collect();
    assert_eq!(rig.transfers(), expected);

    assert!(rig.has_all(&files));
    assert_eq!(rig.verified(), Some(1));
    // Five contents, the three signed files and the record. Nothing unfinished.
    assert_eq!(rig.stored().len(), 5 + 3 + 1);
    // Nothing in the download folder has a name from the release.
    assert!(rig.stored().keys().all(|name| !name.contains("pak")));
}

/// Progress was told on the way, in order and not too often.
#[tokio::test(start_paused = true)]
async fn progress_is_shown_while_it_downloads() {
    let rig = Rig::new().await;
    rig.complete().await;
    let views: Vec<Value> = {
        let state = rig.fake.state();
        let parse = |view: &String| serde_json::from_str(view).expect("JSON");
        state.views.iter().map(parse).collect()
    };
    let have: Vec<_> = views
        .iter()
        .filter(|view| view["phase"] == "downloading")
        .map(|view| view["have_bytes"].as_u64().expect("a number"))
        .collect();
    assert!(have.len() > 5 && have.len() < 40, "{}", have.len());
    assert!(have.is_sorted());
    // 64 KiB every 10 ms.
    let speed = views.iter().filter_map(|view| view["speed"].as_u64()).max();
    let real = 64 * 1024 * 100;
    assert!(
        speed.is_some_and(|speed| speed > real / 2 && speed < real * 2),
        "{speed:?}"
    );
    let revisions: Vec<_> = views.iter().map(|view| view["revision"].as_u64()).collect();
    assert!(revisions.is_sorted());
}

/// The point of it all: a small update is a small download.
#[tokio::test(start_paused = true)]
async fn a_second_release_brings_only_what_changed() {
    let rig = Rig::new().await;
    rig.complete().await;
    let (first, second) = (first_files(), second_files());

    rig.publish(2, &second);
    let rig = rig.restart().await;
    let changed = &second[2].1;
    let view = rig.check().await;
    assert_eq!(view.phase, DownloadPhase::Ready);
    assert_eq!(view.build.as_deref(), Some("s6-test-2"));
    assert_eq!(view.need_bytes, changed.len() as u64);
    assert_eq!(view.reused_bytes, view.total_bytes - view.need_bytes);

    rig.forget_log();
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Verified);
    let name = short(changed);
    assert_eq!(
        rig.transfers(),
        [format!("link {name}"), format!("get {name} 0 by 5")]
    );
    assert_eq!(view.have_bytes, changed.len() as u64);
    assert!(rig.has_all(&first) && rig.has_all(&second));
    assert_eq!(rig.verified(), Some(2));

    // The base was not taken on trust: its bytes were read again.
    let scanned = rig.fake.state().views.iter().any(|view| {
        let view: Value = serde_json::from_str(view).expect("JSON");
        view["phase"] == "scanning"
            && view["check_bytes"] == json!(size_of(&second) - changed.len() as u64)
    });
    assert!(scanned);
}

/// Same length, one byte different: only hashing can find that.
#[tokio::test(start_paused = true)]
async fn a_damaged_file_from_before_is_fetched_again() {
    let rig = Rig::new().await;
    rig.complete().await;
    let files = first_files();
    let base = rig.object(&files[1].1);
    let mut damaged = files[1].1.clone();
    damaged[4 * MIB] ^= 1;
    fs::write(&base, &damaged).expect("written");

    let rig = rig.restart().await;
    // By name and length all of it is there. Nothing is called verified yet.
    let view = rig.check().await;
    assert_eq!((view.phase, view.need_bytes), (DownloadPhase::Ready, 0));
    rig.forget_log();
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Verified);
    assert_eq!(view.need_bytes, files[1].1.len() as u64);
    assert_eq!(rig.links(), 1);
    assert!(rig.has_all(&files));
}

/// The launcher is closed in the middle of a file. The next run asks for the
/// rest of it, with a link of its own.
#[tokio::test(start_paused = true)]
async fn a_download_goes_on_after_a_restart() {
    let rig = Rig::new().await;
    let files = first_files();
    rig.check().await;
    rig.fake
        .state()
        .faults
        .extend([Fault::Cut(300 * KIB), Fault::Hang(3 * MIB)]);
    // The first file's transfer "breaks" once it is complete, which is no loss.
    rig.hook("hang", |downloads| downloads.pause());
    let view = rig.start().await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Paused, None));
    let kept = fs::read(rig.partial(&files[1].1)).expect("a part");
    assert!(kept.len() >= 2 * MIB && kept[..] == files[1].1[..kept.len()]);
    assert_eq!(rig.verified(), None);
    let links = rig.fake.state().links.len();

    let rig = rig.restart().await;
    let view = rig.check().await;
    assert_eq!(view.phase, DownloadPhase::Ready);
    assert_eq!(view.have_bytes, kept.len() as u64);
    assert_eq!(view.reused_bytes, 300 * 1024);
    assert!(view.can_start && view.can_cancel);
    rig.forget_log();
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Verified);
    let name = short(&files[1].1);
    assert_eq!(
        rig.transfers()[..2],
        [
            format!("link {name}"),
            format!("get {name} {} by {}", kept.len(), links + 1)
        ]
    );
    assert!(rig.has_all(&files));
}

// ---- A connection that breaks -------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_broken_transfer_goes_on_where_it_ended() {
    let rig = Rig::new().await;
    let files = first_files();
    rig.check().await;
    rig.forget_log();
    // The first file, in five requests.
    rig.fake.state().faults.extend([
        Fault::Lost,
        Fault::Cut(100 * KIB),
        Fault::Short(50 * KIB),
        Fault::Stall(0),
    ]);
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Verified);
    let name = short(&files[0].1);
    let at = |from: usize| format!("get {name} {from} by 1");
    // One link did for all of them.
    assert_eq!(
        rig.transfers()[..6],
        [
            format!("link {name}"),
            at(0),
            at(0),
            at(100 * KIB),
            at(150 * KIB),
            at(150 * KIB)
        ]
    );
    assert!(rig.has_all(&files));
}

#[tokio::test(start_paused = true)]
async fn it_gives_up_after_five_problems_and_can_go_on_later() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.fake.state().faults.extend([Fault::Lost; 5]);
    let began = rig.fake.time();
    let view = rig.start().await;
    let problem = (DownloadPhase::Paused, Some(Notice::Unavailable));
    assert_eq!((view.phase, view.notice), problem);
    // One, two, four and eight seconds in between.
    assert_eq!((rig.fake.time() - began).as_secs(), 15);
    assert!(view.can_start && view.hold_seconds.is_none());
    assert_eq!(rig.season().view().phase, ViewPhase::SignedIn);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
}

/// Getting further counts. The same megabytes over and over do not.
#[tokio::test(start_paused = true)]
async fn only_real_progress_buys_more_tries() {
    let rig = Rig::empty().await;
    let files: Files = vec![(BASE, content(9, 60 * MIB))];
    rig.publish(1, &files);
    rig.check().await;
    // Six cuts, each nine megabytes further.
    let cuts = [Fault::Cut(9 * MIB); 6];
    rig.fake.state().faults.extend(cuts);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);

    // A server that starts over each time, and never gets further.
    let files: Files = vec![(BASE, content(10, 60 * MIB))];
    rig.publish(2, &files);
    rig.check().await;
    rig.forget_log();
    let again = [Fault::Again(9 * MIB); 20];
    rig.fake.state().faults.extend(again);
    let view = rig.start().await;
    let problem = (DownloadPhase::Paused, Some(Notice::Unavailable));
    assert_eq!((view.phase, view.notice), problem);
    // The first one counted.
    assert_eq!((rig.links(), rig.transfers().len()), (1, 1 + 5));
}

#[tokio::test(start_paused = true)]
async fn a_link_that_ran_out_is_replaced_and_never_reused() {
    let rig = Rig::new().await;
    let name = short(&first_files()[0].1);
    // It says so itself: half of 40 seconds are over after the stall.
    rig.fake.state().link_life = 40;
    rig.check().await;
    rig.forget_log();
    rig.fault(Fault::Stall(64 * KIB));
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    assert_eq!(
        rig.transfers()[..4],
        [
            format!("link {name}"),
            format!("get {name} 0 by 1"),
            format!("link {name}"),
            format!("get {name} 65536 by 2")
        ]
    );

    // It says fifteen minutes, but is refused after ten seconds.
    let rig = Rig::new().await;
    {
        let mut state = rig.fake.state();
        (state.link_life, state.link_says) = (10, Some(900));
    }
    rig.check().await;
    rig.forget_log();
    rig.fault(Fault::Stall(64 * KIB));
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    assert_eq!(
        rig.transfers()[..5],
        [
            format!("link {name}"),
            format!("get {name} 0 by 1"),
            format!("get {name} 65536 by 1"),
            format!("link {name}"),
            format!("get {name} 65536 by 2")
        ]
    );
}

/// After a sleep the link and the session are measured by the PC's clock.
#[tokio::test(start_paused = true)]
async fn a_link_is_too_old_after_the_pc_slept() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.forget_log();
    rig.fault(Fault::Cut(64 * KIB));
    let fake = rig.fake.clone();
    rig.hook("piece", move |_| {
        fake.state().slept = TimeDelta::hours(1);
    });
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    let name = short(&first_files()[0].1);
    assert_eq!(
        rig.transfers()[2..4],
        [format!("link {name}"), format!("get {name} 65536 by 2")]
    );
}

/// The storage saying no is about the link. It never signs the player out, and
/// it is not asked forever.
#[tokio::test(start_paused = true)]
async fn a_refusing_storage_is_not_a_refused_session() {
    for status in [400, 401, 403] {
        let rig = Rig::new().await;
        rig.check().await;
        rig.forget_log();
        rig.fake.state().faults.extend([Fault::Status(status); 5]);
        let view = rig.start().await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Paused, Some(Notice::Refused))
        );
        // A new link each time.
        assert_eq!((rig.links(), rig.transfers().len()), (5, 10));
        assert_eq!(rig.season().view().phase, ViewPhase::SignedIn);
        assert_eq!(rig.fake.state().stored.as_deref(), Some(TOKEN));
        assert!(rig.stored().values().all(Vec::is_empty));
        assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    }
}

#[tokio::test(start_paused = true)]
async fn what_the_storage_may_not_answer() {
    for (fault, notice, gets) in [
        (Fault::Status(404), Notice::Missing, 1),
        // A redirect is an answer like any other, and leads nowhere.
        (Fault::Status(302), Notice::BadReply, 1),
        (Fault::Status(307), Notice::BadReply, 1),
        (Fault::Status(204), Notice::BadReply, 1),
        (Fault::Status(416), Notice::BadReply, 1),
        (Fault::Encoded, Notice::BadReply, 1),
        (Fault::TooLong, Notice::BadReply, 1),
        (Fault::Range("bytes 0-307199/307200"), Notice::BadReply, 1),
        (Fault::Status(500), Notice::Unavailable, 5),
        (Fault::Status(503), Notice::Unavailable, 5),
        (Fault::Status(429), Notice::RateLimited, 5),
    ] {
        let rig = Rig::new().await;
        rig.check().await;
        rig.forget_log();
        rig.fake.state().faults.extend([fault; 5]);
        let view = rig.start().await;
        let ended = (view.phase, view.notice);
        assert_eq!(ended, (DownloadPhase::Paused, Some(notice)), "{fault:?}");
        assert_eq!(
            (rig.links(), rig.transfers().len()),
            (1, 1 + gets),
            "{fault:?}"
        );
        // Not a byte of it was kept.
        assert!(rig.stored().values().all(Vec::is_empty), "{fault:?}");
    }
}

/// What can go wrong with the rest of a file. The part that is here is never
/// added to; the file starts again from nothing, once.
#[tokio::test(start_paused = true)]
async fn a_rest_that_does_not_fit_starts_the_file_again() {
    let files = first_files();
    let name = short(&files[0].1);
    for fault in [
        Fault::Everything,
        Fault::Status(416),
        Fault::Encoded,
        Fault::Range("bytes 0-307199/307200"),
        Fault::Range("bytes 102400-307198/307200"),
        Fault::Range("bytes 102400-307199/307201"),
        Fault::Range("bytes 102399-307199/307200"),
        Fault::Range("bytes 102400-307199/*"),
        Fault::Range("nonsense"),
        // The right range, and wrong bytes.
        Fault::Wrong,
    ] {
        let rig = Rig::new().await;
        rig.check().await;
        rig.forget_log();
        rig.fake
            .state()
            .faults
            .extend([Fault::Cut(100 * KIB), fault]);
        assert_eq!(
            rig.start().await.phase,
            DownloadPhase::Verified,
            "{fault:?}"
        );
        let gets: Vec<_> = rig
            .transfers()
            .into_iter()
            .filter(|what| what.starts_with(&format!("get {name}")))
            .collect();
        let mut expected = vec![0, 100 * KIB];
        if !matches!(fault, Fault::Everything) {
            expected.push(0);
        }
        let expected: Vec<_> = expected
            .iter()
            .map(|from| format!("get {name} {from} by 1"))
            .collect();
        assert_eq!(gets, expected, "{fault:?}");
        assert!(rig.has_all(&files));
    }
}

#[tokio::test(start_paused = true)]
async fn a_file_that_is_wrong_twice_is_not_kept() {
    let rig = Rig::new().await;
    let files = first_files();
    rig.check().await;
    rig.fake.state().faults.extend([Fault::Wrong, Fault::Wrong]);
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Paused, Some(Notice::Corrupt))
    );
    assert!(!rig.object(&files[0].1).exists());
    assert_eq!(rig.verified(), None);
    // Once is an accident.
    rig.fault(Fault::Wrong);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    assert!(rig.has_all(&files));
}

/// Whatever lies in a partial file is only believed once it was hashed.
#[tokio::test(start_paused = true)]
async fn a_partial_file_is_checked_like_any_other() {
    let files = first_files();
    let (exe, name) = (&files[0].1, short(&files[0].1));
    let mut damaged = exe.clone();
    damaged[5] ^= 1;
    let oversized = [exe.as_slice(), b"more"].concat();
    let from_zero = vec![format!("get {name} 0 by 1")];
    for (left, gets) in [
        // Complete, but the launcher was closed before it was checked.
        (exe.clone(), vec![]),
        (damaged.clone(), from_zero.clone()),
        (oversized, from_zero.clone()),
        // Damaged in the part that is here: found at the end.
        (
            damaged[..200 * KIB].to_vec(),
            [vec![format!("get {name} 204800 by 1")], from_zero.clone()].concat(),
        ),
    ] {
        let rig = Rig::new().await;
        fs::create_dir_all(rig.vault().join("partial")).expect("a folder");
        fs::write(rig.partial(exe), &left).expect("written");
        let checked = rig.check().await;
        if left.len() > exe.len() {
            assert_eq!(checked.have_bytes, 0, "oversized partial cannot be reused");
        }
        rig.forget_log();
        assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
        let of_exe = |what: &String| what.starts_with(&format!("get {name}"));
        let found: Vec<_> = rig.transfers().into_iter().filter(of_exe).collect();
        assert_eq!(found, gets, "{}", left.len());
        assert!(rig.has_all(&files));
    }
}

// ---- A server that is busy ----------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_busy_server_is_left_alone_as_long_as_it_asks() {
    for (reply, waits) in [
        (after(429, 7), 7),
        (after(503, 9), 9),
        (after(403, 11), 11),
        // Its limiter answers with a plain page and no time.
        (page(403), 60),
        (page(429), 60),
        (page(502), 1),
        (None, 1),
    ] {
        for kind in ["whoami", "manifest", "minisig", "slhdsa", "link"] {
            let rig = Rig::new().await;
            rig.check().await;
            rig.forget_log();
            rig.say(kind, reply.clone());
            assert_eq!(rig.start().await.phase, DownloadPhase::Verified, "{kind}");
            let state = rig.fake.state();
            let mut asked = state.log.iter().filter(|(what, _)| what.starts_with(kind));
            let (first, second) = (asked.next(), asked.next());
            let (Some((_, first)), Some((_, second))) = (first, second) else {
                panic!("asked once only")
            };
            let time = (*second - *first).as_millis();
            assert!(
                time >= waits * 1000 && time < waits * 1000 + 100,
                "{kind} {time}"
            );
            drop(state);
            assert_eq!(rig.season().view().phase, ViewPhase::SignedIn);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn review_pausing_does_not_forget_a_server_wait() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.say("whoami", after(429, 60));
    let downloads = rig.downloads.clone();
    let pause = async move {
        tokio::time::sleep(secs(1)).await;
        assert!(downloads.view().wait_seconds.is_some());
        downloads.pause();
    };
    let (view, ()) = tokio::join!(rig.start(), pause);
    assert_eq!(view.phase, DownloadPhase::Paused);
    assert!(!view.can_start && !view.can_check);
    assert!(rig.downloads.begin_start().is_none());
    assert!(rig.downloads.begin_check().is_none());
    tokio::time::sleep(secs(60)).await;
    assert!(rig.view().can_start);
}

#[tokio::test(start_paused = true)]
async fn review_a_short_hold_keeps_the_page_ticking() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.say("whoami", after(429, 180));
    let view = rig.start().await;
    assert_eq!(view.hold_seconds, Some(180));
    tokio::time::advance(secs(180) - Duration::from_micros(100)).await;
    let view = rig.view();
    assert!(!view.can_start);
    assert_eq!(view.hold_seconds, Some(1));
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(rig.view().can_start);
}

/// A long wait is not sat out: the job ends, and no button works before.
#[tokio::test(start_paused = true)]
async fn a_long_wait_stops_the_download_and_holds_the_buttons() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.say("link", after(429, 600));
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Paused, Some(Notice::RateLimited))
    );
    assert_eq!(view.hold_seconds, Some(600));
    assert!(!view.can_start && !view.can_check);
    assert!(rig.downloads.begin_start().is_none() && rig.downloads.begin_check().is_none());
    assert_eq!(rig.links(), 1);
    tokio::time::sleep(secs(601)).await;
    assert_eq!(rig.view().hold_seconds, None);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
}

/// Many small files: never more links in a minute than the server allows.
#[tokio::test(start_paused = true)]
async fn links_are_asked_for_at_a_polite_pace() {
    const NAMES: [&str; 2] = ["Content/a", "Content/b"];
    let rig = Rig::empty().await;
    let files: Files = (0..250u64)
        .map(|n| (NAMES[0], n.to_le_bytes().to_vec()))
        .collect();
    let mut document = document(1, &files);
    for n in 0..files.len() {
        document["files"][n]["path"] = json!(format!("{}{n}", NAMES[1]));
    }
    rig.publish_document(&document, &files);
    rig.complete().await;
    let state = rig.fake.state();
    let links: Vec<_> = state
        .log
        .iter()
        .filter(|(what, _)| what.starts_with("link"))
        .map(|(_, time)| *time)
        .collect();
    assert_eq!(links.len(), 250);
    assert!(links
        .windows(101)
        .all(|some| some[100] - some[0] >= secs(60)));
    // And no slower than it has to be.
    assert!(links[249] - links[0] < secs(150));
}

// ---- Who is asking ---------------------------------------------------------------

/// `401` from ut4stats ends the session, wherever it comes from.
#[tokio::test(start_paused = true)]
async fn a_refused_session_is_signed_out() {
    for kind in ["whoami", "manifest", "minisig", "slhdsa", "link"] {
        let rig = Rig::new().await;
        rig.check().await;
        rig.say(kind, answer(401, &json!({ "error": SERVER_TEXT })));
        let view = rig.start().await;
        assert_eq!(
            (view.phase, view.build),
            (DownloadPhase::Locked, None),
            "{kind}"
        );
        assert!(!view.can_check && !view.can_start && !view.can_pause && !view.can_cancel);
        let access = rig.season().view();
        assert_eq!(access.phase, ViewPhase::Idle);
        assert_eq!(access.notice, Some(access::Notice::SessionEnded));
        assert_eq!(rig.fake.state().stored, None);
        assert!(rig.downloads.begin_check().is_none());
    }
}

fn sign_out(downloads: &Arc<Downloads<Fake>>) {
    let season = downloads.season.clone();
    let job = season.begin_sign_out().expect("signed in");
    tokio::spawn(season.run(job));
}

/// Signing out ends the work at any point, and answers at once.
#[tokio::test(start_paused = true)]
async fn signing_out_stops_everything() {
    for at in [
        "whoami", "manifest", "slhdsa", "link", "get", "piece", "hang",
    ] {
        let rig = Rig::new().await;
        rig.check().await;
        rig.fault(Fault::Hang(200 * KIB));
        rig.hook(at, sign_out);
        rig.forget_log();
        let began = rig.fake.time();
        let view = rig.start().await;
        assert_eq!(
            (view.phase, view.build),
            (DownloadPhase::Locked, None),
            "{at}"
        );
        assert!(rig.fake.time() - began < secs(1), "{at}");
        // Nothing was asked for after that, except to sign out.
        let log = rig.log();
        let end = log
            .iter()
            .position(|what| what == "logout")
            .unwrap_or(log.len());
        assert!(log.len() <= end + 1, "{at}: {log:?}");
        tokio::time::sleep(secs(60)).await;
        assert_eq!(rig.fake.state().stored, None);
        assert_eq!(rig.verified(), None);
        // The folder is free again.
        let vault = Vault::new(&rig.dir.path().join("local"), "season");
        assert!(vault.open().is_ok(), "{at}");
    }
}

/// The last moment there is: all files are here, the release is not verified
/// yet. A session that ends then still counts.
#[tokio::test(start_paused = true)]
async fn a_session_that_ends_at_the_end_verifies_nothing() {
    let rig = Rig::new().await;
    rig.check().await;
    // The questions before the download, and those after it.
    rig.hook("slhdsa", |_| {});
    rig.hook("slhdsa", sign_out);
    assert_eq!(rig.start().await.phase, DownloadPhase::Locked);
    assert!(rig.has_all(&first_files()));
    assert_eq!(rig.verified(), None);
}

#[tokio::test(start_paused = true)]
async fn review_disappearing_files_never_earn_a_verified_receipt() {
    for index in [0, 5] {
        let rig = Rig::new().await;
        rig.check().await;
        let path = rig.object(&first_files()[index].1);
        rig.hook("slhdsa", |_| {});
        rig.hook("slhdsa", move |_| fs::remove_file(path).expect("removed"));
        let view = rig.start().await;
        assert_ne!(view.phase, DownloadPhase::Verified);
        assert!(view.can_start);
        assert_eq!(rig.verified(), None);
        assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
        assert!(rig.has_all(&first_files()));
    }
}

async fn short_release() -> Rig {
    let rig = Rig::empty().await;
    let files = first_files();
    let mut release = document(1, &files);
    release["expires_at"] = json!("2027-01-10T00:01:00Z");
    rig.publish_document(&release, &files);
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
    rig
}

#[tokio::test(start_paused = true)]
async fn review_manifest_expiry_stops_even_a_silent_transfer() {
    let rig = short_release().await;
    rig.fault(Fault::Hang(200 * KIB));
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::Expired));
    assert!(rig.fake.time() < secs(61));
    assert!(view.can_check && !view.can_start);
    assert_eq!(rig.season().view().phase, ViewPhase::SignedIn);
    assert_eq!(rig.verified(), None);
}

#[tokio::test(start_paused = true)]
async fn review_manifest_expiry_after_sleep_stops_before_the_next_object() {
    let rig = short_release().await;
    let fake = rig.fake.clone();
    rig.hook("piece", move |_| fake.state().slept = TimeDelta::minutes(2));
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::Expired));
    assert_eq!(rig.links(), 1);
    assert_eq!(rig.season().view().phase, ViewPhase::SignedIn);
    assert_eq!(rig.verified(), None);
}

#[tokio::test(start_paused = true)]
async fn review_an_expired_verified_build_is_no_longer_current() {
    let rig = short_release().await;
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    rig.fake.state().slept = TimeDelta::minutes(2);
    let view = rig.view();
    assert_eq!(view.notice, Some(Notice::Expired));
    assert_eq!(view.phase, DownloadPhase::Idle);
    assert!(view.can_check && !view.can_start);
    assert_eq!(rig.season().view().phase, ViewPhase::SignedIn);
    rig.publish(2, &second_files());
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
}

/// Another account signs in while the first one's download waits. What the
/// first one's server says then is nobody's business any more.
#[tokio::test(start_paused = true)]
async fn a_late_answer_does_not_touch_the_next_player() {
    let rig = Rig::new().await;
    rig.check().await;
    let old = rig.season().session().expect("signed in").number;
    rig.fake
        .state()
        .players
        .insert(TOKEN_2.into(), "Player Two");
    rig.fake.state().issue = Some(TOKEN_2);
    rig.fault(Fault::Hang(200 * KIB));
    rig.hook("hang", |downloads| {
        let season = downloads.season.clone();
        let job = season.begin_sign_out().expect("signed in");
        tokio::spawn(async move {
            season.clone().run(job).await;
            let job = season.begin_sign_in().expect("signed out");
            season.run(job).await;
        });
    });
    rig.start().await;
    rig.signed_in().await;
    assert_eq!(rig.season().view().name.as_deref(), Some("Player Two"));

    // The first player's `401` arrives now.
    rig.season().refuse(old).await;
    assert_eq!(rig.season().view().name.as_deref(), Some("Player Two"));
    assert_eq!(rig.fake.state().stored.as_deref(), Some(TOKEN_2));

    // Nothing of the first player's view is left, and everything works.
    let view = rig.view();
    assert_eq!((view.phase, view.build), (DownloadPhase::Idle, None));
    rig.complete().await;
}

/// A job that was replaced can't change the state of its successor.
#[tokio::test(start_paused = true)]
async fn an_old_job_changes_nothing() {
    let rig = Rig::new().await;
    rig.check().await;
    let old = rig.downloads.begin_start().expect("ready");
    rig.downloads.pause();
    let revision = rig.view().revision;
    rig.forget_log();
    // It only starts to run now.
    rig.downloads.clone().run(old).await;
    let view = rig.view();
    assert_eq!(
        (view.phase, view.revision),
        (DownloadPhase::Paused, revision)
    );
    assert!(rig.log().is_empty());
}

/// The last thing between an old job and the state. On another thread it may
/// already be past every wait that would have stopped it.
#[tokio::test(start_paused = true)]
async fn a_step_needs_its_own_job_and_its_own_session() {
    let rig = Rig::new().await;
    rig.check().await;
    let Some(Job::Fetch(first)) = rig.downloads.begin_start() else {
        panic!("ready")
    };
    let verified = |ticket| {
        rig.downloads
            .step(ticket, |inner| inner.enter(Stage::Verified))
    };
    rig.downloads.pause();
    assert_eq!(verified(&first), Err(End::Stopped));
    assert_eq!(rig.downloads.current(&first), Err(End::Stopped));
    assert_eq!(rig.downloads.player_name(&first), Err(End::Stopped));
    assert_eq!(rig.view().phase, DownloadPhase::Paused);

    let Some(Job::Fetch(second)) = rig.downloads.begin_start() else {
        panic!("paused")
    };
    assert_eq!(rig.downloads.current(&second), Ok(()));
    let name = PlayerName::parse(NICKNAME);
    assert_eq!(rig.downloads.player_name(&second), Ok(name));
    sign_out(&rig.downloads);
    // Nobody has looked at the downloads since: the job is still the latest.
    assert_eq!(verified(&second), Err(End::Stopped));
    assert_eq!(rig.downloads.player_name(&second), Err(End::Stopped));
    assert_eq!(rig.downloads.current(&second), Err(End::Stopped));
    assert_eq!(rig.view().phase, DownloadPhase::Locked);
}

/// The server's time limit, with nothing else happening: the transfer hangs.
#[tokio::test(start_paused = true)]
async fn a_session_that_runs_out_stops_a_silent_transfer() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.fault(Fault::Hang(200 * KIB));
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Locked);
    let time = rig.fake.time().as_secs();
    assert!((8 * HOUR..8 * HOUR + 31).contains(&time), "{time}");
}

/// The PC sleeps past the end of the session. The next piece to arrive is not
/// used any more.
#[tokio::test(start_paused = true)]
async fn a_session_that_ran_out_in_a_sleep_is_over_at_once() {
    let rig = Rig::new().await;
    rig.check().await;
    let fake = rig.fake.clone();
    rig.hook("piece", move |_| {
        fake.state().slept = TimeDelta::hours(9);
    });
    let began = rig.fake.time();
    assert_eq!(rig.start().await.phase, DownloadPhase::Locked);
    assert!(rig.fake.time() - began < secs(1));
    assert!(rig.stored().values().all(Vec::is_empty));
}

/// Without a verified session there is nothing to see and nothing to press.
#[tokio::test(start_paused = true)]
async fn a_saved_session_alone_shows_nothing() {
    let rig = Rig::new().await;
    rig.complete().await;
    sign_out(&rig.downloads);
    tokio::time::sleep(secs(1)).await;
    let view = rig.view();
    assert_eq!(view.phase, DownloadPhase::Locked);
    let empty = json!({
        "revision": view.revision, "phase": "locked", "build": null, "maps": null,
        "total_bytes": 0, "reused_bytes": 0, "need_bytes": 0, "have_bytes": 0,
        "checked_bytes": 0, "check_bytes": 0, "speed": null, "notice": null, "trouble": false,
        "wait_seconds": null, "short_bytes": 0, "hold_seconds": null, "can_check": false,
        "can_start": false, "can_pause": false, "can_cancel": false,
        "details": [], "more": [], "platform": null, "installable": false, "unpacked_bytes": 0,
        "folder": null, "folder_notice": null, "room_bytes": 0, "free_bytes": null,
        "elsewhere_bytes": 0, "installed": null, "can_choose": false, "can_repair": false,
        "can_play": false, "renderer": null, "can_set_renderer": false, "import": null,
        "patch": false, "asks": false,
    });
    assert_eq!(serde_json::to_value(&view).expect("JSON"), empty);
    assert!(rig.downloads.begin_check().is_none() && rig.downloads.begin_start().is_none());
    // The files stay for the next time.
    assert!(rig.has_all(&first_files()));
}

// ---- The buttons -------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_second_click_does_nothing() {
    let rig = Rig::new().await;
    let first = rig.downloads.begin_check();
    assert!(rig.downloads.begin_check().is_none());
    assert!(rig.downloads.begin_start().is_none());
    rig.press(first).await;
    let first = rig.downloads.begin_start();
    assert!(rig.downloads.begin_start().is_none());
    assert!(rig.downloads.begin_check().is_none());
    rig.hook("piece", |downloads| {
        assert!(downloads.begin_start().is_none());
        assert!(downloads.begin_check().is_none());
    });
    assert_eq!(rig.press(first).await.phase, DownloadPhase::Verified);
    assert_eq!(rig.links(), 4);
}

#[tokio::test(start_paused = true)]
async fn review_pause_keeps_the_bytes_shown_even_below_one_buffer() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.fault(Fault::Hang(100 * KIB));
    rig.hook("hang", |downloads| downloads.pause());
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Paused);
    assert_eq!(view.have_bytes, 100 * KIB as u64);
    let bytes = &first_files()[0].1;
    let partial = fs::read(rig.partial(bytes)).expect("partial");
    assert_eq!(partial.len(), 100 * KIB);
    assert!(partial == bytes[..100 * KIB]);
    rig.forget_log();
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    assert!(rig.transfers()[1].starts_with(&format!("get {} 102400 ", short(bytes))));
}

#[tokio::test(start_paused = true)]
async fn pause_and_go_on() {
    let rig = Rig::new().await;
    let files = first_files();
    rig.check().await;
    rig.fake
        .state()
        .faults
        .extend([Fault::Cut(300 * KIB), Fault::Hang(2 * MIB)]);
    rig.hook("hang", |downloads| {
        assert!(downloads.view().can_pause);
        downloads.pause();
        // Told at once, before the work has noticed.
        let view = downloads.view();
        assert_eq!(view.phase, DownloadPhase::Paused);
        assert!(view.can_start && view.can_cancel && !view.can_pause);
    });
    rig.start().await;
    rig.forget_log();
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    // Access and the release were asked for again, and the file went on.
    assert_eq!(rig.log()[..4], ["whoami", "manifest", "minisig", "slhdsa"]);
    let name = short(&files[1].1);
    assert!(rig.transfers()[1].starts_with(&format!("get {name} 2097152")));
}

/// Pause, resume and pause again while the first job is still putting its file
/// down: one job at a time, and the last click wins.
#[tokio::test(start_paused = true)]
async fn quick_clicks_never_run_two_downloads() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.hook("piece", |downloads| {
        downloads.pause();
        for _ in 0..3 {
            let job = downloads.begin_start().expect("paused");
            tokio::spawn(downloads.clone().run(job));
            downloads.pause();
        }
        let job = downloads.begin_start().expect("paused");
        tokio::spawn(downloads.clone().run(job));
    });
    rig.start().await;
    while rig.view().can_pause {
        tokio::time::sleep(secs(1)).await;
    }
    let view = rig.view();
    assert_eq!((view.phase, view.notice), (DownloadPhase::Verified, None));
    // The first link was used, and then one for each file.
    assert_eq!(rig.links(), 5);
    assert!(rig.has_all(&first_files()));
}

#[tokio::test(start_paused = true)]
async fn cancel_removes_what_is_unfinished_and_nothing_else() {
    let rig = Rig::new().await;
    let files = first_files();
    rig.check().await;
    rig.fake
        .state()
        .faults
        .extend([Fault::Cut(300 * KIB), Fault::Hang(2 * MIB)]);
    rig.hook("hang", |downloads| downloads.pause());
    assert_eq!(rig.start().await.phase, DownloadPhase::Paused);
    let view = rig.cancel().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Ready, Some(Notice::Cancelled))
    );
    assert_eq!((view.have_bytes, view.reused_bytes), (0, 300 * 1024));
    assert!(!view.can_cancel && view.can_start);
    assert!(!rig.partial(&files[1].1).exists());
    assert!(rig.object(&files[0].1).exists());

    // In the middle of a transfer too.
    rig.fault(Fault::Hang(2 * MIB));
    rig.hook("hang", |downloads| {
        let job = downloads.begin_cancel().expect("running");
        assert_eq!(downloads.view().phase, DownloadPhase::Clearing);
        tokio::spawn(downloads.clone().run(job));
    });
    rig.start().await;
    while rig.view().phase == DownloadPhase::Clearing {
        tokio::time::sleep(secs(1)).await;
    }
    assert_eq!(rig.view().notice, Some(Notice::Cancelled));
    assert!(!rig.partial(&files[1].1).exists());
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
}

#[tokio::test(start_paused = true)]
async fn a_check_can_be_cancelled() {
    let rig = Rig::new().await;
    rig.hook("manifest", |downloads| {
        assert!(downloads.view().can_cancel);
        // Nothing to remove, so no work either.
        assert!(downloads.begin_cancel().is_none());
        assert_eq!(downloads.view().phase, DownloadPhase::Idle);
    });
    let view = rig.check().await;
    assert_eq!((view.phase, view.build), (DownloadPhase::Idle, None));
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
}

/// Checking again after a finished download keeps saying that it is finished,
/// until something is missing or something new is out.
#[tokio::test(start_paused = true)]
async fn a_verified_release_stays_verified_while_it_is_the_newest() {
    let rig = Rig::new().await;
    rig.complete().await;
    assert_eq!(rig.check().await.phase, DownloadPhase::Verified);
    rig.fake
        .state()
        .say
        .entry("whoami")
        .or_default()
        .extend([None, None, None, None, None]);
    let view = rig.check().await;
    let problem = (DownloadPhase::Verified, Some(Notice::Unavailable));
    assert_eq!((view.phase, view.notice), problem);
    fs::remove_file(rig.object(&first_files()[1].1)).expect("removed");
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    rig.publish(2, &second_files());
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
}

// ---- What is published -----------------------------------------------------------

/// Every way a release is not one, and that nothing is asked for then.
#[tokio::test(start_paused = true)]
async fn only_a_signed_release_for_this_season_is_shown() {
    let files = first_files();
    let good = document(5, &files);
    let with = |field: &str, value: Value| {
        let mut document = good.clone();
        document[field] = value;
        publish(&document)
    };
    let whole = publish(&good);
    let foreign = sign(&good, &fresh_keys());
    let other = publish(&document(6, &files));
    let mut bad_path = good.clone();
    bad_path["files"][0]["path"] = json!("../outside.exe");
    let cases = [
        ("nothing", None, Notice::Unpublished),
        (
            "no minisign",
            Some(Published {
                minisig: None,
                ..whole.clone()
            }),
            Notice::Incomplete,
        ),
        (
            "no SLH-DSA",
            Some(Published {
                slh_dsa: None,
                ..whole.clone()
            }),
            Notice::Incomplete,
        ),
        ("other keys", Some(foreign.clone()), Notice::Unverified),
        (
            "another minisign key",
            Some(Published {
                minisig: foreign.minisig,
                ..whole.clone()
            }),
            Notice::Unverified,
        ),
        (
            "another SLH-DSA key",
            Some(Published {
                slh_dsa: foreign.slh_dsa,
                ..whole.clone()
            }),
            Notice::Unverified,
        ),
        (
            "another release's bytes",
            Some(Published {
                manifest: other.manifest,
                ..whole.clone()
            }),
            Notice::Unverified,
        ),
        (
            "an empty signature",
            Some(Published {
                slh_dsa: Some(Vec::new()),
                ..whole.clone()
            }),
            Notice::Unverified,
        ),
        (
            "a signature that is not text",
            Some(Published {
                minisig: Some(vec![0xff; 9]),
                ..whole.clone()
            }),
            Notice::Unverified,
        ),
        (
            "another channel",
            Some(with("channel", json!("elim-s7"))),
            Notice::Unverified,
        ),
        (
            "another purpose",
            Some(with("purpose", json!("launcher"))),
            Notice::Unverified,
        ),
        (
            "a path outside",
            Some(publish(&bad_path)),
            Notice::Unverified,
        ),
        (
            "run out",
            Some(with("expires_at", json!("2027-01-09T00:00:00Z"))),
            Notice::Expired,
        ),
        (
            "a newer launcher",
            Some(with("min_launcher_version", json!("2.0.2"))),
            Notice::LauncherTooOld,
        ),
        (
            "a newer format",
            Some(with("schema_version", json!(4))),
            Notice::LauncherTooOld,
        ),
    ];
    let rig = Rig::empty().await;
    for (what, published, notice) in cases {
        rig.fake.state().published = published;
        let view = rig.check().await;
        let shown = (view.phase, view.build, view.notice);
        assert_eq!(shown, (DownloadPhase::Idle, None, Some(notice)), "{what}");
        assert!(view.can_check && !view.can_start, "{what}");
        assert!(rig.downloads.begin_start().is_none(), "{what}");
        // None of them counts as accepted.
        assert!(
            !rig.dir.path().join("settings/accepted.json").exists(),
            "{what}"
        );
        assert!(rig.stored().is_empty(), "{what}");
    }
    assert_eq!(rig.links(), 0);
    rig.publish(1, &files);
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
}

/// The newest release ever accepted is remembered by its number and bytes.
#[tokio::test(start_paused = true)]
async fn an_older_release_is_refused_for_good() {
    let files = first_files();
    let rig = Rig::empty().await;
    let older = publish(&document(4, &files));
    let newer = publish(&document(5, &files));
    let mut twin = document(5, &files);
    twin["build_id"] = json!("s6-test-5b");
    let twin = publish(&twin);
    let set = |rig: &Rig, published: &Published| {
        rig.fake.state().published = Some(published.clone());
    };

    set(&rig, &newer);
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
    for refused in [&older, &twin] {
        set(&rig, refused);
        let view = rig.check().await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Idle, Some(Notice::RolledBack))
        );
    }
    // It outlives the session and the launcher.
    sign_out(&rig.downloads);
    tokio::time::sleep(secs(1)).await;
    rig.fake.state().players.insert(TOKEN.into(), "Player One");
    rig.fake.state().stored = Some(TOKEN.into());
    let rig = rig.restart().await;
    set(&rig, &older);
    assert_eq!(rig.check().await.notice, Some(Notice::RolledBack));
    // The same bytes are fine as often as one likes.
    set(&rig, &newer);
    assert_eq!(rig.check().await.phase, DownloadPhase::Ready);

    // A record that can't be read could hide that, so nothing is accepted.
    let record = rig.dir.path().join("settings/accepted.json");
    for damaged in [&b"{"[..], b"", b"{\"sequence\":5}"] {
        fs::write(&record, damaged).expect("written");
        assert_eq!(rig.check().await.notice, Some(Notice::Record));
        assert_eq!(fs::read(&record).expect("there"), damaged);
    }
}

#[tokio::test(start_paused = true)]
async fn a_build_without_the_keys_downloads_nothing() {
    let dir = Arc::new(temp_folder());
    let state = State {
        players: HashMap::from([(TOKEN.to_string(), "Player One")]),
        stored: Some(TOKEN.to_string()),
        ..State::default()
    };
    let rig = Rig::start_launcher(state, dir, None, Some(Target::Windows)).await;
    let view = rig.view();
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Idle, Some(Notice::NoKeys))
    );
    assert!(!view.can_check && !view.can_start);
    assert!(rig.downloads.begin_check().is_none() && rig.downloads.begin_start().is_none());
    assert!(rig.log().is_empty());
}

/// The player agreed to one release. Another one is shown first, not fetched.
#[tokio::test(start_paused = true)]
async fn a_release_that_changed_meanwhile_is_shown_first() {
    let rig = Rig::new().await;
    rig.check().await;
    rig.publish(2, &second_files());
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Ready, Some(Notice::Changed))
    );
    assert_eq!(view.build.as_deref(), Some("s6-test-2"));
    assert_eq!(rig.links(), 0);

    // While the last file was on its way: nothing is called verified.
    let third = sign(&document(3, &first_files()), keys());
    let fake = rig.fake.clone();
    rig.hook("piece", move |_| fake.state().published = Some(third));
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Ready, Some(Notice::Changed))
    );
    assert_eq!(view.build.as_deref(), Some("s6-test-3"));
    assert_eq!(rig.verified(), None);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
    assert_eq!(rig.verified(), Some(3));
}

/// A new release that goes wrong takes nothing from the one before.
#[tokio::test(start_paused = true)]
async fn a_failed_update_leaves_the_last_release_alone() {
    let rig = Rig::new().await;
    rig.complete().await;
    let before = rig.stored();
    rig.publish(2, &second_files());
    rig.check().await;
    rig.fake.state().faults.extend([Fault::Wrong, Fault::Wrong]);
    assert_eq!(rig.start().await.notice, Some(Notice::Corrupt));
    rig.fault(Fault::Status(404));
    assert_eq!(rig.start().await.notice, Some(Notice::Missing));
    assert_eq!(rig.cancel().await.phase, DownloadPhase::Ready);
    assert_eq!(rig.stored(), before);
    assert_eq!(rig.verified(), Some(1));
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_makes_no_sense_is_not_asked_for_again() {
    let size = first_files()[0].1.len();
    let name = digest(&first_files()[0].1).to_string();
    let link = |change: fn(&mut Value)| {
        let mut body = json!({
            "url": link_url(&name, 1), "sha256": name, "size_bytes": size, "expires_in": 900,
        });
        change(&mut body);
        answer(200, &body)
    };
    for (what, reply) in [
        ("not JSON", page(200)),
        (
            "created",
            link(|_| {}).map(|answer| StrictResponse {
                status: 201,
                ..answer
            }),
        ),
        ("another size", link(|body| body["size_bytes"] = json!(1))),
        (
            "another file",
            link(|body| body["sha256"] = json!("0".repeat(64))),
        ),
        (
            "another place",
            link(|body| body["url"] = json!("https://example.com/?X-Amz-Signature=1")),
        ),
    ] {
        let rig = Rig::new().await;
        rig.check().await;
        rig.forget_log();
        rig.say("link", reply);
        let view = rig.start().await;
        let ended = (view.phase, view.notice);
        assert_eq!(
            ended,
            (DownloadPhase::Paused, Some(Notice::BadReply)),
            "{what}"
        );
        assert_eq!(rig.transfers().len(), 1, "{what}");
    }
    // The object is not on the list, or not in the storage.
    let rig = Rig::new().await;
    rig.check().await;
    rig.say("link", page(404));
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Paused, Some(Notice::Missing))
    );
}

// ---- The drive ---------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_download_that_does_not_fit_is_not_started() {
    let rig = Rig::new().await;
    let total = rig.check().await.total_bytes;
    rig.fake.state().room = Some(total);
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Paused, Some(Notice::NoSpace))
    );
    // What should stay free is counted too.
    assert_eq!(view.short_bytes, 64 * 1024 * 1024);
    assert_eq!(rig.links(), 0);
    rig.fake.state().room = Some(total + 64 * 1024 * 1024);
    let view = rig.start().await;
    assert_eq!((view.phase, view.short_bytes), (DownloadPhase::Verified, 0));

    // Only what is still missing has to fit.
    rig.publish(2, &second_files());
    rig.check().await;
    rig.fake.state().room = Some(64 * 1024 * 1024 + 2 * 1024 * 1024 + 17);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
}

#[tokio::test(start_paused = true)]
async fn a_drive_that_fails_stops_the_download_only() {
    for (error, notice) in [
        (VaultError::Full, Notice::NoSpace),
        (VaultError::Failed, Notice::Disk),
    ] {
        let rig = Rig::new().await;
        rig.check().await;
        // The first file and two pieces of the second.
        rig.fake.state().drive = Some((3, error));
        let view = rig.start().await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Paused, Some(notice))
        );
        assert_eq!(rig.season().view().phase, ViewPhase::SignedIn);
        rig.fake.state().drive = None;
        rig.forget_log();
        assert_eq!(rig.start().await.phase, DownloadPhase::Verified);
        // What was written before is used.
        assert!(
            rig.transfers()[1].contains(" 2097152 "),
            "{:?}",
            rig.transfers()
        );
        assert!(rig.has_all(&first_files()));
    }
}

#[tokio::test(start_paused = true)]
async fn a_folder_in_use_or_in_the_way_is_said_so() {
    let rig = Rig::new().await;
    rig.check().await;
    let vault = Vault::new(&rig.dir.path().join("local"), "season");
    let other = vault.open().expect("another launcher");
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Paused, Some(Notice::InUse))
    );
    drop(other);
    assert_eq!(rig.start().await.phase, DownloadPhase::Verified);

    let rig = Rig::new().await;
    rig.check().await;
    fs::create_dir_all(rig.vault().parent().expect("a parent")).expect("a folder");
    fs::write(rig.vault(), b"a file where the folder should be").expect("written");
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Paused, Some(Notice::Linked))
    );
}

// ---- The requests and answers ---------------------------------------------------

#[test]
fn every_request_is_fixed() {
    let token = ChannelToken::parse(TOKEN).expect("a token");
    let digest = digest(b"abc");
    let link = format!("https://ut4stats.com/api/season/download/{digest}/");
    let manifest = "https://ut4stats.com/api/test_channel/elim-s6/manifest.json";
    for (ask, method, url, limit) in [
        (
            Ask::File(File::Manifest, &token),
            StrictMethod::Get,
            manifest.to_string(),
            4 << 20,
        ),
        (
            Ask::File(File::Minisig, &token),
            StrictMethod::Get,
            format!("{manifest}.minisig"),
            64 << 10,
        ),
        (
            Ask::File(File::SlhDsa, &token),
            StrictMethod::Get,
            format!("{manifest}.slhdsa"),
            64 << 10,
        ),
        (
            Ask::Link(&digest, &token),
            StrictMethod::Post,
            link,
            16 << 10,
        ),
    ] {
        assert_eq!(
            (ask.method(), &*ask.url(), ask.limit()),
            (method, &*url, limit)
        );
        assert_eq!(ask.header(), ("X-NCP-Channel-Token", TOKEN));
        assert!(!format!("{ask:?}").contains(TOKEN));
    }
}

fn offer(change: impl FnOnce(&mut Value)) -> Reply {
    let mut body = json!({
        "url": link_url(&digest(b"abc").to_string(), 1),
        "sha256": digest(b"abc"),
        "size_bytes": 3,
        "expires_in": 900,
    });
    change(&mut body);
    answer(200, &body)
}

#[test]
fn a_link_is_used_as_it_came_and_never_printed() {
    let digest = digest(b"abc");
    let offered = read_link(&offer(|_| {}), &digest, 3).expect("a link");
    assert_eq!(offered.lifetime, secs(900));
    assert_eq!(offered.link.expose(), link_url(&digest.to_string(), 1));
    assert!(!format!("{offered:?}").contains(SIGNATURE));

    // Everything a signing library puts in a query arrives unchanged.
    let name = digest.to_string();
    let signed = format!(
        "{STORAGE}ba/{name}?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=id%2F20270110%2F\
         auto%2Fs3%2Faws4_request&X-Amz-Date=20270110T000000Z&X-Amz-Expires=900\
         &X-Amz-SignedHeaders=host&X-Amz-Signature=0123456789abcdef"
    );
    let reply = offer(|body| body["url"] = json!(signed));
    let offered = read_link(&reply, &digest, 3).expect("a link");
    assert_eq!(offered.link.expose(), signed);
}

#[test]
fn only_the_objects_own_place_is_a_link() {
    let digest = digest(b"abc");
    let name = digest.to_string();
    let good = link_url(&name, 1);
    let host = "c4b0226e4f0ae342a91b10def20394c1.r2.cloudflarestorage.com";
    let bad: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("plain HTTP", good.replacen("https", "http", 1)),
        ("capitals", good.replacen("https", "HTTPS", 1)),
        ("another host", good.replace(host, "example.com")),
        ("another account", good.replacen("c4b0", "c4b1", 1)),
        (
            "a longer host",
            good.replace(host, &format!("{host}.example.com")),
        ),
        (
            "a dot after the host",
            good.replace(host, &format!("{host}.")),
        ),
        (
            "a name and password",
            good.replace(host, &format!("ut4stats.com@{host}")),
        ),
        ("a port", good.replace(host, &format!("{host}:443"))),
        ("another port", good.replace(host, &format!("{host}:8443"))),
        ("another bucket", good.replace("ut4-elim-s6", "ut4-elim-s7")),
        (
            "the public bucket's place",
            good.replace("/objects/", "/public/"),
        ),
        ("a way up", good.replace("/objects/", "/x/../objects/")),
        (
            "an encoded way up",
            good.replace("/objects/", "/x/%2e%2e/objects/"),
        ),
        ("an encoded slash", good.replace("/ba/", "%2Fba/")),
        ("a double slash", good.replace("/ba/", "//ba/")),
        ("a backslash", good.replace("/ba/", "\\ba/")),
        ("another folder", good.replace("/ba/", "/bb/")),
        ("another object", good.replace(&name[2..], &"0".repeat(62))),
        ("capital digits", good.replace(&name, &name.to_uppercase())),
        ("something after the object", good.replace('?', "/?")),
        (
            "no query",
            good.split('?').next().expect("a start").to_string(),
        ),
        (
            "an empty query",
            format!("{}?", good.split('?').next().expect("a start")),
        ),
        (
            "no signature",
            good.replace("X-Amz-Signature", "X-Amz-Something"),
        ),
        (
            "an empty signature",
            good.replace(&format!("{SIGNATURE}1"), ""),
        ),
        ("a fragment", format!("{good}#x")),
        ("a fragment for a query", good.replace('?', "#?")),
        ("a space", format!("{good} ")),
        ("a line", format!("{good}\r\nHost: example.com")),
        ("not ASCII", format!("{good}é")),
        ("too long", format!("{good}{}", "0".repeat(4096))),
    ];
    let malformed = Err(Denied::Trouble(Trouble {
        notice: Notice::BadReply,
        wait: None,
    }));
    for (what, url) in bad {
        let reply = offer(|body| body["url"] = json!(url));
        assert_eq!(read_link(&reply, &digest, 3), malformed, "{what}: {url}");
    }
}

#[test]
fn a_link_answer_must_match_the_signed_release() {
    let digest = digest(b"abc");
    let malformed = Err(Denied::Trouble(Trouble {
        notice: Notice::BadReply,
        wait: None,
    }));
    let changes: [(&str, Value); 14] = [
        ("url", Value::Null),
        ("url", json!([])),
        ("sha256", Value::Null),
        ("sha256", json!(digest.to_string().to_uppercase())),
        ("sha256", json!("0".repeat(64))),
        ("size_bytes", json!(4)),
        ("size_bytes", json!("3")),
        ("size_bytes", json!(3.5)),
        ("size_bytes", json!(-3)),
        ("expires_in", json!(0)),
        ("expires_in", json!(-1)),
        ("expires_in", json!(3601)),
        ("expires_in", json!(1.5)),
        ("expires_in", json!(true)),
    ];
    for (field, value) in changes {
        let reply = offer(|body| body[field] = value.clone());
        assert_eq!(read_link(&reply, &digest, 3), malformed, "{field} {value}");
    }
    for lifetime in [1, 3600] {
        assert!(read_link(
            &offer(|body| body["expires_in"] = json!(lifetime)),
            &digest,
            3
        )
        .is_ok());
    }
    let trouble = |notice, wait| Err(Denied::Trouble(Trouble { notice, wait }));
    for (reply, expected) in [
        (page(401), Err(Denied::Refused)),
        (page(404), Err(Denied::Missing)),
        (page(403), trouble(Notice::RateLimited, None)),
        (after(429, 5), trouble(Notice::RateLimited, Some(secs(5)))),
        (page(503), trouble(Notice::Unavailable, None)),
        (page(301), trouble(Notice::Unavailable, None)),
        (page(202), trouble(Notice::BadReply, None)),
        (None, trouble(Notice::Unavailable, None)),
    ] {
        assert_eq!(read_link(&reply, &digest, 3), expected);
    }
}

/// An answer that never fits is not fetched five times.
#[test]
fn an_answer_that_is_too_long_counts_as_a_bad_one() {
    let too_long = || {
        reply(Err(NetError::ResponseTooLarge {
            url: String::new(),
            max: 1,
        }))
    };
    let denied = read_link(&too_long(), &digest(b"abc"), 3);
    let bad = Trouble {
        notice: Notice::BadReply,
        wait: None,
    };
    assert_eq!(denied, Err(Denied::Trouble(bad)));
    // As a signed file it is empty, and an empty file has no valid signature.
    assert_eq!(super::wire::read_file(too_long()), Ok(Vec::new()));
}

/// A line in a log lives longer than a link or a session.
#[test]
fn nothing_here_logs() {
    for source in [
        include_str!("mod.rs"),
        include_str!("install.rs"),
        include_str!("state.rs"),
        include_str!("job.rs"),
        include_str!("settings.rs"),
        include_str!("wire.rs"),
        include_str!("../mod.rs"),
        include_str!("../flow.rs"),
        include_str!("../wire.rs"),
        include_str!("../keys.rs"),
        include_str!("../../../../crates/host/src/season/play.rs"),
        include_str!("../../../../crates/host/src/season/import.rs"),
        include_str!("../../../../crates/host/src/season/merge.rs"),
        include_str!("../../../../crates/host/src/season/profile.rs"),
    ] {
        for way in [
            "tracing",
            "log::",
            "print!",
            "println!",
            "eprint!",
            "eprintln!",
            "dbg!",
        ] {
            // The window for a folder comes from a module with a name like it.
            let source = source.replace("tauri_plugin_dialog::", "");
            assert!(!source.contains(way), "{way}");
        }
    }
}

/// The sign-in's own view must not change because of a download.
#[tokio::test(start_paused = true)]
async fn a_download_leaves_the_sign_in_alone() {
    let rig = Rig::new().await;
    let before = rig.season().view();
    rig.complete().await;
    let mut now = rig.season().view();
    assert!(now.session_seconds < before.session_seconds);
    now.session_seconds = before.session_seconds;
    assert_eq!(now, before);
    let _: &flow::View = &now;
}

// ---- What the page is given ----------------------------------------------

fn now(rig: &Rig) -> Value {
    serde_json::to_value(rig.view()).expect("JSON")
}

/// The first view that was shown with these values.
fn first(rig: &Rig, wanted: &dyn Fn(&Value) -> bool) -> Value {
    let state = rig.fake.state();
    let mut views = state
        .views
        .iter()
        .map(|view| serde_json::from_str(view).expect("JSON"));
    views.find(wanted).expect("such a view")
}

fn phase(name: &'static str) -> impl Fn(&Value) -> bool {
    move |view| view["phase"] == name
}

fn tidy(path: &str) -> String {
    let path = path.replace('\\', "/");
    match path
        .find("/UT4-Season6")
        .or_else(|| path.find("/profiles/"))
    {
        Some(at) => format!("/games{}", &path[at..]),
        None => path,
    }
}

/// The views the page is drawn from in `tests/wire/season-download.test.ts`,
/// made by the real states. With `NCP_WIRE_WRITE=1` the file is written instead
/// of compared.
#[tokio::test(start_paused = true)]
async fn the_views_the_page_is_tested_with_are_the_real_ones() {
    let mut views = serde_json::Map::new();
    let mut keep = |name: &str, view: Value| {
        let mut view = view;
        view["revision"] = json!(1);
        // This run's folders, and the way this system writes them.
        if let Some(folder) = view["folder"].as_str().map(tidy) {
            view["folder"] = json!(folder);
        }
        let tidy_all = |names: &mut Value| {
            for name in names.as_array_mut().expect("a list") {
                *name = json!(tidy(name.as_str().expect("text")));
            }
        };
        tidy_all(&mut view["details"]);
        for told in view["more"].as_array_mut().expect("a list") {
            tidy_all(&mut told[1]);
        }
        // And the time it was.
        if let Some(backup) = view.pointer_mut("/import/done/backup") {
            if let Some(path) = backup.as_str().map(tidy) {
                let (folder, _) = path.rsplit_once('/').expect("a folder");
                *backup = json!(format!("{folder}/2027-01-04_190000Z"));
            }
        }
        let before = views.insert(name.to_string(), view);
        assert!(before.is_none(), "{name}");
    };
    install::views(&mut keep).await;
    settings::views(&mut keep).await;

    let rig = Rig::new().await;
    keep("idle", now(&rig));
    let fake = rig.fake.clone();
    rig.hook("whoami", move |_| fake.look());
    rig.check().await;
    keep("checking", first(&rig, &phase("checking")));
    keep("ready", now(&rig));
    // Before the first file, a busy server; in the second one, a pause.
    rig.say("link", after(503, 9));
    rig.fake
        .state()
        .faults
        .extend([Fault::Cut(300 * KIB), Fault::Hang(3 * MIB)]);
    rig.hook("hang", |downloads| downloads.pause());
    rig.start().await;
    keep("starting", first(&rig, &phase("starting")));
    keep(
        "waiting",
        first(&rig, &|view| !view["wait_seconds"].is_null()),
    );
    keep("downloading", first(&rig, &|view| !view["speed"].is_null()));
    keep("verifying", first(&rig, &phase("verifying")));
    keep("paused", now(&rig));
    let clear = rig.downloads.begin_cancel();
    keep("clearing", now(&rig));
    rig.press(clear).await;
    keep("cancelled", now(&rig));

    rig.say("link", after(429, 600));
    rig.start().await;
    keep("held", now(&rig));
    tokio::time::sleep(secs(601)).await;
    rig.fake.state().room = Some(1 << 20);
    rig.start().await;
    keep("no_space", now(&rig));
    rig.fake.state().room = None;
    rig.start().await;
    keep("scanning", first(&rig, &phase("scanning")));
    keep("finishing", first(&rig, &phase("finishing")));
    keep("verified", now(&rig));

    let rig = rig.restart().await;
    rig.check().await;
    keep("ready_here", now(&rig));
    rig.publish(2, &second_files());
    rig.check().await;
    keep("ready_update", now(&rig));
    rig.fault(Fault::Hang(MIB));
    rig.hook("hang", |downloads| downloads.pause());
    rig.start().await;
    rig.check().await;
    keep("ready_started", now(&rig));
    sign_out(&rig.downloads);
    keep("locked", now(&rig));

    let dir = Arc::new(temp_folder());
    let state = State {
        players: HashMap::from([(TOKEN.to_string(), "Player One")]),
        stored: Some(TOKEN.to_string()),
        ..State::default()
    };
    keep(
        "no_keys",
        now(&Rig::start_launcher(state, dir, None, Some(Target::Windows)).await),
    );

    let sent = Value::Object(views);
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tests/wire/season-download-views.json"
    );
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(&sent).expect("JSON") + "\n";
        fs::write(path, text).expect("write the fixture");
        return;
    }
    let fixture = fs::read_to_string(path).expect("read the fixture");
    assert_eq!(
        serde_json::from_str::<Value>(&fixture).expect("the fixture is JSON"),
        sent,
        "tests/wire/season-download-views.json is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it"
    );
}
