//! What the game draws with, and settings from UT4 4.15, the whole way from a
//! button to the files and the start of the game.
//!
//! What is taken over and how is tested where it is done, in `ncp-host`. The
//! two binary profiles here are its fixtures: the real engines wrote them, with
//! values nobody has.

use ncp_host::season::import::{Category, Outcome, Problem, Reason, State as Found};
use ncp_host::season::play::Renderer;

use super::super::runs_classic;
use super::super::settings::{ImportView, ImportedView};
use super::install::PROFILE;
use super::*;

const OLD_PROFILE: &[u8] =
    include_bytes!("../../../../../crates/host/tests/fixtures/season-profile-511.bin");
const NEW_PROFILE: &[u8] =
    include_bytes!("../../../../../crates/host/tests/fixtures/season-profile-522.bin");
const OLD_MOD: &[u8] = b"[UTPUGS_STATS]\r\nSendStats=True\r\n[NetcodePlus]\r\nA=\"b//c\"";
const NEW_MOD: &[u8] = b"[UTPUGS_STATS]\r\nSendStats=False\r\n";
const HUD: &[u8] = b"{\"scale\": 0.7}\n";

const PARTS: [Category; 3] = [Category::Crosshairs, Category::Keybinds, Category::Mouse];
const CLASSIC: &str = "home/Documents/UnrealTournament/Saved";

impl Rig {
    fn put(&self, name: &str, bytes: &[u8]) {
        let path = self.dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn ours(&self, name: &str) -> String {
        format!("profiles/{PROFILE}/Saved/{name}")
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.dir.path().join(name)).unwrap()
    }

    /// Somebody who has played both games. The HUD is the same in them.
    async fn returning(target: Target) -> Self {
        let rig = Self::installed(target).await;
        rig.put(&format!("{CLASSIC}/Config/Mod.ini"), OLD_MOD);
        rig.put(&format!("{CLASSIC}/NetcodePlus/HUDLayout.json"), HUD);
        rig.put(&format!("{CLASSIC}/user_profile_2.local"), OLD_PROFILE);
        rig.put(&rig.ours("Config/Mod.ini"), NEW_MOD);
        rig.put(&rig.ours("NetcodePlus/HUDLayout.json"), HUD);
        rig.put(&rig.ours("user_profile_2.4.27.local"), NEW_PROFILE);
        rig
    }

    /// Started again after a sign-out, with the same player signed in.
    async fn restart_signed_in(self) -> Self {
        {
            let mut state = self.fake.state();
            state.stored = Some(TOKEN.into());
            state.players.insert(TOKEN.into(), "Player One");
        }
        self.restart().await
    }

    fn files(&self) -> HashMap<String, Vec<u8>> {
        tree(self.dir.path())
    }

    async fn preview(&self) -> DownloadView {
        self.press(self.downloads.begin_preview()).await
    }

    async fn import(&self, chosen: &[Category]) -> DownloadView {
        self.press(self.downloads.begin_import(chosen)).await
    }

    fn renderer(&self, renderer: Renderer) -> DownloadView {
        self.downloads.set_renderer(renderer);
        self.view()
    }

    /// The renderers the game was last started with.
    fn drew_with(&self) -> Vec<String> {
        let state = self.fake.state();
        let (plan, _) = state.played.last().expect("started");
        let words = plan.arguments().iter().map(|word| word.to_str().unwrap());
        words
            .filter(|word| {
                let word = word.to_ascii_lowercase();
                let word = word.trim_start_matches('-');
                ["d3d", "dx", "sm5", "vulkan", "opengl"]
                    .iter()
                    .any(|name| word.starts_with(name))
            })
            .map(Into::into)
            .collect()
    }
}

fn found(view: &DownloadView) -> Vec<(Found, Option<Reason>)> {
    let looks = &view.import.as_ref().expect("something to see").looks;
    assert_eq!(
        looks.iter().map(|look| look.category).collect::<Vec<_>>(),
        Category::ALL
    );
    looks.iter().map(|look| (look.state, look.reason)).collect()
}

fn done(view: &DownloadView) -> &ImportedView {
    let import = view.import.as_ref().expect("something to see");
    assert!(import.looks.is_empty());
    import.done.as_ref().expect("it is done")
}

// ---- The renderer ----------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_game_draws_with_what_the_player_chose() {
    let rig = Rig::installed(Target::Windows).await;
    // The switch of classic UT4, which has nothing to do with this one.
    rig.put("settings/state.json", b"{\"launch_dx12\":true}");
    let view = rig.view();
    assert_eq!(
        (view.renderer, view.can_set_renderer),
        (Some(Renderer::Dx11), true)
    );
    rig.play().await;
    assert_eq!(rig.drew_with(), ["-d3d11"]);
    // Nothing is written as long as nothing is chosen.
    assert!(!rig.dir.path().join("settings/prefs.json").exists());

    let before = rig.view();
    let view = rig.renderer(Renderer::Dx12);
    assert!(view.revision > before.revision);
    assert_eq!((view.renderer, view.notice), (Some(Renderer::Dx12), None));
    rig.play().await;
    assert_eq!(rig.drew_with(), ["-d3d12"]);

    // It is this PC's choice: for the next start of the launcher, the next
    // sign-in and the next release.
    let rig = rig.restart().await;
    rig.look().await;
    assert_eq!(rig.view().renderer, Some(Renderer::Dx12));
    sign_out(&rig.downloads);
    let view = rig.view();
    assert_eq!((view.renderer, view.can_set_renderer), (None, false));
    rig.downloads.set_renderer(Renderer::Dx11);
    let rig = rig.restart_signed_in().await;
    rig.publish_games(2, &[(Target::Windows, 2)]);
    rig.check().await;
    rig.start().await;
    rig.play().await;
    assert_eq!(rig.drew_with(), ["-d3d12"]);
    rig.renderer(Renderer::Dx11);
    rig.play().await;
    assert_eq!(rig.drew_with(), ["-d3d11"]);
    assert_eq!(rig.read("settings/state.json"), b"{\"launch_dx12\":true}");
}

#[tokio::test(start_paused = true)]
async fn linux_has_vulkan_and_no_choice() {
    let rig = Rig::installed(Target::Linux).await;
    rig.put(
        "settings/prefs.json",
        b"{\"schema\":1,\"renderer\":\"dx12\"}",
    );
    let rig = rig.restart().await;
    rig.look().await;
    let view = rig.renderer(Renderer::Dx11);
    assert_eq!((view.renderer, view.can_set_renderer), (None, false));
    rig.play().await;
    assert_eq!(rig.drew_with(), ["-vulkan"]);
    assert_eq!(
        rig.read("settings/prefs.json"),
        b"{\"schema\":1,\"renderer\":\"dx12\"}"
    );
}

/// A broken file is DirectX 11, and takes nothing else with it.
#[tokio::test(start_paused = true)]
async fn a_choice_that_makes_no_sense_is_none() {
    let long = [
        b"{\"schema\":1,\"renderer\":\"dx12\"}".to_vec(),
        vec![b' '; 5000],
        b"x".to_vec(),
    ];
    let bad: [&[u8]; 8] = [
        b"",
        b"dx12",
        b"{\"schema\":1,\"renderer\":\"vulkan\"}",
        b"{\"schema\":1,\"renderer\":\"dx12 -d3d11\"}",
        b"{\"schema\":1,\"renderer\":[\"dx11\",\"dx12\"]}",
        b"{\"schema\":2,\"renderer\":\"dx12\"}",
        b"{\"schema\":1,\"renderer\":\"dx12\",\"more\":1}",
        &[0xff; 9],
    ];
    let mut rig = Rig::installed(Target::Windows).await;
    for bytes in bad {
        rig.put("settings/prefs.json", bytes);
        rig = rig.restart().await;
        let view = rig.look().await;
        assert_eq!((view.renderer, view.notice), (Some(Renderer::Dx11), None));
        assert!(view.installed.is_some_and(|there| there.proven));
        // And it is left until there is another choice.
        assert_eq!(rig.read("settings/prefs.json"), bytes);
    }
    assert_eq!(rig.renderer(Renderer::Dx12).renderer, Some(Renderer::Dx12));
    let rig = rig.restart().await;
    assert_eq!(rig.view().renderer, Some(Renderer::Dx12));
    // Only its beginning is ever read, and that has no end.
    rig.put("settings/prefs.json", &long.concat());
    assert_eq!(rig.restart().await.view().renderer, Some(Renderer::Dx12));
}

#[tokio::test(start_paused = true)]
async fn a_choice_that_cannot_be_kept_is_said_so() {
    let rig = Rig::installed(Target::Windows).await;
    let path = rig.dir.path().join("settings/prefs.json");
    // A folder in its place.
    fs::create_dir_all(path.join("full")).unwrap();
    let view = rig.renderer(Renderer::Dx12);
    assert_eq!(
        (view.renderer, view.notice),
        (Some(Renderer::Dx11), Some(Notice::RendererUnsaved))
    );
    assert!(view.can_set_renderer && view.can_play);
    rig.play().await;
    assert_eq!(rig.drew_with(), ["-d3d11"]);
    // No file of a failed try is left.
    let names = fs::read_dir(rig.dir.path().join("settings")).unwrap();
    assert_eq!(names.count(), 3);
    fs::remove_dir_all(&path).unwrap();
    rig.renderer(Renderer::Dx12);
    rig.downloads.set_renderer(Renderer::Dx12);
    let view = rig.view();
    assert_eq!((view.renderer, view.notice), (Some(Renderer::Dx12), None));
}

/// What counts is what was chosen when Play was pressed.
#[tokio::test(start_paused = true)]
async fn a_start_keeps_the_renderer_it_began_with() {
    let rig = Rig::installed(Target::Windows).await;
    rig.renderer(Renderer::Dx12);
    for at in ["whoami", "slhdsa", "running"] {
        rig.hook(at, |downloads| {
            assert!(!downloads.view().can_set_renderer);
            downloads.set_renderer(Renderer::Dx11);
        });
    }
    let view = rig.play().await;
    assert_eq!(rig.drew_with(), ["-d3d12"]);
    assert_eq!(view.renderer, Some(Renderer::Dx12));
}

// ---- Settings from UT4 4.15 ------------------------------------------------------

/// The player from the brief: their own `Mod.ini`, the same HUD and a changed
/// profile. Every file but the three is as it was, and the game starts as ever.
#[tokio::test(start_paused = true)]
async fn a_returning_player_takes_their_settings_over() {
    for target in [Target::Windows, Target::Linux] {
        let rig = Rig::returning(target).await;
        let before = rig.files();
        rig.fake.state().views.clear();
        let view = rig.preview().await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
        let available = (Found::Available, None);
        assert_eq!(
            found(&view),
            [
                available,
                (Found::Unchanged, None),
                available,
                available,
                available
            ]
        );
        assert!(view.can_play);
        assert!(rig.files() == before, "looking has written something");
        // The same questions as for a start, and nothing else.
        let round = ["whoami", "manifest", "minisig", "slhdsa"];
        assert_eq!(rig.log(), round);
        let seen = first(&rig, &phase("comparing"));
        assert_eq!(
            (&seen["can_cancel"], &seen["can_play"]),
            (&json!(true), &json!(false))
        );
        rig.forget_log();

        let view = rig.import(&Category::ALL).await;
        assert_eq!((view.phase, view.notice), (DownloadPhase::Installed, None));
        assert_eq!(rig.log(), round);
        let report = done(&view);
        let outcome = |one| match one {
            Category::Hud => (one, Outcome::Unchanged),
            one => (one, Outcome::Imported),
        };
        assert_eq!(report.outcomes, Category::ALL.map(outcome));
        assert_eq!(report.problem, None);
        let seen = first(&rig, &phase("importing"));
        assert_eq!(seen["can_cancel"], json!(false));

        // Two files changed, and their copies are all that is new.
        let after = rig.files();
        let (own_mod, own_profile) = (
            rig.ours("Config/Mod.ini"),
            rig.ours("user_profile_2.4.27.local"),
        );
        let backup = PathBuf::from(report.backup.as_ref().unwrap());
        let backup = backup.strip_prefix(rig.dir.path()).unwrap();
        let backup = backup.to_str().unwrap().replace('\\', "/");
        let mut expected = before.clone();
        for name in [&own_mod, &own_profile] {
            let inside = name.split_once("/Saved/").unwrap().1;
            expected.insert(format!("{backup}/Saved/{inside}"), before[name].clone());
        }
        expected.insert(own_mod.clone(), OLD_MOD.to_vec());
        let merged = after[&own_profile].clone();
        assert!(merged != NEW_PROFILE && merged != OLD_PROFILE);
        expected.insert(own_profile, merged.clone());
        let names = |files: &HashMap<String, Vec<u8>>| -> BTreeSet<String> {
            files.keys().cloned().collect()
        };
        assert_eq!(names(&after), names(&expected));
        assert!(after == expected);

        // The name is still the one of this start, and nothing else is new.
        rig.play().await;
        let (plan, name) = rig.fake.state().played.pop().expect("started");
        assert_eq!(name.expect("suggested").as_str(), NICKNAME);
        let profile = rig.dir.path().join("profiles").join(PROFILE.to_string());
        let user_dir = format!("-UserDir={}", profile.display());
        assert!(plan.arguments().iter().any(|word| *word == *user_dir));
        assert!(rig.files() == after);

        // Nothing is left to do, now and in a new launcher.
        let rig = rig.restart().await;
        rig.look().await;
        let view = rig.preview().await;
        assert_eq!(found(&view), [(Found::Unchanged, None); 5]);
        assert!(rig.files() == after);
    }
}

/// Some of them only, and before the game was ever started.
#[tokio::test(start_paused = true)]
async fn what_was_not_picked_stays() {
    let rig = Rig::returning(Target::Windows).await;
    let profile = rig.ours("user_profile_2.4.27.local");
    rig.preview().await;
    let view = rig.import(&[Category::Mouse]).await;
    assert_eq!(done(&view).outcomes, [(Category::Mouse, Outcome::Imported)]);
    assert_eq!(rig.read(&rig.ours("Config/Mod.ini")), NEW_MOD);
    assert_ne!(rig.read(&profile), NEW_PROFILE);

    fs::remove_file(rig.dir.path().join(&profile)).unwrap();
    let before = rig.files();
    let view = rig.preview().await;
    let launch = (Found::Unavailable, Some(Reason::LaunchFirst));
    assert_eq!(found(&view)[2..], [launch; 3]);
    // Only files of the launcher's own page could ask for that.
    let view = rig.import(&PARTS).await;
    assert_eq!(view.notice, Some(Notice::ImportChanged));
    assert_eq!(found(&view)[2..], [launch; 3]);
    assert!(rig.files() == before);
    let view = rig.import(&[Category::Mod, Category::Mod]).await;
    assert_eq!(done(&view).outcomes, [(Category::Mod, Outcome::Imported)]);
    assert!(!rig.dir.path().join(profile).exists());
}

#[tokio::test(start_paused = true)]
async fn what_has_changed_is_shown_again() {
    let rig = Rig::returning(Target::Windows).await;
    rig.preview().await;
    for name in [
        format!("{CLASSIC}/Config/Mod.ini"),
        rig.ours("Config/Mod.ini"),
    ] {
        rig.put(&name, name.as_bytes());
        let before = rig.files();
        let view = rig.import(&Category::ALL).await;
        assert_eq!(
            (view.phase, view.notice),
            (DownloadPhase::Installed, Some(Notice::ImportChanged))
        );
        assert_eq!(found(&view)[0], (Found::Available, None));
        assert!(rig.files() == before);
    }
    // As it is shown now it goes.
    assert_eq!(done(&rig.import(&Category::ALL).await).problem, None);
    assert_eq!(rig.view().notice, None);
}

/// Its settings are the game's while it runs, whichever of the two it is. What
/// was shown stays for a second try.
#[tokio::test(start_paused = true)]
async fn nothing_is_read_or_written_while_a_game_runs() {
    let rig = Rig::returning(Target::Windows).await;
    let run = |season: bool, classic: bool| {
        let mut state = rig.fake.state();
        state.running = if season {
            vec![rig.base().parent().unwrap().into()]
        } else {
            Vec::new()
        };
        state.classic_runs = classic;
    };
    let running = (DownloadPhase::Installed, Some(Notice::GamesRunning));
    for (season, classic) in [(true, false), (false, true)] {
        run(season, classic);
        let view = rig.preview().await;
        assert_eq!((view.phase, view.notice), running);
        assert_eq!(view.import, None);
    }
    run(false, false);
    let shown = rig.preview().await.import;
    let before = rig.files();
    for (season, classic) in [(true, false), (false, true)] {
        run(season, classic);
        let view = rig.import(&Category::ALL).await;
        assert_eq!((view.phase, view.notice), running);
        assert_eq!(view.import, shown);
        assert!(rig.files() == before);
    }
    run(false, false);
    assert_eq!(done(&rig.import(&Category::ALL).await).problem, None);
}

/// The preview belongs to the player who asked for it and to the game that is
/// installed: anything else puts it away.
#[tokio::test(start_paused = true)]
async fn a_preview_does_not_outlive_what_it_is_about() {
    let gone = |rig: &Rig| {
        assert_eq!(rig.view().import, None);
        assert!(rig.downloads.begin_import(&PARTS).is_none());
    };
    let rig = Rig::returning(Target::Windows).await;
    let before = rig.files();
    // Nothing was looked at yet, or nothing is picked.
    gone(&rig);
    rig.preview().await;
    assert!(rig.downloads.begin_import(&[]).is_none());
    assert!(rig.view().import.is_some());
    rig.downloads.close_import();
    gone(&rig);
    rig.preview().await;
    rig.check().await;
    gone(&rig);
    rig.preview().await;
    rig.play().await;
    gone(&rig);
    // What draws the game has nothing to do with it.
    rig.preview().await;
    rig.renderer(Renderer::Dx12);
    assert!(rig.view().import.is_some());
    sign_out(&rig.downloads);
    gone(&rig);
    assert!(rig.downloads.begin_preview().is_none());

    let rig = rig.restart_signed_in().await;
    rig.look().await;
    rig.preview().await;
    rig.publish_games(2, &[(Target::Windows, 2)]);
    let view = rig.import(&PARTS).await;
    assert_eq!(view.notice, Some(Notice::Outdated));
    gone(&rig);
    assert!(rig.downloads.begin_preview().is_none());
    let after = rig.files();
    for (name, bytes) in &before {
        if !name.starts_with("settings/") {
            assert!(after[name] == *bytes, "{name}");
        }
    }
}

/// A session that ends, a click on Cancel and another launcher, at each point
/// before the first byte is written.
#[tokio::test(start_paused = true)]
async fn what_ends_before_the_writing_writes_nothing() {
    type End = fn(&Arc<Downloads<Fake>>);
    let cancel: End = |downloads| {
        assert!(downloads.begin_cancel().is_none());
    };
    for (at, end) in [
        ("whoami", sign_out as End),
        ("slhdsa", sign_out),
        ("whoami", cancel),
        ("slhdsa", cancel),
        // The installation is held and both games are looked for.
        ("running", sign_out),
        ("classic running", sign_out),
    ] {
        let rig = Rig::returning(Target::Windows).await;
        let before = rig.files();
        rig.hook(at, end);
        rig.press(rig.downloads.begin_preview()).await;
        assert_eq!(rig.view().import, None, "{at}");
        let rig = rig.restart_signed_in().await;
        rig.look().await;
        rig.preview().await;
        rig.hook(at, end);
        let view = rig.import(&Category::ALL).await;
        assert!(
            view.import.is_none_or(|import| import.done.is_none()),
            "{at}"
        );
        let after = rig.files();
        for (name, bytes) in &before {
            assert!(after[name] == *bytes, "{at}: {name}");
        }
        assert!(!after.keys().any(|name| name.contains("Backups")), "{at}");
    }

    // Once it writes there is no way back, and it is not done twice.
    let rig = Rig::returning(Target::Windows).await;
    rig.preview().await;
    for at in ["running", "classic running"] {
        rig.hook(at, |downloads| {
            assert_eq!(downloads.view().phase, DownloadPhase::Importing);
            assert!(downloads.begin_cancel().is_none());
            assert!(downloads.begin_import(&PARTS).is_none());
            assert!(downloads.begin_preview().is_none());
            assert!(downloads.begin_play().is_none());
            assert!(downloads.begin_repair().is_none());
            downloads.close_import();
        });
    }
    assert_eq!(done(&rig.import(&PARTS).await).problem, None);

    // Another launcher installs there.
    let rig = Rig::returning(Target::Windows).await;
    rig.preview().await;
    let site = ncp_host::season::site::Site::at(
        &rig.dir.path().join("home/Programs"),
        Target::Windows,
        "elim-s6",
    );
    let before = rig.files();
    let held = site.open().expect("held");
    let view = rig.import(&PARTS).await;
    assert_eq!(view.notice, Some(Notice::FolderInUse));
    assert!(rig.files() == before);
    drop(held);
    assert_eq!(done(&rig.import(&PARTS).await).problem, None);
}

/// The installation goes away right after it was seen: what was meant for its
/// settings is neither read nor written.
#[tokio::test(start_paused = true)]
async fn an_installation_that_goes_away_gets_nothing() {
    for phase in [DownloadPhase::Comparing, DownloadPhase::Importing] {
        let rig = Rig::returning(Target::Windows).await;
        rig.preview().await;
        let active = "home/Programs/UT4-Season6/windows-x86_64/active.json";
        let active = rig.dir.path().join(active);
        let before = rig.files();
        rig.hook("told", move |downloads| {
            assert_eq!(downloads.view().phase, phase);
            fs::remove_file(&active).expect("there");
        });
        let view = if phase == DownloadPhase::Comparing {
            rig.press(rig.downloads.begin_preview()).await;
            rig.view()
        } else {
            rig.import(&PARTS).await
        };
        assert_eq!((view.notice, view.import), (Some(Notice::Gone), None));
        let mut after = before;
        after.retain(|name, _| !name.ends_with("windows-x86_64/active.json"));
        assert!(rig.files() == after);
    }
}

/// A game that wasn't checked, one that is gone, and a launcher without keys.
#[tokio::test(start_paused = true)]
async fn only_a_checked_installation_gets_settings() {
    let rig = Rig::with_games(Target::Windows).await;
    assert!(rig.downloads.begin_preview().is_none());
    rig.check().await;
    assert!(rig.downloads.begin_preview().is_none());

    let rig = Rig::returning(Target::Windows).await;
    fs::remove_file(rig.dir.path().join("settings/install.json")).unwrap();
    let rig = rig.restart().await;
    rig.look().await;
    assert!(rig.downloads.begin_preview().is_none());

    let rig = Rig::returning(Target::Windows).await;
    rig.preview().await;
    fs::remove_file(rig.base().join("active.json")).unwrap();
    let view = rig.import(&PARTS).await;
    assert_eq!((view.notice, view.import), (Some(Notice::Gone), None));
    assert_eq!(
        rig.read(&rig.ours("user_profile_2.4.27.local")),
        NEW_PROFILE
    );
}

/// Without copies nothing is replaced, and the page is told.
#[tokio::test(start_paused = true)]
async fn a_backup_that_fails_replaces_nothing() {
    let rig = Rig::returning(Target::Windows).await;
    rig.put(&format!("profiles/{PROFILE}/Backups"), b"a file");
    rig.preview().await;
    let before = rig.files();
    let view = rig.import(&[Category::Mod, Category::Mouse]).await;
    assert_eq!(
        *done(&view),
        ImportedView {
            outcomes: vec![
                (Category::Mod, Outcome::Kept),
                (Category::Mouse, Outcome::Kept)
            ],
            backup: None,
            problem: Some(Problem::Backup),
        }
    );
    assert!(rig.files() == before);
    assert!(view.can_play);
}

#[test]
fn classic_ut4_is_known_by_its_name() {
    for (name, counts) in [
        ("UE4-Win64-Shipping.exe", true),
        ("ue4-win64-shipping", true),
        ("UE4-Win64-Shipp", true),
        ("UE4-Linux-Shipping", true),
        ("UE4-Linux-Shipp", true),
        ("UnrealTournament-Win64-Shipping.exe", false),
        ("UE4-Win64", false),
        ("", false),
    ] {
        for place in [None, Some(PathBuf::from("/games/a"))] {
            assert_eq!(runs_classic(&[(name.into(), place)]), counts, "{name}");
        }
    }
}

/// What the page sends is one of these words, or nothing happens.
#[test]
fn the_page_can_only_name_what_there_is() {
    for (word, renderer) in [
        ("dx11", Some(Renderer::Dx11)),
        ("dx12", Some(Renderer::Dx12)),
        ("vulkan", None),
        ("-d3d12", None),
        ("dx12 -log", None),
        ("", None),
    ] {
        let read = serde_json::from_value::<Renderer>(json!(word));
        assert_eq!(read.ok(), renderer, "{word}");
    }
    let read = |value| serde_json::from_value::<Vec<Category>>(value).ok();
    let all = json!(["mod", "hud", "crosshairs", "keybinds", "mouse"]);
    assert_eq!(read(all), Some(Category::ALL.to_vec()));
    for bad in [
        json!(["../../Mod.ini"]),
        json!(["mod", "profile"]),
        json!([{ "mod": "C:/a" }]),
        json!("mod"),
    ] {
        assert_eq!(read(bad), None);
    }
}

// ---- What the page is given --------------------------------------------------------------

/// The part of [`super::the_views_the_page_is_tested_with_are_the_real_ones`]
/// that is about settings.
pub(super) async fn views(keep: &mut impl FnMut(&str, Value)) {
    let rig = Rig::returning(Target::Windows).await;
    rig.preview().await;
    keep("comparing", first(&rig, &phase("comparing")));
    keep("import", now(&rig));
    let fake = rig.fake.clone();
    rig.hook("whoami", move |_| fake.look());
    rig.import(&Category::ALL).await;
    let asking = first(&rig, &|view| {
        view["phase"] == "asking" && !view["import"].is_null()
    });
    keep("import_asking", asking);
    keep("importing", first(&rig, &phase("importing")));
    keep("import_done", now(&rig));
    rig.preview().await;
    keep("import_unchanged", now(&rig));
    fs::remove_dir_all(rig.dir.path().join(format!("profiles/{PROFILE}"))).unwrap();
    rig.fake.state().classic_runs = true;
    rig.import(&[Category::Mod]).await;
    keep("import_running", now(&rig));
    rig.fake.state().classic_runs = false;
    rig.import(&[Category::Mod]).await;
    keep("import_changed", now(&rig));
    fs::remove_dir_all(rig.dir.path().join(CLASSIC)).unwrap();
    rig.preview().await;
    keep("import_missing", now(&rig));

    let rig = Rig::returning(Target::Windows).await;
    rig.put(&format!("profiles/{PROFILE}/Backups"), b"a file");
    rig.preview().await;
    rig.import(&[Category::Mod, Category::Mouse]).await;
    keep("import_no_backup", now(&rig));
    let mut view = now(&rig);
    rig.downloads.close_import();
    rig.renderer(Renderer::Dx12);
    keep("dx12", now(&rig));
    fs::remove_file(rig.dir.path().join("settings/prefs.json")).unwrap();
    fs::create_dir_all(rig.dir.path().join("settings/prefs.json/full")).unwrap();
    rig.renderer(Renderer::Dx11);
    keep("renderer_unsaved", now(&rig));

    // What takes a failing drive in the real world.
    let report = ImportView {
        looks: Vec::new(),
        done: Some(ImportedView {
            outcomes: vec![
                (Category::Mod, Outcome::Broken),
                (Category::Hud, Outcome::Changed),
                (Category::Keybinds, Outcome::Kept),
            ],
            backup: Some(format!("/games/profiles/{PROFILE}/Backups/now")),
            problem: Some(Problem::Write),
        }),
    };
    view["import"] = json!(report);
    keep("import_broken", view);
}
