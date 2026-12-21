//! The "Settings backups" box as the commands answer it: the list, its
//! order, `restored_at`, and the latest settings step it offers to undo.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use ncp_host::ut99::backup::{self, BackupError, PartWay, Plan, Reason, Restored};
use ncp_host::ut99::boundary::{Door, Ownership};
use ncp_host::ut99::switch::{game_dir, Recovery};

use super::super::boundary_tests::{installed, record, Slot};
use super::super::state;
use super::{
    back_up_claimed, begin_step, change_claimed, dismiss_at, finish_restore, list_at,
    overwrite_claimed, restore_claimed, restore_inside, settle_left_step, Asked, Change, PgValues,
    Restoring, Ut99Backups, NOTED_WHILE_HELD, PG_VALUES_CHANGED, RETIRED,
};

/// Record in the state that the latest settings step on `root` took the
/// backup `backup`.
fn note_step(state_file: &Path, root: &Path, backup: Option<String>) -> Result<(), String> {
    state::update(state_file, |s| s.set_settings_step(root, backup)).map(drop)
}

/// A restore request deleting nothing, for a backup of the installed build.
fn asked(backup: bool, undo: bool) -> Asked {
    Asked {
        backup,
        undo,
        removes: Vec::new(),
        pg_values: None,
    }
}

fn at(minutes: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-20T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + Duration::minutes(minutes)
}

fn unknown(_: &Path) -> Option<u64> {
    None
}

fn plan<'a>(minutes: i64, stamp: &'a str, limit: &'a dyn Fn() -> usize) -> Plan<'a> {
    Plan {
        now: at(minutes),
        stamp,
        limit,
        free: &unknown,
        keys: None,
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = installed(dir.path());
    let state = dir.path().join("ut99-state.json");
    // The tests below count on five kept.
    state::update(&state, |s| s.backups_kept = 5).unwrap();
    Fx {
        _dir: dir,
        root,
        state,
    }
}

impl Fx {
    fn door<T>(&self, work: impl FnOnce(&ncp_host::ut99::boundary::Closed<'_>) -> T) -> T {
        let probe = |_: &Path| false;
        Door::new(&self.root, &Slot, &probe, Ownership::Installed)
            .enter(work)
            .unwrap()
    }

    /// A manual backup at minute `minutes`.
    fn take(&self, minutes: i64) -> String {
        self.take_keyed(minutes, None)
    }

    /// [`Fx::take`], recording `keys` as the setting names of PG's list for
    /// the build it is made on.
    fn take_keyed(&self, minutes: i64, keys: Option<&backup::Keys>) -> String {
        let stamp = format!("20261220-{minutes:06}");
        let limit = || state::backups_limit(&self.state);
        let plan = Plan {
            keys,
            ..plan(minutes, &stamp, &limit)
        };
        self.door(|inside| backup::capture(inside, Reason::Manual, &plan, &[]))
            .unwrap()
            .id
    }

    /// Put `id` back at minute `minutes`, after a backup when `backed_up`,
    /// as the tab's command does.
    fn restore(&self, id: &str, minutes: i64, backed_up: bool) -> Result<Restored, BackupError> {
        let stamp = format!("20261220-{minutes:06}");
        let limit = || state::backups_limit(&self.state);
        let plan = plan(minutes, &stamp, &limit);
        let restoring = self.door(|inside| {
            restore_inside(
                &self.state,
                inside,
                id,
                (at(minutes), &limit),
                backed_up.then_some(&plan),
                (None, None),
                None,
            )
        });
        let Restoring::Done(done) = &restoring else {
            panic!("not an Undo");
        };
        let answer = done.0.clone();
        let _ = finish_restore(&self.state, &self.root, id, restoring, |_| None);
        answer
    }

    fn list(&self) -> Ut99Backups {
        list_at(&self.state, &self.root, Some(&Slot), |_| None).unwrap()
    }

    fn ids(&self) -> Vec<String> {
        self.list().backups.into_iter().map(|b| b.id).collect()
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        fs::write(game_dir(&self.root).join("System").join(name), bytes).unwrap();
    }
}

#[test]
fn a_restored_backup_carries_restored_at_and_is_listed_first() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let ids: Vec<String> = (0..5).map(|m| fx.take(m)).collect();
    fx.write("User.ini", b"changed");
    assert!(fx.list().backups.iter().all(|b| b.restored_at.is_none()));
    fx.restore(&ids[0], 10, false).unwrap();
    let list = fx.list();
    assert_eq!(list.backups.len(), 5);
    assert_eq!(list.backups[0].id, ids[0]);
    assert_eq!(list.backups[0].at, "2026-12-20T10:00:00Z");
    assert_eq!(
        list.backups[0].restored_at.as_deref(),
        Some("2026-12-20T10:10:00Z")
    );
    let json = serde_json::to_value(&list.backups[0]).unwrap();
    assert_eq!(json["restored_at"], "2026-12-20T10:10:00Z");
    let json = serde_json::to_value(&list.backups[1]).unwrap();
    assert!(json["restored_at"].is_null());
}

#[test]
fn a_restore_with_a_backup_is_the_step_and_one_without_clears_it() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    fx.write("User.ini", b"changed");
    let done = fx.restore(&first, 1, true).unwrap();
    let taken = done.backup.unwrap();
    assert_eq!(fx.list().step.as_deref(), Some(taken.as_str()));
    fx.write("User.ini", b"changed again");
    let done = fx.restore(&first, 2, false).unwrap();
    assert_eq!(done.backup, None);
    assert_eq!(fx.list().step, None);
}

#[test]
fn a_restore_refused_before_writing_leaves_the_step() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    let second = fx.take(1);
    note_step(&fx.state, &fx.root, Some(first.clone())).unwrap();
    fx.write("User.ini", b"changed");
    // No longer a complete backup: refused.
    fs::remove_file(
        backup::backups_dir(&fx.root)
            .join(&second)
            .join("backup.json"),
    )
    .unwrap();
    let err = fx.restore(&second, 2, true).unwrap_err();
    assert!(matches!(err, BackupError::NotABackup), "{err:?}");
    assert_eq!(fx.list().step.as_deref(), Some(first.as_str()));
}

#[test]
fn a_restore_that_stops_after_a_file_is_the_step() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    let taken = fx.take(1);
    let part_way = |restored: Vec<String>| {
        Err(BackupError::PartWay(Box::new(PartWay {
            file: "User.ini".into(),
            backup: Some(taken.clone()),
            restored,
            left: vec!["User.ini".into()],
            pruned: Vec::new(),
            notes: Vec::new(),
            error: None,
        })))
    };
    // Nothing put back yet: not a step.
    let step = begin_step(&fx.state, &fx.root, Some(&taken), &["User.ini"]).unwrap();
    let _ = finish_restore(
        &fx.state,
        &fx.root,
        &first,
        Restoring::done(part_way(Vec::new()), Some(step)),
        |_| None,
    );
    assert_eq!(fx.list().step, None);
    let step = begin_step(&fx.state, &fx.root, Some(&taken), &["User.ini"]).unwrap();
    let _ = finish_restore(
        &fx.state,
        &fx.root,
        &first,
        Restoring::done(part_way(vec!["UnrealTournament.ini".into()]), Some(step)),
        |_| None,
    );
    assert_eq!(fx.list().step.as_deref(), Some(taken.as_str()));
}

#[test]
fn back_up_now_never_changes_the_step_and_a_pruned_step_is_not_offered() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    note_step(&fx.state, &fx.root, Some(first.clone())).unwrap();
    for m in 1..5 {
        fx.take(m);
        assert_eq!(fx.list().step.as_deref(), Some(first.as_str()), "{m}");
    }
    // The sixth prunes the step's backup: no step, never another one.
    fx.take(5);
    assert!(!fx.ids().contains(&first));
    assert_eq!(fx.list().step, None);
}

#[test]
fn a_step_of_another_build_is_offered_and_a_deleted_backup_is_not() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    note_step(&fx.state, &fx.root, Some(first.clone())).unwrap();
    let mut other = record();
    other.tag = "v469e".into();
    other.save(&game_dir(&fx.root)).unwrap();
    assert_eq!(fx.list().step.as_deref(), Some(first.as_str()));
    assert!(!fx.list().backups[0].same_build);
    record().save(&game_dir(&fx.root)).unwrap();
    assert!(fx.list().backups[0].same_build);
    assert_eq!(fx.list().step.as_deref(), Some(first.as_str()));
    // Its folder no longer a complete backup.
    fs::remove_file(
        backup::backups_dir(&fx.root)
            .join(&first)
            .join("backup.json"),
    )
    .unwrap();
    assert_eq!(fx.list().step, None);
}

#[test]
fn dismiss_clears_the_step_and_keeps_every_backup() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    note_step(&fx.state, &fx.root, Some(first.clone())).unwrap();
    let list = dismiss_at(&fx.state, &fx.root, &first, Some(&Slot), |_| None).unwrap();
    assert_eq!(list.step, None);
    assert_eq!(list.backups.len(), 1);
}

#[test]
fn a_state_file_without_the_step_reads_as_none() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    fx.take(0);
    fs::write(&fx.state, br#"{"install_path":null}"#).unwrap();
    assert_eq!(fx.list().step, None);
}

/// The install slot is still held when Restore notes its step: no later
/// settings step can run in between and then be overwritten by it.
#[test]
fn restore_notes_its_step_while_it_holds_the_install_slot() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    ncp_host::ut99::state::write(
        &fx.state,
        &ncp_host::Ut99State {
            install_path: Some(fx.root.clone()),
            installed_build: Some(ncp_host::InstalledBuild {
                tag: "v469f-rc7".into(),
                arch: ncp_manifest::ut99::Arch::WindowsAmd64,
                sha256: ncp_manifest::Sha256Digest::from_bytes([1; 32]),
            }),
            ..ncp_host::Ut99State::default()
        },
    )
    .unwrap();
    let first = fx.take(0);
    fx.write("User.ini", b"changed");
    let done = tauri::async_runtime::block_on(restore_claimed(
        fx.state.clone(),
        first,
        asked(true, false),
        |_| None,
    ))
    .unwrap();
    let noted: Vec<bool> = NOTED_WHILE_HELD
        .lock()
        .unwrap()
        .iter()
        .filter(|(state, _)| *state == fx.state)
        .map(|(_, held)| *held)
        .collect();
    assert_eq!(noted, [true]);
    assert!(!super::super::install::slot_held(), "released afterwards");
    assert_eq!(fx.list().step, done.backup);
}

/// A restore of a backup made on another build adds PG's values for the
/// settings new in the installed build: from the list the session holds
/// for it and the names the backup recorded for its own build. Without
/// either it says why none were added.
#[test]
fn a_restore_of_another_build_adds_new_settings_or_says_why_it_did_not() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use super::NotAdded;
    let _turn = super::super::install::slot_turn();
    let rc7 = backup::Keys::of(&rc8_list("v469f-rc8").unwrap().1);
    let rc7 = {
        // PG's list for the backup's build: everything but `NewKey`.
        let mut index = (*rc8_list("v469f-rc8").unwrap().1).clone();
        index.known.retain(|k| k.key != "NewKey");
        assert_ne!(backup::Keys::of(&index), rc7);
        backup::Keys::of(&index)
    };
    let cases: [(bool, bool, Option<NotAdded>, PgValues); 3] = [
        (true, true, None, PgValues::Added),
        (false, true, Some(NotAdded::NoList), PgValues::NoList),
        (true, false, Some(NotAdded::NoRecord), PgValues::NoRecord),
    ];
    for (held, recorded, why, shown) in cases {
        let fx = fixture();
        let first = fx.take_keyed(0, recorded.then_some(&rc7));
        let mut other = record();
        other.tag = "v469f-rc8".into();
        other.save(&game_dir(&fx.root)).unwrap();
        let root = fx.root.clone();
        state::update(&fx.state, |s| {
            s.install_path = Some(root);
            s.installed_build = Some(ncp_host::InstalledBuild {
                tag: "v469f-rc8".into(),
                arch: ncp_manifest::ut99::Arch::WindowsAmd64,
                sha256: ncp_manifest::Sha256Digest::from_bytes([1; 32]),
            });
        })
        .unwrap();
        // The names of the installed build's list, recorded when verified.
        state::remember_keys(&fx.state, "v469f-rc8", &rc8_list("v469f-rc8").unwrap().1);
        fx.write("User.ini", b"changed");
        let list_for: super::ListFor = if held { rc8_list } else { |_| None };
        // The question said what the list says now.
        let listed = list_at(&fx.state, &fx.root, Some(&Slot), list_for).unwrap();
        let row = listed.backups.iter().find(|b| b.id == first).unwrap();
        assert_eq!(row.pg_values, Some(shown));
        let done = tauri::async_runtime::block_on(restore_claimed(
            fx.state.clone(),
            first.clone(),
            Asked {
                pg_values: row.pg_values,
                ..asked(true, false)
            },
            list_for,
        ))
        .unwrap();
        let context = format!("held {held} recorded {recorded}");
        let user = fs::read(game_dir(&fx.root).join("System/User.ini")).unwrap();
        assert_eq!(done.pg_not_added, why, "{context}");
        if why.is_none() {
            assert_eq!(done.pg_added, ["NewKey"], "{context}");
            assert_eq!(user, b"[Mine]\r\nUser.ini=1\r\nNewKey=1\r\n", "{context}");
        } else {
            assert!(done.pg_added.is_empty(), "{context}");
            assert_eq!(user, b"[Mine]\r\nUser.ini=1\r\n", "{context}");
        }
        assert_eq!(fx.list().step, done.backup, "{context}");
        // The backup taken first records the names of the installed build.
        let list = fx.list();
        let taken = list
            .backups
            .iter()
            .find(|b| Some(&b.id) == done.backup.as_ref())
            .unwrap();
        assert!(taken.keys_recorded && taken.same_build, "{context}");
        let restored = list.backups.iter().find(|b| b.id == first).unwrap();
        assert_eq!(restored.keys_recorded, recorded, "{context}");
        assert!(!restored.same_build, "{context}");
    }
}

/// PG's list for `v469f-rc8`, with one setting for `User.ini`.
fn rc8_list(
    tag: &str,
) -> Option<(
    ncp_manifest::Sha256Digest,
    std::sync::Arc<ncp_host::ut99::check::Index>,
)> {
    let index = ncp_host::ut99::check::Index {
        known: vec![ncp_host::ut99::check::Known {
            file: ncp_host::ut99::preset::SettingsFile::User,
            section: "Mine".into(),
            key: "NewKey".into(),
            value: "1".into(),
        }],
        ..Default::default()
    };
    (tag == "v469f-rc8").then(|| {
        (
            ncp_manifest::Sha256Digest::from_bytes([7; 32]),
            std::sync::Arc::new(index),
        )
    })
}

/// An install of `v469f-rc8` with a backup made on `v469f-rc7` that
/// recorded the names of that build's list (all but `NewKey`), the latest
/// step's backup, and `User.ini` changed since. Returns the backup.
fn backup_of_rc7(fx: &Fx) -> String {
    let mut index = (*rc8_list("v469f-rc8").unwrap().1).clone();
    index.known.retain(|k| k.key != "NewKey");
    let first = fx.take_keyed(0, Some(&backup::Keys::of(&index)));
    let mut other = record();
    other.tag = "v469f-rc8".into();
    other.save(&game_dir(&fx.root)).unwrap();
    let root = fx.root.clone();
    state::update(&fx.state, |s| {
        s.install_path = Some(root);
        s.installed_build = Some(ncp_host::InstalledBuild {
            tag: "v469f-rc8".into(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: ncp_manifest::Sha256Digest::from_bytes([1; 32]),
        });
    })
    .unwrap();
    state::remember_keys(&fx.state, "v469f-rc8", &rc8_list("v469f-rc8").unwrap().1);
    note_step(&fx.state, &fx.root, Some(first.clone())).unwrap();
    fx.write("User.ini", b"changed");
    first
}

/// The question of a Restore or an Undo of a backup of another build was
/// asked from a list read before PG's list was at hand ("no list": the new
/// settings keep the game's defaults); by the time it is answered the list
/// is at hand and the restore would add PG's values. Nothing is taken or
/// written, the step stays, and the refusal carries the list as it is now.
/// Sent with what that list says, it goes through; the reverse (the list
/// gone since) is refused too.
#[test]
fn a_restore_whose_question_said_otherwise_about_pg_s_values_touches_nothing() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    for undo in [false, true] {
        let fx = fixture();
        let first = backup_of_rc7(&fx);
        let cold = list_at(&fx.state, &fx.root, Some(&Slot), |_| None).unwrap();
        let asked_cold = cold
            .backups
            .iter()
            .find(|b| b.id == first)
            .unwrap()
            .pg_values;
        assert_eq!(asked_cold, Some(PgValues::NoList));
        let before = fx.ids();
        let refusal = tauri::async_runtime::block_on(restore_claimed(
            fx.state.clone(),
            first.clone(),
            Asked {
                pg_values: asked_cold,
                ..asked(true, undo)
            },
            rc8_list,
        ))
        .unwrap_err();
        let context = format!("undo {undo}");
        assert!(refusal.pg_values_changed, "{context}");
        assert!(!refusal.removals_changed, "{context}");
        assert_eq!(refusal.message, PG_VALUES_CHANGED, "{context}");
        assert_eq!(refusal.backup, None, "{context}");
        assert!(refusal.restored.is_empty(), "{context}");
        assert_eq!(user_ini(&fx), b"changed", "{context}: no file written");
        assert_eq!(fx.ids(), before, "{context}: no backup taken");
        let s = state::read(&fx.state).unwrap();
        assert!(s.pending_step.is_none(), "{context}");
        assert_eq!(s.settings_step(&fx.root), Some(first.as_str()), "{context}");
        // The list as it is now: PG's values are added.
        let now = refusal.list.expect("the list as it is now");
        let row = now.backups.iter().find(|b| b.id == first).unwrap();
        assert_eq!(row.pg_values, Some(PgValues::Added), "{context}");
        // Asked again from that list: it goes through and adds them.
        let done = tauri::async_runtime::block_on(restore_claimed(
            fx.state.clone(),
            first.clone(),
            Asked {
                pg_values: row.pg_values,
                ..asked(true, undo)
            },
            rc8_list,
        ))
        .unwrap();
        assert_eq!(done.pg_added, ["NewKey"], "{context}");
        assert_eq!(
            user_ini(&fx),
            b"[Mine]\r\nUser.ini=1\r\nNewKey=1\r\n",
            "{context}"
        );
    }
    // Asked while the list was at hand; answered once it is gone.
    let fx = fixture();
    let first = backup_of_rc7(&fx);
    let before = fx.ids();
    let refusal = tauri::async_runtime::block_on(restore_claimed(
        fx.state.clone(),
        first.clone(),
        Asked {
            pg_values: Some(PgValues::Added),
            ..asked(false, false)
        },
        |_| None,
    ))
    .unwrap_err();
    assert!(refusal.pg_values_changed);
    assert_eq!(user_ini(&fx), b"changed");
    assert_eq!(fx.ids(), before);
    let now = refusal.list.expect("the list as it is now");
    let row = now.backups.iter().find(|b| b.id == first).unwrap();
    assert_eq!(row.pg_values, Some(PgValues::NoList));
    // A backup of the installed build is asked with none, and goes.
    let same = fx.take(5);
    fx.write("User.ini", b"changed again");
    let done = tauri::async_runtime::block_on(restore_claimed(
        fx.state.clone(),
        same,
        asked(false, false),
        |_| None,
    ))
    .unwrap();
    assert_eq!(done.restored, ["User.ini"]);
}

#[test]
fn dismiss_clears_only_the_step_the_tab_showed() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let shown = fx.take(0);
    let newer = fx.take(1);
    note_step(&fx.state, &fx.root, Some(shown.clone())).unwrap();
    // A newer step since: Dismiss of the old line changes nothing.
    note_step(&fx.state, &fx.root, Some(newer.clone())).unwrap();
    let list = dismiss_at(&fx.state, &fx.root, &shown, Some(&Slot), |_| None).unwrap();
    assert_eq!(list.step.as_deref(), Some(newer.as_str()));
    // Dismiss of the line shown now clears it.
    let list = dismiss_at(&fx.state, &fx.root, &newer, Some(&Slot), |_| None).unwrap();
    assert_eq!(list.step, None);
    assert_eq!(list.backups.len(), 2);
}

#[test]
fn a_restore_to_what_the_files_already_hold_leaves_the_step() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    note_step(&fx.state, &fx.root, Some(first.clone())).unwrap();
    let done = fx.restore(&first, 1, true).unwrap();
    assert!(done.already);
    assert_eq!(fx.list().step.as_deref(), Some(first.as_str()));
    assert_eq!(fx.list().backups.len(), 1);
}

#[test]
fn a_restore_that_failed_after_a_file_is_the_step_and_one_before_any_write_is_not() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let first = fx.take(0);
    let taken = fx.take(1);
    let failed = |backup: Option<String>, restored: Vec<String>| {
        Err(BackupError::PartWay(Box::new(PartWay {
            file: "User.ini".into(),
            backup,
            restored,
            left: vec!["User.ini".into()],
            pruned: Vec::new(),
            notes: Vec::new(),
            error: Some("the drive is full".into()),
        })))
    };
    note_step(&fx.state, &fx.root, Some(first.clone())).unwrap();
    // Before any write: a plain refusal, the step stays.
    let _ = finish_restore(
        &fx.state,
        &fx.root,
        &first,
        Restoring::done(Err(BackupError::Io("the drive is full".into())), None),
        |_| None,
    );
    assert_eq!(fx.list().step.as_deref(), Some(first.as_str()));
    // After a file: the backup taken first is the step.
    let step = begin_step(&fx.state, &fx.root, Some(&taken), &["User.ini"]).unwrap();
    let _ = finish_restore(
        &fx.state,
        &fx.root,
        &first,
        Restoring::done(
            failed(Some(taken.clone()), vec!["UnrealTournament.ini".into()]),
            Some(step),
        ),
        |_| None,
    );
    assert_eq!(fx.list().step.as_deref(), Some(taken.as_str()));
    // Without a backup: no step to offer.
    let step = begin_step(&fx.state, &fx.root, None, &["User.ini"]).unwrap();
    let _ = finish_restore(
        &fx.state,
        &fx.root,
        &first,
        Restoring::done(
            failed(None, vec!["UnrealTournament.ini".into()]),
            Some(step),
        ),
        |_| None,
    );
    assert_eq!(fx.list().step, None);
}

#[test]
fn the_number_saved_before_a_backup_decides_how_many_it_keeps() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    for m in 0..5 {
        fx.take(m);
    }
    state::update(&fx.state, |s| s.backups_kept = 3).unwrap();
    assert_eq!(fx.ids().len(), 5, "saving the number deletes nothing");
    fx.take(5);
    assert_eq!(fx.ids().len(), 3);
    // 0: the default number is kept.
    state::update(&fx.state, |s| s.backups_kept = 0).unwrap();
    for m in 6..30 {
        fx.take(m);
    }
    assert_eq!(fx.ids().len(), 20);
}

/// The files the owed PG values were retired for, for the state file
/// `state`, in order.
fn retired(state: &Path) -> Vec<Vec<String>> {
    RETIRED
        .lock()
        .unwrap()
        .iter()
        .filter(|(s, _)| s == state)
        .map(|(_, files)| files.clone())
        .collect()
}

/// Dismiss while a step is under way hides its line but keeps its record:
/// the next start still settles it and retires what was owed to its files,
/// and the line stays hidden.
#[test]
fn dismiss_while_a_step_is_under_way_keeps_it_for_the_recovery() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let earlier = fx.take(0);
    let taken = fx.take(1);
    note_step(&fx.state, &fx.root, Some(earlier.clone())).unwrap();
    let _left = begin_step(&fx.state, &fx.root, Some(&taken), &["User.ini"]).unwrap();
    assert_eq!(fx.list().step.as_deref(), Some(taken.as_str()));
    let list = dismiss_at(&fx.state, &fx.root, &taken, Some(&Slot), |_| None).unwrap();
    assert_eq!(list.step, None);
    assert!(state::read(&fx.state).unwrap().pending_step.is_some());
    // The launcher stopped; the next start puts the install in order.
    settle_left_step(&fx.state, &fx.root, Recovery::Nothing);
    assert!(state::read(&fx.state).unwrap().pending_step.is_none());
    assert_eq!(retired(&fx.state), [vec!["User.ini".to_string()]]);
    assert_eq!(
        fx.list().step,
        None,
        "still dismissed, never the earlier one"
    );
}

/// Dismiss after a settle that couldn't be written: the same.
#[test]
fn dismiss_after_a_failed_settle_keeps_the_step_for_the_recovery() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let taken = fx.take(1);
    let step = begin_step(&fx.state, &fx.root, Some(&taken), &["User.ini"]).unwrap();
    state::refuse_writes(
        &fx.state,
        Some(|before, after| before.pending_step.is_some() && after.pending_step.is_none()),
    );
    let note = step.settle(&["User.ini"]).unwrap_err();
    state::refuse_writes(&fx.state, None);
    assert!(
        note.starts_with("The launcher couldn't note this change"),
        "{note}"
    );
    assert_eq!(fx.list().step.as_deref(), Some(taken.as_str()));
    assert_eq!(
        dismiss_at(&fx.state, &fx.root, &taken, Some(&Slot), |_| None)
            .unwrap()
            .step,
        None
    );
    settle_left_step(&fx.state, &fx.root, Recovery::Nothing);
    assert!(state::read(&fx.state).unwrap().pending_step.is_none());
    assert_eq!(
        retired(&fx.state),
        [vec!["User.ini".to_string()], vec!["User.ini".to_string()]]
    );
    assert_eq!(fx.list().step, None);
}

/// Dismiss of one step never hides a later one.
#[test]
fn dismiss_of_a_step_does_not_hide_the_next_one() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let a = fx.take(0);
    let b = fx.take(1);
    note_step(&fx.state, &fx.root, Some(a.clone())).unwrap();
    assert_eq!(
        dismiss_at(&fx.state, &fx.root, &a, Some(&Slot), |_| None)
            .unwrap()
            .step,
        None
    );
    let step = begin_step(&fx.state, &fx.root, Some(&b), &["User.ini"]).unwrap();
    assert_eq!(fx.list().step.as_deref(), Some(b.as_str()));
    step.settle(&["User.ini"]).unwrap();
    assert_eq!(fx.list().step.as_deref(), Some(b.as_str()));
}

/// A clean reinstall's step left under way is settled by the recovery of
/// its switch: finished, it is the latest step; rolled back, the earlier
/// one is again. With no journal, it is the latest step exactly when the
/// game in use holds the mark of the tree the reinstall built; another
/// mark, none, or a step that recorded none: the earlier one is again.
#[test]
fn a_switch_step_left_under_way_is_settled_by_the_switch_recovery() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use ncp_host::ut99::switch::Operation;
    let built = Some("the mark of the reinstall's tree");
    for (recovery, recorded, live, step) in [
        (Recovery::Finished(Operation::Switch), built, None, 1),
        (Recovery::RolledBack(Operation::Switch), built, built, 0),
        (Recovery::Nothing, built, built, 1),
        (
            Recovery::Nothing,
            built,
            Some("the mark of the tree before"),
            0,
        ),
        (Recovery::Nothing, built, None, 0),
        (Recovery::Nothing, None, None, 0),
    ] {
        let fx = fixture();
        let ids = [fx.take(0), fx.take(1)];
        note_step(&fx.state, &fx.root, Some(ids[0].clone())).unwrap();
        if let Some(mark) = live {
            fs::write(ncp_host::ut99::switch::sentinel(&game_dir(&fx.root)), mark).unwrap();
        }
        let _left = super::begin_switch_step(&fx.state, &fx.root, Some(&ids[1]), recorded).unwrap();
        settle_left_step(&fx.state, &fx.root, recovery);
        let context = format!("{recovery:?} {recorded:?} {live:?}");
        assert_eq!(fx.list().step, Some(ids[step].clone()), "{context}");
        assert!(
            state::read(&fx.state).unwrap().pending_step.is_none(),
            "{context}"
        );
        assert!(retired(&fx.state).is_empty(), "a fresh tree owes nothing");
    }
}

/// The state of `fx` naming its install, as the commands read it.
fn recorded(fx: &Fx) {
    state::update(&fx.state, |s| {
        s.install_path = Some(fx.root.clone());
        s.installed_build = Some(ncp_host::InstalledBuild {
            tag: "v469f-rc7".into(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: ncp_manifest::Sha256Digest::from_bytes([1; 32]),
        });
    })
    .unwrap();
}

fn user_ini(fx: &Fx) -> Vec<u8> {
    fs::read(game_dir(&fx.root).join("System/User.ini")).unwrap()
}

/// A restore whose step can't be recorded before its first write writes
/// nothing; the earlier step stays.
#[test]
fn a_restore_whose_step_cant_be_recorded_writes_nothing() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let earlier = fx.take(0);
    note_step(&fx.state, &fx.root, Some(earlier.clone())).unwrap();
    fx.write("User.ini", b"changed");
    state::refuse_writes(
        &fx.state,
        Some(|before, after| before.pending_step.is_none() && after.pending_step.is_some()),
    );
    let err = fx.restore(&earlier, 1, true).unwrap_err();
    state::refuse_writes(&fx.state, None);
    assert!(
        err.to_string().ends_with("so nothing was changed."),
        "{err}"
    );
    assert_eq!(user_ini(&fx), b"changed");
    assert_eq!(fx.list().step.as_deref(), Some(earlier.as_str()));
}

/// A restore that put the files back but couldn't settle its step (a state
/// file that can't be written, or the launcher stopping right after the
/// last file): the answer keeps what it did and adds a note; Undo offers
/// this restore's backup, never the earlier step, also after a retry that
/// finds the files already back and after a restart.
#[test]
fn a_restore_that_couldnt_settle_its_step_offers_its_own_backup() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let earlier = fx.take(0);
    note_step(&fx.state, &fx.root, Some(earlier.clone())).unwrap();
    fx.write("User.ini", b"changed");
    state::refuse_writes(
        &fx.state,
        Some(|before, after| before.pending_step.is_some() && after.pending_step.is_none()),
    );
    let stamp = "20261220-000001";
    let limit = || state::backups_limit(&fx.state);
    let plan = plan(1, stamp, &limit);
    let restoring = fx.door(|inside| {
        restore_inside(
            &fx.state,
            inside,
            &earlier,
            (at(1), &limit),
            Some(&plan),
            (None, None),
            None,
        )
    });
    let done = finish_restore(&fx.state, &fx.root, &earlier, restoring, |_| None).unwrap();
    state::refuse_writes(&fx.state, None);
    let taken = done.backup.clone().expect("a backup");
    assert_eq!(done.restored, ["User.ini"]);
    assert!(
        done.notes
            .iter()
            .any(|n| n.starts_with("The launcher couldn't note this change")),
        "{:?}",
        done.notes
    );
    assert_eq!(
        done.list.and_then(|l| l.step).as_deref(),
        Some(taken.as_str())
    );
    // Clicked again: already back, nothing changes, still this restore's.
    let again = fx.restore(&earlier, 2, true).unwrap();
    assert!(again.already);
    assert_eq!(fx.list().step.as_deref(), Some(taken.as_str()));
    // The next start settles it.
    settle_left_step(&fx.state, &fx.root, Recovery::Nothing);
    assert!(state::read(&fx.state).unwrap().pending_step.is_none());
    assert_eq!(fx.list().step.as_deref(), Some(taken.as_str()));
    assert_eq!(
        retired(&fx.state),
        [
            vec!["User.ini".to_string()],
            vec![
                "InstaGibPlus.ini".to_string(),
                "UnrealTournament.ini".to_string(),
                "User.ini".to_string()
            ]
        ]
    );
}

/// The launcher stopped after a restore's first file was replaced, before
/// anything else: after the restart Undo offers that restore's backup (or
/// nothing, without one), never the earlier step.
#[test]
fn a_restore_stopped_after_its_first_write_never_offers_the_earlier_step() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for backed in [true, false] {
        let fx = fixture();
        let earlier = fx.take(0);
        let taken = fx.take(1);
        note_step(&fx.state, &fx.root, Some(earlier.clone())).unwrap();
        let backup = backed.then_some(taken.as_str());
        let _left = begin_step(&fx.state, &fx.root, backup, &["User.ini"]).unwrap();
        fx.write("User.ini", b"put back");
        assert_eq!(fx.list().step.as_deref(), backup, "{backed}");
        settle_left_step(&fx.state, &fx.root, Recovery::Nothing);
        assert_eq!(fx.list().step.as_deref(), backup, "{backed}");
    }
}

/// Undo puts back only the step it was shown for; once another step is
/// the latest it touches nothing and answers the list as it is, while a
/// Restore of the same backup from the list still runs.
#[test]
fn undo_of_a_step_that_is_no_longer_the_latest_touches_nothing() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    recorded(&fx);
    let a = fx.take(0);
    let b = fx.take(1);
    note_step(&fx.state, &fx.root, Some(a.clone())).unwrap();
    // B is the latest now; the tab still showed A.
    note_step(&fx.state, &fx.root, Some(b.clone())).unwrap();
    fx.write("User.ini", b"changed");
    let before = fx.ids();
    let refusal = tauri::async_runtime::block_on(restore_claimed(
        fx.state.clone(),
        a.clone(),
        asked(true, true),
        |_| None,
    ))
    .unwrap_err();
    assert_eq!(refusal.message, super::UNDO_STEP_CHANGED);
    let now = refusal.step_changed.expect("the list as it is");
    assert_eq!(now.step.as_deref(), Some(b.as_str()));
    assert_eq!(user_ini(&fx), b"changed");
    assert_eq!(fx.ids(), before, "no backup taken");
    // B's own Undo runs.
    let undone = tauri::async_runtime::block_on(restore_claimed(
        fx.state.clone(),
        b.clone(),
        asked(false, true),
        |_| None,
    ))
    .unwrap();
    assert_eq!(undone.restored, ["User.ini"]);
    // A Restore of A from the list is the player's own choice: it runs.
    fx.write("User.ini", b"changed again");
    let restored = tauri::async_runtime::block_on(restore_claimed(
        fx.state.clone(),
        a,
        asked(false, false),
        |_| None,
    ))
    .unwrap();
    assert_eq!(restored.restored, ["User.ini"]);
}

/// The step changes between Undo's first look and its first write: the
/// look again right before the write stops it with nothing written.
#[test]
fn undo_looks_at_the_step_again_right_before_its_first_write() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let a = fx.take(0);
    let b = fx.take(1);
    note_step(&fx.state, &fx.root, Some(b)).unwrap();
    fx.write("User.ini", b"changed");
    let limit = || state::backups_limit(&fx.state);
    let restoring = fx.door(|inside| {
        restore_inside(
            &fx.state,
            inside,
            &a,
            (at(2), &limit),
            None,
            (None, None),
            Some(&a),
        )
    });
    assert!(matches!(restoring, Restoring::StepChanged), "{restoring:?}");
    assert_eq!(user_ini(&fx), b"changed");
    let refusal = finish_restore(&fx.state, &fx.root, &a, restoring, |_| None).unwrap_err();
    assert!(refusal.step_changed.is_some());
}

/// Lock waits for no game: it is refused only while another command holds
/// the install slot, with nothing changed, and runs while the game runs.
#[test]
fn lock_is_refused_while_the_install_is_busy_and_works_while_the_game_runs() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    recorded(&fx);
    let a = fx.take(0);
    let held = super::super::install::InstallSlot::claim().unwrap();
    let Err(busy) = super::super::install::InstallSlot::claim() else {
        panic!("the install slot is held");
    };
    let refusal = tauri::async_runtime::block_on(change_claimed(
        fx.state.clone(),
        a.clone(),
        Change::Lock(true),
        |_| None,
        &|_: &Path| false,
    ))
    .unwrap_err();
    assert_eq!(refusal.message, busy);
    assert_eq!(refusal.list, None);
    drop(held);
    assert!(!fx.list().backups[0].locked);
    let game_runs = |_: &Path| true;
    let list = tauri::async_runtime::block_on(change_claimed(
        fx.state.clone(),
        a.clone(),
        Change::Lock(true),
        |_| None,
        &game_runs,
    ))
    .unwrap();
    assert_eq!(list.backups.len(), 1);
    assert!(list.backups[0].locked);
    assert!(fx.list().backups[0].locked);
    let list = tauri::async_runtime::block_on(change_claimed(
        fx.state.clone(),
        a,
        Change::Lock(false),
        |_| None,
        &game_runs,
    ))
    .unwrap();
    assert!(!list.backups[0].locked);
}

/// A Lock of a backup gone meanwhile is refused with the host's sentence
/// and the list as it is now, without it.
#[test]
fn a_lock_of_a_gone_backup_carries_the_list_without_it() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    recorded(&fx);
    let a = fx.take(0);
    let b = fx.take(1);
    fs::remove_dir_all(backup::backups_dir(&fx.root).join(&b)).unwrap();
    let refusal = tauri::async_runtime::block_on(change_claimed(
        fx.state.clone(),
        b,
        Change::Lock(true),
        |_| None,
        &|_: &Path| false,
    ))
    .unwrap_err();
    assert_eq!(refusal.message, BackupError::Gone.to_string());
    let list = refusal.list.expect("the list as it is now");
    let ids: Vec<String> = list.backups.into_iter().map(|b| b.id).collect();
    assert_eq!(ids, [a]);
}

/// Rename of `id` to `name` as the command does, `running` asked about the
/// game.
fn rename(
    fx: &Fx,
    id: &str,
    name: &str,
    running: &(dyn ncp_host::ut99::boundary::GameProbe + Sync),
) -> Result<Ut99Backups, super::Ut99LockRefusal> {
    tauri::async_runtime::block_on(change_claimed(
        fx.state.clone(),
        id.to_string(),
        Change::Name(name.to_string()),
        |_| None,
        running,
    ))
}

/// Rename waits for no game: refused only while another command holds the
/// install slot, with nothing changed; it names while the game runs, and an
/// empty name takes the name away.
#[test]
fn rename_is_refused_while_the_install_is_busy_and_works_while_the_game_runs() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    recorded(&fx);
    let a = fx.take(0);
    let held = super::super::install::InstallSlot::claim().unwrap();
    let Err(busy) = super::super::install::InstallSlot::claim() else {
        panic!("the install slot is held");
    };
    let refusal = rename(&fx, &a, "Sniper", &|_: &Path| false).unwrap_err();
    assert_eq!(refusal.message, busy);
    assert_eq!(refusal.list, None);
    drop(held);
    assert_eq!(fx.list().backups[0].name, None);
    let game_runs = |_: &Path| true;
    let list = rename(&fx, &a, "  Sniper ", &game_runs).unwrap();
    assert_eq!(list.backups[0].name.as_deref(), Some("Sniper"));
    assert!(!list.backups[0].locked, "a name doesn't lock");
    let list = rename(&fx, &a, "", &game_runs).unwrap();
    assert_eq!(list.backups[0].name, None);
    let refusal = rename(&fx, &a, &"x".repeat(41), &game_runs).unwrap_err();
    assert_eq!(refusal.message, BackupError::BadName.to_string());
    assert!(refusal.list.is_some());
}

/// A Rename of a backup gone meanwhile is refused with the host's sentence
/// and the list as it is now, without it.
#[test]
fn a_rename_of_a_gone_backup_carries_the_list_without_it() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    recorded(&fx);
    let a = fx.take(0);
    let b = fx.take(1);
    fs::remove_dir_all(backup::backups_dir(&fx.root).join(&b)).unwrap();
    let refusal = rename(&fx, &b, "Sniper", &|_: &Path| false).unwrap_err();
    assert_eq!(refusal.message, BackupError::Gone.to_string());
    let ids: Vec<String> = refusal
        .list
        .expect("the list as it is now")
        .backups
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(ids, [a]);
}

/// Overwrite needs the game closed and the install slot, like Back up now;
/// it is refused, with the list, once the backup is no longer pinned; done,
/// the new copy is pinned and the replaced one is listed, unpinned.
#[test]
fn overwrite_needs_the_game_closed_and_a_pinned_backup() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    recorded(&fx);
    let a = fx.take(0);
    let b = fx.take(1);
    backup::set_locked(&fx.root, &a, true).unwrap();
    let run = |id: &str, running: fn(&Path) -> bool| {
        tauri::async_runtime::block_on(overwrite_claimed(
            fx.state.clone(),
            id.to_string(),
            |_| None,
            running,
        ))
    };
    let before = fx.ids();
    let refusal = run(&a, |_| true).unwrap_err();
    assert_eq!(refusal.message, super::NOW_GAME_RUNNING);
    assert_eq!(fx.ids(), before);
    let held = super::super::install::InstallSlot::claim().unwrap();
    let Err(busy) = super::super::install::InstallSlot::claim() else {
        panic!("the install slot is held");
    };
    assert_eq!(run(&a, |_| false).unwrap_err().message, busy);
    drop(held);
    assert_eq!(fx.ids(), before);
    let refusal = run(&b, |_| false).unwrap_err();
    assert_eq!(refusal.message, BackupError::NotPinned.to_string());
    assert!(refusal.list.is_some_and(|l| l.backups.len() == 2));
    let done = run(&a, |_| false).unwrap();
    let pinned: Vec<&str> = done
        .list
        .backups
        .iter()
        .filter(|x| x.pinned)
        .map(|x| x.id.as_str())
        .collect();
    assert_eq!(pinned, [done.id.as_str()]);
    let old = done.list.backups.iter().find(|x| x.id == a).expect("kept");
    assert!(old.older && !old.pinned);
    let refusal = run(&a, |_| false).unwrap_err();
    assert_eq!(refusal.message, BackupError::NotPinned.to_string());
}

/// Save as profile needs the game closed and the install slot, like Back up
/// now; a blank or bad name writes nothing; done, the new backup is pinned
/// with its name, the latest settings step stays and nothing is pruned.
#[test]
fn a_profile_needs_the_game_closed_and_a_name_and_keeps_the_step() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = super::super::install::slot_turn();
    let fx = fixture();
    recorded(&fx);
    let ids: Vec<String> = (0..5).map(|m| fx.take(m)).collect();
    note_step(&fx.state, &fx.root, Some(ids[0].clone())).unwrap();
    let run = |name: &str, running: fn(&Path) -> bool| {
        tauri::async_runtime::block_on(back_up_claimed(
            fx.state.clone(),
            Some(name.to_string()),
            |_| None,
            running,
        ))
    };
    let before = fx.ids();
    assert_eq!(
        run("Sniper", |_| true).unwrap_err(),
        super::NOW_GAME_RUNNING
    );
    let held = super::super::install::InstallSlot::claim().unwrap();
    let Err(busy) = super::super::install::InstallSlot::claim() else {
        panic!("the install slot is held");
    };
    assert_eq!(run("Sniper", |_| false).unwrap_err(), busy);
    drop(held);
    for bad in ["", "  ", "a\nb"] {
        assert_eq!(
            run(bad, |_| false).unwrap_err(),
            BackupError::BadName.to_string(),
            "{bad:?}"
        );
    }
    assert_eq!(fx.ids(), before);
    let done = run(" Sniper ", |_| false).unwrap();
    assert!(done.pruned.is_empty(), "{:?}", done.pruned);
    let row = done.list.backups.iter().find(|x| x.id == done.id).unwrap();
    assert!(row.pinned);
    assert_eq!(row.name.as_deref(), Some("Sniper"));
    assert_eq!(done.list.backups.iter().filter(|x| x.pinned).count(), 1);
    for id in &ids {
        assert!(fx.ids().contains(id), "{id}");
    }
    assert_eq!(done.list.step.as_deref(), Some(ids[0].as_str()));
    assert_eq!(fx.list().step.as_deref(), Some(ids[0].as_str()));
    // Back up now through the same path still takes an unpinned one.
    let now = tauri::async_runtime::block_on(back_up_claimed(
        fx.state.clone(),
        None,
        |_| None,
        |_| false,
    ))
    .unwrap();
    let row = now.list.backups.iter().find(|x| x.id == now.id).unwrap();
    assert!(!row.pinned && row.name.is_none());
}
