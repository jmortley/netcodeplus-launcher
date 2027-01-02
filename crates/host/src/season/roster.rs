//! The one change a release may ask for in the player's settings
//! ([`ProfileMigration`]): seven more characters on the list of the ones that
//! can be forced, in the season's own `Mod.ini`.
//!
//! ```text
//! [ForceModels]
//! AllowModels=Malcolm_New,CH_Sapphire,…
//! ```
//!
//! The game adds the names on that list to the ones it knows itself, so they
//! only have to be there. What the player has on it stays, in its order, and
//! every other byte of the file does too. Which character is forced, and whether
//! one is, is not decided here.
//!
//! It is looked at before every start, because the file may have been replaced
//! since: by an import from UT4 4.15, or by the player. When nothing is missing
//! nothing is written.
//!
//! There is one thing the game does first. MutTeamSkins did what Force Models
//! does now, and the game takes its settings over once (`NCPlusForceModels.cpp`,
//! `MaybeMigrateFromTeamSkins`): only while there is no `[ForceModels]` at all,
//! whatever is in it. So with such settings that section isn't made here. It is
//! the game's to make, and the names are added to it with the start after that.
//!
//! The file is read like the engine does (`FConfigFile`): a section is a line in
//! brackets, upper and lower case are the same, `;` begins a line that doesn't
//! count and `//` a remark behind one. Where that leaves more than one way to
//! understand the list, the file stays as it is. The engine can also have
//! several lines in one, or one over several ([`super::ini`]). Nothing is
//! written into those: the new file has to be, line by line as the engine reads
//! it, the old one with the names on its one list.

use std::path::{Path, PathBuf};

use ncp_manifest::season::ProfileMigration;

use super::import::{read_season, write, Change, Probe};
use super::ini::{self, entry, section};
use super::profile::MAX_BYTES;

const SECTION: &str = "ForceModels";
const KEY: &str = "AllowModels";
/// The settings of MutTeamSkins are there if this section is.
const OLD: &str = "TeamSkins.Enable";
/// Where the game notes that it doesn't have to look for them any more.
const VERSIONS: &str = "ForceModels.Versioning";
const TAKEN_OVER: &str = "MigratedFromTeamSkins";
/// The names of the files, without their ending. `Malcolm_New` is Taye.
const MODELS: [&str; 7] = [
    "Malcolm_New",
    "CH_Sapphire",
    "CH_NecrisFemale",
    "CH_NecrisFemaleCoat",
    "CH_NecrisFemaleHair",
    "CH_NecrisMale",
    "CH_NecrisMaleAlt",
];

/// How the settings are now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Migrated {
    /// As they should be already. Nothing was written.
    Already,
    /// As they should be since now. This folder has a copy of the file as it was.
    Now(PathBuf),
    /// There is no such file yet. Nothing was made.
    NoFile,
    /// The game has to take over the player's settings of MutTeamSkins first,
    /// and couldn't after this. Nothing was written. To be asked again when it
    /// has run.
    Later,
}

/// Why the settings are as they were. Another try is worth it once the player
/// did something about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotMigrated {
    /// The list is there twice, or in a way that could mean several things, or
    /// the file is no text.
    Unclear,
    /// The file is read-only, or it or a folder on the way is a link.
    Unsafe,
    /// It couldn't be copied or written.
    Failed,
}

/// Do what `migration` asks for in `profile`, if it isn't done yet. The caller
/// sees to it that no game runs and nothing else writes there.
///
/// # Errors
///
/// [`NotMigrated`]; the file is as it was.
pub fn migrate(migration: ProfileMigration, profile: &Path) -> Result<Migrated, NotMigrated> {
    migrate_with(migration, profile, &mut |_, _| Ok(()))
}

pub(super) fn migrate_with(
    migration: ProfileMigration,
    profile: &Path,
    probe: Probe<'_>,
) -> Result<Migrated, NotMigrated> {
    let ProfileMigration::ForceModels329V1 = migration;
    let folder = profile.join("Saved").join("Config");
    let old = read_season(profile, &folder, "Mod.ini").map_err(|_| NotMigrated::Unsafe)?;
    let Some(old) = old else {
        return Ok(Migrated::NoFile);
    };
    if is_game_first(&old)? {
        return Ok(Migrated::Later);
    }
    let Some(new) = completed(&old)? else {
        return Ok(Migrated::Already);
    };
    let change = Change {
        file: 0,
        path: folder.join("Mod.ini"),
        old: Some(old),
        new,
    };
    match write(profile, &[change], probe) {
        Ok(Some(backup)) => Ok(Migrated::Now(backup)),
        _ => Err(NotMigrated::Failed),
    }
}

/// How the text of a file is written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    /// With or without the three bytes that say so.
    Utf8 {
        marked: bool,
    },
    Utf16 {
        big: bool,
    },
}

impl Encoding {
    /// As the engine tells them apart.
    fn read(bytes: &[u8]) -> Option<(Self, String)> {
        let units = |bytes: &[u8], big: bool| {
            let pairs = bytes.chunks_exact(2).map(|pair| [pair[0], pair[1]]);
            let unit = if big {
                u16::from_be_bytes
            } else {
                u16::from_le_bytes
            };
            String::from_utf16(&pairs.map(unit).collect::<Vec<_>>()).ok()
        };
        let (encoding, text) = match bytes {
            [0xFF, 0xFE, rest @ ..] if rest.len() % 2 == 0 => {
                (Self::Utf16 { big: false }, units(rest, false)?)
            }
            [0xFE, 0xFF, rest @ ..] if rest.len() % 2 == 0 => {
                (Self::Utf16 { big: true }, units(rest, true)?)
            }
            _ => {
                let rest = bytes.strip_prefix(b"\xEF\xBB\xBF");
                let text = std::str::from_utf8(rest.unwrap_or(bytes)).ok()?;
                let marked = rest.is_some();
                (Self::Utf8 { marked }, text.to_string())
            }
        };
        // The engine would stop reading there.
        (!text.contains('\0')).then_some((encoding, text))
    }

    fn write(self, text: &str) -> Vec<u8> {
        match self {
            Self::Utf8 { marked } => {
                let mark: &[u8] = if marked { b"\xEF\xBB\xBF" } else { b"" };
                [mark, text.as_bytes()].concat()
            }
            Self::Utf16 { big } => {
                let bytes = |unit: u16| {
                    if big {
                        unit.to_be_bytes()
                    } else {
                        unit.to_le_bytes()
                    }
                };
                let units = [0xFEFF].into_iter().chain(text.encode_utf16());
                units.flat_map(bytes).collect()
            }
        }
    }
}

/// The text of the file `old`, if the same file can be made of it again. So what
/// isn't touched comes out as it went in.
fn read(old: &[u8]) -> Result<(Encoding, String), NotMigrated> {
    Encoding::read(old)
        .filter(|(encoding, text)| encoding.write(text) == old)
        .ok_or(NotMigrated::Unclear)
}

/// Whether the game still takes over the settings of MutTeamSkins, as it
/// decides that itself.
fn is_game_first(old: &[u8]) -> Result<bool, NotMigrated> {
    let (_, text) = read(old)?;
    let (mut theirs, mut inside) = (false, false);
    let (mut done, mut open) = (false, false);
    for line in ini::lines(&text) {
        if let Some(name) = section(&line) {
            if name.eq_ignore_ascii_case(SECTION) {
                return Ok(false);
            }
            theirs |= name.eq_ignore_ascii_case(OLD);
            inside = name.eq_ignore_ascii_case(VERSIONS);
            continue;
        }
        if let Some((key, value)) = entry(&line).filter(|_| inside) {
            if key.eq_ignore_ascii_case(TAKEN_OVER) {
                let set = is_set(value);
                (done, open) = (done || set, open || !set);
            }
        }
    }
    // It says both, and which one counts is up to the engine.
    if theirs && done && open {
        return Err(NotMigrated::Unclear);
    }
    Ok(theirs && !done)
}

/// Whether the engine reads `value` as a number other than 0.
fn is_set(value: &str) -> bool {
    let value = value.trim().trim_start_matches('"').trim_start();
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let digits = digits.chars().take_while(char::is_ascii_digit);
    digits.into_iter().any(|digit| digit != '0')
}

/// What the engine reads in `text`: the names on the list, if there is exactly
/// one, and every other line with its section.
fn as_engine(text: &str) -> (Option<Vec<String>>, Vec<(String, String)>) {
    let mut lists = Vec::new();
    let mut others = Vec::new();
    let (mut name, mut inside) = (String::new(), false);
    for line in ini::lines(text) {
        if let Some(found) = section(&line) {
            name = found.to_ascii_lowercase();
            inside = found.eq_ignore_ascii_case(SECTION);
            if inside {
                continue;
            }
        } else if let Some((key, value)) = entry(&line).filter(|_| inside) {
            if is_list(key) {
                let names = value.trim_matches('"').split(',');
                let names = names.map(|name| name.trim().to_ascii_lowercase());
                lists.push((key == plain(key)).then(|| names.collect::<Vec<_>>()));
                continue;
            }
        }
        others.push((name.clone(), line));
    }
    let list = if lists.len() == 1 { lists.pop() } else { None };
    (list.flatten(), others)
}

/// `key` without the signs that say what to do with a value. What they mean
/// depends on who reads the file.
fn plain(key: &str) -> &str {
    key.trim_start_matches(['+', '-', '.', '!']).trim_start()
}

fn is_list(key: &str) -> bool {
    plain(key).eq_ignore_ascii_case(KEY)
}

/// Whether the engine finds every model on the one list of `new`, and everything
/// else as in `old`.
fn is_sound(old: &str, new: &str) -> bool {
    let (list, others) = as_engine(new);
    let complete = list.is_some_and(|names| {
        let mut models = MODELS.iter().map(|model| model.to_ascii_lowercase());
        models.all(|model| names.contains(&model))
    });
    complete && others == as_engine(old).1
}

/// The file `old` with every model on the list, or `None` if they are.
fn completed(old: &[u8]) -> Result<Option<Vec<u8>>, NotMigrated> {
    let (encoding, text) = read(old)?;
    let addition = addition(&text)?;
    let new = match &addition {
        Some((at, more)) => [&text[..*at], more, &text[*at..]].concat(),
        None => text.clone(),
    };
    if !is_sound(&text, &new) {
        return Err(NotMigrated::Unclear);
    }
    if addition.is_none() {
        return Ok(None);
    }
    let new = encoding.write(&new);
    if new.len() > MAX_BYTES {
        return Err(NotMigrated::Failed);
    }
    Ok(Some(new))
}

/// A line without its end and without a remark behind it: where it starts, and
/// what counts of it.
struct Line<'a> {
    start: usize,
    text: &'a str,
    /// Where the next one starts.
    next: usize,
}

fn lines(text: &str) -> impl Iterator<Item = Line<'_>> {
    let mut start = 0;
    std::iter::from_fn(move || {
        let rest = text.get(start..).filter(|rest| !rest.is_empty())?;
        let len = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let end = if rest[len..].starts_with("\r\n") {
            2
        } else {
            usize::from(len < rest.len())
        };
        let line = Line {
            start,
            text: without_remark(&rest[..len]).trim_end(),
            next: start + len + end,
        };
        start = line.next;
        Some(line)
    })
}

/// `line` up to the first `//` outside quotes.
fn without_remark(line: &str) -> &str {
    let mut quoted = false;
    for (at, sign) in line.char_indices() {
        quoted ^= sign == '"';
        if !quoted && line[at..].starts_with("//") {
            return &line[..at];
        }
    }
    line
}

/// What has to be added to `text`, and where. `None`: nothing.
fn addition(text: &str) -> Result<Option<(usize, String)>, NotMigrated> {
    // Where the line after the section's name starts, and its one list.
    let mut ours = None;
    let mut list = None;
    let mut inside = false;
    for line in lines(text) {
        if let Some(name) = section(line.text) {
            inside = name.eq_ignore_ascii_case(SECTION);
            if inside && ours.replace(line.next).is_some() {
                return Err(NotMigrated::Unclear);
            }
            continue;
        }
        let Some((key, value)) = entry(line.text).filter(|(key, _)| inside && is_list(key)) else {
            continue;
        };
        let end = line.start + line.text.len();
        if plain(key) != key || list.replace((value, end)).is_some() {
            return Err(NotMigrated::Unclear);
        }
    }

    let end_of_line = end_of_line(text);
    let Some((value, end)) = list else {
        let models = format!("{KEY}={}", MODELS.join(","));
        return Ok(Some(match ours {
            Some(at) if text[..at].ends_with(['\r', '\n']) => (at, models + end_of_line),
            Some(at) => (at, format!("{end_of_line}{models}")),
            None => {
                let before = match text {
                    "" => String::new(),
                    _ if text.ends_with(['\r', '\n']) => end_of_line.into(),
                    _ => end_of_line.repeat(2),
                };
                let section = format!("[{SECTION}]{end_of_line}{models}{end_of_line}");
                (text.len(), before + &section)
            }
        }));
    };
    // In quotes as a whole, or without any.
    let (names, end) = match value.strip_prefix('"') {
        Some(rest) => (rest.strip_suffix('"').ok_or(NotMigrated::Unclear)?, end - 1),
        None => (value, end),
    };
    // These would end the line early, or go on in the next one.
    if names.contains(['"', '\\', '{', '}', '|']) {
        return Err(NotMigrated::Unclear);
    }
    let there: Vec<&str> = names.split(',').map(str::trim).collect();
    let missing: Vec<&str> = MODELS
        .into_iter()
        .filter(|model| !there.iter().any(|name| name.eq_ignore_ascii_case(model)))
        .collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let apart = !matches!(there.last(), Some(&""));
    let comma = if apart { "," } else { "" };
    Ok(Some((end, format!("{comma}{}", missing.join(",")))))
}

/// How the lines of `text` end, by its first one.
fn end_of_line(text: &str) -> &'static str {
    let first = text.find(['\r', '\n']).map(|at| &text[at..]);
    match first {
        Some(rest) if rest.starts_with("\r\n") => "\r\n",
        Some(rest) if rest.starts_with('\n') => "\n",
        Some(_) => "\r",
        None if cfg!(windows) => "\r\n",
        None => "\n",
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::import::Step;
    use super::*;

    const ALL: &str = "Malcolm_New,CH_Sapphire,CH_NecrisFemale,CH_NecrisFemaleCoat,\
                       CH_NecrisFemaleHair,CH_NecrisMale,CH_NecrisMaleAlt";
    const V1: ProfileMigration = ProfileMigration::ForceModels329V1;

    fn utf16(text: &str, big: bool) -> Vec<u8> {
        Encoding::Utf16 { big }.write(text)
    }

    /// The text of a file, after the change. `None`: it stays as it is.
    fn after(text: &str) -> Result<Option<String>, NotMigrated> {
        let new = completed(text.as_bytes())?;
        Ok(new.map(|new| String::from_utf8(new).unwrap()))
    }

    #[test]
    fn the_list_is_the_one_that_was_agreed_on() {
        assert_eq!(MODELS.join(","), ALL);
        let default = after("[UTPUGS_STATS]\r\nSendStats=False\r\n")
            .unwrap()
            .unwrap();
        let expected = format!(
            "[UTPUGS_STATS]\r\nSendStats=False\r\n\r\n[ForceModels]\r\nAllowModels={ALL}\r\n"
        );
        assert_eq!(default, expected);
    }

    #[test]
    fn only_what_is_missing_is_added() {
        let rest = "CH_NecrisFemale,CH_NecrisFemaleCoat,CH_NecrisFemaleHair,CH_NecrisMale,\
                    CH_NecrisMaleAlt";
        for (before, expected) in [
            // No section, with and without a last line end.
            ("[A]\nB=1", format!("[A]\nB=1\n\n[ForceModels]\nAllowModels={ALL}\n")),
            ("[A]\nB=1\n", format!("[A]\nB=1\n\n[ForceModels]\nAllowModels={ALL}\n")),
            ("[A]\rB=1\r", format!("[A]\rB=1\r\r[ForceModels]\rAllowModels={ALL}\r")),
            // A section without the list: behind its name, before the rest.
            (
                "[forcemodels]\nbEnabled=True\n[B]\nAllowModels=x\n",
                format!(
                    "[forcemodels]\nAllowModels={ALL}\nbEnabled=True\n[B]\nAllowModels=x\n"
                ),
            ),
            (
                "[ForceModels] // mine\r\n",
                format!("[ForceModels] // mine\r\nAllowModels={ALL}\r\n"),
            ),
            (
                "\n[ForceModels]",
                format!("\n[ForceModels]\nAllowModels={ALL}"),
            ),
            // A list with others, in the player's order and spelling.
            (
                "[ForceModels]\nAllowModels=Mine, ch_sapphire ,Yours,MALCOLM_NEW\nX=1\n",
                format!(
                    "[ForceModels]\nAllowModels=Mine, ch_sapphire ,Yours,MALCOLM_NEW,{rest}\nX=1\n"
                ),
            ),
            ("[ForceModels]\nAllowModels=\n", format!("[ForceModels]\nAllowModels={ALL}\n")),
            ("[ForceModels]\n allowmodels = A, \t\n", format!("[ForceModels]\n allowmodels = A,{ALL} \t\n")),
            (
                "[ForceModels]\nAllowModels=A // not B,C\n",
                format!("[ForceModels]\nAllowModels=A,{ALL} // not B,C\n"),
            ),
            (
                "[ForceModels]\nAllowModels=\"A,B\" // c\n",
                format!("[ForceModels]\nAllowModels=\"A,B,{ALL}\" // c\n"),
            ),
            ("[ForceModels]\nAllowModels=\"\"", format!("[ForceModels]\nAllowModels=\"{ALL}\"")),
            // The engine finds its section here, and puts both together.
            (
                "[A]|[ForceModels]\nX=1\n",
                format!("[A]|[ForceModels]\nX=1\n\n[ForceModels]\nAllowModels={ALL}\n"),
            ),
            // What looks like one and isn't.
            (
                "[ForceModels]\n;AllowModels=A\n//AllowModels=B\nAllowModels2=C\n",
                format!(
                    "[ForceModels]\nAllowModels={ALL}\n;AllowModels=A\n//AllowModels=B\nAllowModels2=C\n"
                ),
            ),
            (
                "[ForceModels.Red]\nAllowModels=A\n [ForceModels]\n",
                format!(
                    "[ForceModels.Red]\nAllowModels=A\n [ForceModels]\n\n[ForceModels]\nAllowModels={ALL}\n"
                ),
            ),
        ] {
            let found = after(before).unwrap().expect(before);
            assert_eq!(found, expected, "{before:?}");
            // And then it is done.
            assert_eq!(after(&found), Ok(None), "{before:?}");
        }
        let nothing = after("").unwrap().unwrap();
        assert!(nothing.starts_with("[ForceModels]"), "{nothing:?}");
        // All there, whatever the order and the spelling.
        let mut names: Vec<_> = ALL.split(',').map(str::to_uppercase).collect();
        names.reverse();
        let done = format!("[FORCEMODELS]\nALLOWMODELS= {} ,x\n", names.join(" , "));
        assert_eq!(after(&done), Ok(None));
    }

    #[test]
    fn every_encoding_stays_what_it_is() {
        let text =
            "[Clan]\r\nName=f\u{f3}x \u{5fcd} \u{1f98a}\r\n[ForceModels]\r\nAllowModels=Mine\r\n";
        let expected = text.replace("=Mine", &format!("=Mine,{ALL}"));
        let marked = |text: &str| [b"\xEF\xBB\xBF", text.as_bytes()].concat();
        for (before, after) in [
            (text.as_bytes().to_vec(), expected.as_bytes().to_vec()),
            (marked(text), marked(&expected)),
            (utf16(text, false), utf16(&expected, false)),
            (utf16(text, true), utf16(&expected, true)),
        ] {
            assert_eq!(completed(&before), Ok(Some(after.clone())));
            assert_eq!(completed(&after), Ok(None));
        }
        assert_eq!(utf16("a", false), [0xFF, 0xFE, b'a', 0]);
        assert_eq!(utf16("a", true), [0xFE, 0xFF, 0, b'a']);
    }

    #[test]
    fn what_is_not_clear_stays() {
        for before in [
            "[ForceModels]\nAllowModels=A\nAllowModels=B\n",
            "[ForceModels]\nAllowModels=A\n[B]\n[FORCEMODELS]\nC=1\n",
            "[ForceModels]\n+AllowModels=A\n",
            "[ForceModels]\nAllowModels=A\n-AllowModels=B\n",
            "[ForceModels]\nAllowModels=\"A\n",
            "[ForceModels]\nAllowModels=\"A\",\"B\"\n",
            "[ForceModels]\nAllowModels=A,\"B\"\n",
            "[ForceModels]\nAllowModels=A,\\\nB\n",
            "[ForceModels]\nAllowModels={A,B}\n",
            "[ForceModels]\nAllowModels=A|B\n",
            "[ForceModels]\nAllowModels=A\0B\n",
            // Lines the engine takes apart, or together.
            "[ForceModels]|AllowModels=A\nX=1\n",
            "[ForceModels]\nX=1|AllowModels=A\n",
            "[ForceModels]\nX=1|+AllowModels=A\n",
            "[A]\nB=1\\\n[ForceModels]\nX=1\n",
            "[A]\nB={1\n",
            "[A]\nB=1 // {\n",
            "[ForceModels]\nX=1\nAllowModels=A\\\n,B\n",
            "[ForceModels]\nX={\nAllowModels=A\n}\n",
        ] {
            assert_eq!(after(before), Err(NotMigrated::Unclear), "{before:?}");
        }
        for before in [
            b"[Clan]\nName=f\xF3x\n".to_vec(),
            // Half a sign, and a pair without its other half.
            [utf16("[A]", false), vec![b'x']].concat(),
            vec![0xFF, 0xFE, 0x00, 0xD8],
            // Without the mark that says what it is.
            utf16("[A]\n", false)[2..].to_vec(),
        ] {
            assert_eq!(completed(&before), Err(NotMigrated::Unclear), "{before:?}");
        }
    }

    /// What a player of UT4 4.15 may have from MutTeamSkins.
    const TEAM_SKINS: &str = "[TeamSkins.Enable]\r\nStyle=2\r\nEverything=1\r\n\r\n\
                              [TeamSkins.SkinColour.Enemy]\r\nH=293.478241\r\n";

    /// The game only takes those over while there is no section for its own, and
    /// while it hasn't noted that it has. Then nothing is written before it did.
    #[test]
    fn the_game_takes_over_the_old_settings_first() {
        let versions = |value: &str| {
            format!("{TEAM_SKINS}[ForceModels.Versioning]\r\nMigratedFromTeamSkins={value}\r\n")
        };
        for (text, first) in [
            (TEAM_SKINS.to_string(), true),
            // Several lines in one, and one over several.
            ("[TeamSkins.Enable]|Style=2\r\nArmour=1\r\n".into(), true),
            ("[A]\r\nB=1|[TeamSkins.Enable]|Style=2\r\n".into(), true),
            (versions("0|X=1"), true),
            (versions("0").replace("MigratedF", "X=1|MigratedF"), true),
            (
                format!("[A]\r\nB={{1\r\n[ForceModels]\r\n}}\r\n{TEAM_SKINS}"),
                true,
            ),
            ("[teamskins.enable]".into(), true),
            (versions("0"), true),
            (versions(""), true),
            (versions("True"), true),
            (versions("1").replace("Migrated", ";Migrated"), true),
            (versions("1").replace("Migrated", "+Migrated"), true),
            (versions("1").replace("[ForceModels.V", "[Mine.V"), true),
            (
                format!("{TEAM_SKINS}[ForceModels.Model.Enemy]\r\nH=1\r\n"),
                true,
            ),
            (versions("1"), false),
            (versions("\"1\""), false),
            (versions(" 01 // done"), false),
            (versions("1|X=1"), false),
            (
                versions("0").replace("MigratedFromTeamSkins=0", "X=1|MigratedFromTeamSkins=1"),
                false,
            ),
            (
                format!("{TEAM_SKINS}X=1 | [A]|[ForceModels]|Style=1\r\nB=1\r\n"),
                false,
            ),
            (versions("-2").to_uppercase(), false),
            // The game leaves one alone that is there, also an empty one.
            (format!("{TEAM_SKINS}[ForceModels]\r\n"), false),
            (format!("[FORCEMODELS]\r\nStyle=1\r\n{TEAM_SKINS}"), false),
            // Not what it looks for.
            (TEAM_SKINS.replace(".Enable", ""), false),
            (TEAM_SKINS.replace("[TeamSkins.E", ";[TeamSkins.E"), false),
            (String::new(), false),
        ] {
            assert_eq!(is_game_first(text.as_bytes()), Ok(first), "{text:?}");
            for marked in [utf16(&text, false), utf16(&text, true)] {
                assert_eq!(is_game_first(&marked), Ok(first), "{text:?}");
            }
            let (_dir, profile) = profile(Some(text.as_bytes()));
            let before = all_files(&profile);
            let migrated = migrate(V1, &profile);
            if first {
                assert_eq!(migrated, Ok(Migrated::Later), "{text:?}");
                assert_eq!(all_files(&profile), before, "{text:?}");
            } else {
                assert!(matches!(migrated, Ok(Migrated::Now(_))), "{text:?}");
            }
        }
        // Done and not done.
        let both = versions("1\r\nMigratedFromTeamSkins=0");
        assert_eq!(is_game_first(both.as_bytes()), Err(NotMigrated::Unclear));
        let both = both.replace("[TeamSkins.Enable]", "[Mine]");
        assert_eq!(is_game_first(both.as_bytes()), Ok(false));
    }

    /// A profile with that `Mod.ini`, if any.
    fn profile(ini: Option<&[u8]>) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profiles").join("329");
        let config = profile.join("Saved").join("Config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("Engine.ini"), "[Other]\n").unwrap();
        if let Some(ini) = ini {
            fs::write(config.join("Mod.ini"), ini).unwrap();
        }
        (dir, profile)
    }

    fn all_files(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(all_files(&path));
            } else {
                found.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
        found.sort();
        found
    }

    #[test]
    fn a_file_is_copied_changed_once_and_then_left_alone() {
        let old = b"[HUD]\r\nScale=0.9\r\n[ForceModels]\r\nAllowModels=Mine\r\n";
        let (_dir, profile) = profile(Some(old));
        let ini = profile.join("Saved/Config/Mod.ini");
        let Ok(Migrated::Now(backup)) = migrate(V1, &profile) else {
            panic!("not changed");
        };
        let new = fs::read(&ini).unwrap();
        let expected = format!("[HUD]\r\nScale=0.9\r\n[ForceModels]\r\nAllowModels=Mine,{ALL}\r\n");
        assert_eq!(new, expected.as_bytes());
        assert_eq!(fs::read(backup.join("Saved/Config/Mod.ini")).unwrap(), old);
        let all = all_files(&profile);
        assert_eq!(all.len(), 3);
        let written = fs::metadata(&ini).unwrap().modified().unwrap();
        for _ in 0..3 {
            assert_eq!(migrate(V1, &profile), Ok(Migrated::Already));
        }
        assert_eq!(all_files(&profile), all);
        assert_eq!(fs::metadata(&ini).unwrap().modified().unwrap(), written);
    }

    #[test]
    fn nothing_is_made_where_there_is_nothing() {
        let (dir, profile) = profile(None);
        let before = all_files(dir.path());
        assert_eq!(migrate(V1, &profile), Ok(Migrated::NoFile));
        assert_eq!(migrate(V1, &profile.join("other")), Ok(Migrated::NoFile));
        assert_eq!(all_files(dir.path()), before);
    }

    #[test]
    fn whatever_goes_wrong_the_file_stays() {
        let old = b"[ForceModels]\nAllowModels=Mine\n";
        for step in [Step::Backup, Step::Stage, Step::Commit, Step::Check] {
            let (_dir, profile) = profile(Some(old));
            let ini = profile.join("Saved/Config/Mod.ini");
            let result = migrate_with(V1, &profile, &mut |at, _| {
                if at == step {
                    return Err(std::io::ErrorKind::Other.into());
                }
                Ok(())
            });
            assert_eq!(result, Err(NotMigrated::Failed), "{step:?}");
            assert_eq!(fs::read(&ini).unwrap(), old, "{step:?}");
            // And it can be tried again.
            assert!(matches!(migrate(V1, &profile), Ok(Migrated::Now(_))));
        }
        // Somebody wrote to it in between: theirs counts.
        let (_dir, profile) = profile(Some(old));
        let ini = profile.join("Saved/Config/Mod.ini");
        let result = migrate_with(V1, &profile, &mut |at, path| {
            if at == Step::Commit {
                fs::write(path, "[Mine]\n")?;
            }
            Ok(())
        });
        assert_eq!(result, Err(NotMigrated::Failed));
        assert_eq!(fs::read(&ini).unwrap(), b"[Mine]\n");
    }

    #[test]
    fn a_file_that_is_not_ours_to_change_stays() {
        let old = b"[ForceModels]\nAllowModels=Mine\n";
        let (_dir, folder) = profile(Some(old));
        let ini = folder.join("Saved/Config/Mod.ini");
        // Somebody wants it to stay as it is.
        let mut permissions = fs::metadata(&ini).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&ini, permissions.clone()).unwrap();
        assert_eq!(migrate(V1, &folder), Err(NotMigrated::Unsafe));
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&ini, permissions).unwrap();
        // Another name for a file somewhere else.
        let other = folder.join("other.ini");
        fs::rename(&ini, &other).unwrap();
        fs::hard_link(&other, &ini).unwrap();
        assert_eq!(migrate(V1, &folder), Err(NotMigrated::Unsafe));
        fs::remove_file(&ini).unwrap();
        fs::create_dir(&ini).unwrap();
        assert_eq!(migrate(V1, &folder), Err(NotMigrated::Unsafe));
        assert_eq!(fs::read(&other).unwrap(), old);
        // An unclear one doesn't even get a copy.
        let (_dir, folder) = profile(Some(b"[ForceModels]\nAllowModels=A\nAllowModels=B\n"));
        let before = all_files(&folder);
        assert_eq!(migrate(V1, &folder), Err(NotMigrated::Unclear));
        assert_eq!(all_files(&folder), before);
    }
}
