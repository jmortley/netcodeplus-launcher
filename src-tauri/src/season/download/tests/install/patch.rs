//! Releases with a few small files besides the game: put into an installation
//! that is there, without its archive.
//!
//! The games are as small as everywhere here. The files of a patch have the
//! lengths of the first real ones, so the numbers of a real update come out.
//! Every request is in the log, and the scripted servers panic on one that
//! nobody should make.

use std::time::SystemTime;

use ncp_host::season::import::Category;

use super::*;

const REAL: u32 = 329;
const SIZES: [usize; 2] = [14_284, 48_411];
const ALL: u64 = 62_695;
const GAMES: [(Target, u64); 2] = [(Target::Windows, 1), (Target::Linux, 1)];
const ROUND: [&str; 4] = ["whoami", "manifest", "minisig", "slhdsa"];
const MODELS: &str = "Malcolm_New,CH_Sapphire,CH_NecrisFemale,CH_NecrisFemaleCoat,\
                      CH_NecrisFemaleHair,CH_NecrisMale,CH_NecrisMaleAlt";
const MOD: &str = "Saved/Config/Mod.ini";

/// The files of a patch, by the number of each.
type Made = [u64; 2];

fn addons(target: Target, made: Made) -> Game {
    let other = u64::from(target == Target::Linux);
    let bytes = |n: usize| content(9000 + made[n] * 4 + 2 * n as u64 + other, SIZES[n]);
    let named = |(n, path): (usize, &str)| (path.to_string(), bytes(n));
    target.addons().into_iter().enumerate().map(named).collect()
}

/// A release without a patch, for the settings folder the patches are for.
fn plain(sequence: u64, games: &[(Target, u64)]) -> (Value, Files) {
    let (mut document, archives) = release(sequence, games);
    document["profile_version"] = json!(REAL);
    (document, archives)
}

fn patched(sequence: u64, games: &[(Target, u64)], made: Made) -> (Value, Files) {
    let (mut document, mut files) = plain(sequence, games);
    let mut targets = serde_json::Map::new();
    for (target, _) in games {
        let addons = addons(*target, made);
        let list: Vec<_> = addons
            .iter()
            .map(|(path, bytes)| {
                json!({ "path": path, "sha256": digest(bytes), "size_bytes": bytes.len() })
            })
            .collect();
        targets.insert(target.id().into(), json!(list));
        files.extend(addons.into_iter().map(|(_, bytes)| (target.id(), bytes)));
    }
    document["schema_version"] = json!(3);
    document["patch"] = json!({
        "id": format!("patch-{}-{}", made[0], made[1]),
        "base": {
            "build_id": "s6-test-1",
            "sequence": 1,
            "manifest_sha256": digest(plain(1, &GAMES).0.to_string().as_bytes()),
        },
        "profile_migration": "force-models-329-v1",
        "targets": targets,
    });
    (document, files)
}

fn get(bytes: &[u8], from: usize, by: usize) -> [String; 2] {
    let name = short(bytes);
    [format!("link {name}"), format!("get {name} {from} by {by}")]
}

impl Rig {
    /// A player who installed the release before and played it. The launcher
    /// has none of its downloads any more.
    async fn with_base(target: Target) -> Self {
        let rig = Self::on(Some(target)).await;
        rig.publish_plain(1);
        rig.check().await;
        assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
        assert_eq!(rig.play().await.notice, None);
        rig.fresh();
        rig.purge();
        rig
    }

    /// The same with the patch on it.
    async fn with_patch(target: Target) -> Self {
        let rig = Self::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        rig.update().await;
        rig.fresh();
        rig
    }

    /// How many links were given out so far.
    fn given(&self) -> usize {
        self.fake.state().links.len()
    }

    fn fresh(&self) {
        self.forget_log();
        let mut state = self.fake.state();
        state.played.clear();
        state.views.clear();
    }

    fn purge(&self) {
        fs::remove_dir_all(self.vault()).unwrap();
    }

    fn publish_plain(&self, sequence: u64) {
        let (document, files) = plain(sequence, &GAMES);
        self.publish_document(&document, &files);
    }

    fn publish_patch(&self, sequence: u64, made: Made) {
        let (document, files) = patched(sequence, &GAMES, made);
        self.publish_document(&document, &files);
    }

    #[track_caller]
    fn is_ready(&self, view: &DownloadView, notice: Option<Notice>) {
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Installed, notice)
        );
        assert!(view.can_play);
    }

    async fn update(&self) -> DownloadView {
        self.check().await;
        let view = self.start().await;
        self.is_ready(&view, None);
        view
    }

    fn at(&self, path: &str) -> PathBuf {
        self.active().expect("an installation").join(path)
    }

    fn profile_file(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("profiles/{REAL}")).join(name)
    }

    fn mod_ini(&self) -> String {
        fs::read_to_string(self.profile_file(MOD)).unwrap()
    }

    /// The game that is played is that build with these files of a patch, and
    /// nothing else is in it.
    #[track_caller]
    fn has_patched(&self, build: u64, made: Option<Made>) {
        let mut expected = game(self.own(), build);
        expected.extend(made.into_iter().flat_map(|made| addons(self.own(), made)));
        let expected: HashMap<_, _> = expected.into_iter().collect();
        assert!(tree(&self.active().unwrap()) == expected, "another game");
    }

    /// What is beside the game in its folder.
    fn beside(&self) -> Vec<String> {
        let install = self.active().unwrap();
        let files = tree(install.parent().unwrap()).into_keys();
        let mut files: Vec<_> = files.filter(|name| !name.starts_with("game/")).collect();
        files.sort();
        files
    }

    fn run_game(&self, on: bool) {
        // Whoever asks about a folder around the program finds it.
        let root = self.base().parent().unwrap().to_path_buf();
        let places = vec![root, self.active().expect("an installation")];
        self.fake.state().running = if on { places } else { Vec::new() };
    }

    /// How many bytes of files the storage sent, with every request answered in
    /// full.
    fn sent(&self) -> u64 {
        let state = self.fake.state();
        let sizes: HashMap<_, _> = state
            .objects
            .iter()
            .map(|(name, bytes)| (name[..8].to_string(), bytes.len() as u64))
            .collect();
        let parts = state.log.iter().filter_map(|(what, _)| {
            let mut words = what.strip_prefix("get ")?.split(' ');
            let size = sizes[words.next()?];
            Some(size - words.next()?.parse::<u64>().ok()?)
        });
        parts.sum()
    }
}

/// When each of these files was last written.
fn written(folder: &Path, game: &Game) -> Vec<SystemTime> {
    let when = |(path, _): &(String, _)| {
        let meta = fs::metadata(folder.join(path)).unwrap();
        meta.modified().unwrap()
    };
    game.iter().map(when).collect()
}

// ---- The way it should go ------------------------------------------------------------

/// The promise to everybody who has the game: 62,695 bytes, and nothing of its
/// archive, although the launcher has none of that any more. Both systems.
#[tokio::test(start_paused = true)]
async fn an_installed_game_gets_only_the_two_small_files() {
    for target in BOTH {
        let rig = Rig::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        let (base, new) = (game(target, 1), addons(target, [1, 1]));
        let install = rig.active().unwrap();
        let before = written(&install, &base);
        assert!(!rig.vault().exists());

        let view = rig.check().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Ready, None));
        assert!(view.patch && view.asks && view.can_start && !view.can_play);
        let sizes = (view.total_bytes, view.need_bytes, view.reused_bytes);
        assert_eq!(sizes, (ALL, ALL, 0));
        // For the files twice and to spare, but for no second game.
        let room = 2 * (ALL + super::super::super::job::SPARE) + 2 * 4096;
        assert_eq!(view.room_bytes, room);
        let there = view.installed.as_ref().unwrap();
        assert_eq!((there.current, there.damaged), (Some(false), false));
        assert_eq!(rig.log(), ROUND);

        rig.fresh();
        let view = rig.start().await;
        rig.is_ready(&view, None);
        // Everything that was asked for, in order.
        let [cap, esp] = [&new[0].1, &new[1].1];
        let expected: Vec<String> = ROUND
            .iter()
            .map(ToString::to_string)
            .chain(get(cap, 0, rig.given() - 1))
            .chain(get(esp, 0, rig.given()))
            .chain(ROUND.iter().chain(&ROUND).map(ToString::to_string))
            .collect();
        assert_eq!(rig.log(), expected);
        assert_eq!(rig.sent(), ALL);
        println!(
            "{target:?}, {} bytes of files: {:#?}",
            rig.sent(),
            rig.log()
        );
        for archive in BOTH.map(|target| short(&archive_of(target, 1))) {
            assert!(!rig.log().iter().any(|what| what.contains(&archive)));
        }
        // The installed files were read before the first file was asked for.
        assert_eq!(
            rig.phases(),
            [
                "starting",
                "examining",
                "scanning",
                "downloading",
                "verifying",
                "finishing",
                "activating",
                "installed"
            ]
        );

        // In the same folder, and nothing of the game was written again.
        assert_eq!(rig.active().unwrap(), install);
        assert_eq!(rig.installs(), ["install-1"]);
        rig.has_patched(1, Some([1, 1]));
        assert_eq!(written(&install, &base), before);
        assert_eq!(view.installed.unwrap().build, "s6-test-2");
        let verified = fs::read(rig.vault().join("verified.json")).unwrap();
        let verified: Value = serde_json::from_slice(&verified).unwrap();
        assert_eq!(verified["patch"], json!("patch-1-1"));
        assert!(verified.get("archive_sha256").is_none());

        // The list is done, and there is one copy of what it was.
        // Its lines end the way this system's do.
        let own = ["[UTPUGS_STATS]", "SendStats=False"];
        assert!(rig.mod_ini().lines().take(2).eq(own));
        assert_eq!(rig.mod_ini().matches(MODELS).count(), 1);
        let profile = tree(&rig.dir.path().join("profiles"));

        // A second look, a second start of the launcher and two games: nothing
        // is downloaded or written.
        let receipt = fs::read(rig.base().join("active.json")).unwrap();
        for _ in 0..2 {
            rig.fresh();
            let view = rig.check().await;
            rig.is_ready(&view, None);
            assert!(!view.patch && !view.can_start && view.total_bytes > 0);
            let view = rig.play().await;
            rig.is_ready(&view, None);
            assert_eq!(rig.log(), [ROUND, ROUND].concat());
            let (plan, _) = rig.fake.state().played.pop().expect("started");
            assert!(plan.program().ends_with(target.program()));
        }
        let rig = rig.restart().await;
        let view = rig.look().await;
        assert!(view.can_play && view.installed.unwrap().proven);
        assert_eq!(rig.play().await.notice, None);
        assert!(rig.transfers().is_empty());
        assert!(tree(&rig.dir.path().join("profiles")) == profile);
        assert_eq!(fs::read(rig.base().join("active.json")).unwrap(), receipt);
        assert_eq!(rig.repair().await.notice, Some(Notice::Intact));
        assert!(rig.transfers().is_empty());
    }
}

/// Somebody new gets the archive and the two files, and the same game.
#[tokio::test(start_paused = true)]
async fn a_new_player_gets_the_same_game() {
    for target in BOTH {
        let rig = Rig::on(Some(target)).await;
        rig.publish_patch(2, [1, 1]);
        let view = rig.check().await;
        let archive = archive_of(target, 1);
        assert!(!view.patch && view.asks);
        assert_eq!(view.total_bytes, archive.len() as u64 + ALL);
        assert_eq!(view.unpacked_bytes, unpacked(&game(target, 1)) + ALL);
        rig.fresh();
        let view = rig.start().await;
        rig.is_ready(&view, None);
        let new = addons(target, [1, 1]);
        let expected = [
            get(&archive, 0, 1),
            get(&new[0].1, 0, 2),
            get(&new[1].1, 0, 3),
        ];
        assert_eq!(rig.transfers(), expected.concat());
        rig.has_patched(1, Some([1, 1]));
        assert!(!rig.profile_file(MOD).exists());
        // The game's own first settings are still made, with the list in them.
        let view = rig.play().await;
        rig.is_ready(&view, None);
        let first = "[UTPUGS_STATS]\r\nSendStats=False\r\n";
        assert!(rig
            .mod_ini()
            .replace('\n', "\r\n")
            .replace("\r\r", "\r")
            .starts_with(first));
        assert!(rig.mod_ini().contains(&format!("AllowModels={MODELS}")));
        let before = tree(&rig.dir.path().join("profiles"));
        assert_eq!(rig.play().await.notice, None);
        assert!(tree(&rig.dir.path().join("profiles")) == before);

        // What makes it that game is the same as after an update, so the next
        // release without changes here finds it done.
        rig.publish_patch(3, [1, 1]);
        let view = rig.check().await;
        rig.is_ready(&view, None);
        assert_eq!(rig.repair().await.notice, Some(Notice::Intact));
    }
}

/// What changes for the other system only is no update here.
#[tokio::test(start_paused = true)]
async fn a_patch_for_the_other_system_changes_nothing() {
    let rig = Rig::with_patch(Target::Linux).await;
    let before = tree(&rig.base());
    let (mut document, files) = patched(3, &GAMES, [1, 1]);
    let other = addons(Target::Windows, [5, 5]);
    for (n, (_, bytes)) in other.iter().enumerate() {
        document["patch"]["targets"]["windows-x86_64"][n]["sha256"] = json!(digest(bytes));
    }
    document["patch"]["id"] = json!("another-name");
    rig.publish_document(&document, &files);
    let view = rig.check().await;
    rig.is_ready(&view, None);
    assert_eq!(rig.play().await.notice, None);
    // Another game for the other system neither.
    let (document, files) = patched(4, &[(Target::Windows, 2), (Target::Linux, 1)], [1, 1]);
    rig.publish_document(&document, &files);
    let view = rig.check().await;
    rig.is_ready(&view, None);
    assert!(rig.transfers().is_empty());
    assert!(tree(&rig.base()) == before);
}

// ---- The downloads of a patch ----------------------------------------------------------

/// Paused in the middle of the second file, and the launcher closed: it goes on
/// there. Nothing in the game has changed until then.
#[tokio::test(start_paused = true)]
async fn a_patch_goes_on_where_it_was_paused() {
    let rig = Rig::with_base(Target::Windows).await;
    rig.publish_patch(2, [1, 1]);
    let before = tree(&rig.base());
    rig.check().await;
    rig.fresh();
    rig.fault(Fault::Cut(SIZES[0]));
    rig.fault(Fault::Hang(20_000));
    rig.hook("hang", |downloads| downloads.pause());
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Paused);
    assert!(view.patch && view.can_start);
    assert_eq!(view.have_bytes, SIZES[0] as u64 + 20_000);
    assert!(tree(&rig.base()) == before);

    let rig = rig.restart().await;
    let view = rig.check().await;
    assert_eq!((view.phase, view.patch), (DownloadPhase::Ready, true));
    assert_eq!(view.reused_bytes, SIZES[0] as u64);
    assert_eq!(view.have_bytes, 20_000);
    rig.fresh();
    let view = rig.start().await;
    rig.is_ready(&view, None);
    let esp = &addons(Target::Windows, [1, 1])[1].1;
    let by = rig.given();
    assert_eq!(rig.transfers(), get(esp, 20_000, by));
    rig.has_patched(1, Some([1, 1]));
}

#[tokio::test(start_paused = true)]
async fn files_that_are_here_already_are_not_asked_for() {
    for target in BOTH {
        let new = addons(target, [1, 1]);
        // In the launcher's own store, one of them damaged.
        let rig = Rig::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        fs::create_dir_all(rig.vault().join("objects")).unwrap();
        for (_, bytes) in &new {
            fs::write(rig.object(bytes), bytes).unwrap();
        }
        let view = rig.check().await;
        assert_eq!((view.total_bytes, view.need_bytes), (ALL, 0));
        let view = rig.start().await;
        rig.is_ready(&view, None);
        assert!(rig.transfers().is_empty());
        rig.has_patched(1, Some([1, 1]));

        let rig = Rig::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        fs::create_dir_all(rig.vault().join("objects")).unwrap();
        for (n, (_, bytes)) in new.iter().enumerate() {
            let mut bytes = bytes.clone();
            let at = rig.object(&bytes);
            bytes[9] ^= u8::from(n == 1);
            fs::write(at, bytes).unwrap();
        }
        rig.update().await;
        let by = rig.given();
        assert_eq!(rig.transfers(), get(&new[1].1, 0, by));
        rig.has_patched(1, Some([1, 1]));

        // Or in the game, from an admin who handed them out: exactly the same
        // files are the same files.
        let rig = Rig::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        fs::write(rig.at(&new[0].0), &new[0].1).unwrap();
        let view = rig.check().await;
        assert_eq!(view.total_bytes, SIZES[1] as u64);
        fs::write(rig.at(&new[1].0), &new[1].1).unwrap();
        let view = rig.check().await;
        assert!(view.patch && !view.can_play);
        assert_eq!(view.total_bytes, 0);
        let view = rig.start().await;
        rig.is_ready(&view, None);
        assert!(rig.transfers().is_empty());
        rig.has_patched(1, Some([1, 1]));
    }
}

/// Only the file that is another one is downloaded, and the old one goes.
#[tokio::test(start_paused = true)]
async fn a_second_patch_replaces_what_changed() {
    let rig = Rig::with_patch(Target::Windows).await;
    rig.publish_patch(3, [1, 2]);
    let new = addons(Target::Windows, [1, 2]);
    rig.update().await;
    let by = rig.given();
    assert_eq!(rig.transfers(), get(&new[1].1, 0, by));
    rig.has_patched(1, Some([1, 2]));
    // One patch is left beside the game, with nothing but its list.
    let beside: Vec<_> = rig.beside();
    assert_eq!(
        beside.iter().filter(|name| name.contains("patch-")).count(),
        4
    );
    assert!(
        beside.iter().all(|name| !name.contains("patch-1/")),
        "{beside:?}"
    );
    // And the store keeps what a repair may need, not the one before.
    let old = &addons(Target::Windows, [1, 1])[1].1;
    assert!(!rig.object(old).exists() && rig.object(&new[1].1).exists());
    assert_eq!(rig.play().await.notice, None);
}

/// Whatever ends an update before its last step: the game is as it was, byte
/// for byte, and it goes on later without the game's archive.
#[tokio::test(start_paused = true)]
async fn a_patch_that_fails_changes_nothing() {
    type Break = fn(&Rig);
    let last = |rig: &Rig, then: fn(&Arc<Downloads<Fake>>)| {
        rig.hook("whoami", |_| {});
        rig.hook("whoami", |_| {});
        rig.hook("whoami", then);
    };
    let breaks: [(&str, Break, Option<Notice>); 9] = [
        (
            "a damaged file",
            |rig| rig.fake.state().faults.extend([Fault::Wrong, Fault::Wrong]),
            Some(Notice::Corrupt),
        ),
        (
            "a file that isn't there",
            |rig| rig.fault(Fault::Status(404)),
            Some(Notice::Missing),
        ),
        (
            "a full drive",
            |rig| rig.fake.state().drive = Some((0, VaultError::Full)),
            Some(Notice::NoSpace),
        ),
        (
            "a drive that can't be read",
            |rig| rig.fake.state().unpack = Some((2, UnpackError::Disk(VaultError::Failed))),
            Some(Notice::FolderDisk),
        ),
        (
            "cancelled while it is read",
            |rig| rig.hook("unpack", cancel),
            Some(Notice::Cancelled),
        ),
        (
            "cancelled while it is downloaded",
            |rig| rig.hook("piece", cancel),
            Some(Notice::Cancelled),
        ),
        ("signed out", |rig| rig.hook("piece", sign_out), None),
        (
            "refused while it is downloaded",
            |rig| {
                let fake = rig.fake.clone();
                rig.hook("piece", move |_| fake.state().players.clear());
            },
            None,
        ),
        (
            "another release",
            |rig| {
                let fake = rig.fake.clone();
                let (document, files) = patched(3, &GAMES, [2, 2]);
                for (_, bytes) in files {
                    let name = digest(&bytes).to_string();
                    rig.fake.state().objects.insert(name, bytes);
                }
                let next = publish(&document);
                rig.hook("piece", move |_| fake.state().published = Some(next));
            },
            Some(Notice::Changed),
        ),
    ];
    for (what, breaks, notice) in breaks {
        let rig = Rig::with_base(Target::Windows).await;
        let before = tree(&rig.base());
        let profile = tree(&rig.dir.path().join("profiles"));
        rig.publish_patch(2, [1, 1]);
        rig.check().await;
        breaks(&rig);
        rig.start().await;
        rig.settle().await;
        let view = rig.view();
        assert_eq!(view.notice, notice, "{what}");
        assert!(!view.can_play, "{what}");
        assert!(tree(&rig.base()) == before, "{what}");
        assert!(tree(&rig.dir.path().join("profiles")) == profile, "{what}");
        if notice.is_some() {
            {
                let mut state = rig.fake.state();
                (state.drive, state.unpack) = (None, None);
                state.faults.clear();
            }
            let view = rig.check().await;
            assert!(view.patch, "{what}");
            let view = rig.start().await;
            rig.is_ready(&view, None);
            let archive = short(&archive_of(Target::Windows, 1));
            assert!(!rig.log().iter().any(|asked| asked.contains(&archive)));
            assert_eq!(rig.installs(), ["install-1"], "{what}");
        }
    }

    // And at the very end, with everything ready to be put in its place.
    for (what, breaks, notice) in [
        (
            "cancelled",
            cancel as fn(&Arc<Downloads<Fake>>),
            Some(Notice::Cancelled),
        ),
        ("signed out", sign_out, None),
    ] {
        let rig = Rig::with_base(Target::Linux).await;
        let before = tree(&rig.base());
        rig.publish_patch(2, [1, 1]);
        rig.check().await;
        last(&rig, breaks);
        rig.start().await;
        rig.settle().await;
        assert_eq!(rig.view().notice, notice, "{what}");
        assert!(tree(&rig.base()) == before, "{what}");
        if notice.is_some() {
            rig.forget_log();
            rig.update().await;
            assert!(rig.transfers().is_empty());
        }
    }
}

/// What was downloaded and right is another file by the time it is put beside
/// the game. The game stays as it was, and only that file is asked for again.
#[tokio::test(start_paused = true)]
async fn a_file_is_read_again_before_it_counts() {
    let rig = Rig::with_base(Target::Windows).await;
    let before = tree(&rig.base());
    rig.publish_patch(2, [1, 1]);
    rig.check().await;
    let spoiled = rig.object(&addons(Target::Windows, [1, 1])[1].1);
    rig.hook("whoami", |_| {});
    rig.hook("whoami", move |_| {
        assert!(spoiled.exists());
        fs::write(spoiled, vec![0; SIZES[1]]).unwrap();
    });
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::FolderDisk));
    assert!(!view.can_play && tree(&rig.base()) == before);
    rig.forget_log();
    rig.update().await;
    assert_eq!(rig.sent(), SIZES[1] as u64);
    rig.has_patched(1, Some([1, 1]));
}

#[tokio::test(start_paused = true)]
async fn a_full_drive_is_said_before_anything_is_asked_for() {
    let rig = Rig::with_base(Target::Windows).await;
    rig.publish_patch(2, [1, 1]);
    let before = tree(&rig.base());
    rig.fake.state().room = Some(ALL);
    let view = rig.check().await;
    assert!(view.room_bytes > ALL && view.room_bytes < 200 * MIB as u64);
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::NoSpace));
    assert_eq!(view.short_bytes, view.room_bytes - ALL);
    assert!(rig.transfers().is_empty());
    assert!(tree(&rig.base()) == before);
    // Full only once the files are here.
    rig.fake.state().room = Some(1 << 40);
    let fake = rig.fake.clone();
    rig.hook("whoami", |_| {});
    rig.hook("whoami", move |_| fake.state().room = Some(1));
    rig.check().await;
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::NoSpace));
    assert!(tree(&rig.base()) == before);
    rig.fake.state().room = Some(1 << 40);
    rig.update().await;
    rig.has_patched(1, Some([1, 1]));
}

// ---- Releases that don't count -----------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_patch_has_to_be_signed_and_sound() {
    let (good, _) = patched(2, &GAMES, [1, 1]);
    let with = |pointer: &str, value: Value| {
        let mut document = good.clone();
        *document.pointer_mut(pointer).expect("there") = value;
        publish(&document)
    };
    let whole = publish(&good);
    let windows = "/patch/targets/windows-x86_64";
    let linux = addons(Target::Linux, [1, 1]);
    let cases = [
        (
            "no second signature",
            Published {
                slh_dsa: None,
                ..whole.clone()
            },
            Notice::Incomplete,
        ),
        (
            "the signatures of another one",
            Published {
                manifest: publish(&patched(2, &GAMES, [1, 2]).0).manifest,
                ..whole.clone()
            },
            Notice::Unverified,
        ),
        ("other keys", sign(&good, &fresh_keys()), Notice::Unverified),
        (
            "run out",
            with("/expires_at", json!("2027-01-09T00:00:00Z")),
            Notice::Expired,
        ),
        (
            "for a newer launcher",
            with("/min_launcher_version", json!("2.0.2")),
            Notice::LauncherTooOld,
        ),
        (
            "the other system's file",
            with(&format!("{windows}/0/path"), json!(linux[0].0)),
            Notice::Unverified,
        ),
        (
            "one file only",
            with(windows, json!([good.pointer(windows).unwrap()[0]])),
            Notice::Unverified,
        ),
        (
            "a file somewhere else",
            with(
                &format!("{windows}/1/path"),
                json!("UnrealTournament/Binaries/Win64/UnrealTournament-Win64-Shipping.exe"),
            ),
            Notice::Unverified,
        ),
        (
            "something unknown to do with the settings",
            with("/patch/profile_migration", json!("force-models-329-v2")),
            Notice::Unverified,
        ),
        (
            "other settings than it is for",
            with("/profile_version", json!(PROFILE)),
            Notice::Unverified,
        ),
        (
            "a patch for a later release",
            with("/patch/base/sequence", json!(2)),
            Notice::Unverified,
        ),
        (
            "a large file",
            with(&format!("{windows}/0/size_bytes"), json!(17 << 20)),
            Notice::Unverified,
        ),
    ];
    let rig = Rig::with_base(Target::Windows).await;
    let before = tree(&rig.base());
    for (what, published, notice) in cases {
        rig.fake.state().published = Some(published);
        let view = rig.check().await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Idle, Some(notice)),
            "{what}"
        );
        assert!(!view.can_start && !view.patch, "{what}");
    }
    assert!(rig.transfers().is_empty());
    assert!(tree(&rig.base()) == before);
}

// ---- An installation that isn't as it was --------------------------------------------------

/// One byte of the game is another one. That is found before anything is asked
/// for, and the whole download is the player's choice.
#[tokio::test(start_paused = true)]
async fn a_damaged_game_is_not_downloaded_again_unasked() {
    for target in BOTH {
        let rig = Rig::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        let at = rig.at(target.paks()[0]);
        let good = fs::read(&at).unwrap();
        let mut bad = good.clone();
        bad[200_000] ^= 1;
        fs::write(&at, &bad).unwrap();
        // At a glance it is fine.
        let view = rig.check().await;
        assert_eq!((view.patch, view.total_bytes), (true, ALL));
        rig.fresh();
        let view = rig.start().await;
        let archive = archive_of(target, 1);
        let whole = archive.len() as u64 + ALL;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Ready, Some(Notice::BaseDamaged))
        );
        assert_eq!((view.total_bytes, view.need_bytes), (whole, whole));
        assert!(!view.patch && view.can_start && !view.can_play && !view.can_repair);
        assert!(view.installed.as_ref().unwrap().damaged);
        assert!(rig.transfers().is_empty());

        // It stays known, also to a launcher that is started again.
        let rig = rig.restart().await;
        let view = rig.look().await;
        assert!(view.installed.unwrap().damaged && !view.can_play && !view.can_repair);
        let view = rig.check().await;
        assert_eq!(
            (view.phase, view.total_bytes),
            (DownloadPhase::Ready, whole)
        );
        assert!(rig.transfers().is_empty());

        // The player wants it.
        let links = rig.given();
        let view = rig.start().await;
        rig.is_ready(&view, Some(Notice::Leftover));
        assert!(!view.installed.unwrap().damaged);
        assert_eq!(rig.transfers()[..2], get(&archive, 0, links + 1));
        rig.has_patched(1, Some([1, 1]));
        // The file that isn't the launcher's any more is still there.
        assert_eq!(fs::read(&at).unwrap(), bad);
        assert_eq!(rig.play().await.notice, None);
    }
}

/// It was damaged, and isn't any more when the player comes back. Looking again
/// takes a minute, and nothing large is downloaded.
#[tokio::test(start_paused = true)]
async fn a_game_that_was_put_right_needs_no_download() {
    let rig = Rig::with_base(Target::Windows).await;
    rig.publish_patch(2, [1, 1]);
    let at = rig.at(Target::Windows.paks()[0]);
    let good = fs::read(&at).unwrap();
    let mut bad = good.clone();
    bad[200_000] ^= 1;
    fs::write(&at, &bad).unwrap();
    rig.check().await;
    assert_eq!(rig.start().await.notice, Some(Notice::BaseDamaged));
    fs::write(&at, &good).unwrap();
    let view = rig.start().await;
    rig.is_ready(&view, None);
    assert!(!view.installed.unwrap().damaged);
    assert_eq!(rig.sent(), ALL);
    assert_eq!(rig.installs(), ["install-1"]);
    rig.has_patched(1, Some([1, 1]));
}

/// A file with another length is seen right away, and so is the price.
#[tokio::test(start_paused = true)]
async fn a_game_with_a_missing_file_says_what_a_repair_takes() {
    let rig = Rig::with_base(Target::Linux).await;
    rig.publish_patch(2, [1, 1]);
    fs::remove_file(rig.at(Target::Linux.paks()[1])).unwrap();
    let archive = archive_of(Target::Linux, 1).len() as u64;
    let view = rig.check().await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Ready, None));
    assert_eq!((view.patch, view.total_bytes), (false, archive + ALL));
    assert!(view.installed.unwrap().damaged);
    let view = rig.start().await;
    rig.is_ready(&view, None);
    rig.has_patched(1, Some([1, 1]));
    assert_eq!(rig.installs(), ["install-2"]);
}

/// With the archive still here a damaged game is made again from it. If that
/// one is damaged too, nothing is downloaded before the player says so.
#[tokio::test(start_paused = true)]
async fn a_damaged_game_is_made_again_from_what_is_here() {
    for whole in [true, false] {
        let rig = Rig::with_base(Target::Windows).await;
        rig.publish_patch(2, [1, 1]);
        let archive = archive_of(Target::Windows, 1);
        fs::create_dir_all(rig.vault().join("objects")).unwrap();
        let mut here = archive.clone();
        here[99] ^= u8::from(!whole);
        fs::write(rig.object(&archive), here).unwrap();
        let at = rig.at(Target::Windows.paks()[0]);
        let mut bad = fs::read(&at).unwrap();
        bad[200_000] ^= 1;
        fs::write(&at, &bad).unwrap();
        assert!(rig.check().await.patch);
        let view = rig.start().await;
        let asked = rig.log().iter().any(|what| what.contains(&short(&archive)));
        assert!(!asked);
        if whole {
            rig.is_ready(&view, Some(Notice::Leftover));
            assert_eq!(rig.sent(), ALL);
            rig.has_patched(1, Some([1, 1]));
        } else {
            assert_eq!(view.notice, Some(Notice::BaseDamaged));
            assert_eq!(view.need_bytes, archive.len() as u64 + ALL);
            assert!(rig.transfers().is_empty());
            let view = rig.start().await;
            rig.is_ready(&view, Some(Notice::Leftover));
        }
    }
}

/// The page said that only little or nothing is to be downloaded, and by the
/// click it is the whole game. Whatever happened in between, the page says the
/// new price, and nothing is downloaded before another click.
#[tokio::test(start_paused = true)]
async fn a_small_download_never_becomes_a_large_one_unasked() {
    /// What is on this PC when the price is shown.
    #[derive(Clone, Copy, PartialEq)]
    enum Here {
        /// The game without the patch.
        Base,
        /// The game with it, and the release without it is published again.
        Patched,
        /// A game with a missing file, and the archive.
        BrokenAndArchive,
        /// Only the archive.
        Archive,
    }
    fn first(rig: &Rig) -> PathBuf {
        rig.at(Target::Windows.paks()[0])
    }
    fn lose_archive(rig: &Rig) {
        fs::remove_file(rig.object(&archive_of(Target::Windows, 1))).unwrap();
    }
    fn spoil_archive(rig: &Rig) {
        let mut bad = archive_of(Target::Windows, 1);
        let good = rig.object(&bad);
        bad[99] ^= 1;
        fs::write(good, bad).unwrap();
    }
    fn lose_game(rig: &Rig) {
        fs::remove_file(rig.base().join("active.json")).unwrap();
    }
    fn lose_file(rig: &Rig) {
        fs::remove_file(first(rig)).unwrap();
    }
    fn cut_file(rig: &Rig) {
        fs::write(first(rig), "short").unwrap();
    }
    type Happens = fn(&Rig);
    let (broken, lost) = (Notice::BaseDamaged, Notice::ArchiveLost);
    let cases: [(Here, Happens, Notice); 9] = [
        (Here::Base, lose_file, broken),
        (Here::Base, cut_file, broken),
        (Here::Base, lose_game, Notice::Gone),
        (Here::Patched, lose_file, broken),
        (Here::Patched, lose_game, Notice::Gone),
        (Here::BrokenAndArchive, lose_archive, broken),
        (Here::BrokenAndArchive, spoil_archive, broken),
        (Here::Archive, lose_archive, lost),
        (Here::Archive, spoil_archive, lost),
    ];
    let archive = archive_of(Target::Windows, 1);
    for (n, (here, happens, notice)) in cases.into_iter().enumerate() {
        let rig = match here {
            Here::Base | Here::BrokenAndArchive => Rig::with_base(Target::Windows).await,
            Here::Patched => Rig::with_patch(Target::Windows).await,
            Here::Archive => Rig::on(Some(Target::Windows)).await,
        };
        let small = if here == Here::Patched {
            rig.publish_plain(3);
            0
        } else {
            rig.publish_patch(2, [1, 1]);
            ALL
        };
        if matches!(here, Here::BrokenAndArchive | Here::Archive) {
            fs::create_dir_all(rig.vault().join("objects")).unwrap();
            fs::write(rig.object(&archive), &archive).unwrap();
        }
        if here == Here::BrokenAndArchive {
            lose_file(&rig);
        }
        let view = rig.check().await;
        assert_eq!((view.need_bytes, view.notice), (small, None), "{n}");
        happens(&rig);
        rig.fresh();

        let view = rig.start().await;
        let (phase, large) = (DownloadPhase::Ready, archive.len() as u64 + small);
        assert_eq!((view.phase, view.notice), (phase, Some(notice)), "{n}");
        assert_eq!((view.need_bytes, view.total_bytes), (large, large), "{n}");
        assert!(view.can_start && !view.can_play && !view.patch, "{n}");
        assert!(rig.transfers().is_empty(), "{n}");

        // Now the player knows.
        let view = rig.start().await;
        assert_eq!(view.phase, DownloadPhase::Installed, "{n}");
        assert!(view.can_play, "{n}");
        assert_eq!(rig.sent(), large, "{n}");
        rig.has_patched(1, (small > 0).then_some([1, 1]));
    }
}

/// A part of the archive is here, and the page said what is left of it. Then it
/// has to begin again: it is gone, it is damaged, or the storage can't go on
/// with it. Nobody pays for that before the page said the new price, whatever
/// release it is that somebody with a game takes.
#[tokio::test(start_paused = true)]
async fn a_download_that_has_to_begin_again_says_so_first() {
    type Happens = fn(&Rig, &Path);
    let happens: [(&str, Happens, u64); 5] = [
        ("gone", |_, part| fs::remove_file(part).unwrap(), 0),
        ("shorter", |_, part| fs::write(part, [0; 9]).unwrap(), 0),
        (
            "damaged",
            |_, part| {
                let mut bytes = fs::read(part).unwrap();
                bytes[9] ^= 1;
                fs::write(part, bytes).unwrap();
            },
            1024,
        ),
        // The mock counts a reply that was turned down as if it were the rest.
        ("not continued", |rig, _| rig.fault(Fault::Everything), 1024),
        ("not known", |rig, _| rig.fault(Fault::Status(416)), 1024),
    ];
    for target in BOTH {
        for (what, happens, sent) in happens {
            for back in [false, true] {
                let rig = if back {
                    // A damaged game goes back to the release without the patch.
                    let rig = Rig::with_patch(target).await;
                    fs::remove_file(rig.at(target.paks()[0])).unwrap();
                    rig.publish_plain(3);
                    rig
                } else {
                    let rig = Rig::on(Some(target)).await;
                    rig.publish_patch(2, [1, 1]);
                    rig
                };
                let small = if back { 0 } else { ALL };
                let archive = archive_of(target, 1);
                let part = rig.partial(&archive);
                fs::create_dir_all(part.parent().unwrap()).unwrap();
                fs::write(&part, &archive[..archive.len() - 1024]).unwrap();
                let view = rig.check().await;
                assert_eq!(view.need_bytes - view.have_bytes, 1024 + small);
                happens(&rig, &part);
                rig.fresh();

                let view = rig.start().await;
                let now = (view.phase, view.notice);
                let asks = (DownloadPhase::Ready, Some(Notice::ArchiveLost));
                assert_eq!(now, asks, "{what} {back}");
                let left = view.need_bytes - view.have_bytes;
                let kept = if what == "shorter" { 9 } else { 0 };
                let all = archive.len() as u64 - kept + small;
                assert_eq!(left, all, "{what} {back}");
                assert!(rig.sent() <= sent, "{what} {back}: {}", rig.sent());

                // The player wants it. The nine wrong bytes cost one more click.
                let view = rig.start().await;
                let view = if kept > 0 {
                    assert_eq!(view.notice, Some(Notice::ArchiveLost));
                    rig.start().await
                } else {
                    view
                };
                assert!(view.can_play, "{what} {back}: {:?}", view.notice);
                rig.has_patched(1, (!back).then_some([1, 1]));
            }
        }
    }
}

/// The installation goes away at any point of an update. The page says so, what
/// a new one takes, and waits. Then there is one.
#[tokio::test(start_paused = true)]
async fn a_game_that_goes_away_during_an_update_is_asked_about() {
    for target in BOTH {
        for (at, before) in [("piece", 0), ("piece", 1), ("whoami", 1), ("whoami", 2)] {
            let rig = Rig::with_base(target).await;
            rig.publish_patch(2, [1, 1]);
            assert_eq!(rig.check().await.need_bytes, ALL);
            let active = rig.base().join("active.json");
            rig.fresh();
            for _ in 0..before {
                rig.hook(at, |_| {});
            }
            rig.hook(at, move |_| fs::remove_file(&active).unwrap());
            let view = rig.start().await;
            let archive = archive_of(target, 1).len() as u64;
            let now = (view.phase, view.notice);
            let asks = (DownloadPhase::Ready, Some(Notice::Gone));
            assert_eq!(now, asks, "{at} {before}");
            // The two small files are here now.
            assert_eq!(view.need_bytes, archive, "{at} {before}");
            assert!(view.can_start && view.installed.is_none());
            assert_eq!(rig.sent(), ALL);
            rig.fresh();
            let view = rig.start().await;
            assert!(view.can_play, "{at} {before}: {:?}", view.notice);
            assert_eq!(rig.sent(), archive);
            rig.has_patched(1, Some([1, 1]));
        }
    }
}

/// The drive with the game isn't connected by the click. That is what the page
/// says, and when it is back nothing is different.
#[tokio::test(start_paused = true)]
async fn a_game_on_a_drive_that_is_away_is_not_gone() {
    let rig = Rig::on(Some(Target::Windows)).await;
    let drive = rig.dir.path().join("drive");
    fs::create_dir(&drive).unwrap();
    rig.publish_plain(1);
    rig.check().await;
    rig.choose(&drive).await;
    let view = rig.start().await;
    rig.is_ready(&view, None);
    rig.purge();
    rig.publish_patch(2, [1, 1]);
    assert!(rig.check().await.patch);
    rig.fresh();
    let away = drive.with_extension("away");
    fs::rename(&drive, &away).unwrap();
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::FolderMissing));
    assert!(rig.transfers().is_empty());
    fs::rename(&away, &drive).unwrap();
    rig.update().await;
    assert_eq!(rig.sent(), ALL);
    let games = drive.join("UT4-Season6").join(Target::Windows.id());
    assert!(games.join("install-1/patch-1").exists());
    assert!(!games.join("install-2").exists());
}

/// The same after the update: one of its files costs that file, and one of the
/// game's is asked about.
#[tokio::test(start_paused = true)]
async fn a_repair_costs_what_is_broken() {
    for target in BOTH {
        for n in 0..2 {
            let rig = Rig::with_patch(target).await;
            rig.purge();
            let (path, bytes) = addons(target, [1, 1]).swap_remove(n);
            let at = rig.at(&path);
            let mut bad = bytes.clone();
            bad[100] ^= 1;
            fs::write(&at, &bad).unwrap();
            // As long as the right one, and still never started.
            let view = rig.play().await;
            assert_eq!(view.notice, Some(Notice::Damaged));
            assert!(!view.can_play && view.can_repair);
            assert_eq!(rig.played(), 0);
            rig.fresh();
            let view = rig.repair().await;
            rig.is_ready(&view, Some(Notice::SetAside));
            let by = rig.given();
            assert_eq!(rig.transfers(), get(&bytes, 0, by));
            rig.has_patched(1, Some([1, 1]));
            // Somebody may still want what was there.
            assert_eq!(view.details.len(), 1);
            assert_eq!(fs::read(&view.details[0]).unwrap(), bad);
            assert!(!Path::new(&view.details[0]).starts_with(rig.active().unwrap()));
            assert_eq!(rig.play().await.notice, None);
            // It stays through the next updates, like everything of theirs.
            rig.publish_patch(3, [2, 2]);
            rig.update().await;
            assert_eq!(fs::read(&view.details[0]).unwrap(), bad);

            // Gone altogether, with the file still in the store.
            rig.fresh();
            fs::remove_file(rig.at(&path)).unwrap();
            assert_eq!(rig.play().await.notice, Some(Notice::Damaged));
            let view = rig.repair().await;
            rig.is_ready(&view, None);
            assert!(rig.transfers().is_empty());
            rig.has_patched(1, Some([2, 2]));
        }
    }
    let rig = Rig::with_patch(Target::Windows).await;
    let at = rig.at(Target::Windows.paks()[0]);
    let mut bad = fs::read(&at).unwrap();
    bad[200_000] ^= 1;
    fs::write(&at, &bad).unwrap();
    let view = rig.repair().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Ready, Some(Notice::BaseDamaged))
    );
    // The two files are still here.
    let archive = archive_of(Target::Windows, 1).len() as u64;
    assert_eq!((view.need_bytes, view.reused_bytes), (archive, ALL));
    assert!(rig.transfers().is_empty() && !view.can_play);
    let view = rig.start().await;
    rig.is_ready(&view, Some(Notice::Leftover));
    rig.has_patched(1, Some([1, 1]));
}

/// A file somebody else put where one of the patch goes stays, and nothing is
/// downloaded or changed until it is gone.
#[tokio::test(start_paused = true)]
async fn a_file_in_the_way_is_named_and_left_alone() {
    for target in BOTH {
        let rig = Rig::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        let [cap, _] = target.addons();
        let theirs = rig.at(cap);
        fs::write(&theirs, "an early one").unwrap();
        let before = tree(&rig.base());
        rig.check().await;
        rig.fresh();
        let view = rig.start().await;
        assert_eq!(view.notice, Some(Notice::InTheWay));
        assert_eq!(view.details.len(), 1);
        assert!(Path::new(&view.details[0]).ends_with(cap));
        assert_eq!(rig.log(), ROUND);
        assert!(tree(&rig.base()) == before);
        // Put there while the others were on their way.
        fs::remove_file(&theirs).unwrap();
        let late = theirs.clone();
        rig.hook("piece", move |_| fs::write(late, "an early one").unwrap());
        rig.check().await;
        let view = rig.start().await;
        assert_eq!(view.notice, Some(Notice::InTheWay));
        assert!(tree(&rig.base()) == before);
        fs::remove_file(&theirs).unwrap();
        rig.update().await;
        rig.has_patched(1, Some([1, 1]));
    }
}

/// The other PAKs the game would load: they stop it as before, and the two of
/// the patch don't count as such only where they belong.
#[tokio::test(start_paused = true)]
async fn paks_from_elsewhere_still_stop_the_game() {
    let rig = Rig::with_patch(Target::Windows).await;
    let [cap, _] = Target::Windows.addons();
    let name = cap.rsplit('/').next().unwrap();
    let saved = rig.profile_file("Saved/Paks");
    fs::create_dir_all(&saved).unwrap();
    for theirs in [
        rig.at("UnrealTournament/Content/Paks/custom.pak"),
        rig.at("UnrealTournament/Content/Paks/FrameCap427-LinuxNoEditor.pak"),
        rig.at(&format!("UnrealTournament/Content/Paks/~mods/{name}")),
        saved.join(name),
    ] {
        fs::create_dir_all(theirs.parent().unwrap()).unwrap();
        fs::copy(rig.at(cap), &theirs).unwrap();
        let view = rig.play().await;
        assert_eq!(view.notice, Some(Notice::ExtraPaks), "{theirs:?}");
        assert_eq!(view.details.len(), 1);
        assert_eq!(rig.repair().await.notice, Some(Notice::ExtraPaks));
        assert!(theirs.exists());
        fs::remove_file(&theirs).unwrap();
    }
    assert_eq!((rig.played(), rig.links()), (0, 0));
    assert_eq!(rig.play().await.notice, None);
}

/// The note that this launcher checked the installation is gone, or it is from
/// another PC. All of it is read before it counts, as before.
#[tokio::test(start_paused = true)]
async fn a_game_nobody_checked_is_read_first() {
    let rig = Rig::with_base(Target::Linux).await;
    fs::remove_file(rig.dir.path().join("settings/install.json")).unwrap();
    let rig = rig.restart().await;
    rig.publish_patch(2, [1, 1]);
    let view = rig.check().await;
    assert!(view.patch && !view.installed.unwrap().proven);
    rig.update().await;
    assert_eq!(rig.sent(), ALL);
    fs::remove_file(rig.dir.path().join("settings/install.json")).unwrap();
    let rig = rig.restart().await;
    let view = rig.check().await;
    assert!(!view.can_play && view.can_repair);
    assert_eq!(rig.repair().await.notice, Some(Notice::Intact));
    assert_eq!(rig.play().await.notice, None);
}

// ---- While a game runs ---------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_game_that_runs_is_not_changed() {
    let rig = Rig::with_base(Target::Windows).await;
    rig.publish_patch(2, [1, 1]);
    let before = tree(rig.dir.path().join("home").as_path());
    rig.check().await;
    rig.run_game(true);
    rig.fresh();
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::CloseToUpdate));
    assert_eq!(rig.log(), ROUND);
    assert!(tree(rig.dir.path().join("home").as_path()) == before);

    // Started by hand right before the last step.
    rig.run_game(false);
    rig.check().await;
    let (fake, root) = (rig.fake.clone(), rig.base().parent().unwrap().to_path_buf());
    rig.hook("whoami", |_| {});
    rig.hook("whoami", |_| {});
    rig.hook("whoami", move |_| fake.state().running = vec![root]);
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::CloseToUpdate));
    assert!(tree(rig.dir.path().join("home").as_path()) == before);

    rig.run_game(false);
    rig.fresh();
    rig.update().await;
    assert!(rig.transfers().is_empty());
    rig.has_patched(1, Some([1, 1]));
}

// ---- An update that is interrupted -----------------------------------------------------------

/// The launcher or the PC ended right after the decision, at each point of
/// putting the files into their places. Every time the next start finds all of
/// the new game, and nothing is downloaded. A game that was started by hand in
/// between is waited for.
#[tokio::test(start_paused = true)]
async fn a_patch_that_was_interrupted_is_finished() {
    let (old, new) = ([1, 1], [2, 2]);
    for target in BOTH {
        for first in [None, Some(old)] {
            for placed in 0..=2 {
                for cleared in [false, true] {
                    let rig = Rig::with_base(target).await;
                    if let Some(first) = first {
                        rig.publish_patch(2, first);
                        rig.update().await;
                    }
                    let install = rig.active().unwrap().parent().unwrap().to_path_buf();
                    let before = tree(&install);
                    rig.publish_patch(3, new);
                    rig.update().await;
                    // Back to where it was, but for the receipt.
                    let name = |files: &HashMap<String, Vec<u8>>| {
                        let mut names = files.keys().filter_map(|name| name.split_once('/'));
                        let found = names.find(|(folder, _)| folder.starts_with("patch-"));
                        found.map(|(folder, _)| folder.to_string())
                    };
                    let folder = install.join(name(&tree(&install)).unwrap());
                    fs::remove_file(folder.join("finished")).unwrap();
                    for (path, bytes) in before.iter().filter(|(path, _)| path.contains("patch-")) {
                        let path = install.join(path);
                        fs::create_dir_all(path.parent().unwrap()).unwrap();
                        fs::write(path, bytes).unwrap();
                    }
                    for (n, (path, bytes)) in addons(target, new).iter().enumerate().skip(placed) {
                        let at = install.join("game").join(path);
                        fs::rename(&at, folder.join(digest(bytes).to_string())).unwrap();
                        if let Some(first) = first.filter(|_| !(cleared && n == placed)) {
                            fs::write(&at, &addons(target, first)[n].1).unwrap();
                        }
                    }
                    rig.purge();

                    let rig = rig.restart().await;
                    let view = rig.look().await;
                    assert!(view.can_play);
                    rig.run_game(true);
                    let half = tree(&install);
                    assert_eq!(rig.play().await.notice, Some(Notice::Running));
                    assert!(tree(&install) == half);
                    rig.run_game(false);
                    rig.fresh();
                    let view = rig.play().await;
                    rig.is_ready(&view, None);
                    assert_eq!(
                        (rig.played(), rig.log()),
                        (1, ROUND.map(Into::into).to_vec())
                    );
                    rig.has_patched(1, Some(new));
                    // Nothing of it is left but the list of the last one.
                    let beside = rig.beside();
                    let patch = beside.iter().filter(|name| name.contains("patch-"));
                    assert_eq!((patch.count(), beside.len()), (4, 8), "{beside:?}");
                }
            }
        }
    }
}

/// It ended before the decision. The old game is what there is, and what was
/// prepared goes away.
#[tokio::test(start_paused = true)]
async fn a_patch_that_was_only_prepared_never_counts() {
    let rig = Rig::with_base(Target::Linux).await;
    let install = rig.active().unwrap().parent().unwrap().to_path_buf();
    let before = tree(&install);
    let folder = install.join("patch-1");
    fs::create_dir(&folder).unwrap();
    for (_, bytes) in addons(Target::Linux, [1, 1]) {
        fs::write(folder.join(digest(&bytes).to_string()), &bytes[..100]).unwrap();
    }
    fs::write(folder.join(".tmpAb12Zz"), "{\"pur").unwrap();
    // One with something that isn't the launcher's.
    fs::create_dir(install.join("patch-7")).unwrap();
    fs::write(install.join("patch-7/mine.txt"), "mine").unwrap();
    let rig = rig.restart().await;
    assert!(rig.look().await.can_play);
    assert_eq!(rig.play().await.notice, None);
    assert!(!folder.exists());
    assert_eq!(tree(&install).len(), before.len() + 1);
    assert_eq!(fs::read(install.join("patch-7/mine.txt")).unwrap(), b"mine");
}

/// Somebody took a file away between the decision and the end. The game doesn't
/// start with one of two, and a repair costs that one.
#[tokio::test(start_paused = true)]
async fn half_a_patch_is_never_played() {
    let rig = Rig::with_patch(Target::Windows).await;
    let install = rig.active().unwrap().parent().unwrap().to_path_buf();
    let [cap, _] = Target::Windows.addons();
    fs::remove_file(rig.at(cap)).unwrap();
    fs::remove_file(install.join("patch-1/finished")).unwrap();
    rig.purge();
    let rig = rig.restart().await;
    rig.look().await;
    let view = rig.play().await;
    assert_eq!((view.notice, rig.played()), (Some(Notice::Damaged), 0));
    let view = rig.repair().await;
    rig.is_ready(&view, None);
    assert_eq!(rig.sent(), SIZES[0] as u64);
    rig.has_patched(1, Some([1, 1]));
}

// ---- Back to the release before --------------------------------------------------------------

/// A later release without the files takes them out again, whether they came
/// with the game or after it. Nothing else goes, and nothing is downloaded.
#[tokio::test(start_paused = true)]
async fn a_rollback_takes_out_what_the_patch_put_in() {
    for target in BOTH {
        for fresh in [false, true] {
            let rig = if fresh {
                let rig = Rig::on(Some(target)).await;
                rig.publish_patch(2, [1, 1]);
                rig.update().await;
                assert_eq!(rig.play().await.notice, None);
                rig.fresh();
                rig
            } else {
                Rig::with_patch(target).await
            };
            let base = written(&rig.active().unwrap(), &game(target, 1));
            let list = rig.mod_ini();
            let note = rig.at("UnrealTournament/Content/Paks/note.txt");
            fs::write(&note, "mine").unwrap();
            // An older one is refused, whatever it says.
            rig.publish_plain(1);
            assert_eq!(rig.check().await.notice, Some(Notice::RolledBack));
            rig.publish_plain(3);
            let view = rig.check().await;
            assert_eq!((view.phase, view.total_bytes), (DownloadPhase::Ready, 0));
            assert!(view.patch && !view.can_play);
            // The one that isn't published any more doesn't start.
            assert!(rig.downloads.begin_play().is_none());
            let view = rig.start().await;
            rig.is_ready(&view, None);
            assert!(rig.transfers().is_empty());
            assert_eq!(rig.installs(), ["install-1"]);
            assert_eq!(fs::read(&note).unwrap(), b"mine");
            fs::remove_file(&note).unwrap();
            rig.has_patched(1, None);
            assert_eq!(written(&rig.active().unwrap(), &game(target, 1)), base);
            // More characters to choose from hurt nobody.
            assert_eq!(rig.mod_ini(), list);
            assert_eq!(rig.play().await.notice, None);
            assert_eq!(rig.repair().await.notice, Some(Notice::Intact));
            let rig = rig.restart().await;
            assert!(rig.look().await.can_play);

            // And in again.
            rig.publish_patch(4, [1, 1]);
            rig.forget_log();
            rig.update().await;
            assert_eq!(rig.sent(), ALL);
            rig.has_patched(1, Some([1, 1]));
            assert_eq!(rig.mod_ini(), list);
        }
    }
}

/// One of them was changed by somebody since: it can't stay, the game would
/// load it, and it isn't the launcher's to delete.
#[tokio::test(start_paused = true)]
async fn a_rollback_keeps_what_somebody_changed() {
    let rig = Rig::with_patch(Target::Windows).await;
    let [_, esp] = Target::Windows.addons();
    fs::write(rig.at(esp), "theirs").unwrap();
    rig.publish_plain(3);
    rig.check().await;
    let view = rig.start().await;
    rig.is_ready(&view, Some(Notice::SetAside));
    rig.has_patched(1, None);
    assert_eq!(fs::read(&view.details[0]).unwrap(), b"theirs");
    assert_eq!(rig.play().await.notice, None);
}

/// Another program has one of them open, so that it can't be removed yet. It is
/// still known whose it is when it can be.
#[cfg(windows)]
#[tokio::test(start_paused = true)]
async fn a_rollback_that_was_held_up_is_finished_later() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let rig = Rig::with_patch(Target::Windows).await;
    let [cap, esp] = Target::Windows.addons();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(rig.at(esp))
        .unwrap();
    rig.publish_plain(3);
    rig.update().await;
    assert!(!rig.at(cap).exists() && rig.at(esp).exists());
    for _ in 0..2 {
        let view = rig.play().await;
        assert_eq!((view.notice, rig.played()), (Some(Notice::ExtraPaks), 0));
        assert!(Path::new(&view.details[0]).ends_with(esp));
    }
    drop(held);
    let rig = rig.restart().await;
    rig.look().await;
    let view = rig.play().await;
    rig.is_ready(&view, None);
    assert_eq!(rig.played(), 1);
    rig.has_patched(1, None);
    assert!(rig.transfers().is_empty());
}

/// A virus scanner has both open for a moment just when they are to go. That is
/// no reason to give up and call the game damaged.
#[cfg(windows)]
#[tokio::test(start_paused = true)]
async fn a_file_that_is_busy_for_a_moment_is_waited_for() {
    use std::os::windows::fs::OpenOptionsExt as _;

    for next in [None, Some([2, 2])] {
        let rig = Rig::with_patch(Target::Windows).await;
        match next {
            Some(made) => rig.publish_patch(3, made),
            None => rig.publish_plain(3),
        }
        let busy = Target::Windows.addons().map(|path| rig.at(path));
        rig.check().await;
        rig.hook("whoami", |_| {});
        rig.hook("whoami", |_| {});
        rig.hook("whoami", move |_| {
            let held = busy.map(|path| {
                let mut options = fs::OpenOptions::new();
                options.read(true).share_mode(1).open(path).unwrap()
            });
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                drop(held);
            });
        });
        let view = rig.start().await;
        rig.is_ready(&view, None);
        rig.has_patched(1, next);
    }
}

/// A new game after a patched one: that one goes as a whole.
#[tokio::test(start_paused = true)]
async fn a_new_game_leaves_nothing_of_a_patched_one() {
    for target in BOTH {
        for made in [[1, 1], [2, 2]] {
            let rig = Rig::with_patch(target).await;
            let (document, files) = patched(3, &GAMES.map(|(target, _)| (target, 2)), made);
            rig.publish_document(&document, &files);
            let view = rig.check().await;
            assert!(!view.patch && !view.installed.as_ref().unwrap().damaged);
            let here = if made == [1, 1] { ALL } else { 0 };
            assert_eq!(view.reused_bytes, here);
            let view = rig.start().await;
            rig.is_ready(&view, None);
            rig.has_patched(2, Some(made));
            assert_eq!(rig.installs(), ["install-2"]);
        }
    }
}

// ---- The player's settings ---------------------------------------------------------------------

/// Whatever the player has in the file and on the list stays, and it is done
/// once.
#[tokio::test(start_paused = true)]
async fn the_list_of_characters_keeps_what_the_player_has() {
    let rig = Rig::with_base(Target::Windows).await;
    rig.publish_patch(2, [1, 1]);
    let before = "; mine\r\n[HUD]\r\nScale=0.9\r\n[ForceModels]\r\nAllowModels=Mine, ch_sapphire // x\r\nbEnemy=True\r\n";
    fs::write(rig.profile_file(MOD), before).unwrap();
    rig.update().await;
    let rest = MODELS.replace("CH_Sapphire,", "");
    let after = before.replace("ch_sapphire", &format!("ch_sapphire,{rest}"));
    assert_eq!(rig.mod_ini(), after);
    let all = tree(&rig.dir.path().join("profiles"));
    let copies: Vec<_> = all
        .iter()
        .filter(|(name, _)| name.contains("/Backups/"))
        .collect();
    assert_eq!(copies.len(), 1, "{:?}", all.keys());
    assert_eq!(copies[0].1, before.as_bytes());
    for _ in 0..3 {
        assert_eq!(rig.play().await.notice, None);
    }
    assert!(tree(&rig.dir.path().join("profiles")) == all);
}

/// The file can't be changed, or nobody can say what it means. The game starts
/// all the same, it is said, and the next start gets it done, without another
/// download.
#[tokio::test(start_paused = true)]
async fn a_list_that_cannot_be_changed_is_tried_again() {
    let twice = b"[ForceModels]\r\nAllowModels=A\r\nAllowModels=B\r\n".to_vec();
    let broken = b"[Clan]\r\nName=f\xF3x\r\n".to_vec();
    for (bytes, locked) in [
        (twice, false),
        (broken, false),
        (b"[A]\r\nB=1".to_vec(), true),
    ] {
        let rig = Rig::with_base(Target::Windows).await;
        rig.publish_patch(2, [1, 1]);
        let at = rig.profile_file(MOD);
        fs::write(&at, &bytes).unwrap();
        let lock = |on: bool| {
            let mut permissions = fs::metadata(&at).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(on);
            fs::set_permissions(&at, permissions).unwrap();
        };
        lock(locked);
        let before = tree(&rig.dir.path().join("profiles"));
        rig.check().await;
        let view = rig.start().await;
        rig.is_ready(&view, Some(Notice::Roster));
        assert!(Path::new(&view.details[0]).ends_with(MOD));
        rig.fresh();
        let view = rig.play().await;
        rig.is_ready(&view, Some(Notice::Roster));
        assert_eq!(rig.played(), 1);
        assert!(tree(&rig.dir.path().join("profiles")) == before);
        lock(false);
        if !locked {
            fs::write(&at, "[Clan]\r\nName=fox\r\n").unwrap();
        }
        assert_eq!(rig.play().await.notice, None);
        assert!(rig.mod_ini().contains(MODELS));
        assert!(rig.transfers().is_empty());
    }
}

/// The player has settings of MutTeamSkins, which the game takes over as long as
/// it has none of its own. So it gets to do that before the list is made, for
/// somebody who has the game and for somebody new whose file is a copy.
#[tokio::test(start_paused = true)]
async fn the_list_waits_for_the_game_to_take_over_team_skins() {
    const THEIRS: &str = "[TeamSkins.Enable]\r\nStyle=2\r\nArmour=1\r\n\r\n\
                          [TeamSkins.SkinColour.Enemy]\r\nH=293.478241\r\n";
    for fresh in [false, true] {
        let rig = if fresh {
            let rig = Rig::on(Some(Target::Windows)).await;
            let classic = "home/Documents/UnrealTournament/Saved/Config/Mod.ini";
            let classic = rig.dir.path().join(classic);
            fs::create_dir_all(classic.parent().unwrap()).unwrap();
            fs::write(&classic, THEIRS).unwrap();
            rig
        } else {
            let rig = Rig::with_base(Target::Windows).await;
            fs::write(rig.profile_file(MOD), THEIRS).unwrap();
            rig
        };
        rig.publish_patch(2, [1, 1]);
        rig.check().await;
        let view = rig.start().await;
        rig.is_ready(&view, Some(Notice::RosterLater));
        assert!(view.details.is_empty());
        for n in 1..=2 {
            let view = rig.play().await;
            rig.is_ready(&view, Some(Notice::RosterLater));
            assert_eq!((rig.played(), rig.mod_ini()), (n, THEIRS.to_string()));
        }
        assert!(!rig.profile_file("Backups").exists());
        // What the game writes when it has.
        let taken = format!(
            "{THEIRS}\r\n[ForceModels]\r\nEnabled=True\r\nStyle=2\r\n\r\n\
             [ForceModels.Versioning]\r\nMigratedFromTeamSkins=1\r\n"
        );
        fs::write(rig.profile_file(MOD), &taken).unwrap();
        for _ in 0..2 {
            let view = rig.play().await;
            rig.is_ready(&view, None);
            let list = format!("[ForceModels]\r\nAllowModels={MODELS}\r\n");
            assert_eq!(rig.mod_ini(), taken.replace("[ForceModels]\r\n", &list));
        }
        assert!(rig.profile_file("Backups").exists());
    }
}

/// A start can have more to say than one thing, and none of it is lost.
#[tokio::test(start_paused = true)]
async fn everything_there_is_to_say_is_said() {
    let rig = Rig::with_base(Target::Linux).await;
    fs::write(rig.profile_file(MOD), "[TeamSkins.Enable]\n").unwrap();
    rig.publish_patch(2, [1, 1]);
    rig.check().await;
    rig.start().await;
    let started = Started { no_vulkan: true };
    rig.fake.state().starts.push_back(Ok(started));
    let view = rig.play().await;
    rig.is_ready(&view, Some(Notice::NoVulkan));
    assert_eq!(view.more, [(Notice::RosterLater, Vec::new())]);
    // The next job begins without it.
    let view = rig.repair().await;
    rig.is_ready(&view, Some(Notice::Intact));
    assert!(view.more.is_empty());
}

/// Settings from UT4 4.15 replace the file byte for byte, as they say. The
/// characters are back with the next start, and what was imported stays.
#[tokio::test(start_paused = true)]
async fn an_import_is_followed_by_the_list() {
    const THEIRS: &[u8] = b"[UTPUGS_STATS]\nSendStats=True\n[ForceModels]\nAllowModels=Old";
    let rig = Rig::with_patch(Target::Windows).await;
    let classic = "home/Documents/UnrealTournament/Saved/Config/Mod.ini";
    let classic = rig.dir.path().join(classic);
    fs::create_dir_all(classic.parent().unwrap()).unwrap();
    fs::write(&classic, THEIRS).unwrap();
    let before = tree(&rig.dir.path().join("profiles"));
    // Looked at, and not imported: nothing happens.
    rig.press(rig.downloads.begin_preview()).await;
    assert!(tree(&rig.dir.path().join("profiles")) == before);
    rig.press(rig.downloads.begin_preview()).await;
    let parts = [Category::Mod];
    let view = rig.press(rig.downloads.begin_import(&parts)).await;
    assert_eq!(view.notice, None);
    assert_eq!(fs::read(rig.profile_file(MOD)).unwrap(), THEIRS);
    let view = rig.play().await;
    rig.is_ready(&view, None);
    let theirs = std::str::from_utf8(THEIRS).unwrap();
    assert_eq!(rig.mod_ini(), format!("{theirs},{MODELS}"));
    assert_eq!(fs::read(&classic).unwrap(), THEIRS);
}

// ---- What the page is given -----------------------------------------------------------------------

pub(super) async fn views(keep: &mut impl FnMut(&str, Value)) {
    let rig = Rig::with_base(Target::Windows).await;
    rig.publish_patch(2, [1, 1]);
    rig.check().await;
    keep("patch_ready", now(&rig));
    fs::write(rig.at(Target::Windows.addons()[0]), "theirs").unwrap();
    rig.start().await;
    keep("in_the_way", now(&rig));
    fs::remove_file(rig.at(Target::Windows.addons()[0])).unwrap();
    rig.run_game(true);
    rig.start().await;
    keep("close_to_update", now(&rig));
    rig.run_game(false);
    fs::write(rig.profile_file(MOD), "[ForceModels]\n+AllowModels=A\n").unwrap();
    rig.fresh();
    rig.start().await;
    for (name, phase_name) in [
        ("patch_examining", "examining"),
        ("patch_activating", "activating"),
    ] {
        keep(name, first(&rig, &phase(phase_name)));
    }
    keep("roster", now(&rig));
    fs::write(rig.profile_file(MOD), "[TeamSkins.Enable]\nStyle=2\n").unwrap();
    rig.play().await;
    keep("roster_later", now(&rig));
    let started = Started { no_vulkan: true };
    rig.fake.state().starts.push_back(Ok(started));
    rig.play().await;
    keep("two_notices", now(&rig));
    fs::write(rig.at(Target::Windows.addons()[1]), "theirs").unwrap();
    rig.repair().await;
    keep("set_aside", now(&rig));
    rig.publish_plain(3);
    rig.check().await;
    keep("patch_back", now(&rig));
    let at = rig.at(Target::Windows.paks()[0]);
    let mut bad = fs::read(&at).unwrap();
    bad[0] ^= 1;
    fs::write(&at, bad).unwrap();
    rig.publish_patch(4, [2, 2]);
    rig.check().await;
    rig.start().await;
    keep("base_damaged", now(&rig));
    rig.check().await;
    keep("damaged_ready", now(&rig));
    let rig = rig.restart().await;
    rig.look().await;
    keep("idle_damaged", now(&rig));

    // Somebody who only has the download.
    let rig = Rig::on(Some(Target::Windows)).await;
    rig.publish_patch(2, [1, 1]);
    let archive = archive_of(Target::Windows, 1);
    fs::create_dir_all(rig.vault().join("objects")).unwrap();
    fs::write(rig.object(&archive), &archive).unwrap();
    rig.check().await;
    fs::remove_file(rig.object(&archive)).unwrap();
    rig.start().await;
    keep("archive_lost", now(&rig));
}

// Start with a price for a short resume. The partial disappears before the click.
#[tokio::test(start_paused = true)]
async fn review329_lost_partial_needs_a_new_quote() {
    let mut failures = Vec::new();
    for target in BOTH {
        let rig = Rig::on(Some(target)).await;
        rig.publish_patch(2, [1, 1]);
        let archive = archive_of(target, 1);
        let part = rig.partial(&archive);
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        fs::write(&part, &archive[..archive.len() - 1024]).unwrap();
        let view = rig.check().await;
        let shown = view.need_bytes - view.have_bytes;
        assert_eq!(shown, 1024 + ALL);
        fs::remove_file(part).unwrap();
        rig.fresh();
        let view = rig.start().await;
        println!(
            "{target:?} lost partial: shown={shown} sent={} phase={:?} notice={:?} transfers={:?}",
            rig.sent(),
            view.phase,
            view.notice,
            rig.transfers()
        );
        if !rig.transfers().is_empty() {
            failures.push((target, rig.sent()));
        }
    }
    assert!(failures.is_empty(), "Failed on {failures:?}");
}

// Losing the receipt during a transfer must not mark a new full install verified.
#[tokio::test(start_paused = true)]
async fn review329_receipt_lost_mid_patch_needs_a_new_quote() {
    let mut failures = Vec::new();
    for target in BOTH {
        let rig = Rig::with_base(target).await;
        rig.publish_patch(2, [1, 1]);
        assert_eq!(rig.check().await.need_bytes, ALL);
        let active = rig.base().join("active.json");
        rig.fresh();
        rig.hook("piece", move |_| fs::remove_file(&active).unwrap());
        let view = rig.start().await;
        println!(
            "{target:?} receipt lost: sent={} phase={:?} notice={:?} need={} can_start={}",
            rig.sent(),
            view.phase,
            view.notice,
            view.need_bytes,
            view.can_start
        );
        assert!(rig.sent() <= ALL);
        if view.phase == DownloadPhase::Verified && !view.can_start {
            failures.push((target, 0));
        }
        if view.can_start && view.phase == DownloadPhase::Verified {
            rig.fresh();
            let next = rig.start().await;
            println!(
                "Install click: sent={} phase={:?} notice={:?} transfers={:?}",
                rig.sent(),
                next.phase,
                next.notice,
                rig.transfers()
            );
            if !rig.transfers().is_empty() {
                failures.push((target, rig.sent()));
            }
        }
    }
    assert!(failures.is_empty(), "Failed on {failures:?}");
}

// A return to v2 can start with a broken installation AND an invalid cached archive.
#[tokio::test(start_paused = true)]
async fn review329_bad_cache_during_rollback_needs_a_new_quote() {
    let mut failures = Vec::new();
    for target in BOTH {
        let rig = Rig::with_patch(target).await;
        rig.publish_plain(3);
        let mut archive = archive_of(target, 1);
        let at = rig.object(&archive);
        archive[99] ^= 1;
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(&at, &archive).unwrap();
        fs::remove_file(rig.at(target.paks()[0])).unwrap();
        let view = rig.check().await;
        println!(
            "{target:?} rollback shown: need={} phase={:?} can_start={}",
            view.need_bytes, view.phase, view.can_start
        );
        if view.need_bytes == 0 && view.can_start {
            rig.fresh();
            let view = rig.start().await;
            println!(
                "Rollback: sent={} phase={:?} notice={:?} transfers={:?}",
                rig.sent(),
                view.phase,
                view.notice,
                rig.transfers()
            );
            if !rig.transfers().is_empty() {
                failures.push((target, rig.sent()));
            }
        }
    }
    assert!(failures.is_empty(), "Failed on {failures:?}");
}

// UE FParse::LineExtended reads unquoted pipes as separate logical INI lines.
#[tokio::test(start_paused = true)]
async fn review329_team_skins_in_chained_ini_must_stay_for_native_import() {
    let mut failures = Vec::new();
    for target in BOTH {
        let rig = Rig::with_base(target).await;
        let old = "[TeamSkins.Enable]|Style=2\r\nArmour=1\r\n";
        fs::write(rig.profile_file(MOD), old).unwrap();
        rig.publish_patch(2, [1, 1]);
        rig.check().await;
        let view = rig.start().await;
        rig.is_ready(&view, Some(Notice::RosterLater));
        println!(
            "{target:?} legacy: notice={:?} has ForceModels={}",
            view.notice,
            rig.mod_ini().contains("[ForceModels]")
        );
        if rig.mod_ini() != old {
            failures.push(target);
        }
    }
    assert!(failures.is_empty(), "Failed on {failures:?}");
}
