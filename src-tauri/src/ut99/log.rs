//! UT99 tab: the log file a tester sends when something went wrong.
//!
//! `ut99.log` sits next to `state.json` in the launcher's own folder
//! (`%APPDATA%\org.netcodeplus.launcher\` on Windows). One line per entry:
//!
//! ```text
//! 2026-12-18T14:03:07.123Z WARN ncp_host::ut99::content: PG content: download failed file=Maps/CTF-X.unr reason="timed out"
//! ```
//!
//! What goes in:
//! - every `tracing` event of the UT99 code: the targets under
//!   `ncp_host::ut99`, `ncp_manifest::ut99` and this crate's `ut99` module;
//! - `tracing` events of the shared network and manifest crates (`ncp_net`,
//!   `ncp_manifest`) only while a UT99 call runs them, marked with
//!   [`scope`]. The UT4 side's events are not written;
//! - a command of the UT99 tab that fails, sent by the tab's `invoke`
//!   wrapper (`src/ut99-log.ts`) through [`ut99_log_error`].
//!
//! The file is capped at [`CAP`]; when full it becomes `ut99.old.log`
//! (replacing the one before) and a new file starts. Writing never fails a
//! command: an error is dropped, and the next line tries again.
//!
//! Never in the file: a value after `password=`, `token=` or `secret=`, and
//! a field whose name ends in `password`, `token` or `secret`; both become
//! `***` ([`mask_secrets`]).
//!
//! The subscriber is written here rather than taken from
//! `tracing-subscriber`: it needs only `tracing`, which the library crates
//! already use, so the build gains no crate.

use std::borrow::Cow;
use std::cell::Cell;
use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use chrono::{DateTime, Utc};
use ncp_host::ut99::content::{Downloaded, Placed};
use tauri::AppHandle;
use tracing::field::{Field, Visit};
use tracing::instrument::Instrumented;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Instrument, Metadata, Subscriber};

use crate::commands::state_path;

/// The log file's name, beside `state.json`.
const FILE_NAME: &str = "ut99.log";
/// The one older file kept.
const OLD_FILE_NAME: &str = "ut99.old.log";
/// Most bytes in one file before it is rotated.
pub(crate) const CAP: u64 = 1024 * 1024;
/// Most bytes of one line; a longer one is cut.
const MAX_LINE: usize = 8 * 1024;
/// Most characters kept of a failed command's name and error text, which come
/// from the webview.
const MAX_COMMAND: usize = 64;
const MAX_ERROR: usize = 4000;

/// Targets whose events are always UT99's.
const UT99_TARGETS: [&str; 3] = [
    "ncp_host::ut99",
    "ncp_manifest::ut99",
    "netcodeplus_launcher_lib::ut99",
];
/// Shared crates whose events are UT99's only inside a [`scope`].
const SHARED_TARGETS: [&str; 2] = ["ncp_net", "ncp_manifest"];
/// Keys whose `key=value` value is masked; also the field-name endings.
const SECRET_KEYS: [&str; 3] = ["password", "token", "secret"];
/// What a secret is replaced by.
const MASK: &str = "***";

/// The span [`scope`] opens, by its id; every other span gets [`OTHER_SPAN`].
const SCOPE_SPAN: u64 = 1;
const OTHER_SPAN: u64 = 2;

thread_local! {
    /// How deep this thread is inside [`scope`] spans.
    static IN_SCOPE: Cell<usize> = const { Cell::new(0) };
}

/// The file this launcher writes to, once [`init`] ran.
static SINK: OnceLock<Arc<LogFile>> = OnceLock::new();

// ---- the file -------------------------------------------------------------------

/// An append-only log file capped at `cap` bytes, with one older file.
/// Safe to share between threads; each line goes out in one write.
pub(crate) struct LogFile {
    path: PathBuf,
    old: PathBuf,
    cap: u64,
    open: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    file: Option<File>,
    len: u64,
}

impl LogFile {
    /// `ut99.log` in `dir`, rotated at `cap` bytes.
    pub(crate) fn in_dir(dir: &Path, cap: u64) -> Self {
        Self {
            path: dir.join(FILE_NAME),
            old: dir.join(OLD_FILE_NAME),
            cap,
            open: Mutex::new(Open::default()),
        }
    }

    /// Append `line` and a line break. Any error is dropped: the log never
    /// fails what it describes.
    pub(crate) fn write(&self, line: &str) {
        let mut bytes = Vec::with_capacity(line.len().min(MAX_LINE) + 1);
        bytes.extend_from_slice(cut(line, MAX_LINE).as_bytes());
        bytes.push(b'\n');
        let _ = self.append(&bytes);
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        // A panic while the lock was held left at worst a short line.
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let n = bytes.len() as u64;
        if open.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            open.len = file.metadata()?.len();
            open.file = Some(file);
        }
        if open.len > 0 && open.len + n > self.cap {
            // Closed first: Windows does not rename an open file.
            open.file = None;
            // When the rename fails (the old file is held open elsewhere),
            // the file starts over instead, so the cap still holds.
            let _ = fs::rename(&self.path, &self.old);
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)?;
            open.len = 0;
            open.file = Some(file);
        }
        let written = match open.file.as_mut() {
            Some(file) => file.write_all(bytes),
            None => return Ok(()),
        };
        match written {
            Ok(()) => {
                open.len += n;
                Ok(())
            }
            Err(e) => {
                // Opened again for the next line.
                open.file = None;
                Err(e)
            }
        }
    }
}

/// `s` cut to at most `max` bytes, on a character boundary.
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ---- line format ----------------------------------------------------------------

/// One log line: UTC time, level, target, message, then ` key=value` fields
/// (already formatted). Line breaks are escaped and secrets masked, so it is
/// always one line.
fn format_line(
    now: DateTime<Utc>,
    level: &str,
    target: &str,
    message: &str,
    fields: &str,
) -> String {
    let mut line = format!(
        "{} {level} {target}: ",
        now.format("%Y-%m-%dT%H:%M:%S%.3fZ")
    );
    escape_into(&mut line, message);
    line.push_str(fields);
    mask_secrets(&line).into_owned()
}

/// Append `s` with control characters (line breaks above all) escaped.
fn escape_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
}

/// ` name=value`, the value in quotes when it is empty or holds a space, a
/// quote, an `=` or a control character.
fn push_field(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push('=');
    if is_secret_name(name) {
        out.push_str(MASK);
        return;
    }
    let plain = !value.is_empty()
        && !value
            .chars()
            .any(|c| c == ' ' || c == '"' || c == '=' || c == '\\' || c.is_control());
    if plain {
        out.push_str(value);
        return;
    }
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => escape_into(out, c.encode_utf8(&mut [0; 4])),
        }
    }
    out.push('"');
}

fn is_secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SECRET_KEYS.iter().any(|key| name.ends_with(key))
}

/// `text` with the value after every `password=`, `token=` or `secret=`
/// (any letter case, also as the end of a longer key such as
/// `access_token=`) replaced by `***`. A plain value runs to the next `?`,
/// `&`, space, quote, `,`, `;` or line end: how URL options (UT's
/// `server?password=x`), query strings and command lines separate values.
/// A quoted value (`token="a b"`, `token='a'`, or `token=\"a\"` inside a
/// field value that was quoted itself) runs to its closing quote, which
/// stays; without one, to the end of the text.
pub(crate) fn mask_secrets(text: &str) -> Cow<'_, str> {
    let lower = text.to_ascii_lowercase();
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    for key in SECRET_KEYS {
        let pattern = format!("{key}=");
        let mut from = 0;
        while let Some(at) = lower[from..].find(&pattern) {
            let after = from + at + pattern.len();
            let (start, end) = secret_value(text, after);
            if end > start && &text[start..end] != MASK {
                cuts.push((start, end));
            }
            from = end.max(after);
        }
    }
    if cuts.is_empty() {
        return Cow::Borrowed(text);
    }
    cuts.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end) in cuts {
        if start < at {
            continue;
        }
        out.push_str(&text[at..start]);
        out.push_str(MASK);
        at = end;
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// Where the secret value that starts at `after` (right after `key=`) in
/// `text` begins and ends, without its quotes: see [`mask_secrets`].
fn secret_value(text: &str, after: usize) -> (usize, usize) {
    let rest = &text[after..];
    let quote = ["\\\"", "\\'", "\"", "'"]
        .into_iter()
        .find(|q| rest.starts_with(q));
    if let Some(quote) = quote {
        let start = after + quote.len();
        let end = text[start..].find(quote).map_or(text.len(), |n| start + n);
        return (start, end);
    }
    let end = rest
        .find(|c: char| matches!(c, '?' | '&' | '"' | '\'' | ',' | ';') || c.is_whitespace())
        .map_or(text.len(), |n| after + n);
    (after, end)
}

/// The command line `exe args…` as one string for the log, each part with a
/// space or quote in quotes, secrets masked.
pub(crate) fn command_line(exe: &Path, args: &[&str]) -> String {
    let parts =
        std::iter::once(exe.to_string_lossy()).chain(args.iter().map(|a| Cow::Borrowed(*a)));
    let mut line = String::new();
    for part in parts {
        if !line.is_empty() {
            line.push(' ');
        }
        if part.is_empty() || part.contains([' ', '"']) {
            let _ = write!(line, "\"{}\"", part.replace('"', "\\\""));
        } else {
            line.push_str(&part);
        }
    }
    mask_secrets(&line).into_owned()
}

// ---- the subscriber -------------------------------------------------------------

/// Writes the UT99 code's `tracing` events to a [`LogFile`] and drops every
/// other event.
pub(crate) struct Ut99Subscriber {
    sink: Arc<LogFile>,
}

impl Ut99Subscriber {
    pub(crate) fn new(sink: Arc<LogFile>) -> Self {
        Self { sink }
    }
}

fn starts_with_any(target: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| target.starts_with(p))
}

fn is_scope_span(meta: &Metadata<'_>) -> bool {
    meta.is_span() && meta.target() == module_path!() && meta.name() == "ut99"
}

/// Whether an event goes into the file, on this thread now.
fn wanted(meta: &Metadata<'_>) -> bool {
    let target = meta.target();
    starts_with_any(target, &UT99_TARGETS)
        || (starts_with_any(target, &SHARED_TARGETS) && IN_SCOPE.with(Cell::get) > 0)
}

impl Subscriber for Ut99Subscriber {
    fn register_callsite(&self, meta: &'static Metadata<'static>) -> Interest {
        if is_scope_span(meta) || (meta.is_event() && starts_with_any(meta.target(), &UT99_TARGETS))
        {
            Interest::always()
        } else if meta.is_event() && starts_with_any(meta.target(), &SHARED_TARGETS) {
            // Depends on the thread being inside a scope at the time.
            Interest::sometimes()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        is_scope_span(meta) || (meta.is_event() && wanted(meta))
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        Id::from_u64(if is_scope_span(span.metadata()) {
            SCOPE_SPAN
        } else {
            OTHER_SPAN
        })
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        // Asked again: with an `always` interest from another subscriber
        // `enabled` is skipped.
        let meta = event.metadata();
        if !wanted(meta) {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let line = format_line(
            Utc::now(),
            meta.level().as_str(),
            meta.target(),
            &fields.message,
            &fields.rest,
        );
        self.sink.write(&line);
    }

    fn enter(&self, span: &Id) {
        if span.into_u64() == SCOPE_SPAN {
            IN_SCOPE.with(|d| d.set(d.get() + 1));
        }
    }

    fn exit(&self, span: &Id) {
        if span.into_u64() == SCOPE_SPAN {
            IN_SCOPE.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
}

// ---- summaries ------------------------------------------------------------------

/// Most failed files named in one summary line; each failure also has a line
/// of its own from the content code.
const MAX_NAMED: usize = 10;

/// `path: why; path: why`, at most [`MAX_NAMED`] of them, then how many more.
fn failures(list: &[(String, String)]) -> String {
    let mut out = list
        .iter()
        .take(MAX_NAMED)
        .map(|(path, why)| format!("{path}: {why}"))
        .collect::<Vec<_>>()
        .join("; ");
    if list.len() > MAX_NAMED {
        let _ = write!(out, "; and {} more", list.len() - MAX_NAMED);
    }
    out
}

/// What a PG content download round did.
pub(crate) fn content_downloaded(d: &Downloaded) {
    tracing::info!(
        fetched = d.fetched.len(),
        placed = d.placed.len(),
        updated = d.updated.len(),
        failed = d.failed.len(),
        place_failed = d.place_failed.len(),
        failures = %failures(&d.failed.iter().chain(&d.place_failed).cloned().collect::<Vec<_>>()),
        "PG content downloaded"
    );
}

/// What placing PG content right before Play did.
pub(crate) fn content_placed(p: &Placed) {
    tracing::info!(
        placed = p.placed.len(),
        failed = p.failed.len(),
        failures = %failures(&p.failed),
        missing = p.totals.files_missing,
        "PG content placed before Play"
    );
}

/// An event's message and its other fields, formatted.
#[derive(Default)]
struct Fields {
    message: String,
    rest: String,
}

impl Fields {
    fn put(&mut self, name: &str, value: &str) {
        if name == "message" {
            self.message.push_str(value);
        } else {
            push_field(&mut self.rest, name, value);
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field.name(), value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.put(field.name(), &format!("{value:?}"));
    }
}

/// Run `work` marked as UT99's, so the shared network and manifest crates'
/// events it causes go into the log. Only what runs on the polling thread is
/// marked, not a task it spawns.
pub(crate) fn scope<F: Future>(work: F) -> Instrumented<F> {
    work.instrument(tracing::info_span!("ut99"))
}

// ---- start and commands ---------------------------------------------------------

/// Where the log file is: next to `state.json`.
fn log_dir(app: &AppHandle) -> Result<PathBuf, String> {
    state_path(app)?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "the launcher has no folder of its own".to_string())
}

/// Start the log: open the file in the launcher's folder, take the UT99
/// events, and write what this launcher is. Called once at startup; a
/// second call does nothing. Never fails the start.
pub fn init(app: &AppHandle) {
    let Ok(dir) = log_dir(app) else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let sink = Arc::new(LogFile::in_dir(&dir, CAP));
    if SINK.set(Arc::clone(&sink)).is_err() {
        return;
    }
    let _ = tracing::subscriber::set_global_default(Ut99Subscriber::new(sink));
    let ut99 = super::state::path(app)
        .and_then(|p| super::state::read(&p))
        .unwrap_or_default();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        ut99_build = cfg!(feature = "ut99"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        installed = ?ut99.installed_build.as_ref().map(|b| (&b.tag, b.arch)),
        testing_builds = ut99.testing_channel,
        prefer_32bit = ut99.prefer_32bit,
        "launcher started"
    );
}

/// The UT99 tab's `invoke` wrapper reports a command that failed. One line
/// with the command's name and its error text.
#[tauri::command]
pub fn ut99_log_error(command: String, error: String) {
    let command: String = command.chars().take(MAX_COMMAND).collect();
    let error: String = error.chars().take(MAX_ERROR).collect();
    tracing::warn!(command = %command, error = %error, "command failed");
}

/// Show the log file in the OS file manager (selected in its folder).
#[tauri::command]
pub fn ut99_open_log(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let dir = log_dir(&app)?;
    let file = dir.join(FILE_NAME);
    if file.is_file() {
        app.opener()
            .reveal_item_in_dir(&file)
            .map_err(|e| e.to_string())
    } else if dir.is_dir() {
        app.opener()
            .open_path(dir.to_string_lossy().to_string(), None::<&str>)
            .map_err(|e| e.to_string())
    } else {
        Err("There is no log file yet.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn at() -> DateTime<Utc> {
        "2026-12-18T14:03:07.123456Z".parse().unwrap()
    }

    #[test]
    fn a_line_has_utc_time_level_target_message_and_fields() {
        let mut fields = String::new();
        push_field(&mut fields, "file", "Maps/CTF-X.unr");
        push_field(&mut fields, "attempt", "2");
        push_field(&mut fields, "reason", "timed out \"twice\"\nthen gave up");
        push_field(&mut fields, "empty", "");
        let line = format_line(
            at(),
            "WARN",
            "ncp_host::ut99::content",
            "download\nfailed",
            &fields,
        );
        assert_eq!(
            line,
            r#"2026-12-18T14:03:07.123Z WARN ncp_host::ut99::content: download\nfailed file=Maps/CTF-X.unr attempt=2 reason="timed out \"twice\"\nthen gave up" empty="""#
        );
        assert!(!line.contains('\n'));
    }

    #[test]
    fn passwords_and_tokens_are_masked() {
        assert_eq!(
            mask_secrets("open 1.2.3.4:7777?Name=Banko?password=hunter2?Team=1"),
            "open 1.2.3.4:7777?Name=Banko?password=***?Team=1"
        );
        assert_eq!(
            mask_secrets("PASSWORD=a&access_token=b c secret=d,next"),
            "PASSWORD=***&access_token=*** c secret=***,next"
        );
        assert_eq!(mask_secrets("password= nothing"), "password= nothing");
        assert_eq!(mask_secrets("password=***"), "password=***");
        assert!(matches!(mask_secrets("no secrets here"), Cow::Borrowed(_)));
        // Two keys back to back, and a key at the very end.
        assert_eq!(
            mask_secrets("x?password=a?adminpassword=b?token="),
            "x?password=***?adminpassword=***?token="
        );

        let mut fields = String::new();
        push_field(&mut fields, "join_password", "hunter2");
        push_field(&mut fields, "Token", "abc");
        assert_eq!(fields, " join_password=*** Token=***");
    }

    #[test]
    fn quoted_secret_values_are_masked_through_the_whole_line() {
        assert_eq!(
            mask_secrets(r#"token="two words" next"#),
            r#"token="***" next"#
        );
        assert_eq!(mask_secrets("secret='x y',z"), "secret='***',z");
        assert_eq!(
            mask_secrets(r#"password="open to the end"#),
            r#"password="***"#
        );
        assert_eq!(mask_secrets(r#"token="""#), r#"token="""#);
        // An error text with a quoted secret, written as a field value that
        // is quoted itself: its quotes are escaped by the time it is masked.
        let mut fields = String::new();
        push_field(
            &mut fields,
            "error",
            r#"refused: token="abc def" and password='p w' then"#,
        );
        let line = format_line(at(), "WARN", "ut99", r#"login secret="m s""#, &fields);
        assert_eq!(
            line,
            r#"2026-12-18T14:03:07.123Z WARN ut99: login secret="***" error="refused: token=\"***\" and password='***' then""#
        );
        for leaked in ["abc", "def", "p w", "m s"] {
            assert!(!line.contains(leaked), "{leaked} in {line}");
        }
    }

    #[test]
    fn the_command_line_masks_the_join_password() {
        let exe =
            Path::new(r"C:\Users\Some One\UnrealTournament99\game\System64\UnrealTournament.exe");
        assert_eq!(
            command_line(exe, &["203.0.113.7:7777?password=s3cret", "-log"]),
            r#""C:\Users\Some One\UnrealTournament99\game\System64\UnrealTournament.exe" 203.0.113.7:7777?password=*** -log"#
        );
    }

    #[test]
    fn the_file_rotates_at_the_cap_and_keeps_one_older_file() {
        let dir = tempfile::tempdir().unwrap();
        let log = LogFile::in_dir(dir.path(), 100);
        // 30 bytes a line with its line break: three fit, the fourth rotates.
        for i in 0..10 {
            log.write(&format!("line {i:02} {}", ".".repeat(21)));
        }
        let now = lines(&dir.path().join(FILE_NAME));
        let old = lines(&dir.path().join(OLD_FILE_NAME));
        assert_eq!(now.len(), 1);
        assert!(now[0].starts_with("line 09"));
        assert_eq!(old.len(), 3);
        assert!(old[0].starts_with("line 06"));
        for name in [FILE_NAME, OLD_FILE_NAME] {
            assert!(fs::metadata(dir.path().join(name)).unwrap().len() <= 100);
        }
        // No third file.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_full_file_from_an_earlier_run_is_rotated_first() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE_NAME), "x".repeat(95)).unwrap();
        LogFile::in_dir(dir.path(), 100).write("new start");
        assert_eq!(lines(&dir.path().join(FILE_NAME)), ["new start"]);
        assert_eq!(
            fs::metadata(dir.path().join(OLD_FILE_NAME)).unwrap().len(),
            95
        );
    }

    #[test]
    fn a_long_line_is_cut() {
        let dir = tempfile::tempdir().unwrap();
        LogFile::in_dir(dir.path(), CAP).write(&"é".repeat(MAX_LINE));
        let written = lines(&dir.path().join(FILE_NAME));
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].len(), MAX_LINE);
    }

    #[test]
    fn concurrent_writers_keep_every_line_whole() {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(LogFile::in_dir(dir.path(), CAP));
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let log = Arc::clone(&log);
                std::thread::spawn(move || {
                    for i in 0..200 {
                        log.write(&format!("thread {t} line {i:03} end"));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let all = lines(&dir.path().join(FILE_NAME));
        assert_eq!(all.len(), 8 * 200);
        assert!(all
            .iter()
            .all(|l| l.starts_with("thread ") && l.ends_with(" end") && l.len() <= 24));
    }

    #[test]
    fn an_unwritable_folder_neither_fails_nor_panics() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the folder should be: nothing can be created inside.
        let blocker = dir.path().join("not-a-folder");
        fs::write(&blocker, "").unwrap();
        let log = Arc::new(LogFile::in_dir(&blocker, CAP));
        log.write("dropped");
        tracing::subscriber::with_default(Ut99Subscriber::new(Arc::clone(&log)), || {
            tracing::warn!(target: "ncp_host::ut99::content", file = "x", "also dropped");
        });
        log.write("still dropped");
        assert!(!blocker.join(FILE_NAME).exists());
    }

    #[test]
    fn a_ut99_event_with_fields_is_one_line_and_others_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(LogFile::in_dir(dir.path(), CAP));
        tracing::subscriber::with_default(Ut99Subscriber::new(Arc::clone(&log)), || {
            tracing::info!(
                target: "ncp_host::ut99::content",
                file = %"Maps/CTF-Face-PG2.unr",
                attempt = 2,
                reason = "connection reset\nby peer",
                "PG content: download attempt failed"
            );
            // The UT4 side, and a shared crate outside a UT99 call.
            tracing::warn!(target: "ncp_host::install", "UT4 line");
            tracing::debug!(target: "ncp_net::fetch", url = "https://ut4", "fetched body");
            // A shared crate inside a UT99 call.
            tauri::async_runtime::block_on(scope(async {
                tracing::debug!(target: "ncp_net::fetch", url = "https://ut99", bytes = 10, "fetched body");
            }));
            tracing::debug!(target: "ncp_net::fetch", url = "https://ut4-again", "fetched body");
            // What the tab's `invoke` wrapper sends for a failed command.
            ut99_log_error(
                "ut99_join".into(),
                "couldn't join 203.0.113.7:7777?password=hunter2: refused".into(),
            );
        });
        let all = lines(&dir.path().join(FILE_NAME));
        for line in &all {
            println!("{line}");
        }
        assert_eq!(all.len(), 3, "{all:#?}");
        assert!(all[0].ends_with(
            r#" INFO ncp_host::ut99::content: PG content: download attempt failed file=Maps/CTF-Face-PG2.unr attempt=2 reason="connection reset\nby peer""#
        ));
        assert!(all[1].ends_with(" DEBUG ncp_net::fetch: fetched body url=https://ut99 bytes=10"));
        assert!(all[2].ends_with(
            r#" WARN netcodeplus_launcher_lib::ut99::log: command failed command=ut99_join error="couldn't join 203.0.113.7:7777?password=*** refused""#
        ));
        // `2026-12-18T14:03:07.123Z `: a UTC time with milliseconds.
        assert!(all
            .iter()
            .all(|l| l.as_bytes()[23] == b'Z' && l.as_bytes()[10] == b'T'));
    }
}
