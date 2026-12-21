//! Reading and editing Unreal Engine 1 `.ini` files (`UnrealTournament.ini`,
//! `User.ini`, `InstaGibPlus.ini`).
//!
//! The launcher applies a handful of settings to a player's own files, so an
//! edit must leave every other byte alone: comments, blank lines, repeated keys
//! (`Paths=` in `[Core.System]`, `ServerPackages=` in `[Engine.GameEngine]`),
//! each line's own terminator, and the file's encoding. The UT4 ini code in
//! [`crate::config`] normalises all of those, so this module keeps the file as
//! a list of raw lines and only ever rewrites the lines an edit is about.
//!
//! The format as the game reads it, which reads and edits here follow:
//!
//! - A line ends at a CR, an LF or a CRLF. A file may mix them; each line
//!   keeps its own ending when the file is written back.
//! - A line that starts with `[` and ends with `]` is a section header. The
//!   name is everything between the brackets, spaces included, and names
//!   compare with ASCII case ignored. A line with anything before the `[` or
//!   after the `]` is not a header, so it does not end the section above it.
//! - A name that heads two sections is one section: the game adds the later
//!   section's entries to the earlier one's. Reads and edits here act on
//!   every section of that name.
//! - `Key=Value` splits at the first `=`, so a value may itself contain `=`.
//!   The key is everything before the `=`, spaces included: `Key =1` is not
//!   the key `Key`, so such a line is never read or changed as `Key`. Keys
//!   compare with ASCII case ignored, and an index is part of the key:
//!   `CrosshairLayers[3]` and `CrosshairLayers[13]` are different keys.
//! - A value is read without the spaces and tabs at its end; then a value
//!   that starts and ends with `"` is read without those two quotes. So
//!   `Key="-1"` followed by blanks reads as `-1`, while the blanks before a
//!   value stay and keep its quotes (`Key= "x"` reads as ` "x"`).
//! - A key may repeat. A list such as `Paths` reads every occurrence; a
//!   single setting takes the value of the last one.
//! - A line starting with `;` is a comment.
//!
//! A file that starts with a byte order mark but does not decode in that
//! encoding is kept as it is: it reads as having no sections, and every edit
//! is refused ([`IniError::Undecodable`]).

use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;

use tempfile::NamedTempFile;
use thiserror::Error;

use crate::fs_util::annotate;

/// The bytes of the file at `path` inside a game tree the launcher made: its
/// name is looked at without following it first, and a link or junction is
/// refused before anything opens or reads what it points to. The folders on
/// the way are checked by the caller as before. A missing file is an error
/// of kind [`io::ErrorKind::NotFound`].
///
/// # Errors
///
/// A link, with the sentence for the player; any I/O error reading the file,
/// annotated with its path.
pub(crate) fn read_game_file(path: &Path) -> io::Result<Vec<u8>> {
    let read = |e| annotate(e, "read", path);
    if super::links::kind(path).map_err(read)? == super::links::Kind::Link {
        return Err(link_refusal(path));
    }
    std::fs::read(path).map_err(read)
}

/// Why the game file at `path` is not read: its name is a link or junction.
/// The one sentence every reader of a game file gives the player.
pub(crate) fn link_refusal(path: &Path) -> io::Error {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    io::Error::other(format!(
        "{name} in the game's {folder} folder is a link to a file somewhere else. Put the file itself there in place of the link."
    ))
}

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: &[u8] = &[0xFF, 0xFE];

/// An edit the launcher refused because it would not have written what the
/// caller asked for.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IniError {
    /// A section name that is empty, spans lines or contains `]`, any of
    /// which would write a header that reads back as something else.
    #[error("invalid ini section name {name:?}: {reason}")]
    InvalidSection {
        /// The name as passed in.
        name: String,
        /// What is wrong with it.
        reason: &'static str,
    },

    /// A key that is empty, spans lines, contains `=` or starts with `;` or
    /// `[`, any of which would write a line that does not read back as that
    /// key.
    #[error("invalid ini key {key:?}: {reason}")]
    InvalidKey {
        /// The key as passed in.
        key: String,
        /// What is wrong with it.
        reason: &'static str,
    },

    /// A value that spans lines, which would inject further lines.
    #[error("invalid value for ini key {key:?}: {reason}")]
    InvalidValue {
        /// The key the value was meant for.
        key: String,
        /// What is wrong with the value.
        reason: &'static str,
    },

    /// Text with a character the file's single-byte code page cannot hold.
    /// Writing it would silently corrupt the file, so the edit is refused.
    #[error("{ch:?} in {text:?} cannot be written to an ini file in a single-byte code page")]
    Unrepresentable {
        /// The section name, key or value holding the character.
        text: String,
        /// The first character above U+00FF in it.
        ch: char,
    },

    /// The file starts with a byte order mark but its text is not valid in
    /// that encoding. How the game reads such a file is not known, so the
    /// launcher does not change it.
    #[error("the file's text encoding is damaged, so it was left unchanged")]
    Undecodable,
}

/// An ini file held as its raw lines, so it writes back byte for byte except
/// for the lines an edit touched.
///
/// [`IniDoc::parse`] accepts any bytes: UTF-16 LE with a BOM, UTF-8 with or
/// without a BOM, and otherwise a single-byte Windows code page whose bytes
/// are kept as the characters U+0000..U+00FF, so they round-trip without the
/// code page being known. A file of plain ASCII reads as UTF-8, so text added
/// to it is written as UTF-8. A file with a BOM whose text does not decode
/// is kept as one opaque block that cannot be edited. [`IniDoc::to_bytes`]
/// writes back in the encoding that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IniDoc {
    encoding: Encoding,
    lines: Vec<Line>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8 {
        bom: bool,
    },
    Utf16Le,
    SingleByte,
    /// A UTF-16 LE or UTF-8 BOM followed by text that does not decode in
    /// that encoding. The whole file, BOM included, is one line of
    /// single-byte characters with no ending, so it reads as no sections and
    /// writes back unchanged.
    Broken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    /// The line without its terminator.
    text: String,
    /// `None` only for a last line the file did not end with a newline.
    eol: Option<Eol>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eol {
    Lf,
    CrLf,
    Cr,
}

impl Eol {
    fn as_str(self) -> &'static str {
        match self {
            Eol::Lf => "\n",
            Eol::CrLf => "\r\n",
            Eol::Cr => "\r",
        }
    }
}

impl IniDoc {
    /// Parse `bytes` as an ini file. Never fails: bytes that are neither
    /// UTF-16 nor UTF-8 are read as a single-byte code page, and any line that
    /// is not a header or a `Key=Value` is kept as an opaque line.
    pub fn parse(bytes: &[u8]) -> Self {
        let (encoding, text) = decode(bytes);
        let lines = if encoding == Encoding::Broken {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Line { text, eol: None }]
            }
        } else {
            split_lines(&text)
        };
        Self { encoding, lines }
    }

    /// The file's bytes in the encoding it was read in. Equal to the parsed
    /// input when nothing was edited.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self.encoding {
            Encoding::Utf8 { bom: true } => out.extend_from_slice(UTF8_BOM),
            Encoding::Utf16Le => out.extend_from_slice(UTF16_LE_BOM),
            Encoding::Utf8 { bom: false } | Encoding::SingleByte | Encoding::Broken => {}
        }
        for line in &self.lines {
            self.encoding.encode(&line.text, &mut out);
            if let Some(eol) = line.eol {
                self.encoding.encode(eol.as_str(), &mut out);
            }
        }
        out
    }

    /// Whether the file starts with a byte order mark but its text does not
    /// decode. Such a file reads as having no sections, and every edit is
    /// refused with [`IniError::Undecodable`].
    #[must_use]
    pub fn is_undecodable(&self) -> bool {
        self.encoding == Encoding::Broken
    }

    /// Read and parse the file at `path`, a file of a game tree the launcher
    /// made ([`read_game_file`]: a link or junction is refused before it is
    /// read). The folder the player picks for an import is read by its own
    /// rule, never through this.
    ///
    /// # Errors
    ///
    /// Any I/O error reading the file, annotated with its path; a link with
    /// [`read_game_file`]'s sentence alone. A missing file is an error of
    /// kind [`io::ErrorKind::NotFound`]; whether that matters is the
    /// caller's call.
    pub fn load(path: &Path) -> io::Result<Self> {
        let bytes = read_game_file(path)?;
        Ok(Self::parse(&bytes))
    }

    /// Write the file to `path` atomically, for a tree no game runs from (the
    /// one being built, a scratch copy); the game in use is written only
    /// inside the boundary ([`super::tune::apply`], [`super::commit`]).
    /// The bytes go to a temp file in
    /// the same directory, are flushed to disk, and the temp file is renamed
    /// over `path`, so a crash leaves either the old file or the new one. The
    /// rename is retried briefly on a transient lock (an AV scan, the game
    /// still closing). A read-only target is not made writable; the save
    /// fails instead.
    ///
    /// # Errors
    ///
    /// Any I/O error creating, writing or syncing the temp file, or renaming
    /// it into place, annotated with the step and path that failed.
    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = self.staged_beside(path)?;
        super::commit::persist_over(tmp, path).map_err(|e| annotate(e, "replace ini", path))
    }

    /// The file's bytes in a temporary file beside `path`, flushed to disk
    /// and closed, ready to be moved over it.
    ///
    /// # Errors
    ///
    /// Any I/O error creating, writing or syncing the temp file, annotated.
    pub(crate) fn staged_beside(&self, path: &Path) -> io::Result<tempfile::TempPath> {
        let dir = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        let mut tmp =
            NamedTempFile::new_in(dir).map_err(|e| annotate(e, "create temp ini", dir))?;
        tmp.write_all(&self.to_bytes())
            .map_err(|e| annotate(e, "write temp ini", tmp.path()))?;
        let at = tmp.path().to_path_buf();
        super::commit::finish(tmp).map_err(|e| annotate(e, "sync temp ini", &at))
    }

    /// The names of the file's section headers in file order, as written
    /// between the brackets. A name that heads two sections is yielded twice.
    pub fn section_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.lines.iter().filter_map(|l| header_name(&l.text))
    }

    /// Every `Key=Value` line of every `section` header in file order as
    /// `(key, value)`, both exactly as written: the key is everything before
    /// the first `=`, the value everything after it. Comments, blank lines
    /// and other lines are skipped. Empty when the file has no such section.
    pub fn entries(&self, section: &str) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.section_bodies(section)
            .into_iter()
            .flat_map(move |body| self.lines[body].iter())
            .filter_map(|l| {
                let (key, eq) = split_entry(&l.text)?;
                Some((key, &l.text[eq + 1..]))
            })
    }

    /// The value the game uses for `key` in `section`: that of the last
    /// `key` line across every `section` header, as the game reads it
    /// (without the blanks at its end, then without the quotes around it
    /// when it has them; see the module docs).
    #[must_use]
    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        let key = key.trim_ascii();
        self.entries(section)
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .last()
            .map(|(_, v)| as_game_reads(v))
    }

    /// The values of every `key` line across every `section` header, in file
    /// order, each read as [`IniDoc::get`] reads one. This is how a repeated
    /// key such as `Paths` or `ServerPackages` is read.
    #[must_use]
    pub fn get_all(&self, section: &str, key: &str) -> Vec<&str> {
        let key = key.trim_ascii();
        self.entries(section)
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| as_game_reads(v))
            .collect()
    }

    /// Set a single-valued key: the first `key` line of `section` gets
    /// `value` in place, keeping how the key was spelled there, and every
    /// later `key` line of the section, under a repeated header too, is
    /// removed. When the key is absent its line is added after the last
    /// non-blank line of the first `section` header; when the section is
    /// absent it is added at the end of the file, after one blank line.
    ///
    /// # Errors
    ///
    /// [`IniError`] when the section name, key or value would write something
    /// other than that one setting (see the variants), holds a character the
    /// file's encoding cannot, or the file is [`IniError::Undecodable`]. The
    /// document is unchanged on error.
    pub fn set(&mut self, section: &str, key: &str, value: &str) -> Result<(), IniError> {
        self.set_all(section, key, &[value])
    }

    /// Set a repeated key: every `key` line of `section`, under a repeated
    /// header too, is replaced by one line per entry of `values`, placed where
    /// the first of them was and spelled the way it was. When the key is
    /// absent the lines are added as [`IniDoc::set`] adds one. Empty `values`
    /// removes the key and creates nothing.
    ///
    /// # Errors
    ///
    /// As [`IniDoc::set`], for the section name, the key and each value.
    pub fn set_all(&mut self, section: &str, key: &str, values: &[&str]) -> Result<(), IniError> {
        if self.encoding == Encoding::Broken {
            return Err(IniError::Undecodable);
        }
        let section = valid_section(section)?;
        let key = valid_key(key)?;
        for value in values {
            valid_value(key, value)?;
        }
        for text in [section, key].iter().chain(values) {
            self.encoding.check(text)?;
        }

        let bodies = self.section_bodies(section);
        let Some(first_body) = bodies.first().cloned() else {
            if !values.is_empty() {
                self.append_section(section, key, values);
            }
            return Ok(());
        };
        let hits = self.key_lines(&bodies, key);
        let Some((&first, later)) = hits.split_first() else {
            let at = first_body
                .clone()
                .rev()
                .find(|&i| !self.lines[i].text.trim_ascii().is_empty())
                .map_or(first_body.start, |i| i + 1);
            let lines = values.iter().map(|v| format!("{key}={v}")).collect();
            self.splice(at..at, lines);
            return Ok(());
        };
        // Later lines first, so `first` keeps its index.
        for &i in later.iter().rev() {
            self.splice(i..i + 1, Vec::new());
        }
        let text = &self.lines[first].text;
        let prefix = split_entry(text).map_or(text.len(), |(_, eq)| eq + 1);
        let prefix = &text[..prefix];
        let lines = values.iter().map(|v| format!("{prefix}{v}")).collect();
        self.splice(first..first + 1, lines);
        Ok(())
    }

    /// Remove every `key` line of `section`, under a repeated header too,
    /// returning how many there were. An [`IniError::Undecodable`] file has
    /// no sections, so nothing is removed from it.
    pub fn remove(&mut self, section: &str, key: &str) -> usize {
        let key = key.trim_ascii();
        let bodies = self.section_bodies(section);
        let hits = self.key_lines(&bodies, key);
        for &i in hits.iter().rev() {
            self.splice(i..i + 1, Vec::new());
        }
        hits.len()
    }

    /// Remove every `Key=Value` line for which `drop(section, key, value)`
    /// holds, the key as written before the first `=`, the value as written
    /// after it, and `section` the name of the header above it (empty before
    /// the first header). Only those lines and their own line ends go; every
    /// other byte stays. Returns how many there were. An
    /// [`IniError::Undecodable`] file has no lines to look at, so nothing is
    /// removed from it.
    pub(crate) fn remove_where(&mut self, mut drop: impl FnMut(&str, &str, &str) -> bool) -> usize {
        let mut section = String::new();
        let before = self.lines.len();
        self.lines.retain(|line| {
            if let Some(name) = header_name(&line.text) {
                name.clone_into(&mut section);
                return true;
            }
            !split_entry(&line.text)
                .is_some_and(|(key, eq)| drop(&section, key, &line.text[eq + 1..]))
        });
        before - self.lines.len()
    }

    /// The line indices of the body of every `section` header in file order:
    /// each from the line after the header up to the next header or the end
    /// of the file.
    fn section_bodies(&self, section: &str) -> Vec<Range<usize>> {
        let section = section.trim_ascii();
        let headers: Vec<(usize, &str)> = self
            .lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| header_name(&l.text).map(|name| (i, name)))
            .collect();
        headers
            .iter()
            .enumerate()
            .filter(|(_, (_, name))| name.eq_ignore_ascii_case(section))
            .map(|(n, &(at, _))| {
                let end = headers.get(n + 1).map_or(self.lines.len(), |&(i, _)| i);
                at + 1..end
            })
            .collect()
    }

    /// The indices of the `key` lines in `bodies`, in file order.
    fn key_lines(&self, bodies: &[Range<usize>], key: &str) -> Vec<usize> {
        bodies
            .iter()
            .flat_map(Range::clone)
            .filter(|&i| self.is_key_line(i, key))
            .collect()
    }

    fn is_key_line(&self, i: usize, key: &str) -> bool {
        split_entry(&self.lines[i].text).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key))
    }

    /// The line ending for lines the launcher adds where no neighbour gives
    /// one: that of the first line that has one, or CRLF for a file without
    /// any, as the game writes its ini files on Windows (it reads LF and CR
    /// too).
    fn eol(&self) -> Eol {
        self.lines.iter().find_map(|l| l.eol).unwrap_or(Eol::CrLf)
    }

    /// Add `[section]` with `key` lines at the end of the file, after a blank
    /// line unless the file is empty or already ends with one.
    fn append_section(&mut self, section: &str, key: &str, values: &[&str]) {
        let mut lines = Vec::with_capacity(values.len() + 2);
        if self
            .lines
            .last()
            .is_some_and(|l| !l.text.trim_ascii().is_empty())
        {
            lines.push(String::new());
        }
        lines.push(format!("[{section}]"));
        lines.extend(values.iter().map(|v| format!("{key}={v}")));
        let end = self.lines.len();
        self.splice(end..end, lines);
    }

    /// Replace the lines in `range` with `texts`. New lines end the way the
    /// replaced span did; a pure insertion ends the way the line before it
    /// does, or with the file's ending when that line has none. So a one-line
    /// edit keeps its terminator, and a file without a final newline still
    /// has none afterwards.
    fn splice(&mut self, range: Range<usize>, texts: Vec<String>) {
        let eol = self.eol();
        let unterminated_end =
            range.end == self.lines.len() && self.lines.last().is_some_and(|l| l.eol.is_none());
        let fill = match self.lines[range.clone()].last() {
            Some(replaced) => replaced.eol.unwrap_or(eol),
            None => range
                .start
                .checked_sub(1)
                .and_then(|i| self.lines[i].eol)
                .unwrap_or(eol),
        };
        let start = range.start;
        self.lines.splice(
            range,
            texts.into_iter().map(|text| Line {
                text,
                eol: Some(fill),
            }),
        );
        if unterminated_end {
            // The old last line may now be followed by new ones.
            if let Some(before) = start.checked_sub(1).and_then(|i| self.lines.get_mut(i)) {
                before.eol.get_or_insert(eol);
            }
            if let Some(last) = self.lines.last_mut() {
                last.eol = None;
            }
        }
    }
}

impl Encoding {
    /// Fail when `text` holds a character this encoding cannot write.
    fn check(self, text: &str) -> Result<(), IniError> {
        match self {
            Encoding::Utf8 { .. } | Encoding::Utf16Le => Ok(()),
            Encoding::Broken => Err(IniError::Undecodable),
            Encoding::SingleByte => match text.chars().find(|&c| u32::from(c) > 0xFF) {
                Some(ch) => Err(IniError::Unrepresentable {
                    text: text.to_owned(),
                    ch,
                }),
                None => Ok(()),
            },
        }
    }

    fn encode(self, text: &str, out: &mut Vec<u8>) {
        match self {
            Encoding::Utf8 { .. } => out.extend_from_slice(text.as_bytes()),
            Encoding::Utf16Le => {
                for unit in text.encode_utf16() {
                    out.extend_from_slice(&unit.to_le_bytes());
                }
            }
            // Every char is at most U+00FF: parsing made them from single
            // bytes and `check` keeps the setters from adding higher ones.
            Encoding::SingleByte | Encoding::Broken => {
                out.extend(text.chars().map(|c| c as u8));
            }
        }
    }
}

/// Detect the encoding of `bytes` and decode them. A UTF-16 LE BOM means
/// UTF-16, a UTF-8 BOM means UTF-8; when the text after either does not
/// decode, the file is [`Encoding::Broken`]. Without a BOM, valid UTF-8
/// reads as UTF-8 and anything else one char per byte.
fn decode(bytes: &[u8]) -> (Encoding, String) {
    let single_byte = || -> String { bytes.iter().copied().map(char::from).collect() };
    if let Some(body) = bytes.strip_prefix(UTF16_LE_BOM) {
        return match decode_utf16_le(body) {
            Some(text) => (Encoding::Utf16Le, text),
            None => (Encoding::Broken, single_byte()),
        };
    }
    if let Some(body) = bytes.strip_prefix(UTF8_BOM) {
        return match std::str::from_utf8(body) {
            Ok(text) => (Encoding::Utf8 { bom: true }, text.to_owned()),
            Err(_) => (Encoding::Broken, single_byte()),
        };
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => (Encoding::Utf8 { bom: false }, text.to_owned()),
        Err(_) => (Encoding::SingleByte, single_byte()),
    }
}

fn decode_utf16_le(body: &[u8]) -> Option<String> {
    let units = body.chunks_exact(2);
    if !units.remainder().is_empty() {
        return None;
    }
    char::decode_utf16(units.map(|u| u16::from_le_bytes([u[0], u[1]])))
        .collect::<Result<String, _>>()
        .ok()
}

/// Split `text` into lines, each ending at a CRLF, a lone CR or a lone LF,
/// and remember which one ended it.
fn split_lines(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let Some(end) = rest.find(['\r', '\n']) else {
            lines.push(Line {
                text: rest.to_owned(),
                eol: None,
            });
            break;
        };
        let (eol, len) = match rest.as_bytes()[end..] {
            [b'\r', b'\n', ..] => (Eol::CrLf, 2),
            [b'\r', ..] => (Eol::Cr, 1),
            _ => (Eol::Lf, 1),
        };
        lines.push(Line {
            text: rest[..end].to_owned(),
            eol: Some(eol),
        });
        rest = &rest[end + len..];
    }
    lines
}

/// The name of a `[Section]` header line as written between the brackets,
/// `None` for any other line. The line must start with `[` and end with `]`.
fn header_name(line: &str) -> Option<&str> {
    line.strip_prefix('[')?.strip_suffix(']')
}

/// The key of a `Key=Value` line as written before its first `=`, and the
/// index of that `=`. `None` for comments, lines without `=`, and lines with
/// nothing before the `=` but spaces.
fn split_entry(line: &str) -> Option<(&str, usize)> {
    if line.trim_ascii_start().starts_with(';') {
        return None;
    }
    let eq = line.find('=')?;
    let key = &line[..eq];
    (!key.trim_ascii().is_empty()).then_some((key, eq))
}

/// `value` as the game reads it: the spaces and tabs at its end off first,
/// then the outer `"` pair when it starts and ends with one. In the other
/// order a quoted value with blanks after it would keep its quotes.
fn as_game_reads(value: &str) -> &str {
    let value = value.trim_end_matches([' ', '\t']);
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

fn valid_section(name: &str) -> Result<&str, IniError> {
    let invalid = |reason| IniError::InvalidSection {
        name: name.to_owned(),
        reason,
    };
    let trimmed = name.trim_ascii();
    if trimmed.is_empty() {
        Err(invalid("it is empty"))
    } else if trimmed.contains(['\r', '\n']) {
        Err(invalid("it contains a line break"))
    } else if trimmed.contains(']') {
        Err(invalid("it contains ']'"))
    } else {
        Ok(trimmed)
    }
}

fn valid_key(key: &str) -> Result<&str, IniError> {
    let invalid = |reason| IniError::InvalidKey {
        key: key.to_owned(),
        reason,
    };
    let trimmed = key.trim_ascii();
    if trimmed.is_empty() {
        Err(invalid("it is empty"))
    } else if trimmed.contains(['\r', '\n']) {
        Err(invalid("it contains a line break"))
    } else if trimmed.contains('=') {
        Err(invalid("it contains '='"))
    } else if trimmed.starts_with(';') {
        Err(invalid("it would make the line a comment"))
    } else if trimmed.starts_with('[') {
        Err(invalid("it could make the line a section header"))
    } else {
        Ok(trimmed)
    }
}

fn valid_value(key: &str, value: &str) -> Result<(), IniError> {
    if value.contains(['\r', '\n']) {
        return Err(IniError::InvalidValue {
            key: key.to_owned(),
            reason: "it contains a line break",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trips(bytes: &[u8]) {
        assert_eq!(IniDoc::parse(bytes).to_bytes(), bytes);
    }

    fn utf16(text: &str) -> Vec<u8> {
        let mut out = UTF16_LE_BOM.to_vec();
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    fn set(bytes: &[u8], section: &str, key: &str, value: &str) -> Vec<u8> {
        let mut doc = IniDoc::parse(bytes);
        doc.set(section, key, value).unwrap();
        doc.to_bytes()
    }

    const SYSTEM: &str = "[Core.System]\r\n\
        PurgeCacheDays=30\r\n\
        Paths=../System/*.u\r\n\
        Paths=../Maps/*.unr\r\n\
        Paths=../Textures/*.utx\r\n\
        CachePath=../Cache\r\n";

    #[test]
    fn crlf_file_round_trips_byte_for_byte() {
        round_trips(b"[Engine.Engine]\r\nGameRenderDevice=D3D9Drv.D3D9RenderDevice\r\n\r\n");
    }

    #[test]
    fn lf_file_round_trips_byte_for_byte() {
        round_trips(b"[Engine.Engine]\nGameRenderDevice=OpenGLDrv.OpenGLRenderDevice\n");
    }

    #[test]
    fn mixed_endings_without_final_newline_and_preamble_round_trip() {
        round_trips(b"stray preamble\n; comment\r\n[A]\r\nX=1\nno equals here\r\n\r\nY=2");
        round_trips(b"lone\rcarriage return\n");
        round_trips(b"A\rB\nC\r\nD\n\rE\r\r\nF\r");
        round_trips(b"\r\r\n\n\r");
        round_trips(b"");
        round_trips(b"\n\r\n\n");
    }

    #[test]
    fn a_bare_cr_ends_a_line_and_an_edit_before_it_keeps_what_follows() {
        let bytes = b"[D3D11Drv.D3D11RenderDevice]\r\nLODBias=1\rUseVSync=False\r\n\
            [Engine.Input]\rW=MoveForward\r\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("D3D11Drv.D3D11RenderDevice", "LODBias"), Some("1"));
        assert_eq!(
            doc.get("D3D11Drv.D3D11RenderDevice", "UseVSync"),
            Some("False")
        );
        assert_eq!(doc.get("Engine.Input", "W"), Some("MoveForward"));
        assert_eq!(
            set(bytes, "D3D11Drv.D3D11RenderDevice", "LODBias", "0"),
            b"[D3D11Drv.D3D11RenderDevice]\r\nLODBias=0\rUseVSync=False\r\n\
            [Engine.Input]\rW=MoveForward\r\n"
        );
    }

    #[test]
    fn a_header_after_a_bare_cr_starts_a_new_section() {
        let bytes = b"[A]\nX=1\r[B]\rX=2\n";
        assert_eq!(IniDoc::parse(bytes).get("B", "X"), Some("2"));
        assert_eq!(set(bytes, "A", "X", "9"), b"[A]\nX=9\r[B]\rX=2\n");
        assert_eq!(set(bytes, "B", "X", "8"), b"[A]\nX=1\r[B]\rX=8\n");
    }

    #[test]
    fn every_line_keeps_its_own_ending_and_an_added_line_takes_the_one_before_it() {
        let bytes = b"[A]\rX=1\nY=2\r\n\n[B]\r\nZ=3";
        assert_eq!(set(bytes, "A", "X", "5"), b"[A]\rX=5\nY=2\r\n\n[B]\r\nZ=3");
        assert_eq!(
            set(bytes, "A", "W", "4"),
            b"[A]\rX=1\nY=2\r\nW=4\r\n\n[B]\r\nZ=3"
        );
        assert_eq!(set(bytes, "B", "Z", "6"), b"[A]\rX=1\nY=2\r\n\n[B]\r\nZ=6");
        // A file whose first ending is a bare CR gets CR for a new section.
        assert_eq!(set(b"[A]\rX=1", "B", "Y", "2"), b"[A]\rX=1\r\r[B]\rY=2");
    }

    #[test]
    fn utf16_le_file_with_bom_round_trips_and_reads() {
        let bytes = utf16("[Engine.Engine]\r\nLanguage=int\r\nName=Jürgen\u{20AC}\r\n");
        round_trips(&bytes);
        let doc = IniDoc::parse(&bytes);
        assert_eq!(doc.get("Engine.Engine", "Name"), Some("Jürgen\u{20AC}"));
        assert!(!doc.is_undecodable());
    }

    #[test]
    fn utf16_le_file_with_bom_edits_only_the_line_and_keeps_bare_cr() {
        let bytes = utf16("[A]\r\nX=1\rY=2\r\n[A]\nX=3\n");
        assert_eq!(IniDoc::parse(&bytes).get("A", "X"), Some("3"));
        assert_eq!(
            set(&bytes, "A", "X", "9"),
            utf16("[A]\r\nX=9\rY=2\r\n[A]\n")
        );
        assert_eq!(
            set(&bytes, "A", "Y", "\u{20AC}"),
            utf16("[A]\r\nX=1\rY=\u{20AC}\r\n[A]\nX=3\n")
        );
    }

    #[test]
    fn utf8_bom_is_kept() {
        let mut bytes = UTF8_BOM.to_vec();
        bytes.extend_from_slice("[A]\r\nName=Jürgen\r\n".as_bytes());
        round_trips(&bytes);
        assert_eq!(IniDoc::parse(&bytes).get("A", "Name"), Some("Jürgen"));
    }

    #[test]
    fn single_byte_code_page_file_round_trips_and_edits_keep_other_bytes() {
        // "Jürgen" and "…" in Windows-1252: not valid UTF-8.
        let bytes = b"[A]\r\nName=J\xFCrgen\r\nNote=\x85\x80\r\n";
        round_trips(bytes);
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("A", "Name"), Some("J\u{FC}rgen"));
        assert!(!doc.is_undecodable());
        assert_eq!(
            set(bytes, "A", "Name", "Bob"),
            b"[A]\r\nName=Bob\r\nNote=\x85\x80\r\n"
        );
    }

    #[test]
    fn a_file_with_a_bom_that_does_not_decode_reads_empty_and_refuses_every_edit() {
        let broken: [&[u8]; 4] = [
            // UTF-16 LE: an unpaired surrogate in `X=`'s value.
            b"\xFF\xFE[\x00A\x00]\x00\r\x00\n\x00X\x00=\x00\x00\xD8\r\x00\n\x00",
            // UTF-16 LE: odd length after the BOM.
            b"\xFF\xFE[\x00A\x00]\x00\n",
            // UTF-8 BOM followed by invalid UTF-8.
            b"\xEF\xBB\xBF[A]\nX=\xC3\n",
            // A BOM and nothing after a broken unit.
            b"\xFF\xFE\x00",
        ];
        for bytes in broken {
            round_trips(bytes);
            let mut doc = IniDoc::parse(bytes);
            assert!(doc.is_undecodable(), "{bytes:?}");
            assert_eq!(doc.section_names().count(), 0, "{bytes:?}");
            assert_eq!(doc.get("A", "X"), None);
            assert!(doc.get_all("A", "X").is_empty());
            assert_eq!(doc.entries("A").count(), 0);
            // An existing key, a new key in an existing section, and a new
            // section (how a missing section is put back) are all refused.
            for (section, key) in [("A", "X"), ("A", "Z"), ("New.Section", "Key")] {
                assert_eq!(
                    doc.set(section, key, "1"),
                    Err(IniError::Undecodable),
                    "{bytes:?}"
                );
            }
            assert_eq!(doc.set_all("A", "X", &[]), Err(IniError::Undecodable));
            assert_eq!(doc.remove("A", "X"), 0);
            assert_eq!(doc.to_bytes(), bytes);
        }
    }

    #[test]
    fn set_of_an_existing_key_rewrites_only_that_line() {
        let bytes = b"; keep me\r\n[Engine.Engine]\r\ngameRenderDevice= D3DDrv\r\nAudio=Galaxy\r\n\r\n[B]\nX=1\n";
        assert_eq!(
            set(bytes, "engine.engine", "gamerenderdevice", "OpenGLDrv.OpenGLRenderDevice"),
            b"; keep me\r\n[Engine.Engine]\r\ngameRenderDevice=OpenGLDrv.OpenGLRenderDevice\r\nAudio=Galaxy\r\n\r\n[B]\nX=1\n"
        );
    }

    #[test]
    fn set_to_the_current_value_changes_nothing() {
        let bytes = SYSTEM.as_bytes();
        assert_eq!(set(bytes, "Core.System", "CachePath", "../Cache"), bytes);
    }

    #[test]
    fn indexed_keys_with_different_indices_are_distinct() {
        let bytes = b"[IGPlus]\nCrosshairLayers[3]=a\nCrosshairLayers[13]=b\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("IGPlus", "CrosshairLayers[3]"), Some("a"));
        assert_eq!(doc.get("IGPlus", "CrosshairLayers[13]"), Some("b"));
        assert_eq!(doc.get("IGPlus", "CrosshairLayers[1]"), None);
        assert_eq!(
            set(bytes, "IGPlus", "CrosshairLayers[3]", "c"),
            b"[IGPlus]\nCrosshairLayers[3]=c\nCrosshairLayers[13]=b\n"
        );
    }

    #[test]
    fn repeated_paths_survive_a_set_of_another_key_in_the_section() {
        let out = set(SYSTEM.as_bytes(), "Core.System", "PurgeCacheDays", "0");
        assert_eq!(
            out,
            SYSTEM
                .replace("PurgeCacheDays=30", "PurgeCacheDays=0")
                .as_bytes()
        );
        assert_eq!(
            IniDoc::parse(&out).get_all("Core.System", "Paths"),
            ["../System/*.u", "../Maps/*.unr", "../Textures/*.utx"]
        );
    }

    #[test]
    fn a_repeated_key_reads_as_its_last_value_and_set_leaves_one_line() {
        let bytes =
            b"[ALAudio.ALAudioSubsystem]\r\nUseHRTF=Enable\r\nVolume=1\r\nuseHRTF=Disable\r\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(
            doc.get("ALAudio.ALAudioSubsystem", "UseHRTF"),
            Some("Disable")
        );
        assert_eq!(
            doc.get_all("ALAudio.ALAudioSubsystem", "UseHRTF"),
            ["Enable", "Disable"]
        );
        assert_eq!(
            set(bytes, "ALAudio.ALAudioSubsystem", "UseHRTF", "Enable"),
            b"[ALAudio.ALAudioSubsystem]\r\nUseHRTF=Enable\r\nVolume=1\r\n"
        );
    }

    #[test]
    fn set_removes_later_occurrences_of_the_key() {
        assert_eq!(
            set(b"[A]\nX=1\nY=2\nx=3\n", "A", "X", "9"),
            b"[A]\nX=9\nY=2\n"
        );
    }

    #[test]
    fn set_all_replaces_every_occurrence_where_the_first_one_was() {
        let mut doc = IniDoc::parse(SYSTEM.as_bytes());
        doc.set_all("Core.System", "paths", &["../A/*.u", "../B/*.u"])
            .unwrap();
        assert_eq!(
            doc.to_bytes(),
            b"[Core.System]\r\nPurgeCacheDays=30\r\nPaths=../A/*.u\r\nPaths=../B/*.u\r\nCachePath=../Cache\r\n"
        );
        doc.set_all("Core.System", "Paths", &[]).unwrap();
        assert_eq!(
            doc.to_bytes(),
            b"[Core.System]\r\nPurgeCacheDays=30\r\nCachePath=../Cache\r\n"
        );
    }

    #[test]
    fn set_of_a_missing_key_lands_before_the_sections_trailing_blank_lines() {
        assert_eq!(
            set(b"[A]\r\nX=1\r\n\r\n\r\n[B]\r\nY=2\r\n", "A", "Z", "3"),
            b"[A]\r\nX=1\r\nZ=3\r\n\r\n\r\n[B]\r\nY=2\r\n"
        );
        assert_eq!(set(b"[A]\n\n[B]\n", "A", "Z", "3"), b"[A]\nZ=3\n\n[B]\n");
        // Last section, no final newline: the file still ends without one.
        assert_eq!(set(b"[A]\nX=1", "A", "Z", "3"), b"[A]\nX=1\nZ=3");
    }

    #[test]
    fn missing_section_is_added_at_the_end_after_one_blank_line() {
        assert_eq!(
            set(b"[A]\nX=1\n", "IGPlus.Settings", "bEnable", "True"),
            b"[A]\nX=1\n\n[IGPlus.Settings]\nbEnable=True\n"
        );
        assert_eq!(
            set(b"[A]\r\nX=1\r\n\r\n", "B", "Y", "2"),
            b"[A]\r\nX=1\r\n\r\n[B]\r\nY=2\r\n"
        );
        assert_eq!(set(b"", "B", "Y", "2"), b"[B]\r\nY=2\r\n");
        assert_eq!(set(b"[A]\nX=1", "B", "Y", "2"), b"[A]\nX=1\n\n[B]\nY=2");
    }

    #[test]
    fn value_containing_equals_splits_at_the_first_one() {
        let bytes = b"[Engine.Input]\nAliases[0]=(Command=\"Button bFire | Fire\",Alias=Fire)\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(
            doc.get("Engine.Input", "Aliases[0]"),
            Some("(Command=\"Button bFire | Fire\",Alias=Fire)")
        );
        assert_eq!(
            set(
                bytes,
                "Engine.Input",
                "Aliases[0]",
                "(Command=\"Jump\",Alias=Up)"
            ),
            b"[Engine.Input]\nAliases[0]=(Command=\"Jump\",Alias=Up)\n"
        );
    }

    #[test]
    fn a_quoted_value_reads_without_its_outer_quotes() {
        let bytes =
            b"[A]\nH=\"Enable\"\nS=\" a \"\nE=\"\"\nL=\"\nP= \"x\"\nM=\"a\"b\"\nR=(X=\"y\")\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("A", "H"), Some("Enable"));
        assert_eq!(doc.get("A", "S"), Some(" a "));
        assert_eq!(doc.get("A", "E"), Some(""));
        // A lone quote is not a pair.
        assert_eq!(doc.get("A", "L"), Some("\""));
        // The game strips quotes only when the value starts with one.
        assert_eq!(doc.get("A", "P"), Some(" \"x\""));
        assert_eq!(doc.get("A", "M"), Some("a\"b"));
        assert_eq!(doc.get("A", "R"), Some("(X=\"y\")"));
        assert_eq!(doc.get_all("A", "H"), ["Enable"]);
        // `entries` gives the raw text, and an edit elsewhere keeps it.
        assert_eq!(doc.entries("A").next(), Some(("H", "\"Enable\"")));
        assert_eq!(
            set(bytes, "A", "R", "1"),
            b"[A]\nH=\"Enable\"\nS=\" a \"\nE=\"\"\nL=\"\nP= \"x\"\nM=\"a\"b\"\nR=1\n"
        );
    }

    #[test]
    fn blanks_after_a_quoted_value_go_before_its_quotes() {
        let bytes = b"[A]\r\nB=\"-1\"  \r\nT=\"x\"\t \r\nI=\" a \" \r\nN=2  \r\nK=\"\"\"\"  \r\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.get("A", "B"), Some("-1"));
        assert_eq!(doc.get("A", "T"), Some("x"));
        // Blanks inside the quotes are the value's own.
        assert_eq!(doc.get("A", "I"), Some(" a "));
        assert_eq!(doc.get("A", "N"), Some("2"));
        // One pair of quotes comes off, no more.
        assert_eq!(doc.get("A", "K"), Some("\"\""));
        assert_eq!(doc.get_all("A", "B"), ["-1"]);
        // Reading changes no byte: the raw line keeps its quotes and blanks.
        assert_eq!(doc.entries("A").next(), Some(("B", "\"-1\"  ")));
        assert_eq!(doc.to_bytes(), bytes);
    }

    #[test]
    fn a_key_with_spaces_around_it_is_another_key_and_is_left_alone() {
        let bytes = b"[Engine.Engine]\r\nGameRenderDevice =D3D9Drv.D3D9RenderDevice\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(
            doc.get("Engine.Engine", "GameRenderDevice"),
            Some("D3D11Drv.D3D11RenderDevice")
        );
        assert_eq!(
            doc.entries("Engine.Engine").collect::<Vec<_>>(),
            [
                ("GameRenderDevice ", "D3D9Drv.D3D9RenderDevice"),
                ("GameRenderDevice", "D3D11Drv.D3D11RenderDevice")
            ]
        );
        assert_eq!(
            set(bytes, "Engine.Engine", "GameRenderDevice", "VulkanDrv.VulkanRenderDevice"),
            b"[Engine.Engine]\r\nGameRenderDevice =D3D9Drv.D3D9RenderDevice\r\nGameRenderDevice=VulkanDrv.VulkanRenderDevice\r\n"
        );

        let spaced = b"[A]\r\n  X = 1\r\n";
        let mut doc = IniDoc::parse(spaced);
        assert_eq!(doc.get("A", "X"), None);
        assert_eq!(doc.remove("A", "X"), 0);
        assert_eq!(doc.to_bytes(), spaced);
        assert_eq!(set(spaced, "A", " X ", "2"), b"[A]\r\n  X = 1\r\nX=2\r\n");
    }

    #[test]
    fn a_header_with_spaces_is_named_with_them_and_one_with_text_outside_is_no_header() {
        let bytes = b"[A]\nX=1\n [B]\nY=2\n[ C ]\nZ=3\n[D] ;x\nW=4\n";
        let doc = IniDoc::parse(bytes);
        assert_eq!(doc.section_names().collect::<Vec<_>>(), ["A", " C "]);
        // ` [B]` and `[D] ;x` are not headers, so what follows them stays in
        // the section above. `[ C ]` is not the section `C`.
        assert_eq!(doc.get("A", "Y"), Some("2"));
        assert_eq!(doc.get("B", "Y"), None);
        assert_eq!(doc.get("C", "Z"), None);
        assert_eq!(doc.get("D", "W"), None);
        assert_eq!(
            set(bytes, "B", "Y", "5"),
            b"[A]\nX=1\n [B]\nY=2\n[ C ]\nZ=3\n[D] ;x\nW=4\n\n[B]\nY=5\n"
        );
        assert_eq!(
            set(bytes, "C", "Z", "5"),
            b"[A]\nX=1\n [B]\nY=2\n[ C ]\nZ=3\n[D] ;x\nW=4\n\n[C]\nZ=5\n"
        );
        assert_eq!(
            set(bytes, "A", "Y", "6"),
            b"[A]\nX=1\n [B]\nY=6\n[ C ]\nZ=3\n[D] ;x\nW=4\n"
        );
    }

    #[test]
    fn lookup_ignores_ascii_case_of_section_and_key() {
        let doc = IniDoc::parse(b"[WinDrv.WindowsClient]\nStartupFullscreen=True\n");
        assert_eq!(
            doc.get("windrv.windowsclient", " startupfullscreen "),
            Some("True")
        );
        assert_eq!(
            doc.section_names().collect::<Vec<_>>(),
            ["WinDrv.WindowsClient"]
        );
    }

    #[test]
    fn entries_skip_comments_and_blank_lines_and_are_empty_for_a_missing_section() {
        let doc = IniDoc::parse(b"P=0\n[A]\n; X=1\n\njunk\nY=2\n=3\nY=4\n[B]\nZ=5\n");
        assert_eq!(
            doc.entries("A").collect::<Vec<_>>(),
            [("Y", "2"), ("Y", "4")]
        );
        assert_eq!(doc.entries("C").count(), 0);
    }

    #[test]
    fn remove_drops_every_occurrence_and_counts_them() {
        let mut doc = IniDoc::parse(b"[A]\nX=1\nY=2\nX=3");
        assert_eq!(doc.remove("A", "x"), 2);
        assert_eq!(doc.to_bytes(), b"[A]\nY=2");
        assert_eq!(doc.remove("A", "x"), 0);
        assert_eq!(doc.remove("Missing", "x"), 0);
    }

    #[test]
    fn setters_refuse_to_inject_lines_or_sections() {
        let bytes = b"[A]\nX=1\n";
        let mut doc = IniDoc::parse(bytes);
        let attempts = [
            ("A]\n[B", "X", "1"),
            ("A\r\nY=2", "X", "1"),
            ("A]", "X", "1"),
            ("", "X", "1"),
            ("A", "", "1"),
            ("A", "X=Y", "1"),
            ("A", "X\nY", "1"),
            ("A", "X\rY", "1"),
            ("A", ";X", "1"),
            ("A", "[B", "]"),
            ("A", "X", "1\r\n[B]"),
            ("A", "X", "1\rY=2"),
        ];
        for (section, key, value) in attempts {
            assert!(
                doc.set(section, key, value).is_err(),
                "{section:?} {key:?} {value:?}"
            );
        }
        // One bad value anywhere in the list refuses the whole edit.
        assert!(doc.set_all("A", "X", &["ok", "2\n[B]"]).is_err());
        assert_eq!(doc.to_bytes(), bytes);
    }

    #[test]
    fn char_above_u00ff_is_refused_only_for_a_single_byte_file() {
        let mut latin = IniDoc::parse(b"[A]\nName=J\xFCrgen\n");
        assert_eq!(
            latin.set("A", "Name", "5\u{20AC}"),
            Err(IniError::Unrepresentable {
                text: "5\u{20AC}".into(),
                ch: '\u{20AC}'
            })
        );
        latin.set("A", "Name", "\u{E9}").unwrap();
        assert_eq!(latin.to_bytes(), b"[A]\nName=\xE9\n");

        let mut utf8 = IniDoc::parse(b"[A]\nName=x\n");
        utf8.set("A", "Name", "5\u{20AC}").unwrap();
        assert_eq!(utf8.to_bytes(), "[A]\nName=5\u{20AC}\n".as_bytes());

        let mut wide = IniDoc::parse(&utf16("[A]\r\nName=x\r\n"));
        wide.set("A", "Name", "5\u{20AC}").unwrap();
        assert_eq!(wide.to_bytes(), utf16("[A]\r\nName=5\u{20AC}\r\n"));
    }

    #[test]
    fn a_repeated_section_is_read_and_edited_as_one() {
        let bytes = b"[D3D11Drv.D3D11RenderDevice]\nLODBias=0\n[B]\nY=2\n[d3d11drv.d3d11renderdevice]\nLODBias=2\nZ=4\n";
        round_trips(bytes);
        let doc = IniDoc::parse(bytes);
        let section = "D3D11Drv.D3D11RenderDevice";
        assert_eq!(
            doc.section_names().collect::<Vec<_>>(),
            [section, "B", "d3d11drv.d3d11renderdevice"]
        );
        assert_eq!(doc.get(section, "LODBias"), Some("2"));
        assert_eq!(doc.get_all(section, "LODBias"), ["0", "2"]);
        assert_eq!(doc.get(section, "Z"), Some("4"));
        assert_eq!(
            doc.entries(section).collect::<Vec<_>>(),
            [("LODBias", "0"), ("LODBias", "2"), ("Z", "4")]
        );
        // The first occurrence takes the value; the later one goes, and both
        // headers and the other lines stay.
        assert_eq!(
            set(bytes, section, "LODBias", "0"),
            b"[D3D11Drv.D3D11RenderDevice]\nLODBias=0\n[B]\nY=2\n[d3d11drv.d3d11renderdevice]\nZ=4\n"
        );
        // A key only the later occurrence has is edited there.
        assert_eq!(
            set(bytes, section, "Z", "5"),
            b"[D3D11Drv.D3D11RenderDevice]\nLODBias=0\n[B]\nY=2\n[d3d11drv.d3d11renderdevice]\nLODBias=2\nZ=5\n"
        );
        // A key neither has is added to the first.
        assert_eq!(
            set(bytes, section, "Q", "1"),
            b"[D3D11Drv.D3D11RenderDevice]\nLODBias=0\nQ=1\n[B]\nY=2\n[d3d11drv.d3d11renderdevice]\nLODBias=2\nZ=4\n"
        );
        let mut doc = IniDoc::parse(bytes);
        assert_eq!(doc.remove(section, "lodbias"), 2);
        assert_eq!(
            doc.to_bytes(),
            b"[D3D11Drv.D3D11RenderDevice]\n[B]\nY=2\n[d3d11drv.d3d11renderdevice]\nZ=4\n"
        );
    }

    #[test]
    fn set_all_over_a_repeated_section_keeps_the_list_where_it_started() {
        let bytes = b"[Core.System]\r\nPaths=../System/*.u\r\n[Other]\r\nX=1\r\n[Core.System]\r\nPaths=../Maps/*.unr\r\nCachePath=../Cache\r\n";
        let mut doc = IniDoc::parse(bytes);
        assert_eq!(
            doc.get_all("Core.System", "Paths"),
            ["../System/*.u", "../Maps/*.unr"]
        );
        doc.set_all("Core.System", "Paths", &["../A/*.u", "../B/*.u"])
            .unwrap();
        assert_eq!(
            doc.to_bytes(),
            b"[Core.System]\r\nPaths=../A/*.u\r\nPaths=../B/*.u\r\n[Other]\r\nX=1\r\n[Core.System]\r\nCachePath=../Cache\r\n"
        );
    }

    #[test]
    fn save_then_load_round_trips_and_missing_file_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("User.ini");
        let err = IniDoc::load(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let original = b"[Engine.Input]\r\nF=Fire\r\n";
        std::fs::write(&path, original).unwrap();
        let mut doc = IniDoc::load(&path).unwrap();
        doc.set("Engine.Input", "F", "AltFire").unwrap();
        doc.save(&path).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"[Engine.Input]\r\nF=AltFire\r\n"
        );
        assert_eq!(IniDoc::load(&path).unwrap(), doc);
        // Nothing but the file itself is left in the directory.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// The game's `User.ini` and `UnrealTournament.ini` are links to files
    /// outside the install that can't be read, so a read through a link
    /// would fail with another error: every settings reader of the game
    /// stops at the link with the one sentence, and nothing is written.
    #[cfg(unix)]
    #[test]
    fn every_settings_reader_refuses_a_linked_file_before_reading_it() {
        use crate::ut99::preset::SettingsFile;
        use crate::ut99::tune::{Edit, When};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("game").join("System");
        std::fs::create_dir_all(&system).unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        for name in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
            let target = outside.join(name);
            std::fs::write(&target, b"[Engine.Input]\r\nF=Feign\r\n").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o000)).unwrap();
            std::os::unix::fs::symlink(&target, system.join(name)).unwrap();
        }
        let sentence = |name: &str| {
            format!("{name} in the game's System folder is a link to a file somewhere else. Put the file itself there in place of the link.")
        };
        let user = system.join("User.ini");
        let game = sentence("UnrealTournament.ini");

        let load = IniDoc::load(&user).unwrap_err();
        let files = crate::ut99::check::PlayerFiles::load(&system).map(|_| ());
        let renderer = crate::ut99::tune::GameSettings::load(&system).map(|_| ());
        let mouse = crate::ut99::mouse::Ut99Mouse::load(&system).map(|_| ());
        let (forced, tuned) = crate::ut99::boundary::testing::guarded_system(&system, |g| {
            let edit = Edit {
                file: SettingsFile::User,
                section: "Engine.Input",
                when: When::AddSection,
                key: "F",
                value: "Jump".into(),
            };
            (
                crate::ut99::force::enforce(g).map(|_| ()),
                crate::ut99::tune::apply(g, &[edit]),
            )
        });
        for name in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
            let target = outside.join(name);
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                std::fs::read(&target).unwrap(),
                b"[Engine.Input]\r\nF=Feign\r\n"
            );
            assert!(std::fs::symlink_metadata(system.join(name))
                .unwrap()
                .file_type()
                .is_symlink());
        }
        assert_eq!(load.to_string(), sentence("User.ini"));
        assert_eq!(files.unwrap_err().to_string(), game);
        assert_eq!(renderer.unwrap_err().to_string(), game);
        assert_eq!(mouse.unwrap_err().to_string(), sentence("User.ini"));
        assert!(forced.unwrap_err().to_string().contains(&game), "force");
        assert!(
            tuned
                .unwrap_err()
                .to_string()
                .contains(&sentence("User.ini")),
            "tune"
        );
    }

    /// Windows: `System` is a junction to a folder outside the install
    /// (no privilege needed): a settings write refuses it as a link before
    /// reading a file, and nothing outside changes. Where Windows lets the
    /// test make a file link, `User.ini` as one is refused with the
    /// sentence; otherwise that case is skipped.
    #[cfg(windows)]
    #[test]
    fn windows_settings_reads_refuse_a_junction_and_a_file_link() {
        use crate::ut99::preset::SettingsFile;
        use crate::ut99::tune::{Edit, When};
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("game").join("System");
        std::fs::create_dir_all(system.parent().unwrap()).unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("User.ini"), b"[Engine.Input]\r\nF=Feign\r\n").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&system)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink /J: {made:?}");
        let edit = || Edit {
            file: SettingsFile::User,
            section: "Engine.Input",
            when: When::AddSection,
            key: "F",
            value: "Jump".into(),
        };
        let tuned = crate::ut99::boundary::testing::guarded(dir.path(), |g| {
            crate::ut99::tune::apply(g, &[edit()])
        });
        assert!(
            tuned.unwrap_err().to_string().contains("link or junction"),
            "refused as a link"
        );
        assert_eq!(
            std::fs::read(outside.join("User.ini")).unwrap(),
            b"[Engine.Input]\r\nF=Feign\r\n"
        );

        // A file link in a plain folder, where links can be made.
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        if std::os::windows::fs::symlink_file(outside.join("User.ini"), plain.join("User.ini"))
            .is_ok()
        {
            assert_eq!(
                IniDoc::load(&plain.join("User.ini")).unwrap_err().to_string(),
                "User.ini in the game's plain folder is a link to a file somewhere else. Put the file itself there in place of the link."
            );
        }
    }
}
