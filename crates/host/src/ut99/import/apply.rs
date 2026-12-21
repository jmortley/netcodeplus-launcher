//! Writing exactly the rows the player saw.
//!
//! [`apply`] works the list out again from the files as they are now and
//! compares: the digest of the other folder's settings files, of its
//! active renderer's file and of the packs it copies, and every ticked
//! row's settings with both values the player was shown. A row with a
//! question ([`plan::Question`]) is compared with the question as shown,
//! its choices included, and with what the answer writes ([`choose`]): Yes
//! the row's settings, No the question's own (then the crosshair list and
//! pick row isn't written: No selects PG's crosshair). Without an answer
//! neither the row nor the crosshair list and pick is written, and an
//! unticked question row counts as one without an answer; it is sent with
//! its question as shown ([`Unticked`]) and compared the same way, so a
//! question gone or changed since never lets the crosshair list and pick
//! through. Any difference refuses, before anything is written. So does a
//! folder it would write into that is a link or a file ([`super::dest`]).
//! Then, with the game checked closed once more:
//!
//! 1. when the player wants one, a settings backup is taken
//!    ([`crate::ut99::backup::capture`], reason import): complete before
//!    anything else is written, and every file the import writes must still
//!    hold the bytes the list was made from. The caller is told of it
//!    ([`Request::progress`]) and asked whether the import may go on
//!    ([`Request::writing`]) before anything in the game is changed; a no
//!    stops it there;
//! 2. the game is looked for again, and the settings list the list was
//!    made with must still be the accepted one; then every pack the ticked
//!    rows need is copied, each with a move that never replaces a file and
//!    only while the settings list is still the accepted one, asked right
//!    before every try. Only a pack the list showed, with the bytes it was
//!    checked with, is copied. A file of that name that is already there
//!    counts only when it holds the same bytes; otherwise the import stops,
//!    as the list no longer matches. Any other failure stops it too, naming
//!    the pack. Either way no settings file has been touched yet, and packs
//!    already copied stay (they are the player's own and replace nothing)
//!    and were told as they were copied;
//! 3. right before the first settings file is written, everything the
//!    writes rest on is looked at again: the game is closed, the settings
//!    list is still the accepted one, the folders are plain, and every
//!    settings file still holds the bytes the list was made from (or is
//!    still missing). Then every file's new text is staged complete beside
//!    it, and the settings list must still be the accepted one. Any
//!    difference or a file that can't be staged stops the import with no
//!    settings file touched;
//! 4. each settings file is written once, every value through
//!    [`IniDoc::set`] ([`tune::edit_doc`]); a section the file lacks is
//!    added at its end. Right before each file, `System` is looked at again.
//!    A file the install had replaces it in one step, only while it still
//!    holds the bytes the list was made from (the bytes backed up); one it
//!    didn't have is placed only where nothing is, never over a file that
//!    showed up meanwhile. Right before every try of either move (the first
//!    and each one after Windows held the file), the bytes are compared
//!    again and the settings list must still be the accepted one
//!    ([`commit_ini`]): a file changed since, or a list withdrawn or
//!    replaced, stops the import there.
//!
//! An import that stops in 4 names the file it stopped at and the files
//! already written; the backup taken in 1 is how the player goes back. A
//! backup already complete when the import stops before writing simply
//! stays, as any other.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::TempPath;

use super::plan::{self, Context, Entry, Target};
use super::policy::{self, Group};
use super::read::{self, find_in};
use super::{dest, package};
use super::{is_not_accepted, place_accepted, still_accepted, write_file, ImportError};
use crate::ut99::backup::{self, Reason};
use crate::ut99::boundary::{Closed, Door, Refused};
use crate::ut99::commit;
use crate::ut99::ini::{read_game_file, IniDoc};
use crate::ut99::owner;
use crate::ut99::preset::SettingsFile;
use crate::ut99::switch::game_dir;
use crate::ut99::tune::{self, Edit, When};

/// Told before anything in the game is changed ([`Request::writing`]): the
/// backup taken and the settings files the import may change; an error
/// stops it.
pub type Writing<'a> = dyn Fn(Option<&str>, &[&str]) -> Result<(), String> + 'a;

/// What the import did, told as it happens ([`Request::progress`]), so the
/// caller can say all of it even when the import stops after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress<'a> {
    /// The settings backup was taken: its id, the older backups deleted to
    /// keep the limit, and sentences about older ones that couldn't be.
    Backup {
        id: &'a str,
        pruned: &'a [String],
        notes: &'a [String],
    },
    /// A pack was copied into the game, as `Folder/Name`.
    Pack(&'a str),
    /// A settings file was written, by name.
    File(&'a str),
}

/// One ticked row as the tab showed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    /// The row's id.
    pub id: String,
    /// Its settings with both values as shown.
    pub entries: Vec<Entry>,
    /// The row's question as shown, with the answer; `None` for a row the
    /// tab showed without a question.
    #[serde(default)]
    pub answer: Option<Answer>,
}

/// The answer to a row's question ([`plan::Question`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// The question's key as the tab showed it ([`plan::Question::key`]).
    pub question: String,
    /// Yes or No; `None` when the player didn't answer.
    pub yes: Option<bool>,
}

/// A row with a question the tab showed unticked: its id and its question's
/// key as shown ([`plan::Question::key`]). Unticked, the row writes nothing
/// and holds back the rows of [`plan::Question::with`]; that rests on the
/// question as shown, so it is sent back and compared like an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unticked {
    /// The row's id.
    pub id: String,
    /// Its question's key as the tab showed it.
    pub question: String,
}

/// One row the import writes, with what it writes.
#[derive(Debug, Clone, Copy)]
pub struct Chosen<'a> {
    /// The row.
    pub row: &'a plan::Row,
    /// What it writes: its entries, or its question's No.
    pub entries: &'a [Entry],
    /// Its packs are copied (not after No).
    pub packs: bool,
}

/// What the ticked rows and the answers write ([`choose`]).
#[derive(Debug, Clone)]
pub struct Choice<'a> {
    /// The rows written, in the order sent.
    pub rows: Vec<Chosen<'a>>,
    /// Sentences for the result: what an answer did, what was left out.
    pub lines: Vec<String>,
    /// A question with a No was left unanswered.
    pub unanswered: bool,
    /// A question without a No was left unanswered: why both crosshairs
    /// stay as they are.
    pub declined: Option<String>,
}

/// One row of [`ChoiceView`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChosenRow {
    /// The row's id.
    pub id: String,
    /// What it writes.
    pub entries: Vec<Entry>,
    /// The packs copied with it.
    pub packs: Vec<plan::PackCopy>,
}

/// A [`Choice`] as the tab shows it before Import: the rows written, what
/// each writes, and how many settings in all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChoiceView {
    /// The rows written.
    pub rows: Vec<ChosenRow>,
    /// How many settings are written.
    pub settings: usize,
}

impl Choice<'_> {
    /// How many settings it writes.
    #[must_use]
    pub fn settings(&self) -> usize {
        self.rows.iter().map(|c| c.entries.len()).sum()
    }

    /// What the tab shows of it.
    #[must_use]
    pub fn view(&self) -> ChoiceView {
        ChoiceView {
            rows: self
                .rows
                .iter()
                .map(|c| ChosenRow {
                    id: c.row.id.clone(),
                    entries: c.entries.to_vec(),
                    packs: if c.packs {
                        c.row.packs.clone()
                    } else {
                        Vec::new()
                    },
                })
                .collect(),
            settings: self.settings(),
        }
    }
}

/// What the ticked rows `picks` write in the list `preview`, the one rule
/// for the count before Import, the rows and packs the tab shows and what
/// Import writes:
///
/// - a row without a question writes its entries and copies its packs;
/// - Yes to a question does the same;
/// - No writes the question's own settings, copies nothing, and the rows of
///   [`plan::Question::with`] (the crosshair list and pick) are not
///   written: No selects PG's crosshair instead;
/// - no answer writes nothing for the row, and the rows of `with` are not
///   written either: nothing of either crosshair comes over;
/// - a row with a question that is unticked (`unticked`, with the question
///   as shown) writes nothing and the rows of its `with` are not written,
///   as with no answer.
///
/// # Errors
///
/// [`ImportError::Changed`] when a pick isn't in the list, is sent twice,
/// answers another question than the one asked (its key: the text, the
/// choices and what each writes), answers No where there is none, or sends
/// other entries than the answer writes; when an unticked row isn't in the
/// list, is also ticked or sent twice, or names another question than the
/// one the list asks now (or none is asked any more); and when a row of the
/// list with a question is neither ticked nor unticked (a question that
/// wasn't shown).
pub fn choose<'a>(
    preview: &'a plan::Preview,
    picks: &[Pick],
    unticked: &[Unticked],
) -> Result<Choice<'a>, ImportError> {
    let mut seen = HashSet::new();
    let mut rows: Vec<Chosen<'a>> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut unanswered = false;
    let mut declined: Option<String> = None;
    // Rows left out by an answer other than Yes, with whether it was No.
    let mut out: Vec<(&str, bool)> = Vec::new();
    for pick in picks {
        if !seen.insert(pick.id.as_str()) {
            return Err(ImportError::Changed);
        }
        let row = preview
            .rows()
            .find(|r| r.id == pick.id)
            .ok_or(ImportError::Changed)?;
        // An answer counts only for the question the list asks now.
        let asked = pick.answer.as_ref().map(|a| a.question.as_str());
        if asked != row.question.as_ref().map(|q| q.key.as_str()) {
            return Err(ImportError::Changed);
        }
        let chosen = match (&row.question, pick.answer.as_ref().and_then(|a| a.yes)) {
            (None, _) | (Some(_), Some(true)) => Chosen {
                row,
                entries: &row.entries,
                packs: true,
            },
            (Some(q), Some(false)) => {
                // No is answered only where the list offers it.
                if q.no_label.is_none() {
                    return Err(ImportError::Changed);
                }
                lines.push(q.no_line.clone());
                out.extend(q.with.iter().map(|w| (w.as_str(), true)));
                Chosen {
                    row,
                    entries: &q.no,
                    packs: false,
                }
            }
            (Some(q), None) => {
                if q.no_label.is_none() {
                    declined = Some(q.no_line.clone());
                } else {
                    unanswered = true;
                    lines.push(format!(
                        "{} wasn't imported, because its question wasn't answered. To import it, choose the folder again and answer the question.",
                        row.label
                    ));
                }
                out.extend(q.with.iter().map(|w| (w.as_str(), false)));
                continue;
            }
        };
        if pick.entries != chosen.entries {
            return Err(ImportError::Changed);
        }
        if chosen.packs && row.id == format!("unit:{}", policy::IGPLUS_CROSSHAIR_UNIT) {
            lines.extend(row.left_out.iter().cloned());
        }
        rows.push(chosen);
    }
    // An unticked question row counts only for the question shown: one gone
    // or changed since would hold back other rows than the player saw.
    let mut held = HashSet::new();
    for u in unticked {
        if seen.contains(u.id.as_str()) || !held.insert(u.id.as_str()) {
            return Err(ImportError::Changed);
        }
        let row = preview
            .rows()
            .find(|r| r.id == u.id)
            .ok_or(ImportError::Changed)?;
        if row.question.as_ref().map(|q| q.key.as_str()) != Some(u.question.as_str()) {
            return Err(ImportError::Changed);
        }
    }
    // An unticked question row holds back what goes with it, as no answer
    // does. Every question row of the list was shown, ticked or not.
    for row in preview.rows() {
        if let Some(q) = &row.question {
            if seen.contains(row.id.as_str()) {
                continue;
            }
            if !held.contains(row.id.as_str()) {
                return Err(ImportError::Changed);
            }
            let held = q
                .with
                .iter()
                .filter(|w| rows.iter().any(|c| c.row.id == **w));
            if held.clone().next().is_some() {
                unanswered = true;
            }
            out.extend(held.map(|w| (w.as_str(), false)));
        }
    }
    for (id, no) in out {
        let Some(at) = rows.iter().position(|c| c.row.id == id) else {
            continue;
        };
        let left = rows.remove(at);
        // Without a No the question's own sentence says both stay.
        if declined.is_some() && !no {
            continue;
        }
        lines.push(if no {
            format!(
                "{} wasn't imported, because you chose PG's crosshair.",
                left.row.label
            )
        } else {
            format!(
                "{} wasn't imported either, because it goes with the crosshair question.",
                left.row.label
            )
        });
    }
    if let Some(line) = &declined {
        lines.push(line.clone());
    }
    Ok(Choice {
        rows,
        lines,
        unanswered,
        declined,
    })
}

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// The backup taken first; `None` when the player wanted none.
    pub backup: Option<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// How many settings were written.
    pub settings: usize,
    /// The settings files written.
    pub files: Vec<String>,
    /// Packs copied, as `Folder/Name` relative to the game folder.
    pub packs: Vec<String>,
    /// How many rows and settings came over, per group, in list order.
    pub groups: Vec<(Group, usize, usize)>,
    /// Sentences for the result: what an answer did, what was left out.
    pub lines: Vec<String>,
}

/// What the tab sends with Import, and what the list it was shown rests on.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    /// The other folder, as picked.
    pub picked: &'a Path,
    /// The digest of its files the list was made from.
    pub digest: &'a str,
    /// The ticked rows as shown.
    pub picks: &'a [Pick],
    /// The rows with a question shown unticked, with the question as shown.
    pub unticked: &'a [Unticked],
    /// The packs of the list as shown ([`plan::Plan::packs`]): a pack the
    /// import copies must be one of them, with the same bytes.
    pub packs: &'a [plan::PackSource],
    /// Whether the settings list the list was made with is still the one
    /// the launcher accepts for this build; asked before anything is
    /// written, before the packs, before the settings files and right
    /// before every try of writing each one.
    pub accepted: &'a dyn Fn() -> bool,
    /// Told right after the backup is taken and before anything in the game
    /// is changed: the backup (`None`: none) and the names of the settings
    /// files the import may change. An error stops the import there, with
    /// nothing in the game written; its text is the reason.
    pub writing: &'a Writing<'a>,
    /// Told each thing the import did right after it did it.
    pub progress: &'a dyn Fn(Progress<'_>),
}

/// Write the rows of `request` the player saw into the install behind
/// `door`, as the module docs say. Everything is read and checked first;
/// the writes run inside the boundary ([`Door::enter`]: the root proved the
/// launcher's and the game closed right then), which is asked again right
/// before the first settings file is written. With `backup` a settings
/// backup is taken first ([`backup::capture`]); without, none.
///
/// # Errors
///
/// [`ImportError::NotOurs`] for an install the launcher can't prove it
/// made, [`ImportError::Folder`] for the other folder, [`ImportError::Changed`]
/// when anything differs from what the player saw, [`ImportError::Nothing`]
/// with no row or nothing to write, [`ImportError::Unanswered`] when the
/// only rows sent have an unanswered question, [`ImportError::GameRunning`],
/// [`ImportError::Io`] for a
/// folder that is a link or too little disk space for the backup; nothing
/// is written for any of them, and no settings file once the backup is
/// taken. [`ImportError::Io`] while writing.
pub fn apply(
    door: &Door<'_>,
    request: Request<'_>,
    ctx: &Context<'_>,
    backup: Option<&backup::Plan<'_>>,
) -> Result<Applied, ImportError> {
    apply_with(
        door,
        request,
        ctx,
        backup,
        &mut Steps {
            place_pack: &mut write_file,
            write_ini: &mut commit_ini,
        },
    )
}

/// Place a pack's bytes at a target path, in the folder given, never over a
/// file (an error of kind [`io::ErrorKind::AlreadyExists`]), while the
/// settings list is still accepted ([`super::write_file`]).
pub type PlacePack<'a> =
    dyn FnMut(&Closed<'_>, &Path, &Path, &[u8], &dyn Fn() -> bool) -> io::Result<()> + 'a;

/// Put the settings file staged in the temporary file (beside its place)
/// at the path, only over the bytes given, or only where nothing is for
/// `None`, while the settings list is still accepted ([`commit_ini`]).
pub type WriteIni<'a> = dyn FnMut(&Closed<'_>, TempPath, &Path, Option<&[u8]>, &dyn Fn() -> bool) -> io::Result<()>
    + 'a;

/// The two kinds of write [`apply_with`] makes, given so a caller can watch
/// or fail them. Both run inside the boundary.
pub struct Steps<'a> {
    /// Place a pack ([`PlacePack`]).
    pub place_pack: &'a mut PlacePack<'a>,
    /// Put a staged settings file at the path ([`commit_ini`]).
    pub write_ini: &'a mut WriteIni<'a>,
}

/// Put the settings file staged in `tmp` at `path`, the way the import
/// writes one: over the file there in one step, only while it still holds
/// `expected` ([`commit::replace_if`]); or, for a file the install doesn't
/// have (`None`), only where nothing is (an error of kind
/// [`io::ErrorKind::AlreadyExists`] when something is). Right before every
/// try of the move, the first and each one after a transient lock, the
/// bytes are compared again and `accepted` must still say yes.
///
/// # Errors
///
/// The commit's error ([`commit::is_changed`] for a file that changed);
/// an error saying PG's settings list changed when it is no longer
/// accepted. `tmp` is deleted.
pub fn commit_ini(
    inside: &Closed<'_>,
    tmp: TempPath,
    path: &Path,
    expected: Option<&[u8]>,
    accepted: &dyn Fn() -> bool,
) -> io::Result<()> {
    commit_ini_with(inside, tmp, path, expected, accepted, &mut |_| Ok(()))
}

/// [`commit_ini`] with `before_move` run right before each try of the
/// move, after both checks; its error fails that try. Tests hold the file
/// there.
pub(crate) fn commit_ini_with(
    inside: &Closed<'_>,
    tmp: TempPath,
    path: &Path,
    expected: Option<&[u8]>,
    accepted: &dyn Fn() -> bool,
    before_move: &mut dyn FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let dest = inside.file_at(path)?;
    if expected.is_some() {
        return commit::replace_if_with(inside, tmp, &dest, expected, &mut |from, to| {
            still_accepted(accepted)?;
            before_move(to)?;
            std::fs::rename(from, to)
        });
    }
    place_accepted(tmp, dest.path(), accepted, before_move)
}

/// [`apply`] with its writes given.
///
/// # Errors
///
/// As [`apply`].
pub fn apply_with(
    door: &Door<'_>,
    request: Request<'_>,
    ctx: &Context<'_>,
    backup: Option<&backup::Plan<'_>>,
    steps: &mut Steps<'_>,
) -> Result<Applied, ImportError> {
    let root = door.root();
    let Request {
        picked,
        digest,
        picks,
        unticked,
        packs: shown_packs,
        accepted,
        writing,
        progress,
    } = request;
    owner::installed(root).map_err(|e| ImportError::NotOurs(e.to_string()))?;
    let game = game_dir(root);
    let old = read::read_folder(picked, root).map_err(ImportError::Folder)?;
    let target = Target::load(&game).map_err(ImportError::Target)?;
    // The list is made again, so its digest also covers the old renderer
    // and its file.
    let plan = plan::build(&old, &target, ctx);
    if plan.preview.digest != digest || !accepted() {
        return Err(ImportError::Changed);
    }
    if picks.is_empty() {
        return Err(ImportError::Nothing);
    }
    let Choice {
        rows: chosen,
        lines,
        unanswered,
        declined,
    } = choose(&plan.preview, picks, unticked)?;
    let mut groups: Vec<(Group, usize, usize)> = Vec::new();
    for c in &chosen {
        match groups.iter_mut().find(|(g, _, _)| *g == c.row.group) {
            Some(g) => {
                g.1 += 1;
                g.2 += c.entries.len();
            }
            None => groups.push((c.row.group, 1, c.entries.len())),
        }
    }
    groups.sort_by_key(|(g, _, _)| Group::ALL.iter().position(|x| x == g));

    // The packs of the rows written, once each, read and checked again
    // now. No writes none of its row's packs.
    let pack_rows: HashSet<&str> = chosen
        .iter()
        .filter(|c| c.packs)
        .map(|c| c.row.id.as_str())
        .collect();
    let mut packs: Vec<(plan::PackCopy, Vec<u8>, [u8; 32])> = Vec::new();
    for source in plan
        .packs
        .iter()
        .filter(|p| pack_rows.contains(p.row.as_str()))
    {
        if packs.iter().any(|(p, _, _)| {
            p.folder == source.pack.folder && p.name.eq_ignore_ascii_case(&source.pack.name)
        }) {
            continue;
        }
        // Only a pack the list showed, with the bytes it was checked with.
        let shown = shown_packs.iter().any(|p| {
            p.row == source.row
                && p.pack.folder == source.pack.folder
                && p.pack.name.eq_ignore_ascii_case(&source.pack.name)
                && p.sha256 == source.sha256
        });
        // Its real path when planned: a link put there since is not followed.
        let bytes = read_game_file(&source.path).map_err(|_| ImportError::Changed)?;
        let sha: [u8; 32] = Sha256::digest(&bytes).into();
        if !shown || sha != source.sha256 || package::check(&bytes).is_err() {
            return Err(ImportError::Changed);
        }
        packs.push((source.pack.clone(), bytes, sha));
    }

    let edits: Vec<(SettingsFile, Edit<'_>)> = chosen
        .iter()
        .flat_map(|c| c.entries.iter())
        .filter_map(|e| {
            let file = SettingsFile::from_name(&e.file)?;
            Some((
                file,
                Edit {
                    file,
                    section: &e.section,
                    when: When::AddSection,
                    key: &e.key,
                    value: e.yours.clone(),
                },
            ))
        })
        .collect();
    if edits.is_empty() && packs.is_empty() {
        return Err(match (unanswered, declined) {
            (true, _) => ImportError::Unanswered,
            (false, Some(line)) => ImportError::Kept(line),
            (false, None) => ImportError::Nothing,
        });
    }
    let touched: Vec<SettingsFile> = SettingsFile::ALL
        .into_iter()
        .filter(|f| edits.iter().any(|(e, _)| e == f))
        .collect();
    // Every file's new text is worked out before anything is written.
    let mut docs = Vec::new();
    for file in &touched {
        let current = target.file(*file);
        let mut doc = current.doc.clone();
        tune::edit_doc(
            &mut doc,
            edits.iter().filter(|(f, _)| f == file).map(|(_, e)| e),
        )
        .map_err(|e| ImportError::Io(e.to_string()))?;
        docs.push((current, doc));
    }

    // Every folder the import writes into, before anything is written.
    dest::checked(&game, "System")?;
    for (pack, _, _) in &packs {
        dest::checked(&game, &pack.folder)?;
    }
    let source = old.source.clone();
    let settings = groups.iter().map(|(_, _, n)| n).sum();
    let names: Vec<&str> = docs
        .iter()
        .map(|(current, _)| current.file.name())
        .collect();
    door.enter(|inside| {
        let taken = match backup {
            Some(plan) => Some(
                backup::capture(inside, Reason::Import { source }, plan, &[])
                    .map_err(|e| ImportError::Io(e.to_string()))?,
            ),
            None => None,
        };
        if let Some(t) = &taken {
            progress(Progress::Backup {
                id: &t.id,
                pruned: &t.pruned,
                notes: &t.notes,
            });
        }
        // The backup holds what each file the import writes holds now: the
        // bytes the list was made from, or the list is stale.
        if let Some(taken) = &taken {
            if docs
                .iter()
                .any(|(current, _)| taken.held.bytes(current.file) != current.bytes.as_deref())
            {
                return Err(ImportError::Changed);
            }
        }
        // The caller is told before anything in the game is changed, with
        // the backup taken and the settings files the import may change; it
        // may refuse, and then nothing in the game is written.
        writing(taken.as_ref().map(|t| t.id.as_str()), &names).map_err(|e| {
            ImportError::Io(format!(
                "{}. Your settings files and the game weren't changed.",
                e.trim_end_matches('.')
            ))
        })?;
        // The boundary's checks again right before the first pack: a game
        // started meanwhile gets no pack and no settings file.
        inside.recheck().map_err(refused)?;
        // The settings list may have been withdrawn or replaced meanwhile.
        if !accepted() {
            return Err(ImportError::Changed);
        }
        // Every pack first: no settings file may name a pack that isn't there.
        let mut copied = Vec::new();
        for (pack, bytes, sha) in &packs {
            let folder_path = dest::made(inside, &game, &pack.folder)?;
            let placed = place(inside, steps, &folder_path, &pack.name, bytes, sha, accepted)
                .map_err(|e| {
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        ImportError::Changed
                    } else if is_not_accepted(&e) {
                        ImportError::Io(format!(
                            "{e}, so {} wasn't copied. Your settings files weren't changed.",
                            pack.name
                        ))
                    } else {
                        ImportError::Io(format!(
                            "Couldn't copy {} into this install ({e}). Your settings files weren't changed.",
                            pack.name
                        ))
                    }
                })?;
            if placed {
                let name = format!("{}/{}", pack.folder, pack.name);
                progress(Progress::Pack(&name));
                copied.push(name);
            }
        }

        let (system, writes) = commit_point(inside, &game, &docs)?;
        if !accepted() {
            return Err(ImportError::Changed);
        }
        // Every file's new text staged complete beside it before any is
        // written: one that can't be staged stops the import with no
        // settings file touched.
        let mut staged = Vec::with_capacity(docs.len());
        for ((current, doc), path) in docs.iter().zip(&writes) {
            staged.push(doc.staged_beside(path).map_err(|e| {
                ImportError::Io(format!(
                    "Couldn't prepare {} ({e}). Your settings files weren't changed.",
                    current.file.name()
                ))
            })?);
        }
        // The settings list again once everything is staged: one withdrawn
        // or replaced meanwhile gets no settings file.
        if !accepted() {
            return Err(ImportError::Changed);
        }
        let mut staged = staged.into_iter();
        for (i, ((current, _), path)) in docs.iter().zip(&writes).enumerate() {
            let Some(tmp) = staged.next() else {
                break;
            };
            let stop = |e: String| stopped(&e, names[i], &names[..i]);
            // System is looked at again right before each change: one
            // swapped for a link after an earlier file stops the import there.
            if let Err(e) = dest::still(&game, &[system.as_path()]) {
                // The staged files are left where they are: nothing is
                // deleted through a link.
                for t in std::iter::once(tmp).chain(staged.by_ref()) {
                    let _ = t.keep();
                }
                return Err(stop(e.to_string()));
            }
            // Written only over the bytes the list was made from (the bytes
            // backed up), or only where nothing is, and only while the
            // settings list is still the accepted one: both are looked at
            // again right before every try, so an edit made since is never
            // written over and a list withdrawn while a try waited writes
            // nothing.
            (steps.write_ini)(inside, tmp, path, current.bytes.as_deref(), accepted).map_err(|e| {
                stop(if commit::is_changed(&e) {
                    format!(
                        "{} changed while the import ran, so the import left it as it is",
                        names[i]
                    )
                } else if current.bytes.is_none() && e.kind() == io::ErrorKind::AlreadyExists {
                    format!(
                        "{} showed up while the import ran, so the import left it as it is",
                        names[i]
                    )
                } else {
                    e.to_string()
                })
            })?;
            progress(Progress::File(names[i]));
        }
        let (backup, pruned, notes) = match taken {
            Some(t) => (Some(t.id), t.pruned, t.notes),
            None => (None, Vec::new(), Vec::new()),
        };
        Ok(Applied {
            backup,
            pruned,
            notes,
            settings,
            files: names.iter().map(|n| (*n).to_string()).collect(),
            packs: copied,
            groups,
            lines,
        })
    })
    .map_err(refused)?
}

/// What the import says when the boundary was not entered.
pub(crate) fn refused(e: Refused) -> ImportError {
    match e {
        Refused::GameRunning => ImportError::GameRunning,
        Refused::NotOurs(e) => ImportError::NotOurs(e.to_string()),
    }
}

/// The error of an import stopped by `error` at the settings file `at`,
/// after the files `written` were written.
fn stopped(error: &str, at: &str, written: &[&str]) -> ImportError {
    let error = error.trim_end_matches('.');
    ImportError::Io(match written {
        [] => format!("{error}. The import stopped at {at}."),
        [_] => format!(
            "{error}. The import stopped at {at}; {} was already written.",
            dest::names(written)
        ),
        _ => format!(
            "{error}. The import stopped at {at}; {} were already written.",
            dest::names(written)
        ),
    })
}

/// Place one pack named `name` into `folder` through `steps`, while
/// `accepted` says yes right before every try: `Ok(true)` when copied,
/// `Ok(false)` when a file of that name with the same bytes is there
/// already, an error of kind [`io::ErrorKind::AlreadyExists`] for another
/// file there.
fn place(
    inside: &Closed<'_>,
    steps: &mut Steps<'_>,
    folder: &Path,
    name: &str,
    bytes: &[u8],
    sha: &[u8; 32],
    accepted: &dyn Fn() -> bool,
) -> io::Result<bool> {
    let target = folder.join(name);
    match (steps.place_pack)(inside, folder, &target, bytes, accepted) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let there = find_in(folder, name)?
                .map(|p| read_game_file(&p))
                .transpose()?
                .map(|b| <[u8; 32]>::from(Sha256::digest(&b)));
            if there == Some(*sha) {
                Ok(false)
            } else {
                Err(io::Error::new(io::ErrorKind::AlreadyExists, "another file"))
            }
        }
        Err(e) => Err(e),
    }
}

/// Everything the settings writes rest on, looked at again right before the
/// first one (module docs, step 3): the boundary's checks (the game closed,
/// the root the launcher's) are asked again ([`Closed::recheck`]), `System`
/// is a plain folder, and every file of `docs` holds the bytes the list was
/// made from, or is still missing. Returns `System` and the path each file is written at, in the
/// order of `docs`.
fn commit_point(
    inside: &Closed<'_>,
    game: &Path,
    docs: &[(&plan::TargetFile, IniDoc)],
) -> Result<(PathBuf, Vec<PathBuf>), ImportError> {
    inside.recheck().map_err(refused)?;
    let system = dest::made(inside, game, "System")?;
    let mut paths = Vec::with_capacity(docs.len());
    for (current, _) in docs {
        let name = current.file.name();
        let found = find_in(&system, name).map_err(|e| ImportError::io(&e))?;
        let now = found
            .as_deref()
            .map(read_game_file)
            .transpose()
            .map_err(|e| ImportError::io(&e))?;
        if now != current.bytes {
            return Err(ImportError::Changed);
        }
        paths.push(found.unwrap_or_else(|| system.join(name)));
    }
    Ok((system, paths))
}
