use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;

use super::*;
use crate::ut99::boundary::testing::guarded;
use crate::ut99::switch::game_dir;

const UT: &[u8] = b"[URL]\r\nName=Player\r\n";
const USER: &[u8] = b"[Engine.HUD]\r\nHudMode=0\r\n";

/// An install at `<dir>/root` on `v469f-rc7` (64-bit) with `UnrealTournament.ini`
/// and `User.ini`, no `InstaGibPlus.ini`.
fn install(dir: &Path) -> PathBuf {
    let root = dir.join("root");
    let game = game_dir(&root);
    fs::create_dir_all(game.join("System")).unwrap();
    fs::write(game.join("System/UnrealTournament.ini"), UT).unwrap();
    fs::write(game.join("System/User.ini"), USER).unwrap();
    record("v469f-rc7").save(&game).unwrap();
    root
}

fn record(tag: &str) -> BuildRecord {
    BuildRecord {
        tag: tag.into(),
        arch: Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([1; 32]),
        files: Default::default(),
        hashes: Default::default(),
        options: None,
        preset: None,
        clean_install: false,
        settings_from: None,
        placed: Default::default(),
    }
}

fn at(minutes: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-20T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + Duration::minutes(minutes)
}

fn room(_: &Path) -> Option<u64> {
    None
}

/// How many backups the tests keep.
const KEPT: usize = 5;

fn kept() -> usize {
    KEPT
}

/// A backup of `root` at minute `minutes`, named after it.
fn take(root: &Path, minutes: i64) -> Taken {
    take_keyed(root, minutes, None)
}

/// [`take`], recording `keys` as the setting names of PG's list for the
/// build it is made on.
fn take_keyed(root: &Path, minutes: i64, keys: Option<&Keys>) -> Taken {
    let stamp = format!("20261220-{:06}", minutes);
    let plan = Plan {
        now: at(minutes),
        stamp: &stamp,
        limit: &kept,
        free: &room,
        keys,
    };
    guarded(root, |g| capture(g, Reason::Manual, &plan, &[])).unwrap()
}

fn read(root: &Path, name: &str) -> Option<Vec<u8>> {
    fs::read(game_dir(root).join("System").join(name)).ok()
}

/// Every file under `dir`, with its bytes.
fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files_under(&path));
        } else {
            out.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn a_backup_holds_every_file_and_which_were_missing() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let taken = take(&root, 0);
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, taken.id);
    assert_eq!(listed[0].files(), ["UnrealTournament.ini", "User.ini"]);
    assert!(!listed[0].meta.files[2].present);
    assert!(listed[0].same_build(&record("v469f-rc7")));
    assert!(!listed[0].same_build(&record("v469e")));
    // It lives beside the game, not in it.
    assert!(backups_dir(&root)
        .join(&taken.id)
        .join("backup.json")
        .is_file());
    assert!(!game_dir(&root).join(BACKUPS).exists());
}

#[test]
fn restore_puts_back_what_it_held_and_removes_what_it_didnt_have() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0);
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    fs::write(game_dir(&root).join("System/InstaGibPlus.ini"), b"made").unwrap();
    let plan = Plan {
        now: at(1),
        stamp: "20261220-000001",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let done = guarded(&root, |g| {
        restore(g, &first.id, at(900), &kept, Some(&plan))
    })
    .unwrap();
    assert_eq!(done.restored, ["User.ini"]);
    assert_eq!(done.removed, ["InstaGibPlus.ini"]);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    assert_eq!(read(&root, "InstaGibPlus.ini"), None);
    // The files as they were are a new backup, of reason restore; the one
    // put back is marked and listed first.
    let listed = list(&root).unwrap();
    assert_eq!(listed[0].id, first.id);
    assert_eq!(listed[1].id, done.backup.unwrap());
    assert_eq!(
        listed[1].meta.reason,
        Reason::Restore {
            from: first_at(&root, &first.id)
        }
    );
    assert_eq!(
        listed[1].files(),
        ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"]
    );
}

fn first_at(root: &Path, id: &str) -> DateTime<Utc> {
    list(root)
        .unwrap()
        .into_iter()
        .find(|b| b.id == id)
        .unwrap()
        .meta
        .at
}

#[test]
fn a_file_saved_while_restore_runs_stops_it_there_and_restore_runs_again() {
    for backup in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = take(&root, 0);
        fs::write(
            game_dir(&root).join("System/UnrealTournament.ini"),
            b"ut changed",
        )
        .unwrap();
        fs::write(game_dir(&root).join("System/User.ini"), b"user changed").unwrap();
        let plan = Plan {
            now: at(1),
            stamp: "20261220-000001",
            limit: &kept,
            free: &room,
            keys: None,
        };
        let user = game_dir(&root).join("System/User.ini");
        let err = guarded(&root, |g| {
            restore_with(
                g,
                &first.id,
                at(900),
                &kept,
                backup.then_some(&plan),
                &mut |step| {
                    if step == "put back User.ini" {
                        fs::write(&user, b"saved meanwhile")?;
                    }
                    Ok(())
                },
            )
        })
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "User.ini changed while the launcher was putting your settings back, so it was left as it is. UnrealTournament.ini is back as it was. Click Restore again."
        );
        let BackupError::PartWay(stop) = &err else {
            panic!("{err:?}")
        };
        assert_eq!(stop.backup.is_some(), backup);
        assert_eq!(stop.restored, ["UnrealTournament.ini"]);
        assert_eq!(stop.left, ["User.ini"]);
        assert_eq!(fs::read(&user).unwrap(), b"saved meanwhile");
        assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
        // Clicked again it finishes.
        let plan = Plan {
            now: at(2),
            stamp: "20261220-000002",
            limit: &kept,
            free: &room,
            keys: None,
        };
        guarded(&root, |g| {
            restore(g, &first.id, at(900), &kept, backup.then_some(&plan))
        })
        .unwrap();
        assert_eq!(read(&root, "User.ini").unwrap(), USER);
    }
}

#[test]
fn a_stop_before_any_step_leaves_valid_files_whole_backups_and_restore_finishes() {
    for stop_at in 1..=10 {
        for crash in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = install(dir.path());
            let first = take(&root, 0);
            let source = files_under(&backups_dir(&root).join(&first.id).join("System"));
            fs::write(game_dir(&root).join("System/User.ini"), b"new user").unwrap();
            fs::write(game_dir(&root).join("System/InstaGibPlus.ini"), b"new igp").unwrap();
            let plan = Plan {
                now: at(1),
                stamp: "20261220-000001",
                limit: &kept,
                free: &room,
                keys: None,
            };
            let mut n = 0;
            let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                guarded(&root, |g| {
                    restore_with(g, &first.id, at(900), &kept, Some(&plan), &mut |_| {
                        n += 1;
                        if n == stop_at {
                            if crash {
                                panic!("stopped");
                            }
                            return Err(io::Error::other("stopped"));
                        }
                        Ok(())
                    })
                })
            }));
            let context = format!("stop {stop_at} crash {crash}");
            // Each file is the old or the new bytes.
            let user = read(&root, "User.ini").unwrap();
            assert!(user == USER || user == b"new user", "{context}");
            let igp = read(&root, "InstaGibPlus.ini");
            assert!(
                igp.is_none() || igp.as_deref() == Some(b"new igp"),
                "{context}"
            );
            // The backup restored is whole; any other listed one verifies.
            assert_eq!(
                files_under(&backups_dir(&root).join(&first.id).join("System")),
                source,
                "{context}"
            );
            assert!(
                list(&root).unwrap().iter().any(|b| b.id == first.id),
                "{context}"
            );
            let _ = stopped;
            // Restore again finishes.
            let plan = Plan {
                now: at(2),
                stamp: "20261220-000002",
                limit: &kept,
                free: &room,
                keys: None,
            };
            guarded(&root, |g| {
                restore(g, &first.id, at(900), &kept, Some(&plan))
            })
            .unwrap();
            assert_eq!(read(&root, "User.ini").unwrap(), USER, "{context}");
            assert_eq!(read(&root, "InstaGibPlus.ini"), None, "{context}");
        }
    }
}

#[test]
fn only_the_newest_up_to_the_limit_are_kept_and_nothing_else_is_counted_or_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let base = backups_dir(&root);
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    // Not backups: a foreign folder, one with an extra file, one whose copy
    // doesn't match, and (on Unix) a link.
    fs::create_dir_all(base.join("foreign")).unwrap();
    fs::write(base.join("foreign/notes.txt"), b"mine").unwrap();
    let extra = take(&root, -10).id;
    fs::write(base.join(&extra).join("extra.txt"), b"x").unwrap();
    let wrong = take(&root, -20).id;
    fs::write(base.join(&wrong).join("System/User.ini"), b"edited").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(base.join(&ids[0]), base.join("linked")).unwrap();
    let others = [
        files_under(&base.join("foreign")),
        files_under(&base.join(&extra)),
        files_under(&base.join(&wrong)),
    ];
    assert_eq!(list(&root).unwrap().len(), 5);
    let sixth = take(&root, 5);
    assert_eq!(sixth.pruned, [ids[0].clone()]);
    assert!(sixth.notes.is_empty());
    let left: Vec<String> = list(&root).unwrap().into_iter().map(|b| b.id).collect();
    assert_eq!(left.len(), 5);
    assert!(!left.contains(&ids[0]));
    assert!(!base.join(&ids[0]).exists());
    assert_eq!(files_under(&base.join("foreign")), others[0]);
    assert_eq!(files_under(&base.join(&extra)), others[1]);
    assert_eq!(files_under(&base.join(&wrong)), others[2]);
    #[cfg(unix)]
    assert!(fs::symlink_metadata(base.join("linked"))
        .unwrap()
        .file_type()
        .is_symlink());
}

/// A backup of `root` at minute `minutes`, `step` asked before each change.
fn take_with(root: &Path, minutes: i64, step: &mut Step<'_>) -> Result<Taken, BackupError> {
    let stamp = format!("20261220-{:06}", minutes);
    let plan = Plan {
        now: at(minutes),
        stamp: &stamp,
        limit: &kept,
        free: &room,
        keys: None,
    };
    guarded(root, |g| capture_with(g, Reason::Manual, &plan, &[], step))
}

fn ids_of(root: &Path) -> Vec<String> {
    list(root).unwrap().into_iter().map(|b| b.id).collect()
}

#[test]
fn a_deletion_that_fails_part_way_is_a_note_and_the_next_backup_finishes_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let locked = format!("delete {} User.ini", ids[0]);
    let sixth = take_with(&root, 5, &mut |step| {
        if step == locked {
            return Err(io::Error::other("the file is in use"));
        }
        Ok(())
    })
    .unwrap();
    assert!(sixth.pruned.is_empty());
    assert_eq!(
        sixth.notes,
        [format!(
            "An old backup ({}) couldn't be deleted: the file is in use. The launcher tries again after the next backup.",
            ids[0]
        )]
    );
    let leftover = backups_dir(&root).join(format!("{}.removing", ids[0]));
    assert!(leftover.is_dir());
    assert_eq!(list(&root).unwrap().len(), 5);
    assert!(!ids_of(&root).contains(&ids[0]));
    let seventh = take(&root, 6);
    assert!(seventh.notes.is_empty(), "{:?}", seventh.notes);
    assert!(!leftover.exists());
    assert_eq!(seventh.pruned, [ids[1].clone()]);
    assert_eq!(list(&root).unwrap().len(), 5);
}

/// A folder named `<id>.removing` that the record doesn't name: an empty
/// one and one holding a valid-looking `backup.json` and copy.
fn lookalikes(root: &Path, id: &str) -> [PathBuf; 2] {
    let base = backups_dir(root);
    let empty = base.join("x.removing");
    fs::create_dir_all(&empty).unwrap();
    let full = base.join(format!("{id}9.removing"));
    fs::create_dir_all(full.join("System")).unwrap();
    fs::copy(base.join(id).join("backup.json"), full.join("backup.json")).unwrap();
    fs::copy(
        base.join(id).join("System/User.ini"),
        full.join("System/User.ini"),
    )
    .unwrap();
    [empty, full]
}

#[test]
fn a_folder_named_removing_the_record_does_not_name_is_never_touched() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let [empty, full] = lookalikes(&root, &ids[4]);
    let before = files_under(&full);
    let sixth = take(&root, 5);
    assert!(sixth.notes.is_empty(), "{:?}", sixth.notes);
    assert!(empty.is_dir());
    assert_eq!(files_under(&full), before);
    assert_eq!(list(&root).unwrap().len(), 5);
    // The record is gone once its deletions are done.
    assert!(!backups_dir(&root).join(RETIRING_FILE).exists());
}

#[test]
fn a_recorded_leftover_swapped_for_another_folder_stays() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let locked = format!("delete {} User.ini", ids[0]);
    take_with(&root, 5, &mut |step| {
        if step == locked {
            return Err(io::Error::other("the file is in use"));
        }
        Ok(())
    })
    .unwrap();
    let base = backups_dir(&root);
    let leftover = base.join(format!("{}.removing", ids[0]));
    assert!(base.join(RETIRING_FILE).is_file());
    // Another folder with the same contents put in its place.
    let moved = dir.path().join("moved");
    fs::rename(&leftover, &moved).unwrap();
    fs::create_dir_all(leftover.join("System")).unwrap();
    for (path, bytes) in files_under(&moved) {
        fs::write(leftover.join(path.strip_prefix(&moved).unwrap()), bytes).unwrap();
    }
    let before = files_under(&leftover);
    let seventh = take(&root, 6);
    assert_eq!(
        seventh.notes,
        [format!(
            "{} isn't the folder the launcher started deleting, so it was left as it is.",
            leftover.display()
        )]
    );
    assert_eq!(files_under(&leftover), before);
    assert_eq!(list(&root).unwrap().len(), 5);
}

#[test]
fn a_stop_between_the_record_and_the_rename_clears_the_entry_and_retires_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let retire = format!("retire {}", ids[0]);
    let sixth = take_with(&root, 5, &mut |step| {
        if step == retire {
            return Err(io::Error::other("stopped"));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(sixth.notes.len(), 1);
    // Still a complete backup at its own name, and recorded.
    assert_eq!(list(&root).unwrap().len(), 6);
    assert!(backups_dir(&root).join(RETIRING_FILE).is_file());
    let seventh = take(&root, 6);
    assert!(seventh.notes.is_empty(), "{:?}", seventh.notes);
    assert_eq!(seventh.pruned, [ids[0].clone(), ids[1].clone()]);
    assert_eq!(list(&root).unwrap().len(), 5);
    assert!(!backups_dir(&root).join(RETIRING_FILE).exists());
}

#[test]
fn an_unreadable_record_deletes_nothing_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    (0..5).for_each(|m| {
        take(&root, m);
    });
    let record = backups_dir(&root).join(RETIRING_FILE);
    fs::write(&record, b"not json").unwrap();
    let sixth = take(&root, 5);
    assert_eq!(sixth.notes.len(), 1, "{:?}", sixth.notes);
    assert!(sixth.notes[0].starts_with(&format!(
        "The launcher's list of old backups it is deleting ({}) can't be read",
        record.display()
    )));
    assert!(sixth.notes[0].ends_with("so no old backup was deleted."));
    assert_eq!(list(&root).unwrap().len(), 6);
    assert_eq!(fs::read(&record).unwrap(), b"not json");
}

#[test]
fn a_stop_before_any_step_of_a_prune_leaves_whole_backups_and_the_next_one_finishes() {
    for stop_at in 1..=12 {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
        let [empty, full] = lookalikes(&root, &ids[4]);
        let foreign = files_under(&full);
        let mut n = 0;
        let mut pruning = false;
        let _ = take_with(&root, 5, &mut |step| {
            pruning |= ["record", "retire", "check", "delete", "unrecord"]
                .iter()
                .any(|s| step.starts_with(s));
            if pruning {
                n += 1;
                if n == stop_at {
                    return Err(io::Error::other("stopped"));
                }
            }
            Ok(())
        });
        let context = format!("stop {stop_at}");
        // Every listed backup verifies (list only lists those), and five
        // or six are left.
        let listed = ids_of(&root);
        assert!((5..=6).contains(&listed.len()), "{context}: {listed:?}");
        for id in &ids[1..] {
            assert!(listed.contains(id), "{context}");
        }
        take(&root, 6);
        assert_eq!(ids_of(&root).len(), 5, "{context}");
        let names = entries(&backups_dir(&root)).unwrap();
        assert_eq!(names.len(), 7, "{context}: {names:?}");
        assert!(empty.is_dir(), "{context}");
        assert_eq!(files_under(&full), foreign, "{context}");
    }
}

/// Five backups at minutes 0 to 4 and both files changed since.
fn five_and_changed(root: &Path) -> Vec<String> {
    let ids: Vec<String> = (0..5).map(|m| take(root, m).id).collect();
    fs::write(
        game_dir(root).join("System/UnrealTournament.ini"),
        b"ut now",
    )
    .unwrap();
    fs::write(game_dir(root).join("System/User.ini"), b"user now").unwrap();
    ids
}

#[test]
fn the_oldest_of_five_put_back_with_a_backup_is_kept_and_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids = five_and_changed(&root);
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let done = guarded(&root, |g| restore(g, &ids[0], at(10), &kept, Some(&plan))).unwrap();
    let listed = list(&root).unwrap();
    let order: Vec<&str> = listed.iter().map(|b| b.id.as_str()).collect();
    let new = done.backup.clone().unwrap();
    assert_eq!(
        order,
        [ids[0].as_str(), new.as_str(), &ids[4], &ids[3], &ids[2]]
    );
    assert_eq!(done.pruned, [ids[1].clone()]);
    assert_eq!(listed[0].meta.restored_at, Some(at(10)));
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    // Its copies are as they were.
    assert_eq!(listed[0].files(), ["UnrealTournament.ini", "User.ini"]);
}

#[test]
fn the_oldest_of_five_put_back_without_a_backup_moves_first_and_all_five_stay() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids = five_and_changed(&root);
    let done = guarded(&root, |g| restore(g, &ids[0], at(10), &kept, None)).unwrap();
    assert!(done.pruned.is_empty());
    assert_eq!(
        ids_of(&root),
        [
            ids[0].clone(),
            ids[4].clone(),
            ids[3].clone(),
            ids[2].clone(),
            ids[1].clone()
        ]
    );
}

#[test]
fn a_restore_that_stops_part_way_still_marks_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids = five_and_changed(&root);
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let user = game_dir(&root).join("System/User.ini");
    let err = guarded(&root, |g| {
        restore_with(g, &ids[0], at(10), &kept, Some(&plan), &mut |step| {
            if step == "put back User.ini" {
                fs::write(&user, b"saved meanwhile")?;
            }
            Ok(())
        })
    })
    .unwrap_err();
    let BackupError::PartWay(stop) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(stop.pruned, [ids[1].clone()]);
    let listed = ids_of(&root);
    assert_eq!(listed.len(), 5);
    assert_eq!(listed[0], ids[0]);
}

#[test]
fn a_mark_that_fails_leaves_the_restore_done_with_a_note() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids = five_and_changed(&root);
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let done = guarded(&root, |g| {
        restore_with(g, &ids[0], at(10), &kept, Some(&plan), &mut |step| {
            if step == "mark" {
                return Err(io::Error::other("the disk is full"));
            }
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(done.restored, ["UnrealTournament.ini", "User.ini"]);
    assert_eq!(
        done.notes,
        ["The backup you put back couldn't be marked as used (the disk is full), so it may be deleted when the launcher removes old backups."]
    );
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 6);
    assert!(listed.iter().all(|b| b.meta.restored_at.is_none()));
}

#[test]
fn a_stop_between_the_last_write_and_the_mark_leaves_six_and_the_next_backup_prunes() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids = five_and_changed(&root);
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        guarded(&root, |g| {
            restore_with(g, &ids[0], at(10), &kept, Some(&plan), &mut |step| {
                if step == "mark" {
                    panic!("stopped");
                }
                Ok(())
            })
        })
    }));
    assert!(stopped.is_err());
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    assert_eq!(list(&root).unwrap().len(), 6);
    assert_eq!(entries(&backups_dir(&root)).unwrap().len(), 6);
    take(&root, 20);
    assert_eq!(list(&root).unwrap().len(), 5);
    assert_eq!(entries(&backups_dir(&root)).unwrap().len(), 5);
}

#[test]
fn a_backup_json_without_restored_at_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0);
    let text = fs::read_to_string(backups_dir(&root).join(&first.id).join(META_FILE)).unwrap();
    assert!(!text.contains("restored_at"));
    assert_eq!(list(&root).unwrap()[0].meta.restored_at, None);
}

#[test]
fn too_little_disk_space_refuses_before_anything_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let before = files_under(&root);
    let tight = |_: &Path| Some(512 * 1024);
    let plan = Plan {
        now: at(0),
        stamp: "20261220-000000",
        limit: &kept,
        free: &tight,
        keys: None,
    };
    let err = guarded(&root, |g| capture(g, Reason::Manual, &plan, &[])).unwrap_err();
    assert_eq!(
        err.to_string(),
        "There isn't enough free disk space for a settings backup (1.0 MB needed, 512 KB free), so nothing was changed."
    );
    assert_eq!(files_under(&root), before);
    assert!(!backups_dir(&root).exists());
}

/// PG's settings list for the installed build: `(file, section, key,
/// value)`, a repeated key once per line.
fn pg_list(settings: &[(SettingsFile, &str, &str, &str)]) -> Index {
    Index {
        known: settings
            .iter()
            .map(|(file, section, key, value)| crate::ut99::check::Known {
                file: *file,
                section: (*section).into(),
                key: (*key).into(),
                value: (*value).into(),
            })
            .collect(),
        ..Index::default()
    }
}

/// PG's list for the build the backups are made on: `Name`, which the
/// backup's file has, and `OldGone`, which it deliberately lacks.
fn older_list() -> Index {
    use SettingsFile::UnrealTournament;
    pg_list(&[
        (UnrealTournament, "URL", "Name", "PGPlayer"),
        (UnrealTournament, "URL", "OldGone", "1"),
    ])
}

/// PG's list for the build installed later: both of [`older_list`] (`Name`
/// with another value than the backup's), and new ones: a key in a section
/// the backup has, a new section with a repeated key, two for `User.ini`
/// (`HudMode`, which the backup has with another value), and one for
/// `InstaGibPlus.ini`, which the backup doesn't hold.
fn newer_list() -> Index {
    use SettingsFile::{InstaGibPlus, UnrealTournament, User};
    pg_list(&[
        (UnrealTournament, "URL", "Name", "PGPlayer"),
        (UnrealTournament, "URL", "OldGone", "1"),
        (UnrealTournament, "URL", "NewKey", "1"),
        (UnrealTournament, "Engine.Fresh", "Paths", "../A/*.u"),
        (UnrealTournament, "Engine.Fresh", "Paths", "../B/*.u"),
        (User, "Engine.HUD", "HudMode", "2"),
        (User, "engine.hud", "crosshair", "5"),
        (InstaGibPlus, "InstaGibPlus.Settings", "Hit", "1"),
    ])
}

/// The other builds the installed one can be, against a backup made on
/// `v469f-rc7` (64-bit): another tag, and the same tag in 32-bit.
fn other_builds() -> [BuildRecord; 2] {
    let mut x86 = record("v469f-rc7");
    x86.arch = Arch::WindowsX86;
    [record("v469f-rc8"), x86]
}

/// Changed files after a backup at minute 0 that recorded [`older_list`],
/// on the build `installed`.
fn changed_on(root: &Path, installed: &BuildRecord) -> Taken {
    changed_after(root, installed, Some(&Keys::of(&older_list())))
}

/// Changed files after a backup at minute 0 recording `keys`, on the build
/// `installed`.
fn changed_after(root: &Path, installed: &BuildRecord, keys: Option<&Keys>) -> Taken {
    let first = take_keyed(root, 0, keys);
    installed.save(&game_dir(root)).unwrap();
    let system = game_dir(root).join("System");
    fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
    fs::write(system.join("User.ini"), b"user now").unwrap();
    fs::write(system.join("InstaGibPlus.ini"), b"igp now").unwrap();
    first
}

#[test]
fn a_backup_with_no_record_of_its_build_s_settings_is_put_back_exactly_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = changed_after(&root, &record("v469f-rc8"), None);
    let pg = newer_list();
    let done = guarded(&root, |g| {
        restore_onto(
            g,
            &first.id,
            at(900),
            &kept,
            None,
            Some(&pg),
            None,
            &mut |_| Ok(()),
        )
    })
    .unwrap();
    assert_eq!(done.new_settings, NewSettings::NoRecord);
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    assert_eq!(read(&root, "InstaGibPlus.ini").unwrap(), b"igp now");
}

#[test]
fn a_backup_records_the_setting_names_of_pg_s_list_only_when_one_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let keys = Keys::of(&older_list());
    let with = take_keyed(&root, 0, Some(&keys));
    let without = take(&root, 1);
    let listed = list(&root).unwrap();
    let meta = |id: &str| listed.iter().find(|b| b.id == id).unwrap().meta.clone();
    assert_eq!(meta(&with.id).pg_keys, Some(keys.clone()));
    assert!(keys.has(SettingsFile::UnrealTournament, "url", "oldgone"));
    assert!(!keys.has(SettingsFile::User, "URL", "OldGone"));
    assert_eq!(meta(&without.id).pg_keys, None);
    // Names only: no value of the list is written.
    let json = fs::read_to_string(backups_dir(&root).join(&with.id).join(META_FILE)).unwrap();
    assert!(
        json.contains("OldGone") && !json.contains("PGPlayer"),
        "{json}"
    );
    // A backup without a record is written as earlier launchers wrote it.
    let json = fs::read_to_string(backups_dir(&root).join(&without.id).join(META_FILE)).unwrap();
    assert!(!json.contains("pg_keys"), "{json}");
}

#[test]
fn a_backup_of_another_build_is_put_back_with_pg_s_values_for_what_it_lacks() {
    for installed in other_builds() {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = changed_on(&root, &installed);
        let pg = newer_list();
        let done = guarded(&root, |g| {
            restore_onto(
                g,
                &first.id,
                at(900),
                &kept,
                None,
                Some(&pg),
                None,
                &mut |_| Ok(()),
            )
        })
        .unwrap();
        let context = format!("{} {:?}", installed.tag, installed.arch);
        assert_eq!(
            done.restored,
            ["UnrealTournament.ini", "User.ini"],
            "{context}"
        );
        assert!(done.removed.is_empty(), "{context}");
        assert_eq!(
            done.new_settings,
            NewSettings::Added(vec!["NewKey".into(), "Paths".into(), "crosshair".into()]),
            "{context}"
        );
        // The backup's bytes, each new setting added; `Name` keeps the
        // backup's value.
        assert_eq!(
            read(&root, "UnrealTournament.ini").unwrap(),
            concat!(
                "[URL]\r\nName=Player\r\nNewKey=1\r\n",
                "\r\n[Engine.Fresh]\r\nPaths=../A/*.u\r\nPaths=../B/*.u\r\n"
            )
            .as_bytes(),
            "{context}"
        );
        assert_eq!(
            read(&root, "User.ini").unwrap(),
            b"[Engine.HUD]\r\nHudMode=0\r\ncrosshair=5\r\n",
            "{context}"
        );
        // A setting both builds have stays absent: the backup lacked it.
        let ut = String::from_utf8(read(&root, "UnrealTournament.ini").unwrap()).unwrap();
        assert!(!ut.contains("OldGone"), "{context}");
        // A file the backup doesn't hold is left as it is.
        assert_eq!(
            read(&root, "InstaGibPlus.ini").unwrap(),
            b"igp now",
            "{context}"
        );
        // The backup itself is unchanged and listed with its build.
        let listed = list(&root).unwrap();
        assert_eq!(listed[0].id, first.id);
        assert_eq!(listed[0].files(), ["UnrealTournament.ini", "User.ini"]);
        assert!(!listed[0].same_build(&installed));
    }
}

#[test]
fn a_file_the_backup_lacks_stays_on_another_build_and_goes_on_the_same_one() {
    // Another build: left byte for byte, with PG's list or without.
    for pg in [Some(newer_list()), None] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = changed_on(&root, &record("v469f-rc8"));
        let done = guarded(&root, |g| {
            restore_onto(
                g,
                &first.id,
                at(900),
                &kept,
                None,
                pg.as_ref(),
                None,
                &mut |_| Ok(()),
            )
        })
        .unwrap();
        assert!(done.removed.is_empty());
        assert_eq!(read(&root, "InstaGibPlus.ini").unwrap(), b"igp now");
    }
    // The same build: removed, with PG's list too.
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = changed_on(&root, &record("v469f-rc7"));
    let pg = newer_list();
    let done = guarded(&root, |g| {
        restore_onto(
            g,
            &first.id,
            at(900),
            &kept,
            None,
            Some(&pg),
            None,
            &mut |_| Ok(()),
        )
    })
    .unwrap();
    assert_eq!(done.removed, ["InstaGibPlus.ini"]);
    assert_eq!(done.new_settings, NewSettings::SameBuild);
    assert_eq!(read(&root, "InstaGibPlus.ini"), None);
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
}

#[test]
fn without_pg_s_list_a_backup_of_another_build_is_put_back_exactly_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = changed_on(&root, &record("v469f-rc8"));
    let done = guarded(&root, |g| restore(g, &first.id, at(900), &kept, None)).unwrap();
    assert_eq!(done.new_settings, NewSettings::NoList);
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    // Already as in the backup: still says so.
    let again = guarded(&root, |g| restore(g, &first.id, at(901), &kept, None)).unwrap();
    assert!(again.already);
    assert_eq!(again.new_settings, NewSettings::NoList);
    // Once the list is at hand, Restore again adds what it has.
    let pg = newer_list();
    let plan = Plan {
        now: at(902),
        stamp: "20261220-000902",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let done = guarded(&root, |g| {
        restore_onto(
            g,
            &first.id,
            at(902),
            &kept,
            Some(&plan),
            Some(&pg),
            None,
            &mut |_| Ok(()),
        )
    })
    .unwrap();
    assert!(!done.already);
    assert_eq!(done.restored, ["UnrealTournament.ini", "User.ini"]);
    assert_eq!(
        done.new_settings,
        NewSettings::Added(vec!["NewKey".into(), "Paths".into(), "crosshair".into()])
    );
    // Then nothing is left to add.
    let again = guarded(&root, |g| {
        restore_onto(
            g,
            &first.id,
            at(903),
            &kept,
            None,
            Some(&pg),
            None,
            &mut |_| Ok(()),
        )
    })
    .unwrap();
    assert!(again.already);
    assert_eq!(again.new_settings, NewSettings::Added(Vec::new()));
}

#[test]
fn a_restore_onto_another_build_writes_each_file_once_and_stops_at_a_file_saved_meanwhile() {
    let pg = newer_list();
    // Each file is written once: one step before its one commit.
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = changed_on(&root, &record("v469f-rc8"));
    let mut steps = Vec::new();
    guarded(&root, |g| {
        restore_onto_with(
            g,
            &first.id,
            at(900),
            &kept,
            None,
            Some(&pg),
            None,
            &mut |_| Ok(()),
            &mut |step| {
                steps.push(step.to_string());
                Ok(())
            },
        )
    })
    .unwrap();
    assert_eq!(
        steps,
        ["put back UnrealTournament.ini", "put back User.ini", "mark"]
    );
    // A save between the composition and the commit refuses that file.
    for backup in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = changed_on(&root, &record("v469f-rc8"));
        let plan = Plan {
            now: at(1),
            stamp: "20261220-000001",
            limit: &kept,
            free: &room,
            keys: None,
        };
        let user = game_dir(&root).join("System/User.ini");
        let err = guarded(&root, |g| {
            restore_onto_with(
                g,
                &first.id,
                at(900),
                &kept,
                backup.then_some(&plan),
                Some(&pg),
                None,
                &mut |_| Ok(()),
                &mut |step| {
                    if step == "put back User.ini" {
                        fs::write(&user, b"saved meanwhile")?;
                    }
                    Ok(())
                },
            )
        })
        .unwrap_err();
        let BackupError::PartWay(stop) = &err else {
            panic!("{err:?}")
        };
        assert_eq!(stop.restored, ["UnrealTournament.ini"]);
        assert_eq!(stop.left, ["User.ini"]);
        assert_eq!(fs::read(&user).unwrap(), b"saved meanwhile");
        assert_eq!(read(&root, "InstaGibPlus.ini").unwrap(), b"igp now");
    }
}

#[cfg(unix)]
#[test]
fn a_backups_folder_that_is_a_link_is_refused_and_not_read_through() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, backups_dir(&root)).unwrap();
    assert!(list(&root).is_err());
    let plan = Plan {
        now: at(0),
        stamp: "20261220-000000",
        limit: &kept,
        free: &room,
        keys: None,
    };
    assert!(guarded(&root, |g| capture(g, Reason::Manual, &plan, &[])).is_err());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn old_import_snapshots_and_dated_copies_are_never_read_or_touched() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let game = game_dir(&root);
    fs::create_dir_all(game.join("LauncherImport/20261201-100000")).unwrap();
    fs::write(
        game.join("LauncherImport/20261201-100000/import.json"),
        b"{}",
    )
    .unwrap();
    fs::write(game.join("LauncherImport/latest.json"), b"{}").unwrap();
    fs::write(game.join("System/User.backup-20261201-100000.ini"), b"old").unwrap();
    let old = [
        files_under(&game.join("LauncherImport")),
        vec![(
            game.join("System/User.backup-20261201-100000.ini"),
            b"old".to_vec(),
        )],
    ];
    let first = take(&root, 0);
    fs::write(game.join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &first.id, at(900), &kept, None)).unwrap();
    assert_eq!(files_under(&game.join("LauncherImport")), old[0]);
    assert_eq!(
        fs::read(game.join("System/User.backup-20261201-100000.ini")).unwrap(),
        old[1][0].1
    );
    assert_eq!(list(&root).unwrap().len(), 1);
}

#[test]
fn a_restore_with_a_backup_gives_back_what_was_there_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids = five_and_changed(&root);
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let done = guarded(&root, |g| restore(g, &ids[0], at(10), &kept, Some(&plan))).unwrap();
    let plan = Plan {
        now: at(11),
        stamp: "20261220-000011",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let newest = done.backup.unwrap();
    guarded(&root, |g| restore(g, &newest, at(11), &kept, Some(&plan))).unwrap();
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), b"ut now");
    assert_eq!(read(&root, "User.ini").unwrap(), b"user now");
    assert_eq!(list(&root).unwrap().len(), 5);
}

#[test]
fn a_restore_refused_before_its_backup_is_complete_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    let before = files_under(&root);
    let tight = |_: &Path| Some(1);
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &tight,
        keys: None,
    };
    let err = guarded(&root, |g| restore(g, &ids[0], at(900), &kept, Some(&plan))).unwrap_err();
    assert!(matches!(err, BackupError::Space { .. }), "{err:?}");
    assert_eq!(files_under(&root), before, "nothing written anywhere");
    let listed: Vec<String> = list(&root).unwrap().into_iter().map(|b| b.id).collect();
    assert_eq!(listed.len(), 5);
    assert!(listed.contains(&ids[0]));
}

// ---- the backups folder beside the trees ------------------------------------------

/// Stage a build `tag` at `game.new` the way the launcher does, with its
/// own settings files; `clean` as a Clean reinstall marks it.
fn stage(root: &Path, tag: &str, clean: bool) {
    crate::ut99::switch::begin_staging(root).unwrap();
    let staged = crate::ut99::switch::staging_dir(root);
    fs::create_dir_all(staged.join("System")).unwrap();
    fs::write(staged.join("System/User.ini"), b"[fresh]\r\n").unwrap();
    let mut r = record(tag);
    r.clean_install = clean;
    r.save(&staged).unwrap();
}

fn switch_in(root: &Path) {
    guarded(root, crate::ut99::switch::switch).unwrap();
}

#[test]
fn backups_outlive_a_clean_reinstall_deleting_the_previous_build_and_build_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    for m in 0..2 {
        take(&root, m);
    }
    let base = backups_dir(&root);
    let before = files_under(&base);

    // Clean reinstall of the same build: listed, of this build, untouched.
    stage(&root, "v469f-rc7", true);
    switch_in(&root);
    assert_eq!(list(&root).unwrap().len(), 2);
    assert_eq!(files_under(&base), before);

    // Delete previous build.
    guarded(&root, crate::ut99::switch::discard_old).unwrap();
    assert!(!crate::ut99::switch::old_dir(&root).exists());
    assert_eq!(files_under(&base), before);
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|b| b.same_build(&record("v469f-rc7"))));

    // Update to another build: listed, of another build.
    stage(&root, "v469f-rc8", false);
    switch_in(&root);
    let installed = BuildRecord::load(&game_dir(&root)).unwrap();
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|b| !b.same_build(&installed)));

    // Restore previous build: of the installed build again.
    guarded(&root, crate::ut99::switch::revert).unwrap();
    let installed = BuildRecord::load(&game_dir(&root)).unwrap();
    assert_eq!(installed.tag, "v469f-rc7");
    assert!(list(&root)
        .unwrap()
        .iter()
        .all(|b| b.same_build(&installed)));
    assert_eq!(files_under(&base), before);
}

/// The game check reads the tree only: an unreadable `backups` beside it
/// changes nothing.
#[cfg(unix)]
#[test]
fn the_game_check_never_reads_the_backups() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    take(&root, 0);
    let game = game_dir(&root);
    let record = BuildRecord::load(&game).unwrap();
    let open = crate::ut99::tree::check_installed(&game, &record, None, |_, _| {}).unwrap();
    let base = backups_dir(&root);
    fs::set_permissions(&base, fs::Permissions::from_mode(0o000)).unwrap();
    let shut = crate::ut99::tree::check_installed(&game, &record, None, |_, _| {});
    fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
    let shut = shut.unwrap();
    assert_eq!(shut.checked, open.checked);
    assert_eq!(format!("{shut:?}"), format!("{open:?}"));
}

/// A `backups` that is a link to a folder holding a complete backup: it is
/// neither listed nor restored, and nothing is written there.
#[cfg(unix)]
#[test]
fn a_linked_backups_folder_with_a_backup_behind_it_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0);
    let elsewhere = dir.path().join("elsewhere");
    fs::rename(backups_dir(&root), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, backups_dir(&root)).unwrap();
    let outside = files_under(&elsewhere);
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    assert!(list(&root).is_err());
    let err = guarded(&root, |g| restore(g, &first.id, at(900), &kept, None)).unwrap_err();
    assert_eq!(err, BackupError::NotABackup);
    assert_eq!(read(&root, "User.ini").unwrap(), b"changed");
    assert_eq!(files_under(&elsewhere), outside);
}

#[test]
fn a_restore_to_what_the_files_already_hold_takes_no_backup_and_marks_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let system = files_under(&game_dir(&root).join("System"));
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let done = guarded(&root, |g| restore(g, &ids[0], at(10), &kept, Some(&plan))).unwrap();
    assert!(done.already);
    assert_eq!(done.backup, None);
    assert!(done.restored.is_empty() && done.removed.is_empty() && done.pruned.is_empty());
    assert_eq!(files_under(&game_dir(&root).join("System")), system);
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 5);
    assert_eq!(listed[0].id, ids[0]);
    assert_eq!(listed[0].meta.restored_at, Some(at(10)));
}

#[test]
fn a_restore_refused_at_its_first_write_keeps_its_backup_and_does_not_mark_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let user = game_dir(&root).join("System/User.ini");
    fs::write(&user, b"changed").unwrap();
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let err = guarded(&root, |g| {
        restore_with(g, &ids[0], at(10), &kept, Some(&plan), &mut |step| {
            if step == "put back User.ini" {
                fs::write(&user, b"saved meanwhile")?;
            }
            Ok(())
        })
    })
    .unwrap_err();
    let BackupError::PartWay(stop) = &err else {
        panic!("{err:?}")
    };
    assert!(stop.restored.is_empty());
    assert!(stop.pruned.is_empty());
    assert_eq!(fs::read(&user).unwrap(), b"saved meanwhile");
    // The safety backup is kept and newest; the source is still there,
    // never marked as put back.
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 6);
    assert_eq!(Some(&listed[0].id), stop.backup.as_ref());
    let source = listed.iter().find(|b| b.id == ids[0]).unwrap();
    assert_eq!(source.meta.restored_at, None);
}

/// A copy of the folder `from` at `to`: the same files, another folder.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let dest = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &dest);
        } else {
            fs::copy(&path, &dest).unwrap();
        }
    }
}

/// Five backups, then a sixth whose prune runs `at_step` when it reaches
/// the step `name`; returns the root, the five ids and the sixth's notes.
fn prune_with(
    dir: &Path,
    name: &dyn Fn(&str) -> String,
    at_step: &dyn Fn(&Path, &str),
) -> (PathBuf, Vec<String>, Vec<String>) {
    let root = install(dir);
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let wanted = name(&ids[0]);
    let base = backups_dir(&root);
    let sixth = take_with(&root, 5, &mut |step| {
        if step == wanted {
            at_step(&base, &ids[0]);
        }
        Ok(())
    })
    .unwrap();
    (root, ids, sixth.notes)
}

#[test]
fn a_backup_folder_swapped_in_after_the_record_is_not_retired() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    let (root, ids, notes) = prune_with(dir.path(), &|id| format!("retire {id}"), &|base, id| {
        fs::rename(base.join(id), &elsewhere).unwrap();
        copy_tree(&elsewhere, &base.join(id));
    });
    let base = backups_dir(&root);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("isn't the folder the launcher started deleting"),
        "{notes:?}"
    );
    // The folder put in its place is where it was, with all its files.
    assert_eq!(
        files_under(&base.join(&ids[0]))
            .into_iter()
            .map(|(p, b)| (p.strip_prefix(base.join(&ids[0])).unwrap().to_path_buf(), b))
            .collect::<Vec<_>>(),
        files_under(&elsewhere)
            .into_iter()
            .map(|(p, b)| (p.strip_prefix(&elsewhere).unwrap().to_path_buf(), b))
            .collect::<Vec<_>>()
    );
    assert!(!base.join(format!("{}.removing", ids[0])).exists());
    assert!(!base.join(RETIRING_FILE).exists());
}

#[test]
fn a_retirement_name_taken_at_the_rename_changes_neither_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (root, ids, notes) = prune_with(dir.path(), &|id| format!("retire {id}"), &|base, id| {
        fs::create_dir(base.join(format!("{id}.removing"))).unwrap()
    });
    let base = backups_dir(&root);
    assert_eq!(notes.len(), 1, "{notes:?}");
    let taken = base.join(format!("{}.removing", ids[0]));
    assert_eq!(
        fs::read_dir(&taken).unwrap().count(),
        0,
        "nothing merged into it"
    );
    assert!(
        ids_of(&root).contains(&ids[0]),
        "the backup is still complete"
    );
    assert!(!base.join(RETIRING_FILE).exists());
}

#[test]
fn a_retired_folder_swapped_before_its_deletion_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    let (root, ids, notes) = prune_with(dir.path(), &|id| format!("check {id}"), &|base, id| {
        let retired = base.join(format!("{id}.removing"));
        fs::rename(&retired, &elsewhere).unwrap();
        copy_tree(&elsewhere, &retired);
    });
    let retired = backups_dir(&root).join(format!("{}.removing", ids[0]));
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(
        files_under(&retired).len(),
        files_under(&elsewhere).len(),
        "nothing in it deleted"
    );
    assert_eq!(files_under(&retired).len(), 3);
    assert_eq!(list(&root).unwrap().len(), 5);
}

/// Restore the first of two backups, both files changed since, with
/// `injected` failing the write of `at` (a failure that is not a change).
fn restore_failing(
    backup: bool,
    file: &str,
) -> (
    PathBuf,
    tempfile::TempDir,
    String,
    Result<Restored, BackupError>,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0).id;
    fs::write(
        game_dir(&root).join("System/UnrealTournament.ini"),
        b"ut now",
    )
    .unwrap();
    fs::write(game_dir(&root).join("System/User.ini"), b"user now").unwrap();
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let wanted = format!("put back {file}");
    let done = guarded(&root, |g| {
        restore_with(
            g,
            &first,
            at(10),
            &kept,
            backup.then_some(&plan),
            &mut |step| {
                if step == wanted {
                    return Err(io::Error::other("the drive is full"));
                }
                Ok(())
            },
        )
    });
    (root, dir, first, done)
}

#[test]
fn any_failure_after_a_file_is_back_is_a_part_way_result_and_marks_the_backup() {
    for backup in [true, false] {
        let (root, _dir, first, done) = restore_failing(backup, "User.ini");
        let err = done.unwrap_err();
        assert_eq!(
            err.to_string(),
            "User.ini couldn't be put back (the drive is full). UnrealTournament.ini is back as it was. Click Restore again."
        );
        let BackupError::PartWay(stop) = &err else {
            panic!("{err:?}")
        };
        assert_eq!(stop.restored, ["UnrealTournament.ini"]);
        assert_eq!(stop.left, ["User.ini"]);
        assert_eq!(stop.backup.is_some(), backup);
        assert_eq!(stop.error.as_deref(), Some("the drive is full"));
        assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
        assert_eq!(read(&root, "User.ini").unwrap(), b"user now");
        let listed = list(&root).unwrap();
        assert_eq!(listed[0].id, first, "{backup}");
        assert_eq!(listed[0].meta.restored_at, Some(at(10)));
    }
}

#[test]
fn a_failure_at_the_first_write_changes_nothing() {
    let (root, _dir, first, done) = restore_failing(false, "UnrealTournament.ini");
    let err = done.unwrap_err();
    assert!(matches!(err, BackupError::Io(_)), "{err:?}");
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), b"ut now");
    assert_eq!(read(&root, "User.ini").unwrap(), b"user now");
    let listed = list(&root).unwrap();
    assert_eq!(listed[0].id, first);
    assert_eq!(listed[0].meta.restored_at, None);
}

/// A backup of `root` at minute `minutes` keeping `limit()`, `step` asked
/// before each change.
fn take_keeping(
    root: &Path,
    minutes: i64,
    limit: &dyn Fn() -> usize,
    step: &mut Step<'_>,
) -> Taken {
    let stamp = format!("20261220-{:06}", minutes);
    let plan = Plan {
        now: at(minutes),
        stamp: &stamp,
        limit,
        free: &room,
        keys: None,
    };
    guarded(root, |g| capture_with(g, Reason::Manual, &plan, &[], step)).unwrap()
}

#[test]
fn a_limit_of_twenty_keeps_twenty_and_removes_the_oldest_beyond() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let twenty = || 20;
    let ids: Vec<String> = (0..20)
        .map(|m| take_keeping(&root, m, &twenty, &mut |_| Ok(())).id)
        .collect();
    assert_eq!(ids_of(&root).len(), 20);
    let next = take_keeping(&root, 20, &twenty, &mut |_| Ok(()));
    assert_eq!(next.pruned, [ids[0].clone()]);
    assert_eq!(ids_of(&root).len(), 20);
}

#[test]
fn a_lower_limit_deletes_nothing_until_the_next_backup() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    // Lowered to 3: the five stay until a backup's retention pass.
    assert_eq!(ids_of(&root).len(), 5);
    let next = take_keeping(&root, 5, &|| 3, &mut |_| Ok(()));
    assert_eq!(
        next.pruned,
        [ids[0].clone(), ids[1].clone(), ids[2].clone()]
    );
    assert_eq!(ids_of(&root), [next.id, ids[4].clone(), ids[3].clone()]);
}

/// Three backups, then a fourth begun at `from` whose limit is set to `to`
/// once it starts writing; returns what it deleted.
fn limit_changed_during_a_backup(from: usize, to: usize) -> (Vec<String>, usize) {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    for m in 0..3 {
        take(&root, m);
    }
    let limit = std::cell::Cell::new(from);
    let read = || limit.get();
    let next = take_keeping(&root, 3, &read, &mut |_| {
        limit.set(to);
        Ok(())
    });
    (next.pruned, ids_of(&root).len())
}

#[test]
fn a_limit_raised_while_a_backup_is_made_decides_its_retention() {
    let (pruned, left) = limit_changed_during_a_backup(1, 20);
    assert!(pruned.is_empty());
    assert_eq!(left, 4);
}

#[test]
fn a_limit_lowered_while_a_backup_is_made_decides_its_retention() {
    let (pruned, left) = limit_changed_during_a_backup(20, 1);
    assert_eq!(pruned.len(), 3);
    assert_eq!(left, 1);
}

#[test]
fn a_limit_raised_between_two_deletions_stops_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    for m in 0..4 {
        take_keeping(&root, m, &|| 20, &mut |_| Ok(()));
    }
    // 1 when the first deletion is decided, 20 from then on.
    let asked = std::cell::Cell::new(0);
    let read = || {
        asked.set(asked.get() + 1);
        if asked.get() == 1 {
            1
        } else {
            20
        }
    };
    let next = take_keeping(&root, 4, &read, &mut |_| Ok(()));
    assert_eq!(next.pruned.len(), 1);
    assert_eq!(ids_of(&root).len(), 4);
}

#[test]
fn a_limit_raised_while_a_restore_runs_decides_its_retention() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids = five_and_changed(&root);
    let limit = std::cell::Cell::new(1);
    let read = || limit.get();
    let done = guarded(&root, |g| {
        restore_with(g, &ids[0], at(10), &read, None, &mut |_| {
            limit.set(20);
            Ok(())
        })
    })
    .unwrap();
    assert!(done.pruned.is_empty());
    assert_eq!(ids_of(&root).len(), 5);
}

#[test]
fn a_fill_after_a_switch_writes_each_file_once_and_stops_at_a_file_saved_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let old = Keys::of(&older_list());
    let pg = newer_list();
    let mut steps = Vec::new();
    let added = guarded(&root, |g| {
        fill_new_with(g, &pg, &old, &every_file(), &mut |step| {
            steps.push(step.to_string());
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(steps, ["fill UnrealTournament.ini", "fill User.ini"]);
    assert_eq!(added, ["NewKey", "Paths", "crosshair"]);
    // Again: nothing to add, nothing written.
    let again = guarded(&root, |g| fill_new(g, &pg, &old, &every_file())).unwrap();
    assert!(again.is_empty());
    // A save between the composition and the commit refuses that file.
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let user = game_dir(&root).join("System/User.ini");
    let err = guarded(&root, |g| {
        fill_new_with(g, &pg, &old, &every_file(), &mut |step| {
            if step == "fill User.ini" {
                fs::write(&user, b"saved meanwhile")?;
            }
            Ok(())
        })
    })
    .unwrap_err();
    assert!(matches!(err.error, BackupError::Io(_)), "{err:?}");
    // The file before it keeps what was added, and the result names it.
    assert_eq!(err.added, ["NewKey", "Paths"]);
    let ut = String::from_utf8(read(&root, "UnrealTournament.ini").unwrap()).unwrap();
    assert!(
        ut.contains("NewKey=1") && ut.contains("Paths=../A/*.u"),
        "{ut}"
    );
    assert_eq!(fs::read(&user).unwrap(), b"saved meanwhile");
}

/// Thirty different backups at minutes 0 to 29, kept with a limit of 30.
fn thirty(root: &Path) -> Vec<String> {
    let ut = game_dir(root).join("System/UnrealTournament.ini");
    (0..30)
        .map(|m| {
            fs::write(&ut, format!("[URL]\r\nName=P{m}\r\n")).unwrap();
            take_keeping(root, m, &|| 30, &mut |_| Ok(())).id
        })
        .collect()
}

#[test]
fn a_restore_without_a_backup_deletes_no_backup_and_the_next_backup_applies_the_limit() {
    // The saved limit is now 0, read as 20.
    let twenty = || 20;
    for case in ["full", "part way", "already"] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let ids = thirty(&root);
        let system = game_dir(&root).join("System");
        if case == "already" {
            fs::write(system.join("UnrealTournament.ini"), b"[URL]\r\nName=P0\r\n").unwrap();
        } else {
            fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
            fs::write(system.join("User.ini"), b"user now").unwrap();
        }
        let done = guarded(&root, |g| {
            restore_with(g, &ids[0], at(100), &twenty, None, &mut |step| {
                if case == "part way" && step == "put back User.ini" {
                    return Err(io::Error::other("the drive is full"));
                }
                Ok(())
            })
        });
        match case {
            "full" => assert_eq!(done.unwrap().pruned, Vec::<String>::new()),
            "part way" => {
                let Err(BackupError::PartWay(stop)) = done else {
                    panic!("{done:?}")
                };
                assert_eq!(stop.restored, ["UnrealTournament.ini"]);
                assert!(stop.pruned.is_empty());
            }
            _ => assert!(done.unwrap().already),
        }
        let listed = ids_of(&root);
        assert_eq!(listed.len(), 30, "{case}");
        assert_eq!(listed[0], ids[0], "{case}");
        // The next backup made reduces them to the limit.
        take_keeping(&root, 200, &twenty, &mut |_| Ok(()));
        assert_eq!(ids_of(&root).len(), 20, "{case}");
    }
}

#[test]
fn a_same_build_restore_names_the_files_it_would_remove_and_removes_them() {
    let rc7 = record("v469f-rc7");
    // A backup with no file at all.
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let system = game_dir(&root).join("System");
    fs::remove_file(system.join("UnrealTournament.ini")).unwrap();
    fs::remove_file(system.join("User.ini")).unwrap();
    let empty = take(&root, 0);
    fs::write(system.join("UnrealTournament.ini"), UT).unwrap();
    fs::write(system.join("User.ini"), USER).unwrap();
    fs::write(system.join("InstaGibPlus.ini"), b"").unwrap();
    let held = guarded(&root, read_now).unwrap();
    let listed = list(&root).unwrap();
    assert_eq!(
        listed[0].would_remove(&rc7, &held),
        ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"]
    );
    // On another build nothing is removed.
    for other in other_builds() {
        assert!(listed[0].would_remove(&other, &held).is_empty());
    }
    let done = guarded(&root, |g| restore(g, &empty.id, at(10), &kept, None)).unwrap();
    assert_eq!(
        done.removed,
        ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"]
    );
    assert!(done.restored.is_empty());
    assert!(files_under(&system).is_empty());

    // A backup holding an empty file, against an empty file it lacks.
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let system = game_dir(&root).join("System");
    fs::write(system.join("User.ini"), b"").unwrap();
    let zero = take(&root, 0);
    fs::write(system.join("User.ini"), b"x").unwrap();
    fs::write(system.join("InstaGibPlus.ini"), b"").unwrap();
    let held = guarded(&root, read_now).unwrap();
    let listed = list(&root).unwrap();
    assert_eq!(listed[0].would_remove(&rc7, &held), ["InstaGibPlus.ini"]);
    let done = guarded(&root, |g| restore(g, &zero.id, at(10), &kept, None)).unwrap();
    assert_eq!(done.restored, ["User.ini"]);
    assert_eq!(done.removed, ["InstaGibPlus.ini"]);
    assert_eq!(read(&root, "User.ini").unwrap(), b"");
    assert_eq!(read(&root, "InstaGibPlus.ini"), None);
}

#[test]
fn a_restore_onto_another_build_leaves_the_files_its_backup_lacks() {
    for installed in other_builds() {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let system = game_dir(&root).join("System");
        fs::remove_file(system.join("User.ini")).unwrap();
        let first = take(&root, 0);
        installed.save(&game_dir(&root)).unwrap();
        fs::write(system.join("User.ini"), b"").unwrap();
        fs::write(system.join("InstaGibPlus.ini"), b"igp").unwrap();
        let held = guarded(&root, read_now).unwrap();
        assert!(list(&root).unwrap()[0]
            .would_remove(&installed, &held)
            .is_empty());
        let done = guarded(&root, |g| restore(g, &first.id, at(10), &kept, None)).unwrap();
        assert!(done.removed.is_empty());
        assert_eq!(read(&root, "User.ini").unwrap(), b"");
        assert_eq!(read(&root, "InstaGibPlus.ini").unwrap(), b"igp");
    }
}

/// A restore without a backup of the backup at minute 0, after `before`
/// prepared the files; `UnrealTournament.ini` changed since, and `meanwhile`
/// runs right before it is put back.
fn restore_while(
    before: &dyn Fn(&Path),
    meanwhile: &dyn Fn(&Path),
) -> (tempfile::TempDir, PathBuf, Result<Restored, BackupError>) {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let system = game_dir(&root).join("System");
    before(&system);
    let first = take(&root, 0);
    fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
    let done = guarded(&root, |g| {
        restore_with(g, &first.id, at(10), &kept, None, &mut |step| {
            if step == "put back UnrealTournament.ini" {
                meanwhile(&system);
            }
            Ok(())
        })
    });
    (dir, root, done)
}

#[test]
fn a_file_that_needed_no_change_and_changed_meanwhile_stops_the_restore_there() {
    // Absent, then made.
    let (_dir, root, done) = restore_while(&|_| {}, &|system| {
        fs::write(system.join("InstaGibPlus.ini"), b"made").unwrap()
    });
    let Err(BackupError::PartWay(stop)) = &done else {
        panic!("{done:?}")
    };
    assert_eq!(stop.file, "InstaGibPlus.ini");
    assert_eq!(stop.restored, ["UnrealTournament.ini"]);
    assert_eq!(stop.error, None);
    assert_eq!(read(&root, "InstaGibPlus.ini").unwrap(), b"made");
    // Empty, then saved.
    let (_dir, root, done) = restore_while(
        &|system| fs::write(system.join("User.ini"), b"").unwrap(),
        &|system| fs::write(system.join("User.ini"), b"saved").unwrap(),
    );
    let Err(BackupError::PartWay(stop)) = &done else {
        panic!("{done:?}")
    };
    assert_eq!(stop.file, "User.ini");
    assert_eq!(stop.left, ["User.ini"]);
    assert_eq!(read(&root, "User.ini").unwrap(), b"saved");
}

#[test]
fn pg_s_values_are_promised_only_with_the_backup_s_record_and_the_installed_list() {
    let pg = newer_list();
    let rc8 = record("v469f-rc8");
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let keyed = changed_on(&root, &rc8);
    let plain = take(&root, 1);
    let listed = list(&root).unwrap();
    let of = |id: &str| listed.iter().find(|b| b.id == id).unwrap().clone();
    assert_eq!(
        of(&keyed.id).new_settings(&rc8, Some(&pg)),
        NewSettings::Added(vec!["NewKey".into(), "Paths".into(), "crosshair".into()])
    );
    assert_eq!(of(&keyed.id).new_settings(&rc8, None), NewSettings::NoList);
    assert_eq!(
        of(&keyed.id).new_settings(&record("v469f-rc7"), Some(&pg)),
        NewSettings::SameBuild
    );
    // Made on rc8 (installed by changed_on), restored onto rc7.
    let rc7 = record("v469f-rc7");
    assert_eq!(
        of(&plain.id).new_settings(&rc7, Some(&pg)),
        NewSettings::NoRecord
    );
    assert_eq!(
        of(&plain.id).new_settings(&rc7, None),
        NewSettings::NoRecord
    );
}

#[test]
fn a_backup_whose_copy_goes_before_it_is_complete_is_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let copy = backups_dir(&root).join("20261220-000000/System/User.ini");
    let err = take_with(&root, 0, &mut |step| {
        if step == "record" {
            fs::remove_file(&copy)?;
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "The settings backup wasn't complete when the launcher checked it, so nothing was changed. Try again."
    );
    assert!(list(&root).unwrap().is_empty());
    assert!(entries(&backups_dir(&root)).unwrap().is_empty());
    // A restore with a backup stops before writing anything.
    let first = take(&root, 1);
    let system = game_dir(&root).join("System");
    fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let copy = backups_dir(&root).join("20261220-000010/System/User.ini");
    let err = guarded(&root, |g| {
        restore_with(g, &first.id, at(10), &kept, Some(&plan), &mut |step| {
            if step == "record" {
                fs::remove_file(&copy)?;
            }
            Ok(())
        })
    })
    .unwrap_err();
    assert!(matches!(err, BackupError::Io(_)), "{err:?}");
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), b"ut now");
    assert_eq!(ids_of(&root), [first.id]);
}

#[test]
fn a_backup_json_saying_absent_with_a_size_or_digest_is_not_a_backup() {
    for (size, digest) in [(5, None), (0, Some(hex_digest(b"")))] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = take(&root, 0);
        let path = backups_dir(&root).join(&first.id).join(META_FILE);
        let mut meta: Meta = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(!meta.files[2].present);
        meta.files[2].size_bytes = size;
        meta.files[2].sha256 = digest;
        fs::write(&path, serde_json::to_vec_pretty(&meta).unwrap()).unwrap();
        assert!(list(&root).unwrap().is_empty(), "{size}");
    }
}

#[test]
fn a_deletion_record_whose_folder_can_t_be_looked_at_stays_and_the_next_backup_finishes_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let locked = format!("delete {} User.ini", ids[0]);
    take_with(&root, 5, &mut |step| {
        if step == locked {
            return Err(io::Error::other("the file is in use"));
        }
        Ok(())
    })
    .unwrap();
    let base = backups_dir(&root);
    let leftover = base.join(format!("{}.removing", ids[0]));
    assert!(leftover.is_dir());
    LOOKUP_FAILS.with(|on| on.set(true));
    let seventh = take(&root, 6);
    LOOKUP_FAILS.with(|on| on.set(false));
    assert!(
        seventh.notes.contains(&format!(
            "An old backup ({}) couldn't be deleted: it can't be looked at right now. The launcher tries again after the next backup.",
            ids[0]
        )),
        "{:?}",
        seventh.notes
    );
    assert!(leftover.is_dir());
    assert!(read_retiring(&base).unwrap().iter().any(|e| e.id == ids[0]));
    let eighth = take(&root, 7);
    assert!(eighth.notes.is_empty(), "{:?}", eighth.notes);
    assert!(!leftover.exists());
    assert!(!base.join(RETIRING_FILE).exists());
}

#[test]
fn the_caller_is_told_once_right_before_the_first_write_after_the_backup() {
    for backup in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = take(&root, 0);
        let system = game_dir(&root).join("System");
        fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
        fs::write(system.join("User.ini"), b"user now").unwrap();
        let plan = Plan {
            now: at(10),
            stamp: "20261220-000010",
            limit: &kept,
            free: &room,
            keys: None,
        };
        let events = std::cell::RefCell::new(Vec::new());
        let done = guarded(&root, |g| {
            restore_onto_with(
                g,
                &first.id,
                at(10),
                &kept,
                backup.then_some(&plan),
                None,
                None,
                &mut |taken| {
                    // The backup is complete by now.
                    if let Some(id) = taken {
                        assert!(ids_of(&root).contains(&id.to_string()));
                    }
                    events
                        .borrow_mut()
                        .push(format!("writing {}", taken.unwrap_or("-")));
                    Ok(())
                },
                &mut |step| {
                    if step.starts_with("put back") || step.starts_with("remove") {
                        events.borrow_mut().push(step.to_string());
                    }
                    Ok(())
                },
            )
        })
        .unwrap();
        let taken = done.backup.clone().unwrap_or_else(|| "-".into());
        assert_eq!(
            events.into_inner(),
            [
                format!("writing {taken}"),
                "put back UnrealTournament.ini".into(),
                "put back User.ini".into()
            ],
            "{backup}"
        );
        assert_eq!(done.backup.is_some(), backup);
    }
}

#[test]
fn the_caller_is_not_told_when_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0);
    let mut told = 0;
    let done = guarded(&root, |g| {
        restore_onto(g, &first.id, at(10), &kept, None, None, None, &mut |_| {
            told += 1;
            Ok(())
        })
    })
    .unwrap();
    assert!(done.already);
    assert_eq!(told, 0);
}

#[test]
fn a_caller_that_says_no_stops_the_restore_with_nothing_written() {
    for backup in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = take(&root, 0);
        let system = game_dir(&root).join("System");
        fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
        fs::write(system.join("InstaGibPlus.ini"), b"igp now").unwrap();
        let before = files_under(&system);
        let plan = Plan {
            now: at(10),
            stamp: "20261220-000010",
            limit: &kept,
            free: &room,
            keys: None,
        };
        let err = guarded(&root, |g| {
            restore_onto(
                g,
                &first.id,
                at(10),
                &kept,
                backup.then_some(&plan),
                None,
                None,
                &mut |_| Err("The step couldn't be noted.".into()),
            )
        })
        .unwrap_err();
        assert_eq!(err, BackupError::Io("The step couldn't be noted.".into()));
        assert_eq!(files_under(&system), before, "{backup}");
        // A backup taken first stays; the source is not marked.
        let listed = list(&root).unwrap();
        assert_eq!(listed.len(), if backup { 2 } else { 1 });
        let source = listed.iter().find(|b| b.id == first.id).unwrap();
        assert_eq!(source.meta.restored_at, None);
    }
}

/// A restore of `id` with a backup first, the player having been shown
/// `agreed` as the files it removes.
fn restore_agreed(root: &Path, id: &str, agreed: &[&str]) -> Result<Restored, BackupError> {
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    guarded(root, |g| {
        restore_onto(
            g,
            id,
            at(10),
            &kept,
            Some(&plan),
            None,
            Some(agreed),
            &mut |_| Ok(()),
        )
    })
}

#[test]
fn a_restore_whose_removals_changed_since_the_player_was_asked_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0);
    let system = game_dir(&root).join("System");
    fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
    let held = guarded(&root, read_now).unwrap();
    let shown = list(&root).unwrap()[0].would_remove(&record("v469f-rc7"), &held);
    assert!(shown.is_empty());
    // Made while the question was open.
    fs::write(system.join("InstaGibPlus.ini"), b"made").unwrap();
    let before = files_under(&system);
    let err = restore_agreed(&root, &first.id, &shown).unwrap_err();
    assert_eq!(
        err,
        BackupError::RemovalsChanged {
            now: vec!["InstaGibPlus.ini".into()]
        }
    );
    assert_eq!(
        err.to_string(),
        "Your settings files changed since the launcher asked, so nothing was restored. Click Restore again to see what it would delete now."
    );
    assert_eq!(files_under(&system), before);
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 1, "no backup taken");
    assert_eq!(listed[0].meta.restored_at, None);
    // Shown again, it goes ahead.
    let done = restore_agreed(&root, &first.id, &["InstaGibPlus.ini"]).unwrap();
    assert_eq!(done.removed, ["InstaGibPlus.ini"]);
    assert_eq!(read(&root, "InstaGibPlus.ini"), None);
}

#[test]
fn a_restore_refuses_when_a_file_shown_as_removed_went() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let system = game_dir(&root).join("System");
    fs::remove_file(system.join("User.ini")).unwrap();
    let first = take(&root, 0);
    fs::write(system.join("User.ini"), USER).unwrap();
    fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
    fs::remove_file(system.join("User.ini")).unwrap();
    let err = restore_agreed(&root, &first.id, &["User.ini"]).unwrap_err();
    assert_eq!(err, BackupError::RemovalsChanged { now: Vec::new() });
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), b"ut now");
    assert_eq!(list(&root).unwrap().len(), 1);
}

#[test]
fn a_restore_onto_another_build_shown_no_removals_goes_ahead_and_removes_nothing() {
    for installed in other_builds() {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = take(&root, 0);
        installed.save(&game_dir(&root)).unwrap();
        let system = game_dir(&root).join("System");
        fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
        fs::write(system.join("InstaGibPlus.ini"), b"igp").unwrap();
        let done = restore_agreed(&root, &first.id, &[]).unwrap();
        assert_eq!(done.restored, ["UnrealTournament.ini"]);
        assert!(done.removed.is_empty());
        assert_eq!(read(&root, "InstaGibPlus.ini").unwrap(), b"igp");
    }
}

#[test]
fn removals_are_agreed_backed_up_and_written_against_one_read() {
    // At the limit, a file made before the read: refused, no backup taken
    // or deleted.
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..KEPT as i64).map(|m| take(&root, m).id).collect();
    let system = game_dir(&root).join("System");
    fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
    fs::write(system.join("InstaGibPlus.ini"), b"made").unwrap();
    let before = files_under(&system);
    let err = restore_agreed(&root, &ids[0], &[]).unwrap_err();
    assert!(
        matches!(err, BackupError::RemovalsChanged { .. }),
        "{err:?}"
    );
    assert_eq!(ids_of(&root), ids.iter().rev().cloned().collect::<Vec<_>>());
    assert_eq!(files_under(&system), before);

    // At the limit, a file made right after the read: the backup holds the
    // files as read, and the restore stops at the new file, leaving it.
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..KEPT as i64).map(|m| take(&root, m).id).collect();
    let system = game_dir(&root).join("System");
    fs::write(system.join("UnrealTournament.ini"), b"ut now").unwrap();
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        limit: &kept,
        free: &room,
        keys: None,
    };
    let igp = system.join("InstaGibPlus.ini");
    let mut made = false;
    let err = guarded(&root, |g| {
        restore_onto_with(
            g,
            &ids[0],
            at(10),
            &kept,
            Some(&plan),
            None,
            Some(&[]),
            &mut |_| Ok(()),
            &mut |step| {
                if !made && step == "capture" {
                    made = true;
                    fs::write(&igp, b"made")?;
                }
                Ok(())
            },
        )
    })
    .unwrap_err();
    let BackupError::PartWay(stop) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(stop.file, "InstaGibPlus.ini");
    assert_eq!(stop.restored, ["UnrealTournament.ini"]);
    assert_eq!(stop.error, None);
    assert_eq!(fs::read(&igp).unwrap(), b"made");
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    // The safety backup is of the files as read: no InstaGibPlus.ini.
    let safety = load(&root, stop.backup.as_deref().unwrap()).unwrap();
    assert_eq!(safety.files(), ["UnrealTournament.ini", "User.ini"]);
    assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
}

fn locked_of(root: &Path, id: &str) -> bool {
    load(root, id).unwrap().meta.locked
}

#[test]
fn locked_backups_are_never_pruned_and_not_counted_toward_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let twenty = || 20;
    let ids: Vec<String> = (0..20)
        .map(|m| take_keeping(&root, m, &twenty, &mut |_| Ok(())).id)
        .collect();
    // The oldest one and two of the newest are locked.
    let locked = [ids[0].clone(), ids[18].clone(), ids[19].clone()];
    for id in &locked {
        set_locked(&root, id, true).unwrap();
    }
    for m in 20..23 {
        let taken = take_keeping(&root, m, &twenty, &mut |_| Ok(()));
        assert!(taken.pruned.is_empty(), "{:?}", taken.pruned);
    }
    assert_eq!(ids_of(&root).len(), 23);
    let next = take_keeping(&root, 23, &twenty, &mut |_| Ok(()));
    assert_eq!(next.pruned, [ids[1].clone()]);
    let left = ids_of(&root);
    assert_eq!(left.len(), 23);
    for id in &locked {
        assert!(left.contains(id) && locked_of(&root, id), "{id}");
    }
}

#[test]
fn a_lock_taken_after_the_candidates_were_chosen_keeps_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let (root, ids, notes) = prune_with(dir.path(), &|id| format!("record {id}"), &|base, id| {
        set_locked(base.parent().unwrap(), id, true).unwrap();
    });
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(ids_of(&root).len(), 6);
    assert!(locked_of(&root, &ids[0]));
    let base = backups_dir(&root);
    assert!(!base.join(RETIRING_FILE).exists());
    assert!(!base.join(format!("{}.removing", ids[0])).exists());
}

/// Five backups, then a sixth whose prune stops at the step `name` of the
/// oldest; returns the root and the five ids.
fn stopped_at(dir: &Path, name: &dyn Fn(&str) -> String) -> (PathBuf, Vec<String>) {
    let root = install(dir);
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let wanted = name(&ids[0]);
    take_with(&root, 5, &mut |step| {
        if step == wanted {
            return Err(io::Error::other("stopped"));
        }
        Ok(())
    })
    .unwrap();
    (root, ids)
}

#[test]
fn a_backup_whose_deletion_started_can_t_be_locked_and_its_deletion_finishes() {
    // Stopped after the rename: only `<id>.removing` is left.
    let dir = tempfile::tempdir().unwrap();
    let (root, ids) = stopped_at(dir.path(), &|id| format!("check {id}"));
    let base = backups_dir(&root);
    let before = files_under(&base);
    assert_eq!(set_locked(&root, &ids[0], true), Err(BackupError::Gone));
    assert_eq!(set_locked(&root, &ids[0], false), Err(BackupError::Gone));
    assert_eq!(files_under(&base), before);
    let seventh = take(&root, 6);
    assert!(seventh.notes.is_empty(), "{:?}", seventh.notes);
    assert!(!base.join(format!("{}.removing", ids[0])).exists());
    assert!(!ids_of(&root).contains(&ids[0]));

    // Stopped between the record and the rename: complete at its own name.
    let dir = tempfile::tempdir().unwrap();
    let (root, ids) = stopped_at(dir.path(), &|id| format!("retire {id}"));
    let base = backups_dir(&root);
    let before = files_under(&base);
    assert_eq!(set_locked(&root, &ids[0], true), Err(BackupError::Gone));
    assert_eq!(files_under(&base), before);
    assert!(!locked_of(&root, &ids[0]));
    let seventh = take(&root, 6);
    assert!(seventh.notes.is_empty(), "{:?}", seventh.notes);
    assert_eq!(seventh.pruned, [ids[0].clone(), ids[1].clone()]);
    assert!(!base.join(RETIRING_FILE).exists());

    // Gone, and not a backup.
    assert_eq!(
        set_locked(&root, "20261220-999999", true),
        Err(BackupError::Gone)
    );
    fs::create_dir(base.join("foreign")).unwrap();
    assert_eq!(
        set_locked(&root, "foreign", true),
        Err(BackupError::NotABackup)
    );
    assert_eq!(
        set_locked(&root, "../x", true),
        Err(BackupError::NotABackup)
    );
}

#[test]
fn a_lock_survives_a_restore_s_mark_and_a_mark_survives_a_lock() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0).id;
    let second = take(&root, 1).id;
    set_locked(&root, &first, true).unwrap();
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    let done = guarded(&root, |g| restore(g, &first, at(10), &kept, None)).unwrap();
    assert_eq!(done.restored, ["User.ini"]);
    let first_now = load(&root, &first).unwrap();
    assert!(first_now.meta.locked);
    assert_eq!(first_now.meta.restored_at, Some(at(10)));

    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &second, at(20), &kept, None)).unwrap();
    set_locked(&root, &second, true).unwrap();
    let second_now = load(&root, &second).unwrap();
    assert!(second_now.meta.locked);
    assert_eq!(second_now.meta.restored_at, Some(at(20)));
    set_locked(&root, &second, false).unwrap();
    let second_now = load(&root, &second).unwrap();
    assert!(!second_now.meta.locked);
    assert_eq!(second_now.meta.restored_at, Some(at(20)));
}

#[test]
fn locking_a_locked_or_unlocking_an_unlocked_backup_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let id = take(&root, 0).id;
    let base = backups_dir(&root);
    let before = files_under(&base);
    set_locked(&root, &id, false).unwrap();
    assert_eq!(files_under(&base), before);
    set_locked(&root, &id, true).unwrap();
    let locked = files_under(&base);
    set_locked(&root, &id, true).unwrap();
    assert_eq!(files_under(&base), locked);
}

#[test]
fn a_backup_json_without_locked_is_read_as_unlocked() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let id = take(&root, 0).id;
    let path = backups_dir(&root).join(&id).join(META_FILE);
    assert!(!fs::read_to_string(&path).unwrap().contains("locked"));
    assert!(!list(&root).unwrap()[0].meta.locked);
    set_locked(&root, &id, true).unwrap();
    assert!(fs::read_to_string(&path)
        .unwrap()
        .contains("\"locked\": true"));
    assert!(list(&root).unwrap()[0].meta.locked);
}

#[test]
fn a_lock_stopped_before_its_move_leaves_the_old_backup_json() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let id = take(&root, 0).id;
    let base = backups_dir(&root);
    let before = files_under(&base);
    let err = set_locked_with(&root, &id, true, &mut |_, _| {
        Err(io::Error::other("stopped"))
    })
    .unwrap_err();
    assert_eq!(err, BackupError::Io("stopped".into()));
    assert_eq!(files_under(&base), before);
    assert!(!list(&root).unwrap()[0].meta.locked);
}

/// Lock the only backup of a fresh install while its first try of the move
/// meets a transient lock, `meanwhile` run in that wait (given the
/// backups folder and the id); returns the root, the id, the result and
/// the tries made.
fn lock_while_waiting(
    dir: &Path,
    meanwhile: &dyn Fn(&Path, &str),
) -> (PathBuf, String, Result<(), BackupError>, usize) {
    let root = install(dir);
    let id = take(&root, 0).id;
    let base = backups_dir(&root);
    let mut tries = 0;
    let done = set_locked_with(&root, &id, true, &mut |from, to| {
        tries += 1;
        if tries == 1 {
            meanwhile(&base, &id);
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::rename(from, to)
    });
    (root, id, done, tries)
}

#[test]
fn a_backup_folder_swapped_while_a_lock_waits_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    let (root, id, done, tries) = lock_while_waiting(dir.path(), &|base, id| {
        fs::rename(base.join(id), &elsewhere).unwrap();
        copy_tree(&elsewhere, &base.join(id));
    });
    assert_eq!(done, Err(BackupError::Gone));
    assert_eq!(tries, 1);
    let base = backups_dir(&root);
    assert_eq!(
        fs::read(base.join(&id).join(META_FILE)).unwrap(),
        fs::read(elsewhere.join(META_FILE)).unwrap()
    );
    assert!(!locked_of(&root, &id));
    // The staged file is gone.
    assert_eq!(entries(&base).unwrap(), [id]);
}

#[test]
fn a_deletion_started_while_a_lock_waits_wins_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let before = std::cell::RefCell::new(Vec::new());
    let (root, id, done, tries) = lock_while_waiting(dir.path(), &|base, id| {
        let identity = crate::ut99::switch::readable_identity(&base.join(id)).unwrap();
        write_retiring(
            base,
            &[Retiring {
                id: id.to_string(),
                identity,
            }],
        )
        .unwrap();
        *before.borrow_mut() = fs::read(base.join(id).join(META_FILE)).unwrap();
    });
    assert_eq!(done, Err(BackupError::Gone));
    assert_eq!(tries, 1);
    let base = backups_dir(&root);
    assert_eq!(
        fs::read(base.join(&id).join(META_FILE)).unwrap(),
        *before.borrow()
    );
    let mut expected = vec![id, RETIRING_FILE.to_string()];
    expected.sort();
    assert_eq!(entries(&base).unwrap(), expected);
}

#[test]
fn a_backup_json_rewritten_while_a_lock_waits_is_not_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let compact = std::cell::RefCell::new(Vec::new());
    let (root, id, done, tries) = lock_while_waiting(dir.path(), &|base, id| {
        let path = base.join(id).join(META_FILE);
        let meta: Meta = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        *compact.borrow_mut() = serde_json::to_vec(&meta).unwrap();
        fs::write(&path, &*compact.borrow()).unwrap();
    });
    assert_eq!(done, Err(BackupError::NotABackup));
    assert_eq!(tries, 1);
    let base = backups_dir(&root);
    assert_eq!(
        fs::read(base.join(&id).join(META_FILE)).unwrap(),
        *compact.borrow()
    );
    assert_eq!(entries(&base).unwrap(), [id]);
}

#[test]
fn a_lock_that_meets_a_transient_lock_goes_in_on_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (root, id, done, tries) = lock_while_waiting(dir.path(), &|_, _| {});
    assert_eq!(done, Ok(()));
    assert_eq!(tries, 2);
    assert!(locked_of(&root, &id));
}

/// Every settings file, by name.
fn every_file() -> std::collections::BTreeSet<String> {
    ORDER.iter().map(|f| f.name().to_string()).collect()
}

#[test]
fn a_fill_writes_only_the_files_still_owed_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let old = Keys::of(&older_list());
    let pg = newer_list();
    let ut = game_dir(&root).join("System/UnrealTournament.ini");
    let before = fs::read(&ut).unwrap();
    let only = std::iter::once("User.ini".to_string()).collect();
    let mut steps = Vec::new();
    guarded(&root, |g| {
        fill_new_with(g, &pg, &old, &only, &mut |step| {
            steps.push(step.to_string());
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(steps, ["fill User.ini"]);
    assert_eq!(fs::read(&ut).unwrap(), before);
}

/// The pinned backups of `root`, newest used first.
fn pinned(root: &Path) -> Vec<String> {
    list(root)
        .unwrap()
        .into_iter()
        .filter(|b| b.is_pinned)
        .map(|b| b.id)
        .collect()
}

fn plan_at<'a>(stamp: &'a str, minutes: i64, limit: &'a dyn Fn() -> usize) -> Plan<'a> {
    Plan {
        now: at(minutes),
        stamp,
        limit,
        free: &room,
        keys: None,
    }
}

/// Overwrite of the backup `id` of `root` at minute `minutes`, keeping
/// `limit()`, `step` asked before each write.
fn overwrite_at(
    root: &Path,
    minutes: i64,
    id: &str,
    limit: &dyn Fn() -> usize,
    step: &mut Step<'_>,
) -> Result<Taken, BackupError> {
    let stamp = format!("20261220-{minutes:06}");
    guarded(root, |g| {
        overwrite_with(g, &plan_at(&stamp, minutes, limit), id, step)
    })
}

fn ok_step(_: &str) -> io::Result<()> {
    Ok(())
}

#[test]
fn the_newest_copy_of_a_line_is_pinned_when_locked_and_an_older_copy_never_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    assert!(pinned(&root).is_empty());
    set_name(&root, &a, Some("Sniper")).unwrap();
    assert!(pinned(&root).is_empty(), "a name doesn't pin");
    set_locked(&root, &a, true).unwrap();
    assert_eq!(pinned(&root), [a.as_str()]);
    let b = overwrite_at(&root, 1, &a, &kept, &mut ok_step).unwrap().id;
    assert_eq!(pinned(&root), [b.as_str()]);
    let copy = load(&root, &b).unwrap().meta;
    assert_eq!(copy.name.as_deref(), Some("Sniper"));
    assert!(copy.locked);
    // The older copy is unlocked by the overwrite, and can't be locked.
    assert!(!locked_of(&root, &a));
    assert_eq!(set_locked(&root, &a, false), Err(BackupError::OlderCopy));
    assert_eq!(set_locked(&root, &a, true), Err(BackupError::OlderCopy));
    // Only a pinned backup is overwritten.
    let c = take(&root, 2).id;
    assert_eq!(
        overwrite_at(&root, 3, &c, &kept, &mut ok_step).map(|t| t.id),
        Err(BackupError::NotPinned)
    );
    assert_eq!(
        overwrite_at(&root, 3, &a, &kept, &mut ok_step).map(|t| t.id),
        Err(BackupError::NotPinned)
    );
    assert_eq!(
        overwrite_at(&root, 3, "20261220-999999", &kept, &mut ok_step).map(|t| t.id),
        Err(BackupError::Gone)
    );
}

#[test]
fn a_pinned_backup_is_never_pruned_or_counted() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    set_locked(&root, &a, true).unwrap();
    for m in 1..8 {
        take(&root, m);
    }
    assert_eq!(pinned(&root), [a]);
    let others = list(&root).unwrap().iter().filter(|b| !b.is_pinned).count();
    assert_eq!(others, KEPT);
}

#[test]
fn a_stop_at_any_step_of_an_overwrite_before_its_record_leaves_the_old_copy_pinned() {
    let mut n = 1;
    loop {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let a = take(&root, 0).id;
        set_locked(&root, &a, true).unwrap();
        fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
        let mut seen = 0;
        let mut at_record = false;
        let done = overwrite_at(&root, 1, &a, &kept, &mut |step| {
            seen += 1;
            if seen == n {
                at_record = step == "record";
                return Err(io::Error::other("stopped"));
            }
            Ok(())
        });
        assert!(done.is_err(), "step {n}");
        assert_eq!(pinned(&root), [a.as_str()], "step {n}");
        assert_eq!(ids_of(&root), [a.as_str()], "step {n}");
        if at_record {
            break;
        }
        n += 1;
    }
}

#[test]
fn an_overwrite_at_a_limit_of_one_keeps_the_copy_it_replaced_until_the_next_backup() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let one = || 1;
    take_keeping(&root, 0, &one, &mut ok_step);
    let a = take_keeping(&root, 1, &one, &mut ok_step).id;
    set_locked(&root, &a, true).unwrap();
    // One ordinary backup, the limit: the replaced copy is one too many.
    take_keeping(&root, 2, &one, &mut ok_step);
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    let b = overwrite_at(&root, 3, &a, &one, &mut ok_step).unwrap();
    assert!(!b.pruned.contains(&a), "{:?}", b.pruned);
    // The replaced copy is restorable right after.
    let back = guarded(&root, |g| restore(g, &a, at(3), &one, None)).unwrap();
    assert_eq!(back.restored, ["User.ini"]);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    // It is an ordinary backup now: the next backup's retention deletes it.
    let next = take_keeping(&root, 4, &one, &mut ok_step);
    assert!(next.pruned.contains(&a), "{:?}", next.pruned);
    assert_eq!(pinned(&root), [b.id]);
}

#[test]
fn an_overwrite_at_a_limit_of_one_keeps_an_older_ordinary_backup_until_the_next_backup() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let one = || 1;
    let stamp = "20261220-000000";
    let a = guarded(&root, |g| {
        capture(
            g,
            Reason::Import {
                source: "elsewhere".into(),
            },
            &plan_at(stamp, 0, &one),
            &[],
        )
    })
    .unwrap()
    .id;
    fs::write(game_dir(&root).join("System/User.ini"), b"profile").unwrap();
    let b = profile_at(&root, 1, "Sniper", &one, &mut ok_step).unwrap();
    assert!(b.pruned.is_empty(), "{:?}", b.pruned);
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    let new = overwrite_at(&root, 2, &b.id, &one, &mut ok_step).unwrap();
    // Neither the ordinary backup nor the copy replaced goes in this pass.
    assert!(new.pruned.is_empty(), "{:?}", new.pruned);
    assert!(ids_of(&root).contains(&a) && ids_of(&root).contains(&b.id));
    assert_eq!(pinned(&root), [new.id.as_str()]);
    let back = guarded(&root, |g| restore(g, &a, at(3), &one, None)).unwrap();
    assert_eq!(back.restored, ["User.ini"]);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    let back = guarded(&root, |g| restore(g, &b.id, at(4), &one, None)).unwrap();
    assert_eq!(back.restored, ["User.ini"]);
    assert_eq!(read(&root, "User.ini").unwrap(), b"profile");
    // The next backup counts both again and keeps one.
    let next = take_keeping(&root, 5, &one, &mut ok_step);
    let mut pruned = next.pruned.clone();
    pruned.sort();
    let mut both = vec![a, b.id];
    both.sort();
    assert_eq!(pruned, both);
    assert_eq!(pinned(&root), [new.id.as_str()]);
    assert_eq!(ids_of(&root), [next.id, new.id]);
}

/// Named lines of `root`, one per name, each overwritten once with settings
/// of its own, then unlocked: the original and the newer copy of each, in
/// the order of `names`. Minutes 0 up to 4 per line are used.
fn unlocked_lines(root: &Path, names: &[&str]) -> Vec<(String, String)> {
    let mut lines = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let m = i64::try_from(n).unwrap() * 4;
        let user = game_dir(root).join("System/User.ini");
        fs::write(&user, format!("{name}0")).unwrap();
        let first = profile_at(root, m, name, &kept, &mut ok_step).unwrap().id;
        fs::write(&user, format!("{name}1")).unwrap();
        let second = overwrite_at(root, m + 1, &first, &kept, &mut ok_step)
            .unwrap()
            .id;
        set_locked(root, &second, false).unwrap();
        lines.push((first, second));
    }
    assert!(pinned(root).is_empty());
    lines
}

/// Each original of `lines` restored without a backup, in that order, from
/// minute `from`.
fn restore_originals(root: &Path, lines: &[(String, String)], from: i64) {
    for (n, (first, _)) in lines.iter().enumerate() {
        let m = from + i64::try_from(n).unwrap();
        guarded(root, |g| restore(g, first, at(m), &kept, None)).unwrap();
    }
}

#[test]
fn the_slot_an_older_copy_leaves_takes_the_newest_copy_of_its_own_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let lines = unlocked_lines(&root, &["A", "B"]);
    let [(a0, a1), (b0, b1)] = [lines[0].clone(), lines[1].clone()];
    restore_originals(&root, &lines, 20);
    let two = || 2;
    let c = take_keeping(&root, 30, &two, &mut ok_step);
    // Used last first: C, B0, A0, B1, A1.
    assert_eq!(c.pruned, [a0, b0, a1]);
    assert_eq!(ids_of(&root), [c.id, b1]);
    assert!(pinned(&root).is_empty());
}

#[test]
fn each_line_s_vacated_slot_takes_only_that_line_s_newest_copy() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let lines = unlocked_lines(&root, &["A", "B", "D"]);
    restore_originals(&root, &lines, 20);
    let two = || 2;
    let c = take_keeping(&root, 30, &two, &mut ok_step);
    // Used last first: C, D0, B0, A0, D1, B1, A1. D's copies were used
    // after B's and B's after A's, so A goes, then B, and D's newest stays.
    assert_eq!(ids_of(&root), [c.id.clone(), lines[2].1.clone()]);
    let mut pruned = c.pruned.clone();
    pruned.sort();
    let mut gone = vec![
        lines[0].0.clone(),
        lines[0].1.clone(),
        lines[1].0.clone(),
        lines[1].1.clone(),
        lines[2].0.clone(),
    ];
    gone.sort();
    assert_eq!(pruned, gone);
    // A line loses its newest copy only after its older one.
    for (first, second) in &lines[..2] {
        let place = |id: &String| c.pruned.iter().position(|p| p == id).unwrap();
        assert!(place(first) < place(second), "{:?}", c.pruned);
    }
    assert!(pinned(&root).is_empty());
}

#[test]
fn restoring_an_older_copy_never_pins_it_and_unlocking_the_newest_pins_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    set_locked(&root, &a, true).unwrap();
    let b = overwrite_at(&root, 1, &a, &kept, &mut ok_step).unwrap().id;
    // Restoring the old copy makes it the most recently used, not the newest.
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &a, at(10), &kept, None)).unwrap();
    assert_eq!(ids_of(&root)[0], a, "listed first, as used last");
    assert_eq!(pinned(&root), [b.as_str()]);
    // Retention keeps the pinned copy and counts the old one.
    for m in 20..27 {
        take(&root, m);
        assert!(ids_of(&root).contains(&b), "minute {m}");
        let others = list(&root).unwrap().iter().filter(|x| !x.is_pinned).count();
        assert!(others <= KEPT, "minute {m}");
    }
    let others = list(&root).unwrap();
    assert_eq!(others.iter().filter(|x| !x.is_pinned).count(), KEPT);
    // Unlocked, nothing of that line is pinned, and stays so read again.
    set_locked(&root, &b, false).unwrap();
    assert!(pinned(&root).is_empty());
    assert!(pinned(&root).is_empty());
}

#[test]
fn a_name_a_lock_and_a_mark_survive_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let id = take(&root, 0).id;
    let other = take(&root, 1).id;
    set_name(&root, &other, Some("x")).unwrap();
    assert!(!locked_of(&root, &other), "a name doesn't lock");
    set_name(&root, &id, Some("  Sniper  ")).unwrap();
    set_locked(&root, &id, true).unwrap();
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &id, at(10), &kept, None)).unwrap();
    let marked = load(&root, &id).unwrap().meta;
    assert_eq!(marked.restored_at, Some(at(10)));
    assert_eq!(marked.name.as_deref(), Some("Sniper"));
    assert!(marked.locked);
    set_name(&root, &id, Some("iCTF")).unwrap();
    let renamed = load(&root, &id).unwrap().meta;
    assert_eq!(renamed.name.as_deref(), Some("iCTF"));
    assert!(renamed.locked);
    assert_eq!(renamed.restored_at, Some(at(10)));
    set_locked(&root, &id, false).unwrap();
    assert_eq!(load(&root, &id).unwrap().meta.name.as_deref(), Some("iCTF"));
    // Duplicates are allowed; an empty name takes the name away.
    set_name(&root, &other, Some("iCTF")).unwrap();
    set_name(&root, &id, Some("   ")).unwrap();
    assert_eq!(load(&root, &id).unwrap().meta.name, None);
    assert_eq!(load(&root, &id).unwrap().meta.restored_at, Some(at(10)));
}

#[test]
fn a_bad_name_is_refused_with_nothing_written() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let id = take(&root, 0).id;
    let base = backups_dir(&root);
    let before = files_under(&base);
    let long = "é".repeat(41);
    for bad in [
        long.as_str(),
        "a\nb",
        "a\rb",
        "tab\there",
        "a\u{2028}b",
        "nul\0",
    ] {
        assert_eq!(
            set_name(&root, &id, Some(bad)),
            Err(BackupError::BadName),
            "{bad:?}"
        );
        assert_eq!(files_under(&base), before, "{bad:?}");
    }
    assert_eq!(
        set_name(&root, "20261220-999999", Some(&long)),
        Err(BackupError::BadName)
    );
    // Characters are counted, not bytes; anything else is kept as typed,
    // and nothing is named after it.
    let forty = "é".repeat(40);
    set_name(&root, &id, Some(&forty)).unwrap();
    assert_eq!(load(&root, &id).unwrap().meta.name, Some(forty));
    set_name(&root, &id, Some("<b>\"x\" & 'y'</b> ../..\\a")).unwrap();
    assert_eq!(
        load(&root, &id).unwrap().meta.name.as_deref(),
        Some("<b>\"x\" & 'y'</b> ../..\\a")
    );
    assert_eq!(entries(&base).unwrap(), [id]);
}

#[test]
fn a_name_on_a_backup_gone_or_being_deleted_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (root, ids) = stopped_at(dir.path(), &|id| format!("retire {id}"));
    let base = backups_dir(&root);
    let before = files_under(&base);
    assert_eq!(
        set_name(&root, &ids[0], Some("Sniper")),
        Err(BackupError::Gone)
    );
    assert_eq!(
        set_name(&root, "20261220-999999", Some("Sniper")),
        Err(BackupError::Gone)
    );
    assert_eq!(files_under(&base), before);
}

#[test]
fn a_backup_json_of_an_earlier_launcher_reads_unnamed_unlocked_and_of_its_own_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let id = take(&root, 0).id;
    let path = backups_dir(&root).join(&id).join(META_FILE);
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(json.get("line").is_some(), "every capture writes its line");
    assert!(json.get("name").is_none() && json.get("locked").is_none());
    json.as_object_mut().unwrap().remove("line");
    fs::write(&path, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].is_pinned && !listed[0].meta.locked);
    assert_eq!(listed[0].meta.name, None);
    assert_eq!(listed[0].line(), id);
    set_locked(&root, &id, true).unwrap();
    assert_eq!(pinned(&root), [id.as_str()]);
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(json.get("line").is_none());
}

#[test]
fn every_capture_starts_a_line_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    take(&root, 0);
    take(&root, 1);
    let lines: std::collections::BTreeSet<String> = list(&root)
        .unwrap()
        .iter()
        .map(|b| b.line().to_string())
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|l| l.len() == 32));
}

/// Lock A, Overwrite it (B), restore A, unlock B, then backups until the
/// line is gone: nothing of it is pinned at any point after the unlock, and
/// A never is. `fail` names a step of the Overwrite that fails.
fn overwritten_then_unlocked(fail: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    set_locked(&root, &a, true).unwrap();
    let b = overwrite_at(&root, 1, &a, &kept, &mut |step| {
        if step == fail {
            return Err(io::Error::other("stopped"));
        }
        Ok(())
    })
    .unwrap()
    .id;
    assert_eq!(pinned(&root), [b.as_str()], "{fail}");
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &a, at(10), &kept, None)).unwrap();
    assert_eq!(pinned(&root), [b.as_str()], "{fail}");
    set_locked(&root, &b, false).unwrap();
    assert!(pinned(&root).is_empty(), "{fail}");
    for m in 20..40 {
        take(&root, m);
        assert!(pinned(&root).is_empty(), "{fail}: minute {m}");
        let ids = ids_of(&root);
        // The newest copy never goes before the older one.
        assert!(!ids.contains(&a) || ids.contains(&b), "{fail}: minute {m}");
    }
    assert!(!ids_of(&root).contains(&a) && !ids_of(&root).contains(&b));
}

#[test]
fn an_unlocked_line_is_never_pinned_again_as_its_copies_go() {
    overwritten_then_unlocked("");
}

#[test]
fn without_the_overwrite_s_unlock_of_the_old_copy_retention_still_never_pins_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    set_locked(&root, &a, true).unwrap();
    let unlock = format!("unlock {a}");
    let b = overwrite_at(&root, 1, &a, &kept, &mut |step| {
        if step == unlock {
            return Err(io::Error::other("stopped"));
        }
        Ok(())
    })
    .unwrap()
    .id;
    // Stopped between the capture and the unlock of the old copy: exactly
    // one copy, the new one, is pinned, the old one still says locked.
    assert_eq!(pinned(&root), [b.as_str()]);
    assert!(locked_of(&root, &a));
    // Unlock of the head can't be used here (it unlocks the old copy too);
    // write the head's own lock away as an earlier launcher would have.
    let path = backups_dir(&root).join(&b).join(META_FILE);
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("locked");
    fs::write(&path, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    assert!(pinned(&root).is_empty());
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &a, at(10), &kept, None)).unwrap();
    for m in 20..40 {
        take(&root, m);
        assert!(pinned(&root).is_empty(), "minute {m}");
        let ids = ids_of(&root);
        assert!(!ids.contains(&a) || ids.contains(&b), "minute {m}");
    }
}

#[test]
fn unlock_of_the_newest_copy_unlocks_the_older_ones_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    set_locked(&root, &a, true).unwrap();
    let unlock = format!("unlock {a}");
    let b = overwrite_at(&root, 1, &a, &kept, &mut |step| {
        if step == unlock {
            return Err(io::Error::other("stopped"));
        }
        Ok(())
    })
    .unwrap()
    .id;
    assert!(locked_of(&root, &a));
    // A stop at the newest copy's own write leaves it pinned, the older one
    // already unlocked.
    let mut tries = 0;
    let err = set_locked_with(&root, &b, false, &mut |from, to| {
        tries += 1;
        if tries == 2 {
            return Err(io::Error::other("stopped"));
        }
        fs::rename(from, to)
    });
    assert_eq!(err, Err(BackupError::Io("stopped".into())));
    assert!(!locked_of(&root, &a));
    assert_eq!(pinned(&root), [b.as_str()]);
    set_locked(&root, &b, false).unwrap();
    assert!(pinned(&root).is_empty());
}

#[test]
fn an_overwrite_unlocks_the_copy_it_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    set_locked(&root, &a, true).unwrap();
    let b = overwrite_at(&root, 1, &a, &kept, &mut ok_step).unwrap().id;
    assert!(!locked_of(&root, &a));
    assert_eq!(pinned(&root), [b]);
}

#[test]
fn an_overwrite_made_with_the_clock_set_back_is_still_the_pinned_copy() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 10).id;
    set_locked(&root, &a, true).unwrap();
    // Made at minute 5, before its source.
    let b = overwrite_at(&root, 5, &a, &kept, &mut ok_step).unwrap().id;
    assert_eq!(pinned(&root), [b.as_str()]);
    assert!(!locked_of(&root, &a));
    assert_eq!(load(&root, &b).unwrap().meta.rev, 1);
    // Restore the old copy, unlock the new one, back up until the line is
    // gone: nothing of it is ever pinned again.
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &a, at(11), &kept, None)).unwrap();
    assert_eq!(pinned(&root), [b.as_str()]);
    set_locked(&root, &b, false).unwrap();
    for m in 20..40 {
        take(&root, m);
        assert!(pinned(&root).is_empty(), "minute {m}");
        let ids = ids_of(&root);
        assert!(!ids.contains(&a) || ids.contains(&b), "minute {m}");
    }
}

#[test]
fn two_overwrites_in_the_same_second_pin_the_second() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    set_locked(&root, &a, true).unwrap();
    let b = overwrite_at(&root, 1, &a, &kept, &mut ok_step).unwrap().id;
    let c = overwrite_at(&root, 1, &b, &kept, &mut ok_step).unwrap().id;
    assert_ne!(b, c);
    assert_eq!(pinned(&root), [c.as_str()]);
    assert_eq!(load(&root, &c).unwrap().meta.rev, 2);
    assert!(!locked_of(&root, &a) && !locked_of(&root, &b));
}

#[test]
fn a_new_line_writes_no_revision_and_one_without_reads_as_zero() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let id = take(&root, 0).id;
    let path = backups_dir(&root).join(&id).join(META_FILE);
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(json.get("rev").is_none());
    assert_eq!(load(&root, &id).unwrap().meta.rev, 0);
}

/// A named, pinned backup of `root` at minute `minutes`, keeping `limit()`,
/// `step` asked before each write.
fn profile_at(
    root: &Path,
    minutes: i64,
    name: &str,
    limit: &dyn Fn() -> usize,
    step: &mut Step<'_>,
) -> Result<Taken, BackupError> {
    let stamp = format!("20261220-{minutes:06}");
    guarded(root, |g| {
        capture_profile_with(g, &plan_at(&stamp, minutes, limit), name, step)
    })
}

#[test]
fn a_profile_is_saved_named_and_pinned_in_its_one_record() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let a = take(&root, 0).id;
    let mut steps = Vec::new();
    let p = profile_at(&root, 1, "  Sniper  ", &kept, &mut |s| {
        steps.push(s.to_string());
        Ok(())
    })
    .unwrap();
    // backup.json is written once, after the copies: never unlocked first.
    assert_eq!(steps.iter().filter(|s| s.as_str() == "record").count(), 1);
    let meta = load(&root, &p.id).unwrap().meta;
    assert_eq!(meta.name.as_deref(), Some("Sniper"));
    assert!(meta.locked);
    assert_eq!(meta.rev, 0);
    assert_eq!(meta.reason, Reason::Manual);
    assert_ne!(meta.line.as_deref(), Some(load(&root, &a).unwrap().line()));
    assert_eq!(pinned(&root), [p.id.as_str()]);
    assert!(!locked_of(&root, &a));
    // Two profiles of the same name are two lines, both pinned.
    let q = profile_at(&root, 2, "Sniper", &kept, &mut ok_step).unwrap();
    let mut both = pinned(&root);
    both.sort();
    assert_eq!(both, [p.id.clone(), q.id]);
}

#[test]
fn a_profile_name_is_checked_as_a_rename_is_and_must_not_be_blank() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let long = "x".repeat(NAME_CHARS + 1);
    for bad in ["", "   ", "a\nb", "a\u{2028}b", long.as_str()] {
        let mut wrote = false;
        let done = profile_at(&root, 0, bad, &kept, &mut |_| {
            wrote = true;
            Ok(())
        });
        assert_eq!(done.map(|t| t.id), Err(BackupError::BadName), "{bad:?}");
        assert!(!wrote, "{bad:?}");
        assert!(ids_of(&root).is_empty(), "{bad:?}");
    }
    let most = "y".repeat(NAME_CHARS);
    assert!(profile_at(&root, 1, &most, &kept, &mut ok_step).is_ok());
}

#[test]
fn a_stop_at_any_step_of_a_profile_before_its_record_leaves_nothing() {
    let mut n = 1;
    loop {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let a = take(&root, 0).id;
        let mut seen = 0;
        let mut at_record = false;
        let done = profile_at(&root, 1, "Sniper", &kept, &mut |step| {
            seen += 1;
            if seen == n {
                at_record = step == "record";
                return Err(io::Error::other("stopped"));
            }
            Ok(())
        });
        assert!(done.is_err(), "step {n}");
        assert!(pinned(&root).is_empty(), "step {n}");
        assert_eq!(ids_of(&root), [a.as_str()], "step {n}");
        if at_record {
            break;
        }
        n += 1;
    }
}

#[test]
fn a_profile_prunes_no_backup_and_is_never_pruned_or_counted() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..KEPT as i64).map(|m| take(&root, m).id).collect();
    let p = profile_at(&root, 10, "Sniper", &kept, &mut ok_step).unwrap();
    assert!(p.pruned.is_empty(), "{:?}", p.pruned);
    for id in &ids {
        assert!(ids_of(&root).contains(id), "{id}");
    }
    for m in 20..28 {
        take(&root, m);
    }
    assert_eq!(pinned(&root), [p.id.as_str()]);
    let others = list(&root).unwrap().iter().filter(|b| !b.is_pinned).count();
    assert_eq!(others, KEPT);
}
