//! Import and going back with its backup against folders that change under
//! them: a folder swapped for a link, a settings file saved or made while
//! packs are copied, a pack that fails, and which backup is the import's.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::Utc;
use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;

use super::apply::{Answer, Applied, Pick, Progress, Request, Steps, Unticked, Writing};
use super::package::tests::sound_pack;
use super::plan::{self, Context, Plan, Reserved, Target};
use super::read::read_folder;
use super::shim::apply_with;
use super::ImportError;
use crate::ut99::backup::{self, BackupError, Reason, Restored};
use crate::ut99::check::{Checked, Index, Known};
use crate::ut99::ini::IniDoc;
use crate::ut99::preset::SettingsFile;
use crate::ut99::record::BuildRecord;
use crate::ut99::switch::game_dir;

const TAG: &str = "v469f-rc7";
const STAMP: &str = "20261218-140200";

const TARGET_USER: &str = "[Engine.Input]\r\nLeftMouse=Fire\r\nRightMouse=AltFire\r\nF=Feign\r\n\
    Space=Jump\r\n\r\n[Engine.HUD]\r\nHudMode=0\r\nCrosshair=9\r\n\r\n\
    [Botpack.ChallengeHUD]\r\nOpacity=16\r\n";

const TARGET_GAME: &str = "[URL]\r\nName=Player\r\n\r\n[Engine.Engine]\r\n\
    GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n[D3D11Drv.D3D11RenderDevice]\r\nLODBias=0.000000\r\n\r\n\
    [ALAudio.ALAudioSubsystem]\r\nSoundVolume=128\r\nMusicVolume=0\r\n";

const TARGET_IGP: &str = "[ClientSettings]\r\nHitSoundSource=HSSRC_Server\r\nbShowFPS=False\r\n\
    sHitSound[0]=InstaGibPlusAssets_v2.HitSound\r\nsHitSound[1]=\r\nSelectedHitSound=0\r\n";

/// What the player has in a file the import doesn't know about.
const THEIRS: &[u8] = b"[ALAudio.ALAudioSubsystem]\r\nSoundVolume=50\r\n";

struct Fx {
    // Keeps the folder alive; only the link tests (Unix symlinks) read it.
    #[cfg_attr(not(unix), allow(dead_code))]
    dir: tempfile::TempDir,
    root: PathBuf,
    old: PathBuf,
    /// The settings index of this install's build, from its files as made.
    index: Index,
}

impl Fx {
    fn game(&self) -> PathBuf {
        game_dir(&self.root)
    }

    fn system(&self) -> PathBuf {
        self.game().join("System")
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.system().join(name)).ok()
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::write(self.system().join(name), text).unwrap();
    }

    /// A folder outside the install.
    #[cfg(unix)]
    fn elsewhere(&self, name: &str) -> PathBuf {
        let dir = self.dir.path().join("elsewhere").join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plan(&self) -> Plan {
        let old = read_folder(&self.old, &self.root).unwrap();
        let target = Target::load(&self.game()).unwrap();
        let reserved = Reserved::new([]);
        plan::build(
            &old,
            &target,
            &Context {
                index: &self.index,
                reserved: Some(&reserved),
            },
        )
    }

    /// Import every row of `plan` with these writes.
    fn import_with(
        &self,
        plan: &Plan,
        game_closed: &dyn Fn() -> bool,
        steps: &mut Steps<'_>,
    ) -> Result<Applied, ImportError> {
        self.import_accepting(plan, game_closed, &|| true, steps)
    }

    /// [`Self::import_with`] with the settings list accepted while
    /// `accepted` says so.
    fn import_accepting(
        &self,
        plan: &Plan,
        game_closed: &dyn Fn() -> bool,
        accepted: &dyn Fn() -> bool,
        steps: &mut Steps<'_>,
    ) -> Result<Applied, ImportError> {
        self.import_telling(
            plan,
            (game_closed, accepted),
            (&|_, _| Ok(()), &|_| {}),
            steps,
        )
    }

    /// [`Self::import_accepting`] telling `writing` before anything in the
    /// game is changed and `progress` after each step
    /// ([`Request::writing`], [`Request::progress`]).
    fn import_telling(
        &self,
        plan: &Plan,
        (game_closed, accepted): (&dyn Fn() -> bool, &dyn Fn() -> bool),
        (writing, progress): (&Writing<'_>, &dyn Fn(Progress<'_>)),
        steps: &mut Steps<'_>,
    ) -> Result<Applied, ImportError> {
        let picks: Vec<Pick> = plan
            .preview
            .rows()
            .map(|r| Pick {
                id: r.id.clone(),
                entries: r.entries.clone(),
                answer: None,
            })
            .collect();
        let reserved = Reserved::new([]);
        apply_with(
            &self.root,
            Request {
                picked: &self.old,
                digest: &plan.preview.digest,
                picks: &picks,
                unticked: &[],
                packs: &plan.packs,
                accepted,
                writing,
                progress,
            },
            &Context {
                index: &self.index,
                reserved: Some(&reserved),
            },
            (STAMP, Utc::now()),
            game_closed,
            steps,
        )
    }

    /// Import every row of `plan`, with the writes the launcher makes.
    fn import(&self, plan: &Plan) -> Result<Applied, ImportError> {
        self.import_with(
            plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
    }

    /// The backup the latest import took, newest first.
    fn import_backup(&self) -> Option<String> {
        backup::list(&self.root)
            .unwrap()
            .into_iter()
            .find(|b| matches!(b.meta.reason, Reason::Import { .. }))
            .map(|b| b.id)
    }

    /// Put back the backup the latest import took, after a new one.
    fn restore_import(&self) -> Result<Restored, BackupError> {
        let id = self.import_backup().ok_or(BackupError::NotABackup)?;
        super::shim::restore(&self.root, &id, Some("20261218-150000"), &|| true)
    }

    /// The bytes of `name` in the backup `id`.
    fn backed_up(&self, id: &str, name: &str) -> Option<Vec<u8>> {
        fs::read(
            backup::backups_dir(&self.root)
                .join(id)
                .join("System")
                .join(name),
        )
        .ok()
    }

    /// Every file in `System`, sorted, with its bytes.
    fn system_bytes(&self) -> Vec<(String, Vec<u8>)> {
        files_in(&self.system())
    }
}

fn files_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut all: Vec<(String, Vec<u8>)> = fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                fs::read(e.path()).unwrap_or_default(),
            )
        })
        .collect();
    all.sort();
    all
}

/// The settings index for the files in `system`: every key, with the
/// checked marks the preset has.
fn index_of(system: &Path) -> Index {
    let mut index = Index::default();
    for file in SettingsFile::ALL {
        let Ok(bytes) = fs::read(system.join(file.name())) else {
            continue;
        };
        let doc = IniDoc::parse(&bytes);
        let sections: Vec<String> = doc.section_names().map(str::to_string).collect();
        for section in sections {
            for (key, value) in doc.entries(&section) {
                index.known.push(Known {
                    file,
                    section: section.clone(),
                    key: key.to_string(),
                    value: value.to_string(),
                });
            }
        }
    }
    index.checked.push(Checked {
        file: SettingsFile::InstaGibPlus,
        section: "ClientSettings".into(),
        key: "bNoSmoothing".into(),
        value: String::new(),
        comment: vec![],
        game_default: None,
    });
    index
}

/// An install the launcher made with all three settings files, and an
/// other folder whose `User.ini`, `UnrealTournament.ini` and
/// `InstaGibPlus.ini` each differ from them.
fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("UnrealTournament99");
    let game = game_dir(&root);
    for folder in ["System", "Textures", "Sounds", "Maps"] {
        fs::create_dir_all(game.join(folder)).unwrap();
    }
    fs::write(game.join("System/Botpack.u"), b"pkg").unwrap();
    fs::write(game.join("System/User.ini"), TARGET_USER).unwrap();
    fs::write(game.join("System/UnrealTournament.ini"), TARGET_GAME).unwrap();
    fs::write(game.join("System/InstaGibPlus.ini"), TARGET_IGP).unwrap();
    BuildRecord {
        tag: TAG.into(),
        arch: Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([1; 32]),
        files: BTreeSet::from(["System/UnrealTournament.exe".to_string()]),
        hashes: Default::default(),
        options: None,
        preset: None,
        clean_install: false,
        settings_from: None,
        placed: Default::default(),
    }
    .save(&game)
    .unwrap();
    let old = dir.path().join("OldUT");
    for folder in ["System", "Textures", "Sounds"] {
        fs::create_dir_all(old.join(folder)).unwrap();
    }
    fs::write(
        old.join("System/User.ini"),
        "[Engine.HUD]\r\nHudMode=2\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=12\r\n",
    )
    .unwrap();
    fs::write(
        old.join("System/UnrealTournament.ini"),
        "[ALAudio.ALAudioSubsystem]\r\nSoundVolume=200\r\nMusicVolume=10\r\n",
    )
    .unwrap();
    fs::write(
        old.join("System/InstaGibPlus.ini"),
        "[ClientSettings]\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    let index = index_of(&game.join("System"));
    Fx {
        dir,
        root,
        old,
        index,
    }
}

/// [`fixture`] with a hit sound pack in the other folder that the import
/// copies into `Sounds`.
fn with_pack() -> Fx {
    let fx = fixture();
    fs::write(fx.old.join("Sounds/MySounds.uax"), sound_pack()).unwrap();
    fs::write(
        fx.old.join("System/InstaGibPlus.ini"),
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    fx
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[cfg(unix)]
fn is_link_refusal(err: &ImportError) -> bool {
    matches!(err, ImportError::Io(m) | ImportError::Target(m) if m.contains("link") || m.contains("not a plain"))
}

// ---- links ---------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_system_folder_that_is_a_link_is_refused_by_the_list_and_after_it() {
    let fx = fixture();
    let plan = fx.plan();
    // The install's System is swapped for a link to another install's after
    // the list was made.
    let other = fx.elsewhere("OtherUT");
    fs::rename(fx.system(), other.join("System")).unwrap();
    link(&other.join("System"), &fx.system());
    let before = files_in(&other.join("System"));
    let err = fx.import(&plan).unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert_eq!(files_in(&other.join("System")), before);
    assert!(!backup::backups_dir(&fx.root).exists());
    // The list itself refuses it too.
    let err = Target::load(&fx.game()).unwrap_err();
    assert!(err.contains("link"), "{err}");
}

#[cfg(unix)]
#[test]
fn a_pack_folder_that_is_a_link_is_refused_before_anything_is_written() {
    let fx = with_pack();
    let plan = fx.plan();
    assert_eq!(plan.packs.len(), 1, "the hit sound pack is copied");
    let before = fx.system_bytes();
    let other = fx.elsewhere("Sounds");
    fs::remove_dir(fx.game().join("Sounds")).unwrap();
    link(&other, &fx.game().join("Sounds"));
    let err = fx.import(&plan).unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert!(
        files_in(&other).is_empty(),
        "nothing copied through the link"
    );
    assert_eq!(fx.system_bytes(), before);
    assert!(!backup::backups_dir(&fx.root).exists());
}

#[cfg(unix)]
#[test]
fn a_backups_folder_that_is_a_link_is_refused_before_anything_is_written() {
    let fx = fixture();
    let plan = fx.plan();
    let before = fx.system_bytes();
    let other = fx.elsewhere("Backups");
    link(&other, &backup::backups_dir(&fx.root));
    let err = fx.import(&plan).unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert!(files_in(&other).is_empty(), "no copy made through the link");
    assert_eq!(fx.system_bytes(), before);
}

#[cfg(unix)]
fn is_backup_link_refusal(err: &BackupError) -> bool {
    matches!(err, BackupError::Io(m) if m.contains("link") || m.contains("not a plain"))
}

/// Every file under `dir`, recursively, with its bytes.
#[cfg(unix)]
fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(tree(&path));
        } else {
            out.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

#[cfg(unix)]
#[test]
fn restore_refuses_a_link_put_in_after_the_import() {
    let fx = fixture();
    let before = fx.system_bytes();
    fx.import(&fx.plan()).unwrap();
    let imported = fx.system_bytes();
    let id = fx.import_backup().unwrap();

    // System swapped for a link to another folder.
    let other = fx.elsewhere("OtherUT");
    fs::rename(fx.system(), other.join("System")).unwrap();
    link(&other.join("System"), &fx.system());
    let err = fx.restore_import().unwrap_err();
    assert!(is_backup_link_refusal(&err), "{err:?}");
    assert_eq!(files_in(&other.join("System")), imported);
    fs::remove_file(fx.system()).unwrap();
    fs::rename(other.join("System"), fx.system()).unwrap();

    // The backups folder moved out and linked back.
    let base = backup::backups_dir(&fx.root);
    let moved = fx.dir.path().join("moved-backups");
    fs::rename(&base, &moved).unwrap();
    link(&moved, &base);
    let outside = tree(&moved);
    let err = super::shim::restore(&fx.root, &id, None, &|| true).unwrap_err();
    assert_eq!(err, BackupError::NotABackup);
    assert_eq!(fx.system_bytes(), imported);
    assert_eq!(tree(&moved), outside, "nothing marked through the link");
    fs::remove_file(&base).unwrap();
    fs::rename(&moved, &base).unwrap();

    // One backup folder linked to a copy elsewhere.
    let copy = fx.dir.path().join("copy");
    fs::rename(base.join(&id), &copy).unwrap();
    link(&copy, &base.join(&id));
    let outside = tree(&copy);
    let err = super::shim::restore(&fx.root, &id, None, &|| true).unwrap_err();
    assert_eq!(err, BackupError::NotABackup);
    assert_eq!(fx.system_bytes(), imported);
    assert_eq!(tree(&copy), outside);
    fs::remove_file(base.join(&id)).unwrap();
    fs::rename(&copy, base.join(&id)).unwrap();

    // Plain folders again: it goes back.
    fx.restore_import().unwrap();
    assert_eq!(fx.system_bytes(), before);
}

/// A settings file the import created is replaced by a link to a file
/// outside the install before Restore. That file can't be read (no
/// permission), so a read through the link would fail with another error:
/// Restore stops at the link before reading it, and the link, the outside
/// file and the settings files stay as they were.
#[cfg(unix)]
#[test]
fn restore_stops_at_a_created_settings_file_replaced_by_a_link_before_reading_it() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    fs::remove_file(fx.system().join("InstaGibPlus.ini")).unwrap();
    fx.import(&fx.plan()).unwrap();
    let created = fx.read("InstaGibPlus.ini").unwrap();
    let outside = fx.elsewhere("Private").join("InstaGibPlus.ini");
    fs::write(&outside, b"private settings").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o000)).unwrap();
    fs::remove_file(fx.system().join("InstaGibPlus.ini")).unwrap();
    link(&outside, &fx.system().join("InstaGibPlus.ini"));
    let before = fx.system_bytes();

    let err = fx.restore_import().unwrap_err();
    let after = fx.system_bytes();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(is_backup_link_refusal(&err), "{err:?}");
    let still = fs::symlink_metadata(fx.system().join("InstaGibPlus.ini")).unwrap();
    assert!(still.file_type().is_symlink(), "the link is still there");
    assert_eq!(
        fs::read_link(fx.system().join("InstaGibPlus.ini")).unwrap(),
        outside
    );
    assert_eq!(fs::read(&outside).unwrap(), b"private settings");
    assert_eq!(after, before, "nothing written");
    assert_ne!(created, b"private settings");
}

#[cfg(unix)]
#[test]
fn a_read_only_other_folder_still_imports() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    let set = |path: &Path, bits| fs::set_permissions(path, fs::Permissions::from_mode(bits));
    for file in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
        set(&fx.old.join("System").join(file), 0o444).unwrap();
    }
    set(&fx.old.join("System"), 0o555).unwrap();
    set(&fx.old, 0o555).unwrap();
    let plan = fx.plan();
    let applied = fx.import(&plan);
    set(&fx.old, 0o755).unwrap();
    set(&fx.old.join("System"), 0o755).unwrap();
    assert_eq!(applied.unwrap().files.len(), 3);
}

// ---- files changed while packs are copied ---------------------------------------

/// The game starts after the other folder is read and the list made again,
/// and before the first pack is copied: the look right before the first
/// pack sees it. No pack is copied and no settings file is written.
#[test]
fn a_game_started_before_the_first_pack_gets_no_pack_and_no_settings_file() {
    let fx = with_pack();
    let plan = fx.plan();
    let before = fx.system_bytes();
    let looks = std::cell::Cell::new(0);
    // Closed at the entry, the first look; running from then on.
    let closed = || {
        looks.set(looks.get() + 1);
        looks.get() == 1
    };
    let mut placed = 0;
    let err = fx
        .import_with(
            &plan,
            &closed,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    placed += 1;
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::GameRunning);
    assert_eq!(placed, 0, "no pack copied");
    assert!(!fx.game().join("Sounds").join("MySounds.uax").exists());
    assert_eq!(fx.system_bytes(), before, "no settings file written");
}

#[test]
fn a_settings_file_saved_while_packs_are_copied_stops_the_import() {
    let fx = with_pack();
    let plan = fx.plan();
    // An editor saves an unrelated bind while the pack is copied.
    let edited = TARGET_USER.replace("F=Feign", "F=Fire");
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    fx.write("User.ini", &edited);
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert_eq!(fx.read("User.ini").unwrap(), edited.as_bytes());
    assert_eq!(
        fx.read("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
}

#[test]
fn a_settings_file_made_while_packs_are_copied_stops_the_import() {
    let fx = with_pack();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let plan = fx.plan();
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    fx.write("UnrealTournament.ini", THEIRS);
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
}

#[test]
fn a_missing_settings_file_is_made_without_replacing_one_that_showed_up() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let plan = fx.plan();
    let system = fx.system();
    // The file shows up after the last check, while InstaGibPlus.ini (first
    // in file order) is written.
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |g, tmp, path, new, accepted| {
                    if path.ends_with("InstaGibPlus.ini") {
                        fs::write(system.join("UnrealTournament.ini"), THEIRS)?;
                    }
                    super::apply::commit_ini(g, tmp, path, new, accepted)
                },
            },
        )
        .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)), "{err:?}");
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    // InstaGibPlus.ini was written. The import's backup puts it back; the
    // file that showed up is in the backup Restore takes first.
    let done = fx.restore_import().unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert!(fx.read("UnrealTournament.ini").is_none());
    assert_eq!(done.removed, ["UnrealTournament.ini"]);
    let taken = done.backup.unwrap();
    assert_eq!(
        fx.backed_up(&taken, "UnrealTournament.ini").unwrap(),
        THEIRS
    );
}

#[test]
fn a_settings_file_edited_while_another_is_written_stops_the_import_there() {
    let fx = fixture();
    let plan = fx.plan();
    let system = fx.system();
    // UnrealTournament.ini is edited while InstaGibPlus.ini (first in file
    // order) is written.
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |g, tmp, path, new, accepted| {
                    if path.ends_with("InstaGibPlus.ini") {
                        fs::write(system.join("UnrealTournament.ini"), THEIRS)?;
                    }
                    super::apply::commit_ini(g, tmp, path, new, accepted)
                },
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "UnrealTournament.ini changed while the import ran, so the import left it as it is. The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
                .into()
        )
    );
    // The edit is there, the file after it untouched, the first written.
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    // The backup puts both back; the edit is in the backup Restore takes
    // first.
    let done = fx.restore_import().unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(
        fx.read("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    let taken = done.backup.unwrap();
    assert_eq!(
        fx.backed_up(&taken, "UnrealTournament.ini").unwrap(),
        THEIRS
    );
}

#[test]
fn a_missing_settings_file_that_can_t_be_placed_is_not_left_empty() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let plan = fx.plan();
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |g, tmp, path, new, accepted| {
                    if new.is_none() {
                        return Err(io::Error::other("disk full"));
                    }
                    super::apply::commit_ini(g, tmp, path, new, accepted)
                },
            },
        )
        .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)), "{err:?}");
    // No empty file stands in for it, and no staged file is left behind.
    assert!(fx.read("UnrealTournament.ini").is_none());
    let names: Vec<String> = fx.system_bytes().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["Botpack.u", "InstaGibPlus.ini", "User.ini"]);
    fx.restore_import().unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert!(fx.read("UnrealTournament.ini").is_none());
}

// ---- the backup an import took --------------------------------------------------------

#[test]
fn a_failure_on_the_second_file_is_put_back_by_the_import_s_backup() {
    let fx = fixture();
    let before = fx.system_bytes();
    let plan = fx.plan();
    let mut writes = 0;
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |g, tmp, path, new, accepted| {
                    writes += 1;
                    if writes == 2 {
                        return Err(io::Error::other("disk full"));
                    }
                    super::apply::commit_ini(g, tmp, path, new, accepted)
                },
            },
        )
        .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)));
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(fx.import_backup().as_deref(), Some(STAMP));
    fx.restore_import().unwrap();
    assert_eq!(fx.system_bytes(), before);
}

#[test]
fn a_pack_that_fails_changes_no_settings_file_and_keeps_both_backups() {
    let fx = fixture();
    // A finished import of the three files.
    let first = fx.import(&fx.plan()).unwrap();
    let after_first = fx.system_bytes();
    // A second one with a pack whose copy fails.
    fs::write(fx.old.join("Sounds/MySounds.uax"), sound_pack()).unwrap();
    fs::write(
        fx.old.join("System/InstaGibPlus.ini"),
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    let plan = fx.plan();
    assert_eq!(plan.packs.len(), 1);
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |_, _, _, _, _| Err(io::Error::other("disk full")),
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert!(
        matches!(&err, ImportError::Io(m) if m.contains("weren't changed")),
        "{err:?}"
    );
    assert_eq!(fx.system_bytes(), after_first);
    // The backup taken first stays, and so does the first import's.
    let listed: Vec<String> = backup::list(&fx.root)
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(listed.len(), 2);
    assert!(listed.contains(&first.backup.unwrap()));
}

// ---- a retry and the settings list while the files are written ----------------

/// Import every row of `fx`'s list; the first try of writing
/// `UnrealTournament.ini` (the second file) finds it locked, and `meanwhile`
/// runs while it is (an editor saving it, or not).
fn import_with_locked_game_ini(fx: &Fx, meanwhile: &dyn Fn(&Path)) -> Result<Applied, ImportError> {
    import_with_locked_game_ini_accepting(fx, &|| true, meanwhile)
}

/// [`import_with_locked_game_ini`] with the settings list accepted while
/// `accepted` says so.
fn import_with_locked_game_ini_accepting(
    fx: &Fx,
    accepted: &dyn Fn() -> bool,
    meanwhile: &dyn Fn(&Path),
) -> Result<Applied, ImportError> {
    let plan = fx.plan();
    let mut tries = 0;
    fx.import_accepting(
        &plan,
        &|| true,
        accepted,
        &mut Steps {
            place_pack: &mut |g, dir, target, bytes, accepted| {
                super::write_file(g, dir, target, bytes, accepted)
            },
            write_ini: &mut |g, tmp, path, expected, accepted| {
                if !path.ends_with("UnrealTournament.ini") {
                    return super::apply::commit_ini(g, tmp, path, expected, accepted);
                }
                super::apply::commit_ini_with(g, tmp, path, expected, accepted, &mut |to| {
                    tries += 1;
                    if tries == 1 {
                        meanwhile(to);
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    Ok(())
                })
            },
        },
    )
}

#[test]
fn a_settings_list_withdrawn_while_a_locked_settings_file_waits_writes_it_not() {
    let fx = fixture();
    let withdrawn = std::cell::Cell::new(false);
    let err = import_with_locked_game_ini_accepting(&fx, &|| !withdrawn.get(), &|_| {
        withdrawn.set(true);
    })
    .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "PG's settings list for this build changed while the import ran. The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
                .into()
        )
    );
    // The locked file and the one after it as they were; no staged file left.
    assert_eq!(
        fx.read("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    let names: Vec<String> = fx.system_bytes().into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "Botpack.u",
            "InstaGibPlus.ini",
            "UnrealTournament.ini",
            "User.ini"
        ]
    );
}

#[test]
fn a_settings_list_withdrawn_while_a_new_settings_file_waits_places_it_not() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let withdrawn = std::cell::Cell::new(false);
    let err = import_with_locked_game_ini_accepting(&fx, &|| !withdrawn.get(), &|_| {
        withdrawn.set(true);
    })
    .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "PG's settings list for this build changed while the import ran. The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
                .into()
        )
    );
    assert!(fx.read("UnrealTournament.ini").is_none());
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    let names: Vec<String> = fx.system_bytes().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["Botpack.u", "InstaGibPlus.ini", "User.ini"]);
}

#[test]
fn a_new_settings_file_whose_place_is_locked_once_is_placed_on_a_retry() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let applied = import_with_locked_game_ini(&fx, &|_| {}).unwrap();
    assert_eq!(applied.files.len(), 3);
    let game = String::from_utf8(fx.read("UnrealTournament.ini").unwrap()).unwrap();
    assert!(game.contains("SoundVolume=200"), "{game}");
}

/// Everything under `root` but the backups folder, with its bytes.
fn game_tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let backups = backup::backups_dir(root);
    tree_of(root)
        .into_iter()
        .filter(|(p, _)| !p.starts_with(&backups))
        .collect()
}

/// [`with_pack`] with a second hit sound pack.
fn with_two_packs() -> Fx {
    let fx = with_pack();
    fs::write(fx.old.join("Sounds/MoreSounds.uax"), sound_pack()).unwrap();
    fs::write(
        fx.old.join("System/InstaGibPlus.ini"),
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\n\
         sHitSound[1]=MoreSounds.(All).Ding\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    fx
}

/// What `progress` was told, written out.
fn told(progress: &std::cell::RefCell<Vec<String>>, p: Progress<'_>) {
    progress.borrow_mut().push(match p {
        Progress::Backup { id, .. } => format!("backup {id}"),
        Progress::Pack(name) => format!("pack {name}"),
        Progress::File(name) => format!("file {name}"),
    });
}

#[test]
fn a_step_that_cannot_be_recorded_changes_nothing_in_the_game() {
    let fx = with_pack();
    let plan = fx.plan();
    assert_eq!(plan.packs.len(), 1);
    let before = game_tree(&fx.root);
    let asked: std::cell::RefCell<Vec<(Option<String>, Vec<String>)>> = Default::default();
    let progress: std::cell::RefCell<Vec<String>> = Default::default();
    let err = fx
        .import_telling(
            &plan,
            (&|| true, &|| true),
            (
                &|backup, files| {
                    asked.borrow_mut().push((
                        backup.map(str::to_string),
                        files.iter().map(|f| (*f).to_string()).collect(),
                    ));
                    Err("The launcher couldn't save which settings step comes next.".into())
                },
                &|p| told(&progress, p),
            ),
            &mut Steps {
                place_pack: &mut |_, _, target, _, _| panic!("{} copied", target.display()),
                write_ini: &mut |_, _, path, _, _| panic!("{} written", path.display()),
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "The launcher couldn't save which settings step comes next. Your settings files and the game weren't changed."
                .into()
        )
    );
    // Asked once, with the backup taken and every file the import writes;
    // the backup was told first.
    let backup = fx.import_backup().unwrap();
    let asked = asked.into_inner();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0.as_deref(), Some(backup.as_str()));
    assert_eq!(
        asked[0].1,
        ["InstaGibPlus.ini", "UnrealTournament.ini", "User.ini"]
    );
    assert_eq!(progress.into_inner(), [format!("backup {backup}")]);
    // The whole install byte for byte as it was but the new backup: no pack,
    // no settings file, no staged file.
    assert_eq!(game_tree(&fx.root), before);
    assert!(!fx.game().join("Sounds/MySounds.uax").exists());
}

#[test]
fn an_import_stopped_part_way_tells_exactly_what_it_did() {
    let fx = with_pack();
    let plan = fx.plan();
    let progress: std::cell::RefCell<Vec<String>> = Default::default();
    let mut n = 0;
    let err = fx
        .import_telling(
            &plan,
            (&|| true, &|| true),
            (&|_, _| Ok(()), &|p| told(&progress, p)),
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |g, tmp, path, expected, accepted| {
                    n += 1;
                    if n == 2 {
                        return Err(io::Error::other("disk full"));
                    }
                    super::apply::commit_ini(g, tmp, path, expected, accepted)
                },
            },
        )
        .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)), "{err:?}");
    assert_eq!(
        progress.into_inner(),
        [
            format!("backup {}", fx.import_backup().unwrap()),
            "pack Sounds/MySounds.uax".to_string(),
            "file InstaGibPlus.ini".to_string(),
        ]
    );
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(
        fx.read("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
}

#[test]
fn a_settings_list_withdrawn_while_a_pack_waits_copies_it_not() {
    let fx = with_two_packs();
    let plan = fx.plan();
    assert_eq!(plan.packs.len(), 2);
    let before = fx.system_bytes();
    let withdrawn = std::cell::Cell::new(false);
    let progress: std::cell::RefCell<Vec<String>> = Default::default();
    let mut tries = 0;
    let err = fx
        .import_telling(
            &plan,
            (&|| true, &|| !withdrawn.get()),
            (&|_, _| Ok(()), &|p| told(&progress, p)),
            &mut Steps {
                // The second pack's name is held once; the list is withdrawn
                // while that try waits.
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    if !target.ends_with("MoreSounds.uax") {
                        return super::write_file(g, dir, target, bytes, accepted);
                    }
                    super::write_file_with(g, dir, target, bytes, accepted, &mut |_| {
                        tries += 1;
                        if tries == 1 {
                            withdrawn.set(true);
                            return Err(io::ErrorKind::PermissionDenied.into());
                        }
                        Ok(())
                    })
                },
                write_ini: &mut |_, _, path, _, _| panic!("{} written", path.display()),
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "PG's settings list for this build changed while the import ran, so MoreSounds.uax wasn't copied. Your settings files weren't changed."
                .into()
        )
    );
    // The pack copied before is told, and stays; the waiting one isn't there.
    assert_eq!(
        progress.into_inner(),
        [
            format!("backup {}", fx.import_backup().unwrap()),
            "pack Sounds/MySounds.uax".to_string(),
        ]
    );
    assert!(fx.game().join("Sounds/MySounds.uax").exists());
    assert!(!fx.game().join("Sounds/MoreSounds.uax").exists());
    let left: Vec<_> = fs::read_dir(fx.game().join("Sounds"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["MySounds.uax"]);
    assert_eq!(fx.system_bytes(), before);
}

#[test]
fn an_edit_saved_while_a_locked_settings_file_waits_is_never_written_over() {
    let fx = fixture();
    let err =
        import_with_locked_game_ini(&fx, &|path| fs::write(path, THEIRS).unwrap()).unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "UnrealTournament.ini changed while the import ran, so the import left it as it is. The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
                .into()
        )
    );
    // The save is there, the file after it untouched, the first written,
    // and no staged file is left.
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    let names: Vec<String> = fx.system_bytes().into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "Botpack.u",
            "InstaGibPlus.ini",
            "UnrealTournament.ini",
            "User.ini"
        ]
    );
    // The import's backup puts the first file back; the save is in the
    // backup Restore takes first.
    let done = fx.restore_import().unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    let taken = done.backup.unwrap();
    assert_eq!(
        fx.backed_up(&taken, "UnrealTournament.ini").unwrap(),
        THEIRS
    );
}

#[test]
fn a_locked_settings_file_that_did_not_change_is_written_on_a_retry() {
    let fx = fixture();
    let applied = import_with_locked_game_ini(&fx, &|_| {}).unwrap();
    assert_eq!(applied.files.len(), 3);
    let game = String::from_utf8(fx.read("UnrealTournament.ini").unwrap()).unwrap();
    assert!(game.contains("SoundVolume=200"), "{game}");
}

/// [`fixture`] with one finished import, and the other folder changed
/// since so a second one has something to write.
fn imported_once() -> (Fx, Applied) {
    let fx = fixture();
    let first = fx.import(&fx.plan()).unwrap();
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.HUD]\r\nHudMode=1\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
    )
    .unwrap();
    (fx, first)
}

#[test]
fn a_settings_list_withdrawn_once_the_files_are_staged_writes_nothing() {
    let (fx, first) = imported_once();
    let before = fx.system_bytes();
    let plan = fx.plan();
    // Accepted at the start, before the packs and at the last check of the
    // files; withdrawn from the next question on, once everything is staged.
    let asked = std::cell::Cell::new(0);
    let err = fx
        .import_accepting(
            &plan,
            &|| true,
            &|| {
                asked.set(asked.get() + 1);
                asked.get() <= 3
            },
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |_, _, path, _, _| panic!("{} written", path.display()),
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert_eq!(asked.get(), 4);
    // Nothing written, no staged file left, the first import's backup
    // still there.
    assert_eq!(fx.system_bytes(), before);
    assert!(backup::list(&fx.root)
        .unwrap()
        .iter()
        .any(|b| Some(&b.id) == first.backup.as_ref()));
}

#[test]
fn a_settings_list_withdrawn_after_the_first_file_stops_the_import_there() {
    let (fx, _) = imported_once();
    // Two files for the second import: the other folder's game file
    // changes too.
    fs::write(
        fx.old.join("System/UnrealTournament.ini"),
        "[ALAudio.ALAudioSubsystem]\r\nSoundVolume=100\r\nMusicVolume=10\r\n",
    )
    .unwrap();
    let plan = fx.plan();
    let before = fx.system_bytes();
    let written = std::cell::Cell::new(0);
    let err = fx
        .import_accepting(
            &plan,
            &|| true,
            &|| written.get() == 0,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |g, tmp, path, expected, accepted| {
                    super::apply::commit_ini(g, tmp, path, expected, accepted)?;
                    written.set(written.get() + 1);
                    Ok(())
                },
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "PG's settings list for this build changed while the import ran. The import stopped at User.ini; UnrealTournament.ini was already written."
                .into()
        )
    );
    assert_eq!(written.get(), 1);
    // The backup this import took puts the partial result back.
    assert_ne!(fx.system_bytes(), before);
    fx.restore_import().unwrap();
    assert_eq!(fx.system_bytes(), before);
}

// ---- Restore over a file saved while it runs ------------------------------------------

/// What an editor saves meanwhile.
const SAVED: &[u8] = b"[ClientSettings]\r\nbShowFPS=False\r\nSavedMeanwhile=1\r\n";

/// Put back the import's backup in `fx` without a new one; right before
/// `name` is changed, `meanwhile` runs (an editor saving it).
fn restore_saving(fx: &Fx, name: &str, meanwhile: &dyn Fn(&Path)) -> Result<Restored, BackupError> {
    let id = fx.import_backup().unwrap();
    let at = fx.system().join(name);
    super::shim::restore_stepping(&fx.root, &id, &mut |step| {
        if step.ends_with(name) {
            meanwhile(&at);
        }
        Ok(())
    })
}

#[test]
fn a_save_while_restore_runs_is_never_written_over() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let err = restore_saving(&fx, "InstaGibPlus.ini", &|path| {
        fs::write(path, SAVED).unwrap()
    })
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "InstaGibPlus.ini changed while the launcher was putting your settings back, so it was left as it is. UnrealTournament.ini and User.ini are back as they were. Click Restore again."
    );
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), SAVED);
    // Clicked again, with a backup first: the save is in that backup.
    let done = fx.restore_import().unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(
        fx.backed_up(&done.backup.unwrap(), "InstaGibPlus.ini")
            .unwrap(),
        SAVED
    );
}

#[test]
fn a_file_the_import_made_and_saved_before_its_removal_stays() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    fx.import(&fx.plan()).unwrap();
    let err = restore_saving(&fx, "UnrealTournament.ini", &|path| {
        fs::write(path, THEIRS).unwrap()
    })
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "UnrealTournament.ini changed while the launcher was putting your settings back, so it was left as it is. Click Restore again."
    );
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    // Without a save, the file the import made is taken away.
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    fx.import(&fx.plan()).unwrap();
    restore_saving(&fx, "UnrealTournament.ini", &|_| {}).unwrap();
    assert!(fx.read("UnrealTournament.ini").is_none());
}

#[test]
fn a_save_to_the_second_file_stops_restore_there_and_it_can_run_again() {
    let fx = fixture();
    let before = fx.system_bytes();
    fx.import(&fx.plan()).unwrap();
    let err =
        restore_saving(&fx, "User.ini", &|path| fs::write(path, THEIRS).unwrap()).unwrap_err();
    let BackupError::PartWay(stop) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(stop.restored, ["UnrealTournament.ini"]);
    assert_eq!(stop.left, ["User.ini", "InstaGibPlus.ini"]);
    assert_eq!(
        fx.read("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    assert_eq!(fx.read("User.ini").unwrap(), THEIRS);
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    // Clicked again, it finishes; the save is in the backup taken first.
    let done = fx.restore_import().unwrap();
    assert_eq!(
        fx.backed_up(&done.backup.unwrap(), "User.ini").unwrap(),
        THEIRS
    );
    assert_eq!(fx.system_bytes(), before);
}

// ---- a folder swapped for a link between two files --------------------------------

#[cfg(unix)]
#[test]
fn restore_stops_when_system_turns_into_a_link_after_the_first_file() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let imported = fx.system_bytes();
    let id = fx.import_backup().unwrap();
    let other = fx.elsewhere("OtherUT").join("System");
    let outside = std::cell::RefCell::new(Vec::new());
    let err = super::shim::restore_stepping(&fx.root, &id, &mut |step| {
        if step == "put back User.ini" {
            fs::rename(fx.system(), &other)?;
            link(&other, &fx.system());
            *outside.borrow_mut() = files_in(&other);
        }
        Ok(())
    })
    .unwrap_err();
    // Stopped where it was: one file back, the link named.
    let BackupError::PartWay(stop) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(stop.restored, ["UnrealTournament.ini"]);
    assert!(
        stop.error.as_deref().is_some_and(|e| e.contains("link")),
        "{err:?}"
    );
    // Nothing was written into the other folder once it was a link.
    assert_eq!(files_in(&other), *outside.borrow());
    let find = |name: &str| {
        files_in(&other)
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, b)| b)
    };
    // The first file was put back before the swap; the others are as the
    // import left them.
    assert_eq!(
        find("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    for name in ["User.ini", "InstaGibPlus.ini"] {
        let at_import = imported.iter().find(|(n, _)| n == name).unwrap();
        assert_eq!(find(name).unwrap(), at_import.1, "{name}");
    }
    // The backup is still complete: Restore can finish once the folder is
    // plain again.
    fs::remove_file(fx.system()).unwrap();
    fs::rename(&other, fx.system()).unwrap();
    fx.restore_import().unwrap();
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
}

#[cfg(unix)]
#[test]
fn restore_stops_when_its_backup_folder_turns_into_a_link_after_the_first_file() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let id = fx.import_backup().unwrap();
    let base = backup::backups_dir(&fx.root);
    let copy = fx.dir.path().join("copy");
    let err = super::shim::restore_stepping(&fx.root, &id, &mut |step| {
        if step == "mark" {
            fs::rename(base.join(&id), &copy)?;
            link(&copy, &base.join(&id));
        }
        Ok(())
    });
    // The files are back; the copy outside is not marked.
    let done = err.unwrap();
    assert_eq!(done.restored.len(), 3);
    assert_eq!(done.notes.len(), 1, "{:?}", done.notes);
    let json = fs::read_to_string(copy.join("backup.json")).unwrap();
    assert!(!json.contains("restored_at"), "{json}");
}

#[cfg(unix)]
#[test]
fn an_import_stops_when_system_turns_into_a_link_after_the_first_file() {
    let fx = fixture();
    let plan = fx.plan();
    let other = fx.elsewhere("OtherUT").join("System");
    let outside = std::cell::RefCell::new(Vec::new());
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes, accepted| {
                    super::write_file(g, dir, target, bytes, accepted)
                },
                write_ini: &mut |g, tmp, path, new, accepted| {
                    super::apply::commit_ini(g, tmp, path, new, accepted)?;
                    // Right after the first file, System becomes a link.
                    if path.ends_with("InstaGibPlus.ini") {
                        fs::rename(fx.system(), &other)?;
                        link(&other, &fx.system());
                        *outside.borrow_mut() = files_in(&other);
                    }
                    Ok(())
                },
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(format!(
            "{} is a link or junction, which the launcher does not write through. \
             The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written.",
            fx.system().display()
        ))
    );
    assert_eq!(files_in(&other), *outside.borrow());
    let find = |name: &str| {
        files_in(&other)
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, b)| b)
    };
    assert_eq!(
        find("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    assert_eq!(find("User.ini").unwrap(), TARGET_USER.as_bytes());
    // The import's backup was taken: InstaGibPlus.ini was written.
    assert!(fx.import_backup().is_some());
}

/// Restore reads no settings file through a `System` that is a link.
#[cfg(unix)]
#[test]
fn restore_reads_nothing_through_a_linked_system_folder() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let other = fx.elsewhere("OtherUT");
    fs::rename(fx.system(), other.join("System")).unwrap();
    link(&other.join("System"), &fx.system());
    let before = files_in(&other.join("System"));
    let err = fx.restore_import().unwrap_err();
    assert!(is_backup_link_refusal(&err), "{err:?}");
    assert_eq!(files_in(&other.join("System")), before);
    assert_eq!(
        backup::list(&fx.root).unwrap().len(),
        1,
        "no backup of the outside files"
    );
}

/// A junction at `at` to the folder `target`, made without any privilege.
#[cfg(windows)]
fn junction(at: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(at)
        .arg(target)
        .output()
        .unwrap();
    assert!(made.status.success(), "mklink /J: {made:?}");
}

/// `System` is a junction to a folder outside the install holding the
/// imported settings files: Restore refuses it as a link, and nothing under
/// that folder changes or is copied into the install.
#[cfg(windows)]
#[test]
fn restore_refuses_a_system_folder_that_is_a_junction() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let outside = fx.dir.path().join("OtherUT");
    fs::rename(fx.system(), &outside).unwrap();
    junction(&fx.system(), &outside);
    let before = files_in(&outside);
    let err = fx.restore_import().unwrap_err();
    assert!(
        matches!(&err, BackupError::Io(m) if m.contains("link")),
        "{err:?}"
    );
    assert_eq!(files_in(&outside), before, "nothing changed outside");
}

/// A settings file the import created, replaced by a file link to a file
/// outside: Restore stops at the link. File links need a privilege on
/// Windows; without it the case is skipped.
#[cfg(windows)]
#[test]
fn restore_stops_at_a_settings_file_that_is_a_file_link_where_links_can_be_made() {
    let fx = fixture();
    fs::remove_file(fx.system().join("InstaGibPlus.ini")).unwrap();
    fx.import(&fx.plan()).unwrap();
    let outside = fx.dir.path().join("private-InstaGibPlus.ini");
    fs::write(&outside, b"private settings").unwrap();
    let at = fx.system().join("InstaGibPlus.ini");
    fs::remove_file(&at).unwrap();
    if std::os::windows::fs::symlink_file(&outside, &at).is_err() {
        return;
    }
    let err = fx.restore_import().unwrap_err();
    assert!(
        // The refusal names the file; its wording for a file link differs
        // by system, what counts is that nothing went through the link.
        matches!(&err, BackupError::Io(m) if m.contains("InstaGibPlus.ini")),
        "{err:?}"
    );
    assert!(fs::symlink_metadata(&at).unwrap().file_type().is_symlink());
    assert_eq!(fs::read(&outside).unwrap(), b"private settings");
}

// ---- the InstaGibPlus crosshair question ---------------------------------------------

const OFF_LAYER: &str = "(Texture=\"\",OffsetX=0,Color=(R=0,G=0,B=0,A=0),bUse=False)";
const SHAPE_LAYER: &str =
    "(Texture=\"\",ScaleX=8.000000,ScaleY=8.000000,Color=(R=0,G=255,B=0,A=255),bUse=True,Shape=1,Thickness=0)";

/// This install's `User.ini` with a crosshair pick and list of its own.
const OWN_USER: &str =
    "[Engine.Input]\r\nF=Feign\r\n\r\n[Engine.HUD]\r\nHudMode=0\r\nCrosshair=3\r\n\r\n\
    [Botpack.ChallengeHUD]\r\nOpacity=16\r\nCrosshairCount=12\r\nCrossHairs[3]=MyOwn.X\r\n\
    CrossHairs[9]=CrossDot.CrossDot0\r\nCrosshairColor=(R=0,G=16,B=0)\r\n";

/// A texture pack holding the pictures `names`.
fn texture_pack(names: &[&str]) -> Vec<u8> {
    let exports: Vec<(i64, i32, &str)> = names.iter().map(|n| (-3, 0, *n)).collect();
    super::package::tests::package(
        &[
            ("Core", "Package", 0, "Core"),
            ("Core", "Package", 0, "Engine"),
            ("Core", "Class", -2, "Texture"),
            ("Core", "Class", -1, "Package"),
        ],
        &exports,
    )
}

/// This install's `InstaGibPlus.ini`: the factory on, all 32 layers off.
fn own_igplus() -> String {
    let layers: String = (0..32)
        .map(|i| format!("CrosshairLayers[{i}]={OFF_LAYER}\r\n"))
        .collect();
    format!("[ClientSettings]\r\nbShowFPS=False\r\nbUseCrosshairFactory=True\r\n{layers}")
}

/// An install with its own crosshair pick and the factory on, PG's
/// crosshair (pick 9, `ZaxXHair.LGCross12`) in its settings index and its
/// pack in `Textures`; the other folder has its own crosshair pick and an
/// InstaGibPlus crosshair whose layer 0 picture is missing there too.
fn crosshair_fx() -> Fx {
    let mut fx = fixture();
    fx.write("User.ini", OWN_USER);
    fx.write("InstaGibPlus.ini", own_igplus());
    fs::write(
        fx.game().join("Textures/ZaxXHair.utx"),
        texture_pack(&["LGCross12"]),
    )
    .unwrap();
    fx.index = index_of(&fx.system());
    for (key, value) in [
        ("Crosshair", "9"),
        ("CrosshairCount", "20"),
        ("CrossHairs[9]", "ZaxXHair.LGCross12"),
    ] {
        fx.index
            .known
            .iter_mut()
            .find(|k| k.key == key)
            .unwrap()
            .value = value.into();
    }
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.HUD]\r\nCrosshair=1\r\n\r\n[Botpack.ChallengeHUD]\r\nCrosshairCount=15\r\n",
    )
    .unwrap();
    fs::write(
        fx.old.join("System/InstaGibPlus.ini"),
        format!(
            "[ClientSettings]\r\nbUseCrosshairFactory=True\r\n\
             CrosshairLayers[0]=(Texture=\"Gone.Ring\",ScaleX=1.000000,ScaleY=1.000000,bUse=True)\r\n\
             CrosshairLayers[1]={SHAPE_LAYER}\r\n"
        ),
    )
    .unwrap();
    fx
}

const IGPLUS_ROW: &str = "unit:igplus_crosshair";
const CROSSHAIR_ROW: &str = "unit:crosshairs";

fn row_of<'a>(plan: &'a Plan, id: &str) -> &'a plan::Row {
    plan.preview.rows().find(|r| r.id == id).unwrap()
}

/// The pick the tab sends for `row` with the answer `yes` to its question.
fn answered(row: &plan::Row, yes: Option<bool>) -> Pick {
    let q = row.question.as_ref();
    Pick {
        id: row.id.clone(),
        entries: match (q, yes) {
            (Some(q), Some(false)) => q.no.clone(),
            _ => row.entries.clone(),
        },
        answer: q.map(|q| Answer {
            question: q.key.clone(),
            yes,
        }),
    }
}

/// The question rows of `plan` not among `picks`, as the tab sends them:
/// each with its question's key as shown.
fn unticked_of(plan: &Plan, picks: &[Pick]) -> Vec<Unticked> {
    plan.preview
        .rows()
        .filter(|r| !picks.iter().any(|p| p.id == r.id))
        .filter_map(|r| {
            r.question.as_ref().map(|q| Unticked {
                id: r.id.clone(),
                question: q.key.clone(),
            })
        })
        .collect()
}

/// Import `picks` from the list `plan` the tab showed, with its unticked
/// question rows ([`unticked_of`]).
fn import_picks(fx: &Fx, plan: &Plan, picks: &[Pick]) -> Result<Applied, ImportError> {
    let unticked = unticked_of(plan, picks);
    let reserved = Reserved::new([]);
    apply_with(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks,
            unticked: &unticked,
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| Ok(()),
            progress: &|_| {},
        },
        &Context {
            index: &fx.index,
            reserved: Some(&reserved),
        },
        (STAMP, Utc::now()),
        &|| true,
        &mut Steps {
            place_pack: &mut |g, dir, target, bytes, accepted| {
                super::write_file(g, dir, target, bytes, accepted)
            },
            write_ini: &mut super::apply::commit_ini,
        },
    )
}

#[test]
fn no_switches_the_factory_off_selects_pg_s_crosshair_and_the_backup_brings_it_all_back() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let q = igplus.question.as_ref().unwrap();
    assert_eq!(q.no_label.as_deref(), Some("No, use PG's crosshair"));
    let user_before = fx.read("User.ini").unwrap();
    let igplus_before = fx.read("InstaGibPlus.ini").unwrap();
    // The crosshair pick from the other folder is sent too: No wins.
    let applied = import_picks(
        &fx,
        &plan,
        &[
            answered(igplus, Some(false)),
            answered(row_of(&plan, CROSSHAIR_ROW), None),
        ],
    )
    .unwrap();
    assert_eq!(
        applied.lines,
        [
            "The InstaGibPlus crosshair is switched off, so the game shows PG's crosshair.",
            "Your crosshair list and pick wasn't imported, because you chose PG's crosshair.",
        ]
    );
    // Only the crosshair settings change; every other line stays as it was.
    assert_eq!(
        String::from_utf8(fx.read("User.ini").unwrap()).unwrap(),
        OWN_USER
            .replace("Crosshair=3", "Crosshair=9")
            .replace("CrosshairCount=12", "CrosshairCount=20")
            .replace(
                "CrossHairs[9]=CrossDot.CrossDot0",
                "CrossHairs[9]=ZaxXHair.LGCross12"
            )
    );
    // The factory is off; the layers are this install's.
    assert_eq!(
        String::from_utf8(fx.read("InstaGibPlus.ini").unwrap()).unwrap(),
        own_igplus().replace("bUseCrosshairFactory=True", "bUseCrosshairFactory=False")
    );
    fx.restore_import().unwrap();
    assert_eq!(fx.read("User.ini").unwrap(), user_before);
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), igplus_before);
}

const NO_PG_PACK: &str = "Your crosshair stays as it is because PG's crosshair isn't in this install; click Update to put PG's files back, then import again.";
const NO_PG_LIST: &str = "Your crosshair stays as it is because the launcher doesn't have PG's settings list yet; click Check for updates, then import again.";

/// With PG's crosshair not possible here (`unavailable`), declining the
/// question keeps both crosshair settings of this install byte for byte,
/// even with the other folder's own crosshair pick sent too, and says why
/// in `sentence`; No can't be sent, and Yes still imports.
fn declining_keeps_this_install_s_crosshairs(unavailable: impl Fn(&mut Fx), sentence: &str) {
    let mut fx = crosshair_fx();
    unavailable(&mut fx);
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let user = fx.read("User.ini").unwrap();
    let own = fx.read("InstaGibPlus.ini").unwrap();
    // No isn't offered: sending it is a list that changed.
    assert_eq!(
        import_picks(&fx, &plan, &[answered(igplus, Some(false))]).unwrap_err(),
        ImportError::Changed
    );
    // Declined, with the crosshair pick and another setting sent too.
    let mut picks = vec![
        answered(igplus, None),
        answered(row_of(&plan, CROSSHAIR_ROW), None),
    ];
    picks.extend(
        plan.preview
            .rows()
            .filter(|r| r.id.starts_with("UnrealTournament.ini"))
            .map(|r| answered(r, None)),
    );
    assert!(picks.len() > 2);
    let applied = import_picks(&fx, &plan, &picks).unwrap();
    assert_eq!(applied.lines, [sentence]);
    assert_eq!(fx.read("User.ini").unwrap(), user);
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), own);

    // Yes still imports the crosshair.
    let mut fx = crosshair_fx();
    unavailable(&mut fx);
    let plan = fx.plan();
    import_picks(
        &fx,
        &plan,
        &[answered(row_of(&plan, IGPLUS_ROW), Some(true))],
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(fx.read("InstaGibPlus.ini").unwrap()).unwrap(),
        own_igplus().replace(
            &format!("CrosshairLayers[1]={OFF_LAYER}"),
            &format!("CrosshairLayers[1]={SHAPE_LAYER}")
        )
    );
}

#[test]
fn without_pg_s_crosshair_pack_declining_keeps_this_install_s_crosshairs() {
    declining_keeps_this_install_s_crosshairs(
        |fx| fs::remove_file(fx.game().join("Textures/ZaxXHair.utx")).unwrap(),
        NO_PG_PACK,
    );
}

#[test]
fn without_pg_s_crosshair_settings_declining_keeps_this_install_s_crosshairs() {
    declining_keeps_this_install_s_crosshairs(
        |fx| fx.index.known.retain(|k| k.key != "Crosshair"),
        NO_PG_LIST,
    );
}

#[test]
fn yes_imports_the_crosshair_without_the_missing_layer() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let applied = import_picks(
        &fx,
        &plan,
        &[
            answered(igplus, Some(true)),
            answered(row_of(&plan, CROSSHAIR_ROW), None),
        ],
    )
    .unwrap();
    assert_eq!(
        applied.lines,
        ["IG+ crosshair layer 0 is left out: its file Gone is in neither this install nor the folder you picked."]
    );
    assert_eq!(
        String::from_utf8(fx.read("InstaGibPlus.ini").unwrap()).unwrap(),
        own_igplus().replace(
            &format!("CrosshairLayers[1]={OFF_LAYER}"),
            &format!("CrosshairLayers[1]={SHAPE_LAYER}")
        )
    );
    assert_eq!(
        String::from_utf8(fx.read("User.ini").unwrap()).unwrap(),
        OWN_USER
            .replace("Crosshair=3", "Crosshair=1")
            .replace("CrosshairCount=12", "CrosshairCount=15")
    );
}

#[test]
fn an_unanswered_question_changes_nothing_of_either_crosshair() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let before = fx.system_bytes();
    // Alone: nothing is written.
    assert_eq!(
        import_picks(&fx, &plan, &[answered(igplus, None)]).unwrap_err(),
        ImportError::Unanswered
    );
    assert_eq!(fx.system_bytes(), before);
    assert!(!backup::backups_dir(&fx.root).exists());
    // With the crosshair list and pick: that stays this install's too, and
    // with nothing else nothing is written.
    assert_eq!(
        import_picks(
            &fx,
            &plan,
            &[
                answered(igplus, None),
                answered(row_of(&plan, CROSSHAIR_ROW), None),
            ],
        )
        .unwrap_err(),
        ImportError::Unanswered
    );
    assert_eq!(fx.system_bytes(), before);
}

/// [`crosshair_fx`] whose other folder also has its own F key.
fn crosshair_fx_with_bind() -> Fx {
    let fx = crosshair_fx();
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.Input]\r\nF=Jump\r\n\r\n[Engine.HUD]\r\nCrosshair=1\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nCrosshairCount=15\r\n",
    )
    .unwrap();
    fx
}

const BIND_ROW: &str = "User.ini|Engine.Input|F";

/// [`crosshair_fx`] whose other folder has its own F key and a crosshair
/// list naming a pack of its own.
fn crosshair_fx_with_own_pack() -> Fx {
    let fx = crosshair_fx();
    fs::write(fx.old.join("Textures/MyXhair.utx"), texture_pack(&["Ring"])).unwrap();
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.Input]\r\nF=Jump\r\n\r\n[Engine.HUD]\r\nCrosshair=1\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nCrosshairCount=15\r\nCrossHairs[3]=MyXhair.Ring\r\n",
    )
    .unwrap();
    fx
}

#[test]
fn the_crosshair_list_without_its_question_row_is_not_imported_nor_its_pack() {
    let fx = crosshair_fx_with_own_pack();
    let plan = fx.plan();
    let crosshairs = row_of(&plan, CROSSHAIR_ROW);
    assert!(
        crosshairs.packs.iter().any(|p| p.name == "MyXhair.utx"),
        "{:?}",
        crosshairs.packs
    );
    let own_pack = fx.game().join("Textures/MyXhair.utx");
    let before = fx.system_bytes();
    // The InstaGibPlus crosshair row isn't sent: its question counts as not
    // answered, so the crosshair list and pick stays this install's.
    assert_eq!(
        import_picks(&fx, &plan, &[answered(crosshairs, None)]).unwrap_err(),
        ImportError::Unanswered
    );
    assert_eq!(fx.system_bytes(), before);
    assert!(!own_pack.exists());
    // With another row, only that row comes over.
    let picks = [
        answered(crosshairs, None),
        answered(row_of(&plan, BIND_ROW), None),
    ];
    let view = super::apply::choose(&plan.preview, &picks, &unticked_of(&plan, &picks))
        .unwrap()
        .view();
    let ids: Vec<&str> = view.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, [BIND_ROW]);
    let igplus = fx.read("InstaGibPlus.ini").unwrap();
    let applied = import_picks(&fx, &plan, &picks).unwrap();
    assert_eq!(
        applied.lines,
        ["Your crosshair list and pick wasn't imported either, because it goes with the crosshair question."]
    );
    assert_eq!(
        String::from_utf8(fx.read("User.ini").unwrap()).unwrap(),
        OWN_USER.replace("F=Feign", "F=Jump")
    );
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), igplus);
    assert!(!own_pack.exists());
}

#[test]
fn the_count_the_rows_and_the_import_follow_one_choice_for_each_answer() {
    for (yes, bind) in [
        (Some(true), false),
        (Some(true), true),
        (Some(false), false),
        (Some(false), true),
        (None, false),
        (None, true),
    ] {
        let fx = if bind {
            crosshair_fx_with_bind()
        } else {
            crosshair_fx()
        };
        let plan = fx.plan();
        let igplus = row_of(&plan, IGPLUS_ROW);
        let crosshairs = row_of(&plan, CROSSHAIR_ROW);
        let q = igplus.question.as_ref().unwrap();
        assert_eq!(q.with, [CROSSHAIR_ROW]);
        let mut picks = vec![answered(igplus, yes), answered(crosshairs, None)];
        if bind {
            picks.push(answered(row_of(&plan, BIND_ROW), None));
        }
        let choice =
            super::apply::choose(&plan.preview, &picks, &unticked_of(&plan, &picks)).unwrap();
        let view = choice.view();
        let ids: Vec<&str> = view.rows.iter().map(|r| r.id.as_str()).collect();
        let mut expected: Vec<&str> = match yes {
            Some(true) => vec![IGPLUS_ROW, CROSSHAIR_ROW],
            Some(false) => vec![IGPLUS_ROW],
            None => vec![],
        };
        if bind {
            expected.push(BIND_ROW);
        }
        assert_eq!(ids, expected, "{yes:?} {bind}");
        let settings = match yes {
            Some(true) => igplus.entries.len() + crosshairs.entries.len(),
            Some(false) => q.no.len(),
            None => 0,
        } + usize::from(bind);
        assert_eq!(view.settings, settings, "{yes:?} {bind}");
        // No copies none of the row's packs.
        if yes == Some(false) {
            assert!(view.rows[0].packs.is_empty());
            assert_eq!(view.rows[0].entries, q.no);
        }
        let user = fx.read("User.ini").unwrap();
        let applied = import_picks(&fx, &plan, &picks);
        if settings == 0 {
            assert_eq!(applied.unwrap_err(), ImportError::Unanswered);
            continue;
        }
        let applied = applied.unwrap();
        assert_eq!(applied.settings, settings, "{yes:?} {bind}");
        let now = String::from_utf8(fx.read("User.ini").unwrap()).unwrap();
        // The other folder's crosshair pick comes over only with Yes.
        assert_eq!(now.contains("Crosshair=1\r\n"), yes == Some(true));
        assert_eq!(now.contains("F=Jump"), bind);
        if yes.is_none() {
            assert!(applied.lines.contains(
                &"Your crosshair list and pick wasn't imported either, because it goes with the crosshair question.".to_string()
            ));
            assert_eq!(
                now,
                String::from_utf8(user)
                    .unwrap()
                    .replace("F=Feign", "F=Jump")
            );
        }
    }
}

#[test]
fn a_question_whose_choices_changed_since_it_was_shown_is_refused() {
    // PG's crosshair pack is missing while the list is made: the question
    // has only Yes. It is back before Import: the same text now has a No.
    let fx = crosshair_fx();
    let pg = fx.game().join("Textures/ZaxXHair.utx");
    let bytes = fs::read(&pg).unwrap();
    fs::remove_file(&pg).unwrap();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    assert_eq!(igplus.question.as_ref().unwrap().no_label, None);
    fs::write(&pg, bytes).unwrap();
    let now = fx.plan();
    let asked = row_of(&now, IGPLUS_ROW).question.as_ref().unwrap();
    assert_eq!(asked.text, igplus.question.as_ref().unwrap().text);
    assert!(asked.no_label.is_some());
    let before = fx.system_bytes();
    let picks = [
        answered(igplus, None),
        answered(row_of(&plan, CROSSHAIR_ROW), None),
    ];
    assert_eq!(
        import_picks(&fx, &plan, &picks).unwrap_err(),
        ImportError::Changed
    );
    assert_eq!(fx.system_bytes(), before);
}

#[test]
fn an_answer_counts_only_for_the_question_it_was_given_to() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let before = fx.system_bytes();
    // Another question's text.
    let mut other = answered(igplus, Some(true));
    other.answer.as_mut().unwrap().question = "Import the crosshair anyway?".into();
    assert_eq!(
        import_picks(&fx, &plan, &[other]).unwrap_err(),
        ImportError::Changed
    );
    // The missing picture showed up in the other folder since: the list has
    // no question any more.
    fs::write(fx.old.join("Textures/Gone.utx"), texture_pack(&["Ring"])).unwrap();
    assert_eq!(
        import_picks(&fx, &plan, &[answered(igplus, Some(false))]).unwrap_err(),
        ImportError::Changed
    );
    assert_eq!(row_of(&fx.plan(), IGPLUS_ROW).question, None);
    assert_eq!(fx.system_bytes(), before);
}

#[test]
fn an_unticked_crosshair_question_gone_before_import_refuses_it_before_any_write() {
    // The InstaGibPlus picture is missing: its row has a question. The row
    // is unticked; the crosshair list (with its own pack) and a bind stay
    // ticked. The preview leaves both crosshairs out.
    let fx = crosshair_fx_with_own_pack();
    let plan = fx.plan();
    assert!(row_of(&plan, IGPLUS_ROW).question.is_some());
    let picks = [
        answered(row_of(&plan, CROSSHAIR_ROW), None),
        answered(row_of(&plan, BIND_ROW), None),
    ];
    let view = super::apply::choose(&plan.preview, &picks, &unticked_of(&plan, &picks))
        .unwrap()
        .view();
    let ids: Vec<&str> = view.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, [BIND_ROW]);
    // The missing picture shows up in the other folder before Import; its
    // settings files are as they were. The list has no question any more.
    fs::write(fx.old.join("Textures/Gone.utx"), texture_pack(&["Ring"])).unwrap();
    assert_eq!(row_of(&fx.plan(), IGPLUS_ROW).question, None);
    let before = tree_of(&fx.root);
    assert_eq!(
        import_picks(&fx, &plan, &picks).unwrap_err(),
        ImportError::Changed
    );
    // Nothing written: no pack, no settings file, no backup.
    assert_eq!(tree_of(&fx.root), before);
}

#[test]
fn an_unticked_crosshair_question_whose_choices_changed_is_refused() {
    // PG's crosshair pack is missing while the list is made: the question
    // has only Yes. It is back before Import: the question now has a No.
    let fx = crosshair_fx_with_bind();
    let pg = fx.game().join("Textures/ZaxXHair.utx");
    let bytes = fs::read(&pg).unwrap();
    fs::remove_file(&pg).unwrap();
    let plan = fx.plan();
    let picks = [
        answered(row_of(&plan, CROSSHAIR_ROW), None),
        answered(row_of(&plan, BIND_ROW), None),
    ];
    fs::write(&pg, bytes).unwrap();
    let before = fx.system_bytes();
    assert_eq!(
        import_picks(&fx, &plan, &picks).unwrap_err(),
        ImportError::Changed
    );
    assert_eq!(fx.system_bytes(), before);
}

#[test]
fn every_question_row_is_sent_ticked_or_unticked_once() {
    let fx = crosshair_fx_with_bind();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let key = igplus.question.as_ref().unwrap().key.clone();
    let bind = [answered(row_of(&plan, BIND_ROW), None)];
    let unticked = |question: &str| Unticked {
        id: IGPLUS_ROW.into(),
        question: question.into(),
    };
    let choose = |picks: &[Pick], unticked: &[Unticked]| {
        super::apply::choose(&plan.preview, picks, unticked).map(|c| c.view())
    };
    // Neither ticked nor unticked: a question that wasn't shown.
    assert_eq!(choose(&bind, &[]).unwrap_err(), ImportError::Changed);
    // Unticked with another question, twice, or ticked as well.
    assert_eq!(
        choose(&bind, &[unticked("another")]).unwrap_err(),
        ImportError::Changed
    );
    assert_eq!(
        choose(&bind, &[unticked(&key), unticked(&key)]).unwrap_err(),
        ImportError::Changed
    );
    assert_eq!(
        choose(&[answered(igplus, Some(true))], &[unticked(&key)]).unwrap_err(),
        ImportError::Changed
    );
    // A row without a question can't be sent unticked.
    assert_eq!(
        choose(
            &bind,
            &[
                unticked(&key),
                Unticked {
                    id: BIND_ROW.into(),
                    question: key.clone(),
                }
            ]
        )
        .unwrap_err(),
        ImportError::Changed
    );
    let view = choose(&bind, &[unticked(&key)]).unwrap();
    let ids: Vec<&str> = view.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, [BIND_ROW]);
}

/// Every reader of the files the import and its backups rely on stops at a
/// file that is a link, before reading what it points to: this install's
/// settings file (the plan), a backup's copy and its `backup.json`. A
/// readable outside file would be taken for the install's own; an
/// unreadable one would fail another way.
#[cfg(unix)]
#[test]
fn the_readers_of_game_and_backup_files_refuse_a_link_before_reading_it() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let id = fx.import_backup().unwrap();
    let folder = backup::backups_dir(&fx.root).join(&id);
    let outside = fx.elsewhere("Outside");
    let relink = |at: &Path, mode: u32, as_name: &str| {
        let to = outside.join(as_name);
        fs::rename(at, &to).unwrap();
        fs::set_permissions(&to, fs::Permissions::from_mode(mode)).unwrap();
        link(&to, at);
        to
    };

    // The copy Restore puts back, unreadable outside.
    let imported = fx.system_bytes();
    let copy = relink(&folder.join("System/User.ini"), 0o000, "copy-User.ini");
    let restored = fx.restore_import();
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(restored.unwrap_err(), BackupError::NotABackup);
    assert_eq!(fx.system_bytes(), imported);

    // This install's settings file, unreadable outside.
    let user = relink(&fx.system().join("User.ini"), 0o000, "User.ini");
    let target = Target::load(&fx.game());
    fs::set_permissions(&user, fs::Permissions::from_mode(0o644)).unwrap();
    let err = target.unwrap_err();
    assert!(
        err.contains("User.ini in the game's System folder is a link to a file somewhere else."),
        "{err}"
    );

    // A backup's description, readable outside: not taken for the backup's.
    relink(&folder.join("backup.json"), 0o644, "backup.json");
    assert!(
        backup::list(&fx.root).unwrap().is_empty(),
        "the description is not read"
    );
}

/// Too little free space for the backup asked for: the import is refused
/// before anything is written, no pack, no settings file, no backup.
#[test]
fn too_little_space_for_the_backup_refuses_the_import_before_anything_is_written() {
    let fx = with_pack();
    let plan = fx.plan();
    assert_eq!(plan.packs.len(), 1);
    let before = tree_of(&fx.root);
    let picks: Vec<Pick> = plan
        .preview
        .rows()
        .map(|r| Pick {
            id: r.id.clone(),
            entries: r.entries.clone(),
            answer: None,
        })
        .collect();
    let reserved = Reserved::new([]);
    let err = super::shim::apply_short_of_space(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks: &picks,
            unticked: &[],
            packs: &plan.packs,
            accepted: &|| true,
            writing: &|_, _| panic!("no settings file may be written"),
            progress: &|_| panic!("no settings file may be written"),
        },
        &Context {
            index: &fx.index,
            reserved: Some(&reserved),
        },
    )
    .unwrap_err();
    assert!(
        matches!(&err, ImportError::Io(m) if m.starts_with("There isn't enough free disk space for a settings backup")),
        "{err:?}"
    );
    assert_eq!(tree_of(&fx.root), before);
}

/// Every file under `dir`, recursively, with its bytes.
fn tree_of(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.push((path.clone(), Vec::new()));
            out.extend(tree_of(&path));
        } else {
            out.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}
