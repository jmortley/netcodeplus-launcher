//! Releases with a game: installing, updating, repairing and playing it.
//!
//! The same scripted world as for the downloads, with small games in real
//! archives, signed like real ones, and folders on this PC. No game is started:
//! [`Fake::start_game`] only notes what would have been.

mod patch;

use std::io::Write as _;

use super::super::{programs, runs_in};
use super::*;

type Game = Vec<(String, Vec<u8>)>;

const BOTH: [Target; 2] = [Target::Windows, Target::Linux];
/// The profile version, unlike any real one so far.
pub(super) const PROFILE: u32 = 4711;

/// A game for `target`. Every `build` has another season PAK.
fn game(target: Target, build: u64) -> Game {
    let [base, season] = target.paks();
    let mut game: Game = vec![
        (base.into(), content(7, 300 * KIB)),
        (season.into(), content(100 + build, 90 * KIB)),
        (
            "Engine/Config/With a space.ini".into(),
            b"[Same]\r\n".to_vec(),
        ),
    ];
    for name in target.programs().iter().copied().chain([target.program()]) {
        if !game.iter().any(|(path, _)| path == name) {
            game.push((
                name.into(),
                format!("{name} for {}\n", target.id()).into_bytes(),
            ));
        }
    }
    game
}

/// The archive `target` uses, as plain as it gets.
fn pack(target: Target, game: &Game) -> Vec<u8> {
    let root = target.package_root();
    if target == Target::Windows {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (path, bytes) in game {
            zip.start_file(format!("{root}/{path}"), options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        return zip.finish().unwrap().into_inner();
    }
    let mut tar = Vec::new();
    for (path, bytes) in game {
        let mut header = [0; 512];
        let mut put = |at: usize, text: &str| {
            header[at..at + text.len()].copy_from_slice(text.as_bytes());
        };
        let name = format!("{root}/{path}");
        // The two halves a long name is kept in.
        let cut = name[..name.len().min(101)].rfind('/').unwrap_or(0);
        if name.len() > 100 {
            put(345, &name[..cut]);
            put(0, &name[cut + 1..]);
        } else {
            put(0, &name);
        }
        put(100, "0000644\0");
        put(124, &format!("{:011o}\0", bytes.len()));
        put(136, "00000000000\0");
        put(148, "        0");
        put(257, "ustar\x0000");
        let sum: u32 = header.iter().copied().map(u32::from).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar.extend(header);
        tar.extend(bytes);
        tar.resize(tar.len().next_multiple_of(512), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    tar
}

/// What the signed list says about one system's game.
fn package(target: Target, game: &Game, archive: &[u8]) -> Value {
    let files: Vec<_> = game
        .iter()
        .map(|(path, bytes)| {
            json!({ "path": path, "content_sha256": digest(bytes), "unpacked_bytes": bytes.len() })
        })
        .collect();
    json!({
        "archive_format": target.format(),
        "sha256": digest(archive),
        "size_bytes": archive.len(),
        "unpacked_size_bytes": game.iter().map(|(_, bytes)| bytes.len()).sum::<usize>(),
        "files": files,
    })
}

/// The list of a release with these games, and the archives to go with it.
fn release(sequence: u64, games: &[(Target, u64)]) -> (Value, Files) {
    let mut document = document(sequence, &Vec::new());
    let mut targets = serde_json::Map::new();
    let mut archives = Vec::new();
    for (target, build) in games {
        let game = game(*target, *build);
        let archive = pack(*target, &game);
        targets.insert(target.id().into(), package(*target, &game, &archive));
        archives.push((target.id(), archive));
    }
    let fields = document.as_object_mut().unwrap();
    fields.remove("files");
    fields.insert("schema_version".into(), json!(2));
    fields.insert("profile_version".into(), json!(PROFILE));
    fields.insert("targets".into(), Value::Object(targets));
    (document, archives)
}

fn unpacked(game: &Game) -> u64 {
    game.iter().map(|(_, bytes)| bytes.len() as u64).sum()
}

fn archive_of(target: Target, build: u64) -> Vec<u8> {
    pack(target, &game(target, build))
}

impl Rig {
    /// A PC with that system, and the first release for both.
    pub(super) async fn with_games(target: Target) -> Self {
        let rig = Self::on(Some(target)).await;
        rig.publish_games(1, &[(Target::Windows, 1), (Target::Linux, 1)]);
        rig
    }

    /// The first release is installed on it.
    pub(super) async fn installed(target: Target) -> Self {
        let rig = Self::with_games(target).await;
        rig.check().await;
        let view = rig.start().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
        rig.forget_log();
        rig
    }

    pub(super) fn publish_games(&self, sequence: u64, games: &[(Target, u64)]) {
        let (document, archives) = release(sequence, games);
        self.publish_document(&document, &archives);
    }

    fn own(&self) -> Target {
        self.target.expect("a system with a game")
    }

    /// The folder for this PC's games: `…/UT4-Season6/<system>`.
    pub(super) fn base(&self) -> PathBuf {
        let folder = self.dir.path().join("home/Programs/UT4-Season6");
        folder.join(self.own().id())
    }

    /// The folder of the game that is played, by what is on the drive.
    fn active(&self) -> Option<PathBuf> {
        let receipt: Value =
            serde_json::from_slice(&fs::read(self.base().join("active.json")).ok()?).ok()?;
        Some(self.base().join(receipt["install"].as_str()?).join("game"))
    }

    /// The folders of all installations, finished or not.
    fn installs(&self) -> Vec<String> {
        let entries = fs::read_dir(self.base()).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries
            .map(|entry| entry.file_name().into_string().unwrap())
            .filter(|name| name.starts_with("install-"))
            .collect();
        names.sort();
        names
    }

    /// The game that is played is that build, whole, with nothing else in it.
    #[track_caller]
    fn has_game(&self, build: u64) {
        let active = self.active().expect("an installation");
        let expected: HashMap<_, _> = game(self.own(), build).into_iter().collect();
        assert!(tree(&active) == expected, "not build {build}");
    }

    pub(super) async fn look(&self) -> DownloadView {
        self.press(self.downloads.begin_look()).await
    }

    async fn repair(&self) -> DownloadView {
        self.press(self.downloads.begin_repair()).await
    }

    pub(super) async fn play(&self) -> DownloadView {
        self.press(self.downloads.begin_play()).await
    }

    async fn choose(&self, folder: &Path) -> DownloadView {
        self.fake.state().picks.push_back(folder.to_path_buf());
        self.press(self.downloads.begin_choose()).await
    }

    fn played(&self) -> usize {
        self.fake.state().played.len()
    }

    fn accepted(&self) -> u64 {
        let record = fs::read(self.dir.path().join("settings/accepted.json")).unwrap();
        let record: Value = serde_json::from_slice(&record).unwrap();
        record["sequence"].as_u64().unwrap()
    }

    /// The phases the page has seen, in the order they first came up.
    fn phases(&self) -> Vec<String> {
        let mut phases: Vec<String> = Vec::new();
        for text in &self.fake.state().views {
            let view: Value = serde_json::from_str(text).unwrap();
            let phase = view["phase"].as_str().unwrap();
            if !phases.iter().any(|seen| seen == phase) {
                phases.push(phase.into());
            }
        }
        phases
    }
}

// ---- The way it should go ------------------------------------------------------

/// From nothing to a running game, on both systems: one archive is asked for,
/// and it is the right one.
#[tokio::test(start_paused = true)]
async fn a_game_is_downloaded_installed_and_played() {
    for target in BOTH {
        let rig = Rig::with_games(target).await;
        let view = rig.check().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Ready, None));
        assert_eq!((view.platform, view.installable), (Some(target), true));
        let archive = archive_of(target, 1);
        let size = archive.len() as u64;
        assert_eq!((view.total_bytes, view.need_bytes), (size, size));
        assert_eq!(view.unpacked_bytes, unpacked(&game(target, 1)));
        // Both the download and the game go to this one drive.
        assert!(view.room_bytes > size + view.unpacked_bytes);
        assert_eq!((view.free_bytes, view.elsewhere_bytes), (Some(1 << 40), 0));
        let folder = view.folder.clone().expect("a usual folder");
        assert!(Path::new(&folder).ends_with("home/Programs/UT4-Season6"));
        // So far nothing was made there.
        assert!(!Path::new(&folder).exists());
        assert!(view.can_start && view.can_choose && !view.can_play && !view.can_repair);
        assert_eq!(view.installed, None);

        rig.forget_log();
        rig.fake.state().views.clear();
        let view = rig.start().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
        let installed = view.installed.clone().expect("installed");
        assert_eq!(installed.build, "s6-test-1");
        assert_eq!((installed.current, installed.proven), (Some(true), true));
        assert!(view.can_play && view.can_repair && view.can_check);
        assert!(!view.can_start && !view.can_choose && !view.can_cancel);
        assert_eq!(view.room_bytes, 0);

        // Asked who and what at the start, after the download, and before the
        // game counts as installed; and for this one archive.
        let round = ["whoami", "manifest", "minisig", "slhdsa"];
        let name = short(&archive);
        let fetched = [format!("link {name}"), format!("get {name} 0 by 1")];
        let expected: Vec<_> = round
            .iter()
            .map(ToString::to_string)
            .chain(fetched)
            .chain(round.iter().chain(&round).map(ToString::to_string))
            .collect();
        assert_eq!(rig.log(), expected);
        assert_eq!(
            rig.phases(),
            [
                "starting",
                "scanning",
                "downloading",
                "verifying",
                "finishing",
                "unpacking",
                "proving",
                "activating",
                "installed"
            ]
        );

        rig.has_game(1);
        assert_eq!(rig.installs(), ["install-1"]);
        let verified = fs::read(rig.vault().join("verified.json")).unwrap();
        let verified: Value = serde_json::from_slice(&verified).unwrap();
        assert_eq!(verified["target"], json!(target));
        assert_eq!(verified["archive_sha256"], json!(digest(&archive)));

        rig.forget_log();
        let view = rig.play().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
        assert_eq!(rig.log(), round);
        let (plan, name) = rig.fake.state().played.pop().expect("started");
        assert_eq!(name.expect("suggested").as_str(), NICKNAME);
        let real = rig.active().unwrap().canonicalize().unwrap();
        assert_eq!(plan.target(), target);
        assert_eq!(
            plan.program().canonicalize().unwrap(),
            real.join(target.program()).canonicalize().unwrap()
        );
        let profile = rig.dir.path().join("profiles").join(PROFILE.to_string());
        let user_dir = format!("-UserDir={}", profile.display());
        assert!(plan.arguments().iter().any(|word| *word == *user_dir));
        assert!(profile.join("Saved/Config/Mod.ini").is_file());
    }
}

/// The older kind of release stays what it was: a download.
#[tokio::test(start_paused = true)]
async fn loose_files_are_never_installed() {
    let rig = Rig::new().await;
    let view = rig.check().await;
    assert!(!view.installable && !view.can_choose);
    let view = rig.start().await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Verified, None));
    assert_eq!((view.room_bytes, view.unpacked_bytes), (0, 0));
    assert!(!view.can_start && !view.can_play && !view.can_repair && !view.can_choose);
    assert!(rig.downloads.begin_play().is_none() && rig.downloads.begin_repair().is_none());
    assert!(tree(&rig.dir.path().join("home")).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_pc_without_a_game_asks_for_none() {
    for (target, games, notice) in [
        (None, &BOTH[..], Notice::Unsupported),
        (
            Some(Target::Linux),
            &[Target::Windows][..],
            Notice::NoTarget,
        ),
        (
            Some(Target::Windows),
            &[Target::Linux][..],
            Notice::NoTarget,
        ),
    ] {
        let rig = Rig::on(target).await;
        let games: Vec<_> = games.iter().map(|target| (*target, 1)).collect();
        rig.publish_games(1, &games);
        let view = rig.check().await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Unavailable, Some(notice))
        );
        assert_eq!((view.platform, view.total_bytes), (target, 0));
        assert!(!view.installable && !view.can_start && !view.can_choose && view.can_check);
        assert!(rig.downloads.begin_start().is_none());
        assert!(rig.downloads.begin_choose().is_none());
        assert_eq!(rig.links(), 0);
        assert!(rig.stored().is_empty());

        // As soon as there is one it can be had.
        if target.is_some() {
            rig.publish_games(2, &[(Target::Windows, 1), (Target::Linux, 1)]);
            assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
            assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
        }
    }
}

/// After a restart the launcher knows what is installed without asking anybody.
#[tokio::test(start_paused = true)]
async fn an_installation_is_still_there_after_a_restart() {
    let rig = Rig::installed(Target::Linux).await.restart().await;
    let view = rig.look().await;
    assert!(rig.log().is_empty());
    assert_eq!(
        (view.phase, view.build.clone()),
        (DownloadPhase::Idle, None)
    );
    let installed = view.installed.clone().expect("found");
    assert_eq!((installed.current, installed.proven), (None, true));
    assert!(view.can_play && view.can_repair && view.can_check && !view.can_choose);
    // Once is enough.
    assert!(rig.downloads.begin_look().is_none());

    let view = rig.play().await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
    assert_eq!((rig.played(), rig.links()), (1, 0));
}

/// A look that was ended by a click is made up for.
#[tokio::test(start_paused = true)]
async fn an_installation_is_found_even_if_the_first_check_fails() {
    let rig = Rig::installed(Target::Windows).await.restart().await;
    let look = rig.downloads.begin_look();
    assert!(rig.downloads.begin_look().is_none());
    offline(&rig.fake);
    let check = rig.downloads.begin_check();
    rig.press(look).await;
    let view = rig.press(check).await;
    assert_eq!(view.notice, Some(Notice::Unavailable));
    assert_eq!(view.installed, None);
    assert!(rig.look().await.installed.is_some());
}

// ---- Updates -------------------------------------------------------------------

/// A release for the other system only is no update here.
#[tokio::test(start_paused = true)]
async fn an_update_for_the_other_system_changes_nothing() {
    for (target, games) in [
        (Target::Windows, [(Target::Windows, 1), (Target::Linux, 2)]),
        (Target::Linux, [(Target::Windows, 2), (Target::Linux, 1)]),
    ] {
        let rig = Rig::installed(target).await;
        let before = tree(&rig.base());
        rig.publish_games(2, &games);
        let view = rig.check().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
        assert_eq!(view.build.as_deref(), Some("s6-test-2"));
        assert_eq!(view.installed.as_ref().unwrap().build, "s6-test-2");
        assert!(view.can_play && !view.can_start);
        assert_eq!(rig.play().await.notice, None);
        assert_eq!((rig.links(), rig.played()), (0, 1));
        assert_eq!(rig.accepted(), 2);
        assert!(tree(&rig.base()) == before);
        // The other archive was never of interest.
        assert!(rig.object(&archive_of(target, 1)).exists());
        assert_eq!(rig.repair().await.notice, Some(Notice::Intact));
        assert_eq!(rig.links(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn an_update_takes_the_place_of_the_old_game() {
    for target in BOTH {
        let rig = Rig::installed(target).await;
        rig.publish_games(2, &[(Target::Windows, 2), (Target::Linux, 2)]);
        let view = rig.check().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Ready, None));
        let old = view.installed.clone().expect("still there");
        assert_eq!(
            (old.build.as_str(), old.current),
            ("s6-test-1", Some(false))
        );
        // Everybody plays the same build.
        assert!(!view.can_play && !view.can_repair && !view.can_choose && view.can_start);
        assert!(rig.downloads.begin_play().is_none());

        // The old one is there until the last moment.
        let old = rig.active().unwrap();
        let expected: HashMap<_, _> = game(target, 1).into_iter().collect();
        rig.hook("whoami", |_| {});
        rig.hook("whoami", |_| {});
        let there = old.clone();
        rig.hook("whoami", move |_| assert!(tree(&there) == expected));
        let view = rig.start().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
        assert_eq!(view.installed.unwrap().build, "s6-test-2");
        rig.has_game(2);
        assert_eq!(rig.links(), 1);
        // The old one is gone, and its archive with it.
        assert!(!old.exists());
        assert_eq!(rig.installs(), ["install-2"]);
        assert!(!rig.object(&archive_of(target, 1)).exists());
        assert!(rig.object(&archive_of(target, 2)).exists());

        // The place is free for the next one.
        rig.publish_games(3, &[(Target::Windows, 3), (Target::Linux, 3)]);
        rig.check().await;
        rig.start().await;
        rig.has_game(3);
        assert_eq!(rig.installs(), ["install-1"]);
    }
}

/// What a player put or changed in the old game stays, and is said.
#[tokio::test(start_paused = true)]
async fn an_update_removes_only_what_the_launcher_made() {
    let rig = Rig::installed(Target::Windows).await;
    let old = rig.active().unwrap();
    let outside = rig.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("theirs.txt"), "theirs").unwrap();
    fs::write(old.join("Engine/Config/mine.ini"), "mine").unwrap();
    fs::write(old.join("Engine/Config/With a space.ini"), "[Changed]").unwrap();
    fs::write(rig.base().join("note.txt"), "mine").unwrap();
    rig.publish_games(2, &[(Target::Windows, 2)]);
    rig.check().await;
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Installed, Some(Notice::Leftover))
    );
    assert_eq!(view.details.len(), 1);
    assert!(Path::new(&view.details[0]).ends_with("windows-x86_64/install-1"));
    assert!(view.can_play);
    rig.has_game(2);
    let mut left: Vec<_> = tree(&old).into_iter().collect();
    left.sort();
    assert_eq!(
        left,
        [
            (
                "Engine/Config/With a space.ini".into(),
                b"[Changed]".to_vec()
            ),
            ("Engine/Config/mine.ini".into(), b"mine".to_vec()),
        ]
    );
    assert!(rig.base().join("note.txt").exists());
    assert!(outside.join("theirs.txt").exists());

    // It doesn't come up again and again, and stays.
    let view = rig.play().await;
    assert_eq!((view.notice, rig.played()), (None, 1));
    assert_eq!(tree(&old).len(), 2);
}

/// Windows would not let go of a running game's files, and Linux would pull
/// them out from under it.
#[tokio::test(start_paused = true)]
async fn an_old_game_that_still_runs_is_left_until_later() {
    let rig = Rig::installed(Target::Linux).await;
    let old = rig.active().unwrap().canonicalize().unwrap();
    #[cfg(windows)]
    let old = PathBuf::from(old.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    rig.fake.state().running.push(old.clone());
    rig.publish_games(2, &[(Target::Linux, 2)]);
    rig.check().await;
    let view = rig.start().await;
    // It isn't a leftover: it goes away by itself.
    assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
    rig.has_game(2);
    let whole: HashMap<_, _> = game(Target::Linux, 1).into_iter().collect();
    assert!(tree(&old) == whole);

    rig.fake.state().running.clear();
    assert_eq!(rig.play().await.notice, None);
    assert!(!old.exists());
    assert_eq!(rig.installs(), ["install-2"]);
}

/// Whatever goes wrong with an update: the old game is whole, still the one
/// that is played, nothing half done is left, and the newer release stays the
/// newest one accepted.
#[tokio::test(start_paused = true)]
async fn an_update_that_fails_takes_nothing() {
    type Break = fn(&Rig);
    let breaks: [(&str, Break, Option<Notice>); 11] = [
        (
            "a damaged archive",
            |rig| rig.fake.state().faults.extend([Fault::Wrong, Fault::Wrong]),
            Some(Notice::Corrupt),
        ),
        (
            "a full drive while downloading",
            |rig| rig.fake.state().drive = Some((0, VaultError::Full)),
            Some(Notice::NoSpace),
        ),
        (
            "a full drive while unpacking",
            |rig| rig.fake.state().unpack = Some((2, UnpackError::Disk(VaultError::Full))),
            Some(Notice::NoSpace),
        ),
        (
            "a broken drive",
            |rig| rig.fake.state().unpack = Some((2, UnpackError::Disk(VaultError::Failed))),
            Some(Notice::FolderDisk),
        ),
        (
            "while it is read back",
            |rig| rig.fake.state().unpack = Some((6, UnpackError::Disk(VaultError::Failed))),
            Some(Notice::FolderDisk),
        ),
        (
            "a drive without programs",
            |rig| rig.fake.state().unpack = Some((1, UnpackError::NoPrograms)),
            Some(Notice::FolderNoPrograms),
        ),
        (
            "no connection at the end",
            |rig| {
                let fake = rig.fake.clone();
                rig.hook("unpack", move |_| offline(&fake));
            },
            Some(Notice::Unavailable),
        ),
        (
            "another release at the end",
            |rig| {
                let fake = rig.fake.clone();
                let (document, archives) = release(3, &[(Target::Windows, 3)]);
                let (_, archive) = &archives[0];
                let name = digest(archive).to_string();
                rig.fake.state().objects.insert(name, archive.clone());
                let third = publish(&document);
                rig.hook("unpack", move |_| fake.state().published = Some(third));
            },
            Some(Notice::Changed),
        ),
        (
            "cancelled while unpacking",
            |rig| rig.hook("unpack", cancel),
            Some(Notice::Cancelled),
        ),
        (
            "a session that is refused at the end",
            |rig| {
                let fake = rig.fake.clone();
                rig.hook("unpack", move |_| fake.state().players.clear());
            },
            None,
        ),
        ("signed out", |rig| rig.hook("unpack", sign_out), None),
    ];
    for (what, breaks, notice) in breaks {
        let rig = Rig::installed(Target::Windows).await;
        let before = tree(&rig.base());
        rig.publish_games(2, &[(Target::Windows, 2)]);
        rig.check().await;
        breaks(&rig);
        let view = rig.start().await;
        rig.settle().await;
        if notice.is_some() {
            assert_eq!(rig.view().notice, notice, "{what}");
            assert!(view.installed.is_some(), "{what}");
        } else {
            assert_eq!(rig.view().phase, DownloadPhase::Locked, "{what}");
            assert_eq!(rig.view().installed, None, "{what}");
        }
        assert!(rig.accepted() >= 2, "{what}");
        assert!(tree(&rig.base()) == before, "{what}");
        rig.has_game(1);
        assert_eq!(rig.installs(), ["install-1"], "{what}");

        // Nothing is in the way of the next try.
        if notice.is_some() {
            rig.fake.state().say.clear();
            rig.fake.state().unpack = None;
            rig.fake.state().drive = None;
            rig.check().await;
            let view = rig.start().await;
            assert_eq!(view.phase, DownloadPhase::Installed, "{what}");
            assert_eq!(rig.installs(), ["install-2"], "{what}");
        }
    }
}

/// The server can't be reached, for longer than anybody waits for it.
fn offline(fake: &Fake) {
    let mut state = fake.state();
    let replies = state.say.entry("whoami").or_default();
    replies.extend((0..20).map(|_| None));
}

fn cancel(downloads: &Arc<Downloads<Fake>>) {
    let job = downloads.begin_cancel().expect("can be cancelled");
    tokio::spawn(downloads.clone().run(job));
}

impl Rig {
    /// Let whatever a hook started come to its end.
    async fn settle(&self) {
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let phase = self.view().phase;
            if !matches!(phase, DownloadPhase::Clearing) {
                break;
            }
        }
        tokio::time::sleep(secs(2)).await;
    }
}

// ---- An installation that is interrupted ------------------------------------------

/// Cancelled while it was unpacked: the download stays, and the next click goes
/// on from there. After a restart as well.
#[tokio::test(start_paused = true)]
async fn a_verified_download_is_installed_without_another_one() {
    for restart in [false, true] {
        let mut rig = Rig::with_games(Target::Linux).await;
        rig.check().await;
        rig.hook("unpack", |_| {});
        rig.hook("unpack", cancel);
        rig.start().await;
        rig.settle().await;
        let view = rig.view();
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Verified, Some(Notice::Cancelled))
        );
        assert!(view.can_start && view.can_choose && !view.can_play);
        assert_eq!((view.installed, rig.active()), (None, None));
        assert!(rig.installs().is_empty());
        if restart {
            rig = rig.restart().await;
            let view = rig.check().await;
            assert_eq!((view.phase, view.need_bytes), (DownloadPhase::Ready, 0));
        }
        rig.forget_log();
        assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
        assert_eq!(rig.links(), 0);
        rig.has_game(1);
    }
}

/// A download that was paused so long that its link is no good any more goes on
/// with another one, and is installed.
#[tokio::test(start_paused = true)]
async fn a_paused_download_is_installed_later() {
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    rig.fault(Fault::Hang(200 * KIB));
    rig.hook("hang", |downloads| downloads.pause());
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Paused);
    assert!(view.installable && view.can_start && view.can_choose);
    tokio::time::sleep(secs(3600)).await;
    let rig = rig.restart().await;
    rig.check().await;
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
    let name = short(&archive_of(Target::Windows, 1));
    let from = 200 * KIB;
    let expected = [format!("link {name}"), format!("get {name} {from} by 2")];
    assert_eq!(rig.transfers(), expected);
    rig.has_game(1);
}

/// Signing out ends an installation at any point, at once, for good.
#[tokio::test(start_paused = true)]
async fn signing_out_ends_an_installation() {
    for (at, before) in [
        ("unpack", 0),
        ("unpack", 3),
        // The second half is reading back.
        ("unpack", 6),
        ("whoami", 2),
        ("manifest", 2),
        ("slhdsa", 2),
    ] {
        let rig = Rig::with_games(Target::Windows).await;
        rig.check().await;
        for _ in 0..before {
            rig.hook(at, |_| {});
        }
        rig.hook(at, sign_out);
        let view = rig.start().await;
        assert_eq!(view.phase, DownloadPhase::Locked, "{at} {before}");
        assert_eq!((view.folder, view.installed), (None, None));
        rig.settle().await;
        assert_eq!(rig.active(), None, "{at} {before}");
        assert!(rig.installs().is_empty(), "{at} {before}");
        // Both folders are free again.
        assert!(rig.site().open().is_ok());
        // Whoever comes next starts from the verified download.
        assert!(rig.object(&archive_of(Target::Windows, 1)).exists());
    }
}

impl Rig {
    fn site(&self) -> ncp_host::season::site::Site {
        let folder = self.dir.path().join("home/Programs");
        ncp_host::season::site::Site::choose(&folder, self.own(), "elim-s6", &[]).expect("a site")
    }
}

/// The session ends while the last question is on its way: the answer comes too
/// late, and the next player's view has nothing of it.
#[tokio::test(start_paused = true)]
async fn an_installation_does_not_outlive_its_session() {
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    {
        let mut state = rig.fake.state();
        state.players.insert(TOKEN_2.into(), "Player Two");
        state.issue = Some(TOKEN_2);
    }
    for _ in 0..2 {
        rig.hook("slhdsa", |_| {});
    }
    rig.hook("slhdsa", |downloads| {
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
    let view = rig.view();
    assert_eq!((view.phase, view.installed), (DownloadPhase::Idle, None));
    assert_eq!(rig.active(), None);
    // The second player starts anew, without another download.
    rig.forget_log();
    rig.check().await;
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
    assert_eq!(rig.links(), 0);
}

/// The release runs out, or the PC sleeps past the session, while the game is
/// being unpacked.
#[tokio::test(start_paused = true)]
async fn an_installation_does_not_outlive_its_release() {
    let rig = Rig::on(Some(Target::Windows)).await;
    let (mut document, archives) = release(1, &[(Target::Windows, 1)]);
    document["expires_at"] = json!("2027-01-10T01:00:00Z");
    rig.publish_document(&document, &archives);
    rig.check().await;
    let fake = rig.fake.clone();
    rig.hook("unpack", move |_| fake.state().slept = TimeDelta::hours(2));
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Idle, Some(Notice::Expired))
    );
    rig.settle().await;
    assert_eq!(rig.active(), None);
    assert!(rig.installs().is_empty());

    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    let fake = rig.fake.clone();
    rig.hook("unpack", move |_| fake.state().slept = TimeDelta::hours(9));
    assert_eq!(rig.start().await.phase, DownloadPhase::Locked);
    rig.settle().await;
    assert_eq!(rig.active(), None);
    assert!(rig.installs().is_empty());
}

/// The launcher or the PC ended in the middle. What it left is recognised by
/// the signed list next to it, never counts, and goes away with the next work.
#[tokio::test(start_paused = true)]
async fn what_a_crash_leaves_behind_is_cleaned_up() {
    let rig = Rig::installed(Target::Windows).await;
    let base = rig.base();
    let first = base.join("install-1");
    let half = |name: &str| {
        let folder = base.join(name);
        fs::create_dir_all(folder.join("game/Engine/Config")).unwrap();
        for file in [
            "release.json",
            "release.json.minisig",
            "release.json.slhdsa",
        ] {
            fs::copy(first.join(file), folder.join(file)).unwrap();
        }
        let part = "game/Engine/Config/With a space.ini";
        fs::write(folder.join(part), "[Sa").unwrap();
        folder
    };
    let plain = half("install-2");
    // Before there was even a list.
    fs::create_dir(base.join("install-3")).unwrap();
    fs::write(base.join("install-3/.tmpAb12Zz"), "{\"pur").unwrap();
    fs::write(base.join(".tmpAb12Zz"), "{\"sch").unwrap();
    // One with something of the player's in it.
    let with_theirs = half("install-4");
    fs::write(with_theirs.join("game/mine.txt"), "mine").unwrap();
    // One whose list is not the signed one: nothing says what is the
    // launcher's in there.
    let unsigned = half("install-5");
    let list = fs::read_to_string(unsigned.join("release.json")).unwrap();
    fs::write(
        unsigned.join("release.json"),
        list.replace("s6-test-1", "s6-test-9"),
    )
    .unwrap();
    // And a folder that only has such a name.
    fs::create_dir(base.join("install-x")).unwrap();

    let rig = rig.restart().await;
    let view = rig.look().await;
    assert!(view.installed.is_some_and(|there| there.proven));
    // Looking changes nothing.
    assert_eq!(rig.installs().len(), 6);
    assert_eq!(rig.play().await.notice, None);
    rig.has_game(1);
    assert!(!plain.exists() && !base.join(".tmpAb12Zz").exists());
    assert_eq!(
        rig.installs(),
        ["install-1", "install-4", "install-5", "install-x"]
    );
    assert_eq!(tree(&with_theirs.join("game")).len(), 1);
    assert_eq!(tree(&unsigned).len(), 4);
}

/// Nobody can tell any more which installation is the one that is played. One
/// that was finished stays until there is another.
#[tokio::test(start_paused = true)]
async fn a_damaged_receipt_costs_no_game_before_there_is_another() {
    for damage in [None, Some(""), Some("{\"schema\":1"), Some("[]")] {
        let rig = Rig::installed(Target::Windows).await;
        let old = rig.active().unwrap();
        let path = rig.base().join("active.json");
        if let Some(contents) = damage {
            fs::write(path, contents).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
        let rig = rig.restart().await;
        let view = rig.look().await;
        assert!(view.installed.is_none() && !view.can_play);
        assert_eq!(rig.check().await.phase, DownloadPhase::Ready);
        let whole: HashMap<_, _> = game(Target::Windows, 1).into_iter().collect();
        let there = old.clone();
        rig.hook("unpack", move |_| assert!(tree(&there) == whole));
        rig.hook("unpack", cancel);
        rig.start().await;
        rig.settle().await;
        assert_eq!(rig.installs(), ["install-1"]);
        assert!(tree(&old) == game(Target::Windows, 1).into_iter().collect());
        assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
        assert_eq!((rig.installs(), rig.links()), (vec!["install-2".into()], 0));
        rig.has_game(1);
    }
}

/// The last step can't be made. The old game stays, also for a launcher that is
/// started again right then, and the next try gets through.
#[tokio::test(start_paused = true)]
async fn an_activation_that_fails_can_be_tried_again() {
    let rig = Rig::installed(Target::Windows).await;
    rig.publish_games(2, &[(Target::Windows, 2)]);
    rig.check().await;
    let active = rig.base().join("active.json");
    // Held open by another program, without letting anybody replace it.
    #[cfg(windows)]
    let hold = {
        use std::os::windows::fs::OpenOptionsExt as _;
        let path = active.clone();
        move || {
            let held = fs::OpenOptions::new().read(true).share_mode(1).open(&path);
            Box::new(held.expect("free")) as Box<dyn Send>
        }
    };
    // On Linux nothing is held like that, but a folder can't be replaced.
    #[cfg(unix)]
    let hold = {
        let path = active.clone();
        move || {
            fs::rename(&path, path.with_extension("moved")).unwrap();
            fs::create_dir(&path).unwrap();
            Box::new(()) as Box<dyn Send>
        }
    };
    let held = Arc::new(Mutex::new(None));
    let keep = held.clone();
    rig.hook("slhdsa", |_| {});
    rig.hook("slhdsa", |_| {});
    rig.hook("slhdsa", move |_| *lock(&keep) = Some(hold()));
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::FolderDisk));
    assert_eq!(view.phase, DownloadPhase::Verified);
    drop(lock(&held).take());
    #[cfg(unix)]
    {
        fs::remove_dir(&active).unwrap();
        fs::rename(active.with_extension("moved"), &active).unwrap();
    }
    rig.has_game(1);
    assert_eq!(rig.installs(), ["install-1"]);

    let rig = rig.restart().await;
    assert!(rig.look().await.installed.is_some_and(|there| there.proven));
    rig.check().await;
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
    assert_eq!(rig.links(), 0);
    rig.has_game(2);
}

// ---- Verify and repair ------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_whole_installation_is_only_read() {
    let rig = Rig::installed(Target::Windows).await;
    let before = tree(rig.dir.path());
    let view = rig.repair().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Installed, Some(Notice::Intact))
    );
    assert_eq!(rig.links(), 0);
    assert!(tree(rig.dir.path()) == before);
    assert!(rig.phases().contains(&"examining".to_string()));
}

/// From the archive that is here when that is right, and otherwise from a new
/// one.
#[tokio::test(start_paused = true)]
async fn a_damaged_installation_is_made_again() {
    for target in BOTH {
        for (archive, links) in [("good", 0), ("bad", 1), ("gone", 1)] {
            let rig = Rig::installed(target).await;
            let path = rig.active().unwrap().join(target.paks()[1]);
            let mut bytes = fs::read(&path).unwrap();
            bytes[70_000] ^= 1;
            fs::write(&path, bytes).unwrap();
            let object = rig.object(&archive_of(target, 1));
            match archive {
                "bad" => {
                    let mut bytes = fs::read(&object).unwrap();
                    bytes[70_000] ^= 1;
                    fs::write(&object, bytes).unwrap();
                }
                "gone" => fs::remove_file(&object).unwrap(),
                _ => {}
            }
            let view = rig.repair().await;
            // The changed file isn't what the launcher put there, so it stays.
            assert_eq!(
                (view.phase, view.notice),
                (DownloadPhase::Installed, Some(Notice::Leftover)),
                "{archive}"
            );
            assert_eq!(rig.links(), links, "{archive}");
            rig.has_game(1);
            assert!(view.can_play);
            assert_eq!(rig.play().await.notice, None);
        }
    }
}

/// The game stays known as broken until it is made again: a repair that can't
/// be finished doesn't make it playable.
#[tokio::test(start_paused = true)]
async fn a_repair_that_fails_does_not_make_it_playable() {
    let rig = Rig::installed(Target::Linux).await;
    let program = rig.active().unwrap().join(Target::Linux.program());
    fs::write(&program, "changed").unwrap();
    fs::remove_file(rig.object(&archive_of(Target::Linux, 1))).unwrap();
    rig.fault(Fault::Status(404));
    let view = rig.repair().await;
    assert_eq!(view.notice, Some(Notice::Missing));
    let there = view.installed.expect("still there");
    assert!(!there.proven && !view.can_play);
    assert_eq!(fs::read(&program).unwrap(), b"changed");
    // Nor after a restart.
    let rig = rig.restart().await;
    let view = rig.look().await;
    assert!(!view.can_play && view.can_repair);
    assert!(rig.downloads.begin_play().is_none());
    let view = rig.repair().await;
    assert_eq!(view.phase, DownloadPhase::Installed);
    assert!(view.can_play);
    rig.has_game(1);
}

/// Something else on the PC changes a file right after it was written. That is
/// what the reading back is for.
#[tokio::test(start_paused = true)]
async fn a_file_that_changes_while_installing_is_noticed() {
    for add in [false, true] {
        let rig = Rig::with_games(Target::Windows).await;
        rig.check().await;
        let game = rig.base().join("install-1/game");
        let files = self::game(Target::Windows, 1).len();
        // Every file is one piece here. After the last one is written there is
        // the first to be read, and before that a look at what is there.
        for _ in 0..files - usize::from(add) {
            rig.hook("unpack", |_| {});
        }
        rig.hook("unpack", move |_| {
            let name = if add {
                "new.txt"
            } else {
                "Engine/Config/With a space.ini"
            };
            fs::write(game.join(name), "[Sam3]\r\n").unwrap();
        });
        let view = rig.start().await;
        assert_eq!(view.notice, Some(Notice::FolderDisk), "{add}");
        assert_eq!(rig.active(), None);
    }
}

/// They sign out, or change their mind, while the game is looked at before the
/// start. It isn't started then.
#[tokio::test(start_paused = true)]
async fn a_start_that_is_called_off_starts_nothing() {
    let rig = Rig::installed(Target::Windows).await;
    rig.hook("running", sign_out);
    rig.play().await;
    rig.settle().await;
    assert_eq!(rig.played(), 0);
    rig.has_game(1);

    // Asking can be cancelled synchronously. Launching has no Cancel button.
    let rig = Rig::installed(Target::Windows).await;
    rig.hook("slhdsa", |downloads| {
        assert!(downloads.view().can_cancel);
        assert!(downloads.begin_cancel().is_none());
    });
    let view = rig.play().await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
    assert!(view.can_play);
    assert_eq!(rig.played(), 0);
    rig.has_game(1);
}

/// PAKs that aren't the game's stop it from being played, and are named; and
/// nobody moves them.
#[tokio::test(start_paused = true)]
async fn other_paks_are_named_and_left_alone() {
    let rig = Rig::installed(Target::Windows).await;
    let in_game = rig
        .active()
        .unwrap()
        .join("UnrealTournament/Content/Paks/custom.pak");
    let in_profile = rig
        .dir
        .path()
        .join(format!("profiles/{PROFILE}/Saved/Paks/map.pak"));
    fs::create_dir_all(in_profile.parent().unwrap()).unwrap();
    fs::write(&in_game, "mine").unwrap();
    fs::write(&in_profile, "mine").unwrap();
    for view in [rig.play().await, rig.repair().await] {
        assert_eq!(view.notice, Some(Notice::ExtraPaks));
        assert_eq!(view.details.len(), 2);
        assert!(
            view.details[0].ends_with("custom.pak"),
            "{:?}",
            view.details
        );
        assert!(view.details[1].ends_with("map.pak"));
        assert!(view.can_play && view.can_repair);
    }
    assert_eq!((rig.played(), rig.links()), (0, 0));
    assert!(in_game.exists() && in_profile.exists());
    fs::remove_file(in_game).unwrap();
    fs::remove_file(in_profile).unwrap();
    let view = rig.play().await;
    assert_eq!(
        (view.notice, view.details.len(), rig.played()),
        (None, 0, 1)
    );
}

// ---- Playing -----------------------------------------------------------------------

/// Whoever isn't let in any more, or has another game than everybody else,
/// doesn't start it. What is installed stays.
#[tokio::test(start_paused = true)]
async fn the_game_is_only_started_with_access_to_the_newest_build() {
    type Change = fn(&Rig);
    let cases: [(&str, Change, Option<Notice>); 7] = [
        ("no access", |rig| rig.fake.state().players.clear(), None),
        (
            "signed out meanwhile",
            |rig| rig.hook("slhdsa", sign_out),
            None,
        ),
        (
            "no connection",
            |rig| offline(&rig.fake),
            Some(Notice::Unavailable),
        ),
        (
            "nothing is published",
            |rig| rig.fake.state().published = None,
            Some(Notice::Unpublished),
        ),
        (
            "a newer one",
            |rig| rig.publish_games(2, &[(Target::Windows, 2)]),
            Some(Notice::Outdated),
        ),
        (
            "none for this system any more",
            |rig| rig.publish_games(2, &[(Target::Linux, 1)]),
            Some(Notice::NoTarget),
        ),
        (
            "one that is over",
            |rig| {
                let (mut document, archives) = release(2, &[(Target::Windows, 1)]);
                document["expires_at"] = json!("2027-01-09T00:00:00Z");
                rig.publish_document(&document, &archives);
            },
            Some(Notice::Expired),
        ),
    ];
    for (what, change, notice) in cases {
        let rig = Rig::installed(Target::Windows).await;
        let before = tree(&rig.base());
        change(&rig);
        let view = rig.play().await;
        assert_eq!(view.notice, notice, "{what}");
        if notice.is_none() {
            assert_eq!((view.phase, view.installed), (DownloadPhase::Locked, None));
        }
        assert_eq!(rig.played(), 0, "{what}");
        assert!(tree(&rig.base()) == before, "{what}");
    }

    // An older list than the one accepted last.
    let rig = Rig::installed(Target::Windows).await;
    rig.publish_games(3, &[(Target::Windows, 1)]);
    assert_eq!(rig.play().await.notice, None);
    rig.publish_games(2, &[(Target::Windows, 1)]);
    assert_eq!(rig.play().await.notice, Some(Notice::RolledBack));
    assert_eq!((rig.played(), rig.accepted()), (1, 3));
}

/// The game is told the name ut4stats has for the player when they press Play.
/// Without one, or with something that isn't one, it starts just the same.
#[tokio::test(start_paused = true)]
async fn the_game_is_told_the_name_from_this_very_start() {
    for target in BOTH {
        let rig = Rig::installed(target).await;
        let shown = || rig.season().view().player_name;
        assert_eq!(shown().as_deref(), Some(NICKNAME));
        for (suggested, expected) in [
            (Some(json!(NICKNAME)), Some(NICKNAME)),
            // Changed since they signed in.
            (Some(json!("other_fox")), Some("other_fox")),
            // An older ut4stats, or one that went back to being one.
            (None, None),
            (Some(json!("long_nickna_ceed")), Some("long_nickna_ceed")),
            (Some(json!(null)), None),
            (Some(json!("sixteen.letters_")), Some("sixteen.letters_")),
            (Some(json!("seventeen.letters")), None),
            (Some(json!("other_fox")), Some("other_fox")),
            (Some(json!("player")), None),
            (Some(json!(["other_fox"])), None),
        ] {
            {
                let suggests = &mut rig.fake.state().suggests;
                suggests.remove(TOKEN);
                suggests.extend(suggested.map(|name| (TOKEN.to_string(), name)));
            }
            let view = rig.play().await;
            assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
            assert!(view.can_play);
            let (plan, name) = rig.fake.state().played.pop().expect("started");
            assert_eq!(name.as_ref().map(PlayerName::as_str), expected);
            assert_eq!(shown().as_deref(), expected);
            // The arguments know nothing of it, and nothing was written.
            let plan = format!("{plan:?}");
            let mut files = tree(rig.dir.path());
            // The game itself and its archive aren't about anybody.
            files.retain(|_, bytes| bytes.len() < 64 * KIB);
            assert!(files.keys().any(|path| path.ends_with("active.json")));
            for private in [NICKNAME, "other_fox", "long_nickna_ceed", "Player One"] {
                assert!(!plan.contains(private), "{plan}");
                for (path, bytes) in &files {
                    let found = bytes
                        .windows(private.len())
                        .any(|part| part == private.as_bytes());
                    assert!(!found, "{path} holds {private}");
                }
            }
        }
        // What is saved of the sign-in is the session alone.
        assert_eq!(rig.fake.state().stored.as_deref(), Some(TOKEN));
    }
}

/// A start that began for one player never ends with their name, or with any,
/// once somebody else has signed in. The next start has the next one's.
#[tokio::test(start_paused = true)]
async fn the_next_player_never_plays_under_the_last_ones_name() {
    for suggested in [Some("second_fox"), None] {
        let rig = Rig::installed(Target::Windows).await;
        {
            let mut state = rig.fake.state();
            state.players.insert(TOKEN_2.into(), "Player Two");
            if let Some(name) = suggested {
                state.suggests.insert(TOKEN_2.into(), json!(name));
            }
            state.issue = Some(TOKEN_2);
        }
        let Some(Job::Play(first, renderer)) = rig.downloads.begin_play() else {
            panic!("installed")
        };
        let name = rig.downloads.player_name(&first).expect("still theirs");
        assert_eq!(name.expect("suggested").as_str(), NICKNAME);

        let season = rig.season();
        let job = season.begin_sign_out().expect("signed in");
        assert!(rig.downloads.player_name(&first) == Err(End::Stopped));
        assert_eq!(season.view().player_name, None);
        season.clone().run(job).await;
        assert_eq!(season.view().player_name, None);
        let job = season.begin_sign_in().expect("signed out");
        tokio::spawn(season.clone().run(job));
        rig.signed_in().await;
        assert_eq!(season.view().name.as_deref(), Some("Player Two"));
        assert_eq!(season.view().player_name.as_deref(), suggested);

        // The first player's start is still on its way.
        assert!(rig.downloads.player_name(&first) == Err(End::Stopped));
        rig.downloads.clone().run(Job::Play(first, renderer)).await;
        assert_eq!(rig.played(), 0);

        rig.look().await;
        assert_eq!(rig.play().await.notice, None);
        let (_, name) = rig.fake.state().played.pop().expect("started");
        assert_eq!(name.as_ref().map(PlayerName::as_str), suggested);
    }
}

/// The last look is right before the start, and it is at everything that ends
/// one. What ends here ends while the files are looked at.
#[tokio::test(start_paused = true)]
async fn what_ends_right_before_the_start_starts_nothing() {
    type Hooked = fn(&Arc<Downloads<Fake>>);
    let cases: [(&str, Hooked); 3] = [
        ("signed out", sign_out),
        ("slept past the end", |downloads| {
            downloads.season.env.state().slept = TimeDelta::hours(9);
        }),
        ("refused", |downloads| {
            let season = downloads.season.clone();
            let number = season.session().expect("signed in").number;
            tokio::spawn(async move { season.refuse(number).await });
            // It is refused at once, and cleaned up after later.
            let season = &downloads.season;
            while season.session().is_some() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }),
    ];
    for (what, end) in cases {
        let rig = Rig::installed(Target::Windows).await;
        rig.hook("running", end);
        let view = rig.play().await;
        rig.settle().await;
        assert_eq!(view.phase, DownloadPhase::Locked, "{what}");
        assert_eq!(rig.played(), 0, "{what}");
        assert_eq!(rig.season().view().player_name, None, "{what}");
        rig.has_game(1);
    }

    // One that the server refuses when it is asked.
    let rig = Rig::installed(Target::Windows).await;
    rig.fake.state().players.clear();
    rig.play().await;
    assert_eq!(rig.played(), 0);
    assert_eq!(rig.season().view().player_name, None);

    // The session goes on, and what was published runs out in that moment.
    let rig = Rig::installed(Target::Windows).await;
    let (mut document, archives) = release(2, &[(Target::Windows, 1)]);
    document["expires_at"] = json!(midnight() + TimeDelta::hours(1));
    rig.publish_document(&document, &archives);
    rig.hook("running", |downloads| {
        downloads.season.env.state().slept = TimeDelta::hours(2);
    });
    let view = rig.play().await;
    assert_eq!((view.notice, rig.played()), (Some(Notice::Expired), 0));
    assert!(rig.season().session().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_game_that_cannot_start_says_why() {
    let rig = Rig::installed(Target::Linux).await;
    let missing = || NotStarted::Libraries(vec!["libopenal.so.1".into()]);
    for (how, notice, details) in [
        (Err(NotStarted::Forbidden), Some(Notice::GameForbidden), 0),
        (Err(missing()), Some(Notice::Libraries), 1),
        (Err(NotStarted::Ended), Some(Notice::GameEnded), 0),
        (Err(NotStarted::Failed), Some(Notice::GameFailed), 0),
        (Ok(Started { no_vulkan: true }), Some(Notice::NoVulkan), 0),
        (Ok(Started { no_vulkan: false }), None, 0),
    ] {
        rig.fake.state().starts.push_back(how);
        let view = rig.play().await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Installed, notice)
        );
        assert_eq!(view.details.len(), details);
        assert!(view.can_play);
    }
    assert_eq!(rig.played(), 6);

    // Already running: a second one would write the same settings.
    let root = PathBuf::from(rig.view().folder.unwrap());
    rig.fake.state().running.push(root);
    assert_eq!(rig.play().await.notice, Some(Notice::Running));
    rig.fake.state().running.clear();

    // A file is missing: said, and the way out is a repair.
    fs::remove_file(rig.active().unwrap().join(Target::Linux.paks()[0])).unwrap();
    let view = rig.play().await;
    assert_eq!(view.notice, Some(Notice::Damaged));
    assert!(!view.can_play && view.can_repair);
    let checked = rig.check().await;
    assert!(!checked.can_play && checked.can_repair);
    let rig = rig.restart().await;
    let reopened = rig.look().await;
    assert!(!reopened.can_play && reopened.can_repair);
    assert_eq!(rig.repair().await.phase, DownloadPhase::Installed);
    assert_eq!(rig.play().await.notice, None);

    // All of it is.
    fs::remove_dir_all(rig.base()).unwrap();
    let view = rig.play().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Verified, Some(Notice::Gone))
    );
    assert_eq!(view.installed, None);
    assert_eq!(rig.played(), 7);
}

/// A folder that says it is the game, from another PC or from somebody else, is
/// read once before it is believed.
#[tokio::test(start_paused = true)]
async fn a_game_from_elsewhere_is_checked_first() {
    let other = Rig::installed(Target::Windows).await;
    let rig = Rig::with_games(Target::Windows).await;
    let to = rig.dir.path().join("home");
    let copy = |bad: bool| {
        let _ = fs::remove_dir_all(to.join("Programs"));
        for (name, mut bytes) in tree(&other.dir.path().join("home")) {
            if bad && name.ends_with(".exe") {
                bytes = b"something else with the same len".to_vec();
            }
            let path = to.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    };
    copy(false);
    let view = rig.look().await;
    let there = view.installed.clone().expect("found");
    assert!(!there.proven && !view.can_play && view.can_repair && !view.can_choose);
    assert!(rig.downloads.begin_play().is_none());
    // It is the current one, so nothing is downloaded.
    let view = rig.check().await;
    assert_eq!(view.phase, DownloadPhase::Installed);
    assert!(!view.can_play);
    let view = rig.repair().await;
    assert_eq!(view.notice, Some(Notice::Intact));
    assert!(view.can_play);
    assert_eq!((rig.play().await.notice, rig.links()), (None, 0));

    // The one with another program in it is never started.
    let rig = Rig::with_games(Target::Windows).await;
    let to = rig.dir.path().join("home");
    let mut files = tree(&other.dir.path().join("home"));
    let program = files
        .iter_mut()
        .find(|(name, _)| name.ends_with(".exe"))
        .expect("a program");
    program.1[0] ^= 1;
    for (name, bytes) in files {
        let path = to.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    rig.look().await;
    let view = rig.repair().await;
    assert_eq!((view.phase, rig.links()), (DownloadPhase::Installed, 1));
    assert_eq!(rig.play().await.notice, None);
    rig.has_game(1);
}

// ---- The folder ----------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_player_chooses_a_folder() {
    let rig = Rig::with_games(Target::Windows).await;
    let mine = rig.dir.path().join("My games");
    fs::create_dir(&mine).unwrap();
    // Not before it is known what is there.
    assert!(rig.downloads.begin_choose().is_none());
    rig.check().await;
    let usual = rig.view().folder;

    // They close the window.
    let view = rig.press(rig.downloads.begin_choose()).await;
    assert_eq!((view.phase, view.folder), (DownloadPhase::Ready, usual));

    let view = rig.choose(&mine).await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Ready, None));
    assert!(Path::new(&view.folder.clone().unwrap()).ends_with("My games/UT4-Season6"));
    assert!(rig.links() == 0 && tree(&mine).is_empty());

    // Remembered.
    let rig = rig.restart().await;
    assert_eq!(rig.look().await.folder, view.folder);
    rig.check().await;
    let view = rig.start().await;
    assert_eq!(view.phase, DownloadPhase::Installed);
    assert!(mine
        .join("UT4-Season6/windows-x86_64/active.json")
        .is_file());
    assert!(tree(&rig.dir.path().join("home")).is_empty());
    // There it stays.
    assert!(!view.can_choose && rig.downloads.begin_choose().is_none());
    let rig = rig.restart().await;
    assert!(rig.look().await.can_play);
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_is_no_good_is_said_so_and_not_kept() {
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    let usual = rig.view().folder;
    let theirs = rig.dir.path().join("theirs");
    fs::create_dir_all(theirs.join("UT4-Season6")).unwrap();
    fs::write(theirs.join("UT4-Season6/save.sav"), "theirs").unwrap();
    let below = rig.dir.path().join("local/below");
    fs::create_dir_all(&below).unwrap();
    for (folder, notice) in [
        (&theirs, Notice::FolderTaken),
        (&below, Notice::FolderUnsuitable),
        (&rig.dir.path().join("nowhere"), Notice::FolderMissing),
    ] {
        let view = rig.choose(folder).await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Ready, Some(notice))
        );
        assert_eq!(view.folder, usual);
    }
    assert_eq!(tree(&theirs).len(), 1);

    // One that goes away later, or that somebody else's folder turns up in, is
    // noticed before anything is downloaded.
    let mine = rig.dir.path().join("mine");
    fs::create_dir(&mine).unwrap();
    rig.choose(&mine).await;
    fs::remove_dir(&mine).unwrap();
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::FolderMissing));
    assert_eq!(rig.links(), 0);
    let view = rig.check().await;
    assert_eq!(view.folder_notice, Some(Notice::FolderMissing));
    fs::create_dir_all(mine.join("UT4-Season6/theirs")).unwrap();
    assert_eq!(rig.start().await.notice, Some(Notice::FolderTaken));
    assert_eq!(rig.links(), 0);
}

/// The window for a folder may stay open for long. What is picked in it counts
/// only for the session and the state it was opened in.
#[tokio::test(start_paused = true)]
async fn a_folder_picked_too_late_is_forgotten() {
    let mine = |rig: &Rig| {
        let mine = rig.dir.path().join("mine");
        fs::create_dir(&mine).unwrap();
        mine
    };
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    rig.hook("pick", sign_out);
    let folder = mine(&rig);
    assert_eq!(rig.choose(&folder).await.phase, DownloadPhase::Locked);
    assert!(!rig.dir.path().join("settings/install.json").exists());

    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    rig.hook("pick", |downloads| {
        assert!(downloads.begin_start().is_none() && downloads.begin_check().is_none());
        assert!(downloads.begin_cancel().is_none());
    });
    let folder = mine(&rig);
    let view = rig.choose(&folder).await;
    assert_eq!((view.phase, view.notice), (DownloadPhase::Ready, None));
    assert!(!view.folder.unwrap().contains("mine"));
    assert!(!rig.dir.path().join("settings/install.json").exists());
}

/// The note is the player's to break. Then the usual folder counts, and what is
/// in it has to be checked again.
#[tokio::test(start_paused = true)]
async fn a_note_that_is_broken_proves_nothing() {
    let rig = Rig::installed(Target::Windows).await;
    let note = rig.dir.path().join("settings/install.json");
    let good = fs::read_to_string(&note).unwrap();
    for bad in [
        String::new(),
        "{}".into(),
        good.replace("\"schema\":1,\"target\"", "\"schema\":2,\"target\""),
        good.replacen('{', "{\"program\":\"cmd\",", 1),
        good.replacen("windows-x86_64", "linux-x86_64", 1),
        good.replace(
            &digest(&archive_of(Target::Windows, 1)).to_string(),
            &"0".repeat(64),
        ),
    ] {
        fs::write(&note, bad).unwrap();
        let again = Rig::start_launcher(
            State {
                players: HashMap::from([(TOKEN.to_string(), "Player One")]),
                stored: Some(TOKEN.to_string()),
                room: Some(1 << 40),
                ..State::default()
            },
            rig.dir.clone(),
            Some(trust(keys())),
            rig.target,
        )
        .await;
        let view = again.look().await;
        assert!(view.installed.is_some_and(|there| !there.proven));
        assert!(!view.can_play && view.can_repair);
    }
}

// ---- Room --------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_room_is_counted_on_each_drive() {
    const SPARE: u64 = 64 * 1024 * 1024;
    let rig = Rig::with_games(Target::Windows).await;
    let archive = archive_of(Target::Windows, 1).len() as u64;
    let files = game(Target::Windows, 1);
    let install = unpacked(&files) + files.len() as u64 * 4096 + SPARE;
    let download = archive + SPARE;
    let set = |rig: &Rig, local: u64, home: u64, apart: bool| {
        let real = |name: &str| rig.dir.path().join(name);
        rig.fake.state().drives = vec![
            (real("local"), 1, Some(local)),
            (real("home"), if apart { 2 } else { 1 }, Some(home)),
        ];
    };

    // One drive: both together.
    set(&rig, install + download - 1, install + download - 1, false);
    let view = rig.check().await;
    assert_eq!(
        (view.room_bytes, view.elsewhere_bytes),
        (install + download, 0)
    );
    assert_eq!(view.free_bytes, Some(install + download - 1));
    let view = rig.start().await;
    assert_eq!((view.notice, view.short_bytes), (Some(Notice::NoSpace), 1));
    assert_eq!(rig.links(), 0);

    // Two: each what goes there, and the one that lacks more is said.
    set(&rig, download - 5, install - 7, true);
    let view = rig.check().await;
    assert_eq!((view.room_bytes, view.elsewhere_bytes), (install, download));
    let view = rig.start().await;
    assert_eq!((view.notice, view.short_bytes), (Some(Notice::NoSpace), 7));
    set(&rig, download - 5, install, true);
    assert_eq!(rig.start().await.short_bytes, 5);
    assert_eq!(rig.links(), 0);
    set(&rig, download, install, true);
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);

    // The download is here: only the game counts. The drive filled up
    // meanwhile, and the download stays.
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    set(&rig, download, install, true);
    let (fake, home) = (rig.fake.clone(), rig.dir.path().join("home"));
    rig.hook("slhdsa", |_| {});
    rig.hook("slhdsa", move |_| {
        fake.state().drives = vec![(home, 2, Some(install - 9))];
    });
    let view = rig.start().await;
    assert_eq!(
        (view.phase, view.notice),
        (DownloadPhase::Verified, Some(Notice::NoSpace))
    );
    assert_eq!(view.short_bytes, 9);
    assert_eq!((view.room_bytes, view.elsewhere_bytes), (install, 0));
    assert!(rig.installs().is_empty());
    set(&rig, 0, install, true);
    rig.forget_log();
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
    assert_eq!(rig.links(), 0);

    // Room that can't be told stops nobody.
    let rig = Rig::with_games(Target::Windows).await;
    rig.fake.state().room = None;
    let view = rig.check().await;
    assert_eq!((view.free_bytes, view.can_start), (None, true));
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
}

/// A signed list for a game of the real size, on a PC with too little room. No
/// number is cut off on the way.
#[tokio::test(start_paused = true)]
async fn a_game_of_the_real_size_is_counted_right() {
    let rig = Rig::with_games(Target::Linux).await;
    let (mut document, archives) = release(2, &[(Target::Linux, 1)]);
    let package = &mut document["targets"]["linux-x86_64"];
    let (huge, before) = (
        10_013_820_167_u64,
        package["unpacked_size_bytes"].as_u64().unwrap(),
    );
    let first = package["files"][0]["unpacked_bytes"].as_u64().unwrap();
    package["files"][0]["unpacked_bytes"] = json!(huge);
    package["unpacked_size_bytes"] = json!(before - first + huge);
    package["size_bytes"] = json!(huge + (1 << 20));
    rig.publish_document(&document, &archives);
    rig.fake.state().room = Some(20_000_000_000);
    let view = rig.check().await;
    assert_eq!(view.need_bytes, huge + (1 << 20));
    assert!(view.room_bytes > 20_000_000_000);
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::NoSpace));
    assert_eq!(view.short_bytes, view.room_bytes - 20_000_000_000);
    assert_eq!(rig.links(), 0);
}

// ---- One at a time --------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_second_click_installs_and_starts_nothing_twice() {
    fn nothing_starts(downloads: &Arc<Downloads<Fake>>) {
        assert!(downloads.begin_start().is_none() && downloads.begin_check().is_none());
        assert!(downloads.begin_repair().is_none() && downloads.begin_play().is_none());
        assert!(downloads.begin_choose().is_none() && downloads.begin_look().is_none());
        // And unpacking can't be paused.
        let phase = downloads.view().phase;
        downloads.pause();
        assert_eq!(downloads.view().phase, phase);
    }
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    for at in ["unpack", "unpack", "unpack"] {
        rig.hook(at, nothing_starts);
    }
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
    let first = rig.downloads.begin_play();
    assert!(rig.downloads.begin_play().is_none() && rig.downloads.begin_repair().is_none());
    rig.press(first).await;
    assert_eq!((rig.links(), rig.played()), (1, 1));
}

/// A second launcher, which has its own state and shares the folders.
#[tokio::test(start_paused = true)]
async fn two_launchers_do_not_work_in_one_folder() {
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    fs::create_dir_all(rig.dir.path().join("home/Programs")).unwrap();
    let held = rig.site().open().unwrap();
    let view = rig.start().await;
    assert_eq!(view.notice, Some(Notice::FolderInUse));
    assert_eq!(rig.links(), 0);
    drop(held);
    assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
    let held = rig.site().open().unwrap();
    assert_eq!(rig.play().await.notice, Some(Notice::FolderInUse));
    assert_eq!(rig.repair().await.notice, Some(Notice::FolderInUse));
    drop(held);
    assert_eq!((rig.play().await.notice, rig.played()), (None, 1));
}

// ---- What must stay as it is ------------------------------------------------------------

/// A signed list whose archive is another one inside: nothing of it is
/// installed, however right its own digest is.
#[tokio::test(start_paused = true)]
async fn an_archive_that_differs_from_its_list_is_not_installed() {
    for target in BOTH {
        type Change = fn(&mut Game);
        let changes: [(&str, Change); 4] = [
            ("another byte", |game| game[1].1[5] ^= 1),
            ("one more", |game| {
                game.push(("Extra.txt".into(), b"x".to_vec()))
            }),
            ("one less", |game| {
                game.pop();
            }),
            ("another name", |game| {
                game[2].0 = "../../escaped.ini".into()
            }),
        ];
        for (what, change) in changes {
            let rig = Rig::on(Some(target)).await;
            let listed = game(target, 1);
            let mut packed = listed.clone();
            change(&mut packed);
            let archive = pack(target, &packed);
            let (mut document, _) = release(1, &[(target, 1)]);
            document["targets"][target.id()] = package(target, &listed, &archive);
            rig.publish_document(&document, &vec![("", archive)]);
            rig.check().await;
            let view = rig.start().await;
            assert_eq!(
                (view.phase, view.notice),
                (DownloadPhase::Verified, Some(Notice::BadPackage)),
                "{what}"
            );
            assert_eq!(rig.active(), None);
            assert!(rig.installs().is_empty(), "{what}");
            let home = tree(&rig.dir.path().join("home"));
            assert_eq!(home.len(), 1, "{what}: {:?}", home.keys());
        }
    }
}

/// Without the season's keys nothing is installed, repaired or played, not even
/// what is there.
#[tokio::test(start_paused = true)]
async fn a_build_without_the_keys_plays_nothing() {
    let rig = Rig::installed(Target::Windows).await;
    let before = tree(&rig.base());
    let state = std::mem::take(&mut *rig.fake.state());
    let rig = Rig::start_launcher(state, rig.dir.clone(), None, rig.target).await;
    let view = rig.look().await;
    assert_eq!(view.notice, Some(Notice::NoKeys));
    assert!(view.installed.is_some());
    assert!(!view.can_play && !view.can_repair && !view.can_start && !view.can_check);
    assert!(rig.downloads.begin_play().is_none() && rig.downloads.begin_repair().is_none());
    assert!(rig.log().is_empty());
    assert!(tree(&rig.base()) == before);
}

/// The season inherits only the player's two settings files. Its own changes
/// then survive Play, repair, restart and an update with the same profile.
#[tokio::test(start_paused = true)]
async fn classic_preferences_follow_the_player_into_an_isolated_profile() {
    for target in BOTH {
        let rig = Rig::with_games(target).await;
        let classic = rig.dir.path().join("home/Documents/UnrealTournament/Saved");
        let saved = rig.dir.path().join(format!("profiles/{PROFILE}/Saved"));
        let settings = "Config/Mod.ini";
        let hud = "NetcodePlus/HUDLayout.json";
        let layout = br#"{"version":1,"position":0.75}"#;
        let prefs = b"[NetcodePlus]\r\nMySetting=42\r\n";
        fs::create_dir_all(classic.join("Config")).unwrap();
        fs::create_dir_all(classic.join("NetcodePlus")).unwrap();
        fs::write(classic.join(settings), prefs).unwrap();
        fs::write(classic.join(hud), layout).unwrap();
        fs::write(classic.join("Config/Input.ini"), "classic only").unwrap();
        let before = tree(&classic);

        rig.check().await;
        assert!(!saved.exists());
        assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
        assert_eq!(fs::read(saved.join(settings)).unwrap(), prefs);
        assert_eq!(fs::read(saved.join(hud)).unwrap(), layout);
        assert!(!saved.join("Config/Input.ini").exists());
        assert_eq!(rig.play().await.notice, None);

        fs::write(saved.join(settings), "season settings").unwrap();
        fs::write(saved.join(hud), "season HUD").unwrap();
        let rig = rig.restart().await;
        rig.look().await;
        assert_eq!(rig.repair().await.notice, Some(Notice::Intact));
        rig.publish_games(2, &[(target, 2)]);
        rig.check().await;
        assert_eq!(rig.start().await.phase, DownloadPhase::Installed);
        assert_eq!(rig.play().await.notice, None);
        assert_eq!(fs::read(saved.join(settings)).unwrap(), b"season settings");
        assert_eq!(fs::read(saved.join(hud)).unwrap(), b"season HUD");
        assert!(tree(&classic) == before);
    }
}

/// A launcher upgrade may find a profile that already has just one file.
#[tokio::test(start_paused = true)]
async fn launch_imports_only_missing_preferences_for_existing_installs() {
    for (missing, existing) in [
        ("Config/Mod.ini", "NetcodePlus/HUDLayout.json"),
        ("NetcodePlus/HUDLayout.json", "Config/Mod.ini"),
    ] {
        let rig = Rig::installed(Target::Windows).await;
        let classic = rig.dir.path().join("home/Documents/UnrealTournament/Saved");
        let saved = rig.dir.path().join(format!("profiles/{PROFILE}/Saved"));
        let bytes: &[u8] = if missing.ends_with(".ini") {
            b"[UTPUGS_STATS]\r\nSendStats=True\r\n[NetcodePlus]\r\nTest=1"
        } else {
            br#"{"scale":0.7}"#
        };
        for name in [missing, existing] {
            let source = classic.join(name);
            fs::create_dir_all(source.parent().unwrap()).unwrap();
            fs::write(source, bytes).unwrap();
        }
        let prior = saved.join(existing);
        fs::create_dir_all(prior.parent().unwrap()).unwrap();
        fs::write(&prior, "already adjusted").unwrap();
        assert_eq!(rig.play().await.notice, None);
        assert_eq!(fs::read(saved.join(missing)).unwrap(), bytes);
        assert_eq!(fs::read(prior).unwrap(), b"already adjusted");
        assert_eq!(fs::read(classic.join(missing)).unwrap(), bytes);
    }
}

/// A classic UT4 beside it, the player's own profile and files in the profile
/// of the season's game: nothing of it changes, whatever is done here.
#[tokio::test(start_paused = true)]
async fn everything_else_on_the_pc_stays_as_it_is() {
    let rig = Rig::with_games(Target::Windows).await;
    let theirs = [
        "home/Programs/UnrealTournament/Engine/Binaries/Win64/UE4-Win64-Shipping.exe",
        "home/Programs/UnrealTournament/UnrealTournament/Content/Paks/UnrealTournament-WindowsNoEditor.pak",
        "home/Programs/UnrealTournament/UnrealTournament/Plugins/A/A.uplugin",
        "home/Documents/UnrealTournament/Saved/Config/Game.ini",
        "profiles/1/Saved/Config/Input.ini",
    ];
    let own = format!("profiles/{PROFILE}/Saved/Config/Mod.ini");
    for name in theirs.iter().copied().chain([own.as_str()]) {
        let path = rig.dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("theirs: {name}")).unwrap();
    }
    rig.check().await;
    rig.start().await;
    rig.play().await;
    rig.repair().await;
    rig.publish_games(2, &[(Target::Windows, 2)]);
    rig.check().await;
    rig.start().await;
    assert_eq!(rig.play().await.notice, None);
    assert_eq!(rig.played(), 2);
    for name in theirs.iter().copied().chain([own.as_str()]) {
        let now = fs::read_to_string(rig.dir.path().join(name)).unwrap();
        assert_eq!(now, format!("theirs: {name}"));
    }
}

/// Which programs count as the game running from a folder.
#[test]
fn a_running_game_is_known_by_its_place() {
    let game = Path::new("/games/UT4-Season6/linux-x86_64/install-1/game");
    let runs =
        |name: &str, place: Option<&str>| runs_in(game, &[(name.into(), place.map(PathBuf::from))]);
    let own = game.join(Target::Linux.program());
    assert!(runs("UnrealTournamen", own.to_str()));
    // Its browser too, and anything else from in there.
    assert!(runs("x", game.join("Engine/Binaries/Linux/x").to_str()));
    // Another installation, a folder with a longer name, or classic UT4.
    for place in [
        "/games/UT4-Season6/linux-x86_64/install-2/game/a",
        "/games/UT4-Season6/linux-x86_64/install-1/game-2/a",
        "/games/UnrealTournament/Engine/Binaries/Linux/UE4-Linux-Shipping",
    ] {
        assert!(!runs("UnrealTournamen", Some(place)), "{place}");
    }
    // Where it is can't be told: only its name can say something.
    for (name, counts) in [
        ("UnrealTournament-Win64-Shipping.exe", true),
        ("UnrealTournament-Linux-Shipping", true),
        ("UnrealTournamen", true),
        ("UE4-Win64-Shipping.exe", false),
        ("Unreal", false),
        ("", false),
    ] {
        assert_eq!(runs(name, None), counts, "{name}");
    }
    #[cfg(windows)]
    {
        let program = [("a.exe".into(), Some(PathBuf::from(r"c:\GAMES\Game\A.exe")))];
        for (folder, inside) in [
            (r"C:\Games\game", true),
            (r"\\?\C:\Games\game", true),
            (r"C:\Games\gam", false),
        ] {
            assert_eq!(runs_in(Path::new(folder), &program), inside, "{folder}");
        }
    }
    // This test runs, and not from there.
    let programs = programs();
    let this = std::env::current_exe().unwrap();
    assert!(runs_in(this.parent().unwrap(), &programs));
}

// ---- What the page is given --------------------------------------------------------------

/// The part of [`super::the_views_the_page_is_tested_with_are_the_real_ones`]
/// that is about a game.
pub(super) async fn views(keep: &mut impl FnMut(&str, Value)) {
    for (name, target, games) in [
        ("unsupported", None, Target::Windows),
        ("no_target", Some(Target::Linux), Target::Windows),
    ] {
        let rig = Rig::on(target).await;
        rig.publish_games(1, &[(games, 1)]);
        rig.check().await;
        keep(name, now(&rig));
    }

    // A first installation, with the window for the folder on the way.
    let rig = Rig::with_games(Target::Windows).await;
    rig.check().await;
    keep("game_ready", now(&rig));
    let fake = rig.fake.clone();
    rig.hook("pick", move |_| fake.look());
    rig.press(rig.downloads.begin_choose()).await;
    keep("choosing", first(&rig, &phase("choosing")));
    let theirs = rig.dir.path().join("theirs");
    fs::create_dir_all(theirs.join("UT4-Season6/theirs")).unwrap();
    rig.choose(&theirs).await;
    keep("folder_taken", now(&rig));
    let gone = rig.dir.path().join("gone");
    fs::create_dir(&gone).unwrap();
    rig.choose(&gone).await;
    fs::remove_dir(&gone).unwrap();
    rig.check().await;
    keep("folder_missing", now(&rig));

    let rig = Rig::with_games(Target::Linux).await;
    let real = |name: &str| rig.dir.path().join(name);
    rig.fake.state().drives = vec![
        (real("local"), 1, Some(1 << 30)),
        (real("home"), 2, Some(1 << 20)),
    ];
    rig.check().await;
    keep("two_drives", now(&rig));
    rig.start().await;
    keep("game_no_space", now(&rig));
    rig.fake.state().drives.clear();
    rig.hook("unpack", cancel);
    rig.start().await;
    rig.settle().await;
    keep("game_verified", now(&rig));
    rig.start().await;
    for name in ["unpacking", "proving", "activating"] {
        keep(name, first(&rig, &phase(name)));
    }
    keep("installed", now(&rig));

    let fake = rig.fake.clone();
    rig.hook("whoami", move |_| fake.look());
    rig.play().await;
    for name in ["asking", "launching"] {
        keep(name, first(&rig, &phase(name)));
    }
    let missing = NotStarted::Libraries(vec!["libopenal.so.1".into()]);
    rig.fake.state().starts.push_back(Err(missing));
    rig.play().await;
    keep("libraries", now(&rig));
    rig.repair().await;
    keep("examining", first(&rig, &phase("examining")));
    keep("intact", now(&rig));
    let extra = rig
        .active()
        .unwrap()
        .join("UnrealTournament/Content/Paks/a<b>.pak");
    #[cfg(windows)]
    let extra = extra.with_file_name("a&b.pak");
    fs::write(&extra, "mine").unwrap();
    rig.play().await;
    let mut view = now(&rig);
    // Windows has no such name.
    let name = view["details"][0].as_str().unwrap().replace("a&b", "a<b>");
    view["details"][0] = json!(name);
    keep("extra_paks", view);
    rig.publish_games(2, &[(Target::Linux, 2)]);
    rig.play().await;
    keep("outdated", now(&rig));
    rig.check().await;
    keep("game_update", now(&rig));
    rig.start().await;
    keep("leftover", now(&rig));

    let rig = rig.restart().await;
    rig.look().await;
    keep("idle_installed", now(&rig));
    fs::remove_file(rig.dir.path().join("settings/install.json")).unwrap();
    let rig = rig.restart().await;
    rig.look().await;
    keep("idle_unproven", now(&rig));
    rig.check().await;
    keep("installed_unproven", now(&rig));
    patch::views(keep).await;
}
