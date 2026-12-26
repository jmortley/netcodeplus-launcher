# UT99 tab: one write boundary for the live game folder

Reference for how the UT99 tab changes the live game folder (`<root>/game`):
every change runs behind one synchronous boundary and goes through a small
set of commit primitives; every read of a file in the game folder refuses a
link before it reads. `H/` = `crates/host/src/ut99/`, `A/` =
`src-tauri/src/ut99/`.

## 1. Types (host crate, `crates/host/src/ut99/boundary.rs`)

```rust
pub trait SlotHeld {}                                   // the app's install slot implements it
pub trait GameProbe { fn running_in(&self, root: &Path) -> bool; }
impl<F: Fn(&Path) -> bool> GameProbe for F {}           // the app's process check, tests' fakes

pub enum Ownership { Installed, Root }                  // owner::installed | owner::check flavour
pub enum Refused { GameRunning, NotOurs(NotOurs) }

pub struct Door<'a> { root, slot: &'a dyn SlotHeld, probe: &'a dyn GameProbe, ownership }
impl Door<'_> { pub fn new(..) -> Self; pub fn enter<T>(&self, work: impl FnOnce(&Closed<'_>) -> T) -> Result<T, Refused> }
pub fn with_closed_owned_game<T>(root, slot, probe, ownership, work) -> Result<T, Refused>

pub struct Closed<'a> { door: &'a Door<'a>, owned: Owned, _local: PhantomData<*const ()>,
                        _brand: PhantomData<fn(&'a ()) -> &'a ()> }      // invariant in 'a
impl<'a> Closed<'a> {
    root(); game(); record(); recheck() -> Result<(), Refused>;
    file(rel) -> io::Result<Dest<'a>>;    folder(rel) -> io::Result<Dest<'a>>;   // in <root>/game
    in_root(rel) -> io::Result<Dest<'a>>;                                        // in <root> (kept/)
    pub(crate) file_at(&Path) / folder_at(&Path) -> io::Result<Dest<'a>>;        // a path of this guard's game only
}
pub struct Dest<'a> { path: PathBuf, _brand: PhantomData<fn(&'a ()) -> &'a ()>, _local: PhantomData<*const ()> }
impl Dest<'_> { path() -> &Path; pub(crate) into_path() -> PathBuf }
```

- `enter` checks, in this order and with nothing in between: ownership
  (`owner::installed` for `Installed`; `owner::check` accepting Installed,
  Switching or Prepared for `Root`), which also refuses a root or tree that is
  a link or junction; then the probe. A `Root` that is only Prepared (a fresh
  install: no game of ours was ever there) skips the probe. Then it runs `work` with `&Closed`.
- The guard is a borrow that cannot leave the closure: `work` is
  `for<'r> FnOnce(&'r Closed<'_>) -> T` and `T` can't name `'r`; `Closed` is
  `!Send + !Sync` (`PhantomData<*const ()>`), so `&Closed` can't go to another
  thread; `work` is synchronous, so the guard can't be held across an
  `.await` of the caller. `Closed` has private fields and no constructor
  outside `enter` (a `#[cfg(test)]` one inside the crate only). Proved by
  `compile_fail` doctests on `with_closed_owned_game`.
- `Closed::recheck` asks ownership and the probe again: for the class C swap,
  right before its first rename (after the long pre-work), and for the import
  right before the first settings file.
- `Dest` is the only thing the commit primitives accept as a destination.
  Only the guard makes one, from a `/`-separated relative path:
  1. checked by name first, before the disk is looked at
     (`boundary::plain_relative`): not empty, no empty name (leading,
     doubled or trailing `/`), no `.` or `..`, no drive or root, no
     character Windows refuses in a name (`\` and `:` included), no name
     ending in a dot or a space, no device name (`preset::is_device_name`).
     `links::plain_below` stops at the first folder that is not there, so
     `missing/../outside` would otherwise never have its `..` looked at;
  2. then every folder on the way (and the folder itself for `folder`) is
     looked at now: `links::plain_below(base, …)`, so none is a link,
     junction or file.
  `file_at`/`folder_at` (crate only) take a path found by walking the game
  folder and refuse it unless it is inside this guard's own game, then go
  through the same two checks. There is no public way to make a `Dest` from
  a path.
- Binding: `Closed<'a>` is invariant in `'a` and every `Dest<'a>` carries
  the same lifetime. Inside `work` (`for<'r, 's> FnOnce(&'r Closed<'s>)`)
  each entry's `'s` is its own universally quantified lifetime, so a `Dest`
  made by one guard can't be passed to a primitive with another guard (a
  second install entered inside the first): it does not compile. Like the
  guard, a `Dest` can't leave the closure (`T` can't name `'s`) and is not
  `Send`. Proved by `compile_fail` doctests on `Closed` (two guards) and on
  `commit::place_new` (a bare `&Path`, `E0308`), each next to a doctest that
  compiles.
- Not an OS lock: a player can start the game by hand in the instant after
  the probe. Stated once, on `with_closed_owned_game` (section 10).

## 2. Bridge between the crates

- Host defines `SlotHeld`, `GameProbe`, `Door`, `Closed`. It never sees the app.
- App: `InstallSlot` implements `SlotHeld`. It is an `Arc` around the
  claim, with `share()`; the claim is released when its last handle goes.
  The probe is the plain function `process::game_running_in` (a
  `Fn(&Path) -> bool`). The app calls `boundary::with_closed_owned_game`
  directly; `*_with` variants take `&dyn GameProbe` for tests.
- Every blocking thread that writes into the install holds its own
  `share()` of the claim, so the slot stays held while it runs, even when
  the command's future is dropped: the build and switch of an install,
  update, Clean reinstall or game-file Repair (`A/install.rs` `on_worker`,
  passed to the recovery, the clearing of `game.new` and the switch), the
  runtime files, Restore PG settings, PG's content, import, Back up now, Save as profile and Restore of a backup.
- `CallerHolds` (`A/install.rs`) is what is left of a stand-in: a
  zero-sized `SlotHeld` for functions whose caller holds the slot and does
  not pass it down (recovery under `installed_root`, `adopt`, `settle_root`,
  the status' recovery, Play's recovery before the start, going back and
  deleting the previous build, `write_installed`, `enforce_held`,
  `set_mouse`). It is not checked; its doc lists every function that passes
  it and the command that claims the slot for each.

## 3. Commit primitives (host, `crates/host/src/ut99/commit.rs`)

Staging (unzip, copy, hash, verify) happens before the boundary into the
launcher's own marked temporary files; inside the boundary only the commit
runs. One retry backoff (`retry`), one "temp file, fsync, close" (`finish`).
The commit itself takes `&Closed`; what becomes of the old file is a policy
chosen by the caller:

Every primitive takes the guard and a `Dest` of the same guard:

| Policy | Function | Old file | Used by |
|---|---|---|---|
| New | `place_new(&Closed<'a>, tmp, &Dest<'a>)` | must be free; no-replace move | content single files and mod sets (`move_in`), preset packages, import packs |
| Atomic | `replace_atomic(&Closed<'a>, tmp, &Dest<'a>)` | replaced in one rename; never absent | every settings ini write of the game in use (`tune::apply`: renderer, screen mode, 3D audio, frame cap, mouse, Use PG's value, required settings, practice session; import, Restore PG settings) |
| Kept | `replace_keeping(&Closed<'a>, tmp, old: &Dest<'a>, new: &Dest<'a>, keep, place)` (crate) | `keep` (`switch::keep_aside`, which makes its kept destination with `in_root("kept/…")`) moves it to `kept/` with no-replace; put back to `old` on failure | Repair (`replace_differing`) |
| AsideUntilSetIn | `replace_set(&Closed<'a>, Vec<SetFile<'a>>)` (`SetFile { tmp, dest: Dest<'a> }`) | each moved aside beside its file under an own name; all put back on failure; asides deleted only after the last new file is in | runtime DLLs (`vcruntime::commit_files` makes each `Dest` inside the boundary) |

The whole-tree swap (`switch`, `revert`, `discard_old`, `discard_staged`,
`recover`) has no path parameter at all: it takes only `&Closed` and
derives every tree, the kept folder, the retired tree and the journal from
`inside.root()`, so it can't be pointed at another install.

Settings backups (`backup.rs`) are written into the install root, beside the
trees, at `backups/<stamp>[-n]`: never inside a tree, so no switch, salvage,
retirement or `kept` move touches them. Each copy and then `backup.json` is
placed with a no-replace move; a link at `backups` or below refuses. Import,
Restore PG settings and Restore take one first when the player wants one;
Restore puts each file back with `replace_if` / `remove_if`, conditional on
the bytes just backed up (or read first, without a backup). A backup made on
another build is put back too: each file it holds gets its bytes plus PG's
value for each setting new in the installed build that it lacks (in the
installed build's verified settings list, not among the setting names the
backup recorded for its own build in `backup.json`), composed in memory and
committed once with `replace_if`; a file it doesn't hold is left as it is.
The setting names come from `ut99-pg-keys.json` beside the tab's state file,
written when a settings list is verified, never inside the install root.

An update to another tag or architecture and Restore previous build carry the
player's settings files into another build; the same rule then adds PG's value
for each setting new in that build (`backup::fill_new`, one `replace_if` per
file, composed in memory). What is owed is written into the UT99 state
(`owed_fill`, with the setting names of the build left) right before the switch,
and settled after it and whenever the required settings are kept, with the game
closed: applied once that build is in use and its list is at hand, dropped when
the install is on another build (a switch rolled back) or nothing can be added.
The switch never depends on it.
Only as many as the
player sets (most recently made or put back first; the number is read
right before each retention pass) are kept: a verified backup is renamed to
`<id>.removing` and emptied, and the next backup finishes a deletion that
stopped. `game/LauncherImport` folders and `*.backup-*.ini` files of earlier
launchers are never read or touched.

## 4. Signatures that take the guard

Host:
- `tune::apply(&Closed, edits)` (the game in use): the files read, edited and
  written inside the boundary, `Closed::recheck` between the read and the
  first write (`TuneError::Refused` then, nothing written), each file
  through `replace_atomic`; `tune::apply_in_build(system, edits)`
  `pub(crate)`, for `game.new` and the preset scratch only.
- `force::enforce(&Closed)`, `practice::reset(&Closed)`, both through
  `tune::apply`.
- `IniDoc::save` is `pub(crate)`; the app can't write an ini file without the
  boundary.
- `preset::prepare_reset(..) -> PreparedReset` (scratch, unzip, pc values;
  outside) and `preset::commit_reset(&Closed, PreparedReset, stamp)`.
- `vcruntime::stage_files(archive, sha, system) -> StagedRuntime` (outside) and
  `vcruntime::commit_files(&Closed, StagedRuntime)`.
- `content`: `Layout` holds `door: &Door` and
  `current: &dyn Fn() -> Result<(), ContentError>` (index approved, same
  tree, no switch pending), asked inside the boundary. A commit the door
  refuses with `GameRunning` leaves the downloaded zips in the cache, to be
  placed later.
- `switch::{switch, revert, discard_old, discard_staged, keep_aside}` take
  `&Closed`; `recover` takes `&Closed` (the app enters only while a journal is
  pending).
- `import::apply(.., &Door, ..)`: read, plan and pack checks outside, the
  backup, packs and settings writes inside one entry; `backup::capture(&Closed, ..)`,
  `backup::restore(&Closed, ..)`.

App: `write_installed` (and through it the renderer, 3D audio, frame cap
and Use PG's value), `set_mouse` (nothing to write: answered without
looking for the game; otherwise read, plan and write again inside one
entry), `enforce_installed(&Closed, when)`, `reset_practice_session(Option<&Closed>)`,
`ut99_reset_settings`, `place_runtime_files`, `build_and_switch` (two
entries: clearing `game.new`, then the switch), `ut99_revert`,
`discard_previous`, `start_from` (section 6), import apply, `ut99_backup_now`,
`ut99_backup_profile`, `ut99_backup_restore`.


## 5. Reading files in the game folder

A file in a game tree the launcher made is read only after its own name is
looked at without following it (`H/links.rs` `kind`); a link or junction is
refused before anything opens or reads what it points to. The folders on the
way are checked by the caller (`links::plain_below`, or the boundary's
`Dest`).

| Reader | Used by |
|---|---|
| `H/ini.rs` `read_game_file` (one refusal sentence, `link_refusal`) | every `IniDoc::load`: the settings check, the required settings, renderer, 3D audio and frame limit, the mouse row, the practice session, every settings write (`tune::apply`); the import's reads of this install (settings files and packages, the files read again before writing) |
| `H/tree.rs` `plain_file` | Verify of the game's files (`check_installed`), the runtime DLL check (`A/verify.rs`), Play's preflight (game program and settings files, section 6) |
| `H/content.rs` `is_link`, `open_plain`, `holds` | PG's maps and files: the files check, Verify and Repair |
| `H/aimtrainer.rs` (`links::kind` before reading) | the aim trainer's status |
| `H/verified.rs` `read_here` (through `backup::read_now`, `backup::load`) | the settings files a backup copies or Restore compares, a backup's copies and `backup.json`; a link refuses before reading |

The folder the player picks for an import is not the launcher's and keeps
its own rule (`H/import/read.rs`). Downloaded archives (patch, CD image,
content zips, preset, runtime files) are read through the handle their
digest was checked on (`H/verified.rs` `open`).

## 6. Play

`A/install.rs` `start_from_with` in this order:

1. An interrupted switch is put in order (`recover_before_play`).
2. `play_preflight`, read only, before anything is placed, written or
   started: the game folder, its `System` folder and the game program its
   record names, the three runtime DLLs next to it, and the settings files
   the required settings are checked in (`User.ini`, `UnrealTournament.ini`,
   `InstaGibPlus.ini`), each looked at without following a link. A link
   stops the start with one sentence saying what to put back
   (`linked_sentence`). A missing settings file stops nothing; a missing
   program does. The runtime installer in `downloads` is refused at a link
   and run while a no-follow handle on it is open.
3. PG's waiting content is placed, file by file, each in its own entry.
4. One entry for the `Demos` folder, the required settings and `ready`
   (the practice reset, or the aim trainer's check).
5. The spawn, outside the boundary. Play makes no network call.

## 7. Switch: the previous build and the player's agreement

- Each switch that sets the tree in use aside as `game.old` writes a note in
  the root (`game.old.set-aside-by-the-launcher`: seconds since 1970 and a
  random nonce). `PreviousBuild` is the build `game.old`'s record names plus
  that note, so an agreement for one tree never matches another set aside
  later, even of the same build.
- The journal carries the note before and after the operation
  (`NoteChange`). The new note is written only once the journal is on disk;
  undoing the operation, in the process or by `recover`, puts the one before
  back (or its absence), and finishing it ends with the new one. When the
  one before can't be put back, the journal stays for the next start.
- A switch that would replace a previous build checks the agreement itself,
  at switch time, before demos and screenshots move or anything else
  changes (`H/switch.rs` `agreed`, `MayReplace`). Install, Update and Clean
  reinstall say they replace it (`MayReplace::Any`); a game-file Repair
  replaces only the previous build the player was shown and agreed to
  (`MayReplace::Only`, from `A/install.rs` `repair_game`). The app checks
  it before the build too (`unagreed_previous`) and again before the trees
  move: the folder can change during the download.

## 8. Design notes

- Runtime files refuse a missing `System` folder instead of creating it. A
  fresh install, an Update or a Clean reinstall place them after the switch
  of a tree whose signed file list was checked (every build's list has
  files in `System`); Verify & Repair rebuilds and switches the tree first
  when the game's files are missing, then places the runtime files; an
  adopted folder needs a build record in `game`, which only a built tree
  has. Only Update's repair-only path could meet a `System` the player
  deleted; it stops with the error, and Verify & Repair rebuilds it.
- The app passes the game probe in two shapes besides `&dyn GameProbe`:
  `impl Fn(&Path) -> bool` (a `GameProbe` already) and `impl Fn() -> bool`
  closed over the root (recovery, adopt, the switch flow). The import's test
  shim keeps the inverted `game_closed` of its tests. All of them end in
  `Door`/`with_closed_owned_game`.
- One "what is at this path" look (`links::kind`) sits behind
  `links::plain_folder`, `owner`'s and `switch`'s `plain_dir`, each keeping
  its own words. `state::write` and `Journal::save` close their temporary
  file through `commit::finish`.

## 9. Proof: every function under `H/` and `A/` that changes the disk

Found with a grep of the non-test code for `fs::{write, rename,
remove_file, remove_dir, remove_dir_all, create_dir, create_dir_all, copy}`,
`OpenOptions`, `persist*`, `NamedTempFile::new_in`, `tempdir_in`, the
no-replace moves, the commit primitives, `.save(`, `state::update/write`,
and the launcher's own helpers around them (`make_downloads`,
`remove_download`, `remove_own`, `remove_zip`, `reserve_aside`, `own_temp`).

Classes: **G** the game in use (`<root>/game`), **T** whole trees,
**N** a tree no game runs from (`game.new`, the preset scratch, an ISO or
patch being unpacked), **L** the launcher's own files outside the game
(`downloads`, state, log, journal), **P** a primitive (called only from the
sites listed).

| Function | Cl | Policy | Why it is safe |
|---|---|---|---|
| `H/commit.rs` `place_new`, `replace_atomic`, `replace_set`, `replace_keeping` | P | New / Atomic / Set / Kept | take `&Closed<'a>` and `Dest<'a>`; nothing else reaches the live game through them |
| `H/commit.rs` `persist_new`, `persist_over`, `rename`, `replace_set_with`, `undo_set` | P | – | crate-private helpers of the primitives above and of N/L writers |
| `H/no_replace.rs` `move_to_free_name`, `move_without_replacing` | P | no-replace move | called by the primitives, `keep_aside`, `move_entry`, content's own moves |
| `H/content.rs` `stage_one` | G | own temp; folder made inside the boundary | the missing folder is made inside `enter` with `inside.folder(..)`; the temporary file is the launcher's own marked file (`.ncp-new-*`), placed only by the commit |
| `H/content.rs` `place_one` | G | New | inside `enter`: index still approved, `Dest` via `file_at` (link check now) |
| `H/content.rs` `place_set`, `move_in`, `move_aside`, `undo`, `undo_one`, `reserve_aside` | G | Set (aside beside) | inside one `enter`: every destination looked at and made a `Dest` before the first move, `move_in` places through `place_new` |
| `H/content.rs` `replace_differing` | G | Kept | inside `enter`: `Dest`s for the player's spelling and the index's; `keep_aside` makes the kept `Dest` |
| `H/content.rs` `remove_stale_temps`, `settle_aside` | G | own temps and asides only | inside `enter` (the guard is a parameter) |
| `H/content.rs` `download`, `fetch_checked`, `prune_cache`, `place_ready`, `remove_zip`, `remove_own` (zips) | L | cache files | `in_cache` (`plain_below(downloads, cache)`) right before each write, rename and delete |
| `H/content.rs` `own_temp` | G | own temp | see `stage_one` |
| `H/preset.rs` `commit_reset`, `place_packages`, `write_backup` | G | Atomic / New / new file | take `&Closed`; every file a `Dest` (`file_at`) |
| `H/preset.rs` `prepare_reset`, `copy_to_temp`, `write_temp`, `apply_with`, `open`, `apply_to_staged`, `apply_to_staged_inner` | N | scratch / staging | scratch folder looked at (`plain_below(root, scratch)`) right before each write; `game.new` is no game in use |
| `H/vcruntime.rs` `commit_files` | G | Set | takes `&Closed`; each DLL a `Dest` made inside |
| `H/vcruntime.rs` `write_temp` | G | own temp | staged in `System` before the boundary, placed only by `commit_files` |
| `H/import/apply.rs` `apply_with`, `apply` | G | New / Atomic | everything after the read and plan runs in one `door.enter`; recheck before the first pack and before the first settings file; every file a `Dest` |
| `H/import/dest.rs` `made` | G | folder | `folder_at` inside the boundary |
| `H/import/mod.rs` `write_file` | G | New | takes `&Closed`; `file_at` |
| `H/backup.rs` `capture`, `restore`, `fill_new`, `prune` | G / root | New (copies, `backup.json`), `replace_if` / `remove_if` (settings files), rename (`backup.json` marked, a backup renamed to `<id>.removing`) | take `&Closed`; the backup folder made with `in_root("backups/…")`, no link at `backups` or below; each settings file a `Dest` made right before its change |
| `H/tune.rs` `apply` | G | Atomic | read, edit, recheck, write inside the boundary; `Dest`s |
| `H/tune.rs` `apply_in_build`, `H/ini.rs` `save`, `staged_beside` | N | atomic rename | `pub(crate)`: `game.new` and the scratch only; `staged_beside` also feeds `replace_atomic` |
| `H/force.rs` `enforce`, `H/practice.rs` `reset` | G | Atomic | take `&Closed`, write through `tune::apply` |
| `H/switch.rs` `switch`, `revert`, `discard_old`, `discard_staged`, `recover`, `keep_aside` | T / G | tree moves / Kept | take `&Closed`, every path from `inside.root()`; recheck after each long step; `keep_aside`: player's file `inside.file(..)`, destination `inside.in_root("kept/…")` |
| `H/switch.rs` `replace_with`, `move_trees`, `finish`, `carry`, `roll_back`, `salvage`, `retire`, `clear_retired`, `delete_marked`, `move_entry`, `begin_staging`, `write_nonce`, `set_note`, `remove_mark`, `Journal::save`, `remove_journal` | T / L | tree moves, marks, journal | reached only from the guarded entry points above (or, for `begin_staging`, from the build of `game.new`) |
| `H/stage.rs` `stage`, `ensure_empty`, `unpack_patch`, `decompress_maps`, `remove_output`, `remove_byproducts`, `remove_skipped`, `dir`, `file`; `H/iso.rs` `extract` | N | build of `game.new` | no game runs from it |
| `H/record.rs` `save` | N | build record | written into `game.new` (and by tests); the live record never changes |
| `H/state.rs` `write` | L | atomic rename | `ut99-state.json` under its own lock |
| `H/verified.rs` `open_for_reading` | – | read only (`OpenOptions` for reading) | – |
| `A/install.rs` `demos_folder` | G | folder | inside Play's entry, `inside.folder("Demos")` |
| `A/install.rs` `start_from_with` | G | one entry | `play_preflight` first, read only; then `Demos` + required settings + `ready` in one `with_closed_owned_game` with Play's own slot; the spawn after it |
| `A/install.rs` `write_installed`, `A/mouse.rs` `set_mouse`, `A/check.rs` `enforce_held`, `enforce_installed`, `reset_practice_session` | G | Atomic | through `tune::apply` inside `with_closed_owned_game` |
| `A/install.rs` `ut99_reset_settings` / `reset_installed`, `place_downloaded_runtime`, `ut99_revert`, `discard_previous`, `build_and_switch`, `clear_for_staging`, `recover_owned` | G / T | via host | each commit inside `with_closed_owned_game` |
| `A/install.rs` `prepare_fresh_root` | L | root, `downloads`, marker | a root `check_fresh_root` just proved empty or new; `make_downloads` |
| `A/install.rs` `make_downloads`, `remove_download`, `prune_downloads`, `Download::{kept_is_good, fetch_with}`, `install`, `repair`, `repair_game`, `install_vc_runtime`, `ut99_install_vc_runtime`, `A/verify.rs` `ut99_repair` | L | `downloads` | `plain_downloads` (`plain_below(root, downloads)`) right before each make, write, rename and delete |
| `A/install.rs` `build_tree`, `check_against_list` | N | `game.new` | no game runs from it |
| `A/install.rs` `adopt`, `recover_and_sync_with`, `ut99_set_options`, `A/state.rs` `try_update` | L | state | state file only |
| `A/log.rs` `append`, `init` | L | log | the launcher's log, not in the install |

## 10. Not covered

- The boundary is not an operating-system lock: a player can start the game
  by hand in the instant after the check, and nothing can see that. The
  checks are as late as the code can make them, right before the change.
- The game's own editor rewrites `System/UnrealEd.ini` (`H/record.rs`
  `REWRITTEN_FILES`). An editor started by hand that saves it in the instant
  of a switch can lose that save to the incoming copy moved to
  `game.displaced`. Accepted: no lock and no `UnrealEd.exe` check.
- A folder swapped for a link in the instant between its look and the
  write is not seen: no portable call writes relative to a folder handle
  held open (`links`). This includes the bytes the upstream downloader
  appends to a `.part` file during a long download: the folder is looked at
  right before the download starts and right before the finished file is
  renamed, not between the appends.
- The launcher's own temporary files of PG's content are written into the
  game folder before the boundary (they are placed only by the commit, and
  a crash leaves them for `remove_stale_temps`).
- Play's preflight looks at the game program, the runtime DLLs and the
  settings files only. The game's other files (DLLs, packages, maps) are
  not looked at before a start: the game loads them itself, and Verify
  checks them.
- `System/UCC.exe` in the tree being built (`game.new`) is run to unpack
  the maps as it came out of the signed patch archive; it is not looked at
  again before it runs. No game runs from that tree, and the whole tree is
  checked against the signed file list before it is switched in.
