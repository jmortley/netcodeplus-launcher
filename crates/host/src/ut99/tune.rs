//! Settings the launcher writes into the installed game's ini files, all
//! through one writer ([`apply`], inside the boundary; [`apply_in_build`]
//! for a tree not in use):
//!
//! - this PC's values, written right after the preset lands in a first
//!   install, a Reinstall and a reset of `UnrealTournament.ini`
//!   ([`pc_edits`], from [`PcSettings::detect`]): the desktop resolution and
//!   the refresh rate;
//! - the renderer picked in the tab ([`renderer_edits`]);
//! - the "Borderless fullscreen" box ([`borderless_edits`],
//!   [`fullscreen_edits`]);
//! - the "3D headphone audio" box ([`hrtf_edit`]);
//! - the frame rate limit ([`frame_rate_limit_edits`]).
//!
//! The ini files are the source of truth: players edit them by hand, so what
//! the tab shows is read back from them ([`GameSettings`]), never remembered.
//!
//! Every edit goes through [`IniDoc`], so every other byte of the file stays
//! as it was. A key missing from its section is added to that section. A
//! missing section is never made up: it is an error, unless the edit says the
//! section is optional ([`When`]).

use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use thiserror::Error;

use super::backup::Held;
use super::boundary::{Closed, Refused};
use super::commit;
use super::ini::{IniDoc, IniError};
use super::pc::{self, Display};
use super::preset::SettingsFile;

/// `[Engine.Engine]`, which names the renderer.
const ENGINE: &str = "Engine.Engine";

/// The three keys of [`ENGINE`] that name the renderer: the one the game
/// starts with, the one it falls back to and uses in a window, and the
/// engine's own. All three always get the same value.
const RENDERER_KEYS: [&str; 3] = ["GameRenderDevice", "WindowedRenderDevice", "RenderDevice"];

/// The sound driver's section.
const AUDIO: &str = "ALAudio.ALAudioSubsystem";

/// The Windows game's window section, which holds the fullscreen resolution
/// and how the game starts ([`ScreenMode`]).
const WINDOWS_CLIENT: &str = "WinDrv.WindowsClient";

/// The Linux and macOS game's window section. Written when the file has it,
/// so the two keep the same resolution.
pub const SDL_CLIENT: &str = "SDLDrv.SDLClient";

/// A refresh rate under this is not written: `RefreshRate=0` stays, which
/// makes the renderer take the desktop's current rate.
pub const MIN_REFRESH_HZ: u32 = 120;

/// The frame rate limits the tab takes, in frames per second; 0 (no limit)
/// is taken too.
pub const FRAME_RATE_LIMITS: std::ops::RangeInclusive<u32> = 30..=1000;

/// The key of the game's own frame rate cap, in both client sections. A
/// renderer section can have one too, which the game does not read.
const FRAME_RATE_LIMIT: &str = "FrameRateLimit";

/// The keys of [`WINDOWS_CLIENT`] that say how the game starts: fullscreen,
/// and in a borderless window.
const STARTUP_KEYS: [&str; 2] = ["StartupFullscreen", "StartupBorderless"];

/// The keys of [`WINDOWS_CLIENT`] that hold the size of the game's window.
const WINDOW_SIZE_KEYS: [&str; 2] = ["WindowedViewportX", "WindowedViewportY"];

/// A renderer the tab offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Renderer {
    /// Its class, the value of the three renderer keys and the name of its
    /// own settings section.
    pub id: &'static str,
    /// What the tab calls it.
    pub label: &'static str,
}

impl Renderer {
    /// Its name in a sentence: the label without what the list adds.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.label.trim_end_matches(" (default)")
    }
}

/// The renderers the tab offers, in its order. Every one is set up in the
/// preset for low input lag and the same look. "(default)" is only a label:
/// a fresh install starts with the renderer its preset names, whichever that
/// is, and nothing here stands in for a renderer the file doesn't name.
pub const RENDERERS: [Renderer; 6] = [
    Renderer {
        id: "ICBINDx11Drv.ICBINDx11RenderDevice",
        label: "ICBIND (default)",
    },
    Renderer {
        id: "VulkanDrv.VulkanRenderDevice",
        label: "Vulkan",
    },
    Renderer {
        id: "D3D11Drv.D3D11RenderDevice",
        label: "Direct3D 11",
    },
    Renderer {
        id: "OpenGLDrv.OpenGLRenderDevice",
        label: "OpenGL",
    },
    Renderer {
        id: "XOpenGLDrv.XOpenGLRenderDevice",
        label: "XOpenGL",
    },
    Renderer {
        id: "D3D9Drv.D3D9RenderDevice",
        label: "Direct3D 9",
    },
];

/// When an [`Edit`] applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// Always. A file without the section is an error.
    Always,
    /// Always; a file without the section gets it, at its end.
    AddSection,
    /// Only when the file has the section; skipped otherwise.
    SectionPresent,
    /// Only when the section already has the key; skipped otherwise.
    KeyPresent,
}

/// One value to write. Sections and keys are the launcher's own constants,
/// or ones a signed settings index or the file itself names; only values
/// come from elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit<'a> {
    /// The file, in the game's `System` folder.
    pub file: SettingsFile,
    /// The section.
    pub section: &'a str,
    /// When the edit applies.
    pub when: When,
    /// The key, set as a single value.
    pub key: &'a str,
    /// The value.
    pub value: String,
}

/// Why [`apply`] wrote nothing.
#[derive(Debug, Error)]
pub enum TuneError {
    /// The file has no such section, and the edit needs it.
    #[error("{file} has no [{section}] section")]
    MissingSection {
        /// The file's name.
        file: &'static str,
        /// The section.
        section: String,
    },

    /// [`IniDoc`] refused the value.
    #[error("could not set {key} in {file}: {source}")]
    Ini {
        /// The file's name.
        file: &'static str,
        /// The key.
        key: String,
        /// Why.
        #[source]
        source: IniError,
    },

    /// The file could not be read or written. The message names the step
    /// and the file.
    #[error("{source}")]
    Io {
        /// `read` or `write`.
        action: &'static str,
        /// The file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },

    /// The checks of the boundary, asked again between the read and the
    /// write, no longer hold (the game started, or the root changed):
    /// nothing was written. The caller says it in its own words.
    #[error("{0}")]
    Refused(Refused),

    /// The file is not in the game's `System` folder. One key alone does
    /// not make a settings file the game reads as the player expects, so
    /// nothing is created: the player is sent to the per-file restore, which
    /// writes PG's whole file.
    #[error(
        "{file} is missing. To add PG's, click Advanced options, Restore PG settings, {file}."
    )]
    MissingFile {
        /// The file's name.
        file: &'static str,
    },

    /// The file's text does not decode ([`IniDoc::is_undecodable`]), so
    /// nothing in it can be read or kept. Its bytes are left as they are.
    #[error("{file} is damaged and can't be read")]
    Damaged {
        /// The file's name.
        file: &'static str,
    },

    /// The file changed after it was read: it is left as it is, with
    /// nothing written over it.
    #[error("{file} changed while the launcher was saving, so nothing was saved. Try again.")]
    Changed {
        /// The file's name.
        file: &'static str,
    },

    /// The step couldn't be recorded before the first write ([`apply_from`]):
    /// nothing was written. The sentence says why.
    #[error("{0}")]
    NotRecorded(String),
}

/// Why [`apply_from`] stopped, and the files it had written by then.
#[derive(Debug)]
pub struct Stopped {
    /// The files written before it stopped, by name, in the order written.
    pub written: Vec<&'static str>,
    /// Why it stopped.
    pub error: TuneError,
}

/// Apply `edits` to the ini files of the game in use, inside the boundary
/// (`inside`): each file read, edited and written within it, read once and
/// written once, and only when something in it changed. Every file's edits
/// are worked out before any file is written, so an error writes nothing (a
/// failed write of a second file can still leave the first one written).
/// The boundary's checks are asked again between the read and the first
/// write ([`Closed::recheck`]). Each file is replaced in one rename, so it
/// is never absent, and only while it still holds the bytes read, compared
/// again right before every try ([`commit::replace_if`]): a file saved
/// meanwhile is left as it is and refuses ([`TuneError::Changed`]). A
/// `System` folder that is a link or junction is refused.
///
/// # Errors
///
/// [`TuneError::Refused`] when the game started or the root changed since
/// the entry, [`TuneError::MissingFile`] when a file an edit is for is not
/// there (no file is created), [`TuneError::Io`] when the folder is a link
/// or a file can't be read or written, [`TuneError::MissingSection`] and
/// [`TuneError::Ini`] as [`edit_doc`].
pub fn apply(inside: &Closed<'_>, edits: &[Edit]) -> Result<(), TuneError> {
    apply_with(inside, edits, None, &mut || Ok(()), &mut |from, to| {
        std::fs::rename(from, to)
    })
    .map(drop)
    .map_err(|stopped| stopped.error)
}

/// [`apply`] over the bytes `base` holds (a backup just taken), not those
/// the files hold now: the edits are worked out from them, and a file is
/// replaced only while it still holds them, so a save made after they were
/// taken is never written over and stops it. Without `base`, as [`apply`].
/// `writing` is asked once, right before the first write; when it fails,
/// nothing is written. Returns the files written, by name, in order.
///
/// # Errors
///
/// As [`apply`], with the files written before it stopped; a file `base`
/// holds none of is [`TuneError::MissingFile`];
/// [`TuneError::NotRecorded`] when `writing` failed.
pub fn apply_from(
    inside: &Closed<'_>,
    edits: &[Edit],
    base: Option<&Held>,
    writing: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Vec<&'static str>, Stopped> {
    apply_with(inside, edits, base, writing, &mut |from, to| {
        std::fs::rename(from, to)
    })
}

/// [`apply_from`] with each try of a rename over a file made by `rename`.
/// Tests fail a try here.
pub(crate) fn apply_with(
    inside: &Closed<'_>,
    edits: &[Edit],
    base: Option<&Held>,
    writing: &mut dyn FnMut() -> Result<(), String>,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<Vec<&'static str>, Stopped> {
    let mut written = Vec::new();
    let none = |error| Stopped {
        written: Vec::new(),
        error,
    };
    let system = inside.folder(SYSTEM).map_err(|source| {
        none(TuneError::Io {
            action: "use folder",
            path: inside.game().join(SYSTEM),
            source,
        })
    })?;
    let changed = edited(system.path(), edits, base).map_err(none)?;
    if changed.is_empty() {
        return Ok(written);
    }
    inside.recheck().map_err(|e| none(TuneError::Refused(e)))?;
    writing().map_err(|e| none(TuneError::NotRecorded(e)))?;
    for (file, path, doc, read) in changed {
        let write = |source| TuneError::Io {
            action: "write",
            path: path.clone(),
            source,
        };
        let replaced = inside
            .file(&format!("{SYSTEM}/{}", file.name()))
            .and_then(|dest| Ok((dest, doc.staged_beside(&path)?)))
            .map_err(write)
            .and_then(|(dest, tmp)| {
                // Only over the bytes the edits were made from, compared
                // again right before every try: a save made meanwhile is
                // never written over.
                commit::replace_if_with(inside, tmp, &dest, Some(read.as_slice()), &mut *rename)
                    .map_err(|source| {
                        if commit::is_changed(&source) {
                            TuneError::Changed { file: file.name() }
                        } else {
                            write(source)
                        }
                    })
            });
        if let Err(error) = replaced {
            return Err(Stopped { written, error });
        }
        written.push(file.name());
    }
    Ok(written)
}

/// The game's folder of settings files, as the launcher's trees spell it.
const SYSTEM: &str = "System";

/// [`apply`] for the `System` folder `system` of a tree no game runs from:
/// the tree being built (`game.new`) and the launcher's scratch copy of a
/// preset. Never the game in use: that goes through [`apply`].
///
/// # Errors
///
/// As [`apply`], without [`TuneError::Refused`].
pub(crate) fn apply_in_build(system: &Path, edits: &[Edit]) -> Result<(), TuneError> {
    for (_, path, doc, _) in edited(system, edits, None)? {
        doc.save(&path).map_err(|source| TuneError::Io {
            action: "write",
            path: path.clone(),
            source,
        })?;
    }
    Ok(())
}

/// A settings file [`edited`] changed: its path, new text and the bytes the
/// edits were made from.
type Edited = (SettingsFile, PathBuf, IniDoc, Vec<u8>);

/// Apply `edits` to every file they are for in `system`, as `base` holds it
/// or, without, as read now; the files that changed, with their paths, new
/// text and the bytes the edits were made from. Writes nothing.
fn edited(system: &Path, edits: &[Edit], base: Option<&Held>) -> Result<Vec<Edited>, TuneError> {
    super::links::plain_folder(system).map_err(|source| TuneError::Io {
        action: "use folder",
        path: system.to_path_buf(),
        source,
    })?;
    let mut files: Vec<SettingsFile> = Vec::new();
    for edit in edits {
        if !files.contains(&edit.file) {
            files.push(edit.file);
        }
    }
    let mut changed = Vec::with_capacity(files.len());
    for file in files {
        let path = system.join(file.name());
        let bytes = match base {
            Some(held) => held
                .bytes(file)
                .map(<[u8]>::to_vec)
                .ok_or(TuneError::MissingFile { file: file.name() })?,
            None => super::ini::read_game_file(&path).map_err(|source| {
                if source.kind() == io::ErrorKind::NotFound {
                    TuneError::MissingFile { file: file.name() }
                } else {
                    TuneError::Io {
                        action: "read",
                        path: path.clone(),
                        source,
                    }
                }
            })?,
        };
        let mut doc = IniDoc::parse(&bytes);
        let before = doc.clone();
        edit_doc(&mut doc, edits.iter().filter(|e| e.file == file))?;
        if doc != before {
            changed.push((file, path, doc, bytes));
        }
    }
    Ok(changed)
}

/// Apply `edits` to `doc`, in order, each as [`IniDoc::set`] does.
///
/// # Errors
///
/// [`TuneError::MissingSection`] for an [`When::Always`] edit whose section
/// the file lacks, [`TuneError::Ini`] for a value [`IniDoc`] refuses. `doc`
/// may hold the edits before the failing one.
pub fn edit_doc<'a, 'b: 'a>(
    doc: &mut IniDoc,
    edits: impl IntoIterator<Item = &'a Edit<'b>>,
) -> Result<(), TuneError> {
    for edit in edits {
        let has_section = || {
            doc.section_names()
                .any(|name| name.eq_ignore_ascii_case(edit.section))
        };
        let applies = match edit.when {
            When::Always if has_section() => true,
            When::Always => {
                return Err(TuneError::MissingSection {
                    file: edit.file.name(),
                    section: edit.section.to_string(),
                })
            }
            When::AddSection => true,
            When::SectionPresent => has_section(),
            When::KeyPresent => doc.get(edit.section, edit.key).is_some(),
        };
        if applies {
            doc.set(edit.section, edit.key, &edit.value)
                .map_err(|source| TuneError::Ini {
                    file: edit.file.name(),
                    key: edit.key.to_string(),
                    source,
                })?;
        }
    }
    Ok(())
}

/// The offered renderer `id` names (ASCII case ignored, as the game does).
#[must_use]
pub fn renderer(id: &str) -> Option<&'static Renderer> {
    RENDERERS
        .iter()
        .find(|r| r.id.eq_ignore_ascii_case(id.trim_ascii()))
}

/// The edits that make the game use the renderer `id`; `None` when it is not
/// one of [`RENDERERS`]. The value written is the list's own, never `id`.
#[must_use]
pub fn renderer_edits(id: &str) -> Option<[Edit<'static>; 3]> {
    let renderer = renderer(id)?;
    Some(RENDERER_KEYS.map(|key| Edit {
        file: SettingsFile::UnrealTournament,
        section: ENGINE,
        when: When::Always,
        key,
        value: renderer.id.to_string(),
    }))
}

/// The edit for the "3D headphone audio" box: `UseHRTF=Enable` when ticked,
/// `Disable` when not. Never `Autodetect`, which turns HRTF on whenever
/// Windows reports headphones, so an unticked box would not mean off.
#[must_use]
pub fn hrtf_edit(on: bool) -> Edit<'static> {
    Edit {
        file: SettingsFile::UnrealTournament,
        section: AUDIO,
        when: When::Always,
        key: "UseHRTF",
        value: if on { "Enable" } else { "Disable" }.to_string(),
    }
}

/// The edits for the frame rate limit: `FrameRateLimit` of
/// `[WinDrv.WindowsClient]`, and of `[SDLDrv.SDLClient]` when the file has
/// it, so the two keep the same value. `limit` 0 is no limit. Never a
/// renderer section's `FrameRateLimit`.
#[must_use]
pub fn frame_rate_limit_edits(limit: u32) -> [Edit<'static>; 2] {
    [
        (WINDOWS_CLIENT, When::Always),
        (SDL_CLIENT, When::SectionPresent),
    ]
    .map(|(section, when)| Edit {
        file: SettingsFile::UnrealTournament,
        section,
        when,
        key: FRAME_RATE_LIMIT,
        value: limit.to_string(),
    })
}

/// How the Windows game shows itself when it starts.
///
/// From the 469f SDK, `WinDrv/Src/WinViewport.cpp`: the game starts
/// fullscreen when `StartupFullscreen` is on, else in a window of
/// `WindowedViewportX` by `WindowedViewportY` (596, 2236-2240). That window
/// is borderless exactly when it is as large as the desktop (2563-2584);
/// `StartupBorderless` is only looked at when the renderer of
/// `GameRenderDevice` could not start (599-603). So a file with
/// `StartupBorderless` on and another window size starts in a plain window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenMode {
    /// Fullscreen.
    Fullscreen,
    /// A window without a border that fills the desktop.
    Borderless,
    /// A window.
    Window,
}

/// An edit of [`WINDOWS_CLIENT`], as the "Borderless fullscreen" box makes.
fn windows_client_edit(key: &'static str, value: String) -> Edit<'static> {
    Edit {
        file: SettingsFile::UnrealTournament,
        section: WINDOWS_CLIENT,
        when: When::Always,
        key,
        value,
    }
}

/// The edits that make the Windows game start in a borderless window on a
/// desktop of `width` by `height`: what the game's own Window Mode menu saves
/// for "Borderless" (`SetScreenMode`, 469f SDK `WinDrv/Src/WinViewport.cpp`
/// 332-374, whose resize saves the window's size, 2771-2780). The size is
/// part of it, since without it the game starts in a plain window
/// ([`ScreenMode`]). The menu also saves the window's colour depth
/// (`WindowedColorBits`), which no start reads and is not touched.
#[must_use]
pub fn borderless_edits(width: u32, height: u32) -> [Edit<'static>; 4] {
    let [x, y] = WINDOW_SIZE_KEYS;
    let [fullscreen, borderless] = STARTUP_KEYS;
    [
        windows_client_edit(x, width.to_string()),
        windows_client_edit(y, height.to_string()),
        windows_client_edit(fullscreen, "False".to_string()),
        windows_client_edit(borderless, "True".to_string()),
    ]
}

/// The edits that make the Windows game start fullscreen: what its Window
/// Mode menu saves for "Full Screen" ([`borderless_edits`]). The window's
/// size stays, as the menu leaves it.
#[must_use]
pub fn fullscreen_edits() -> [Edit<'static>; 2] {
    let [fullscreen, borderless] = STARTUP_KEYS;
    [
        windows_client_edit(fullscreen, "True".to_string()),
        windows_client_edit(borderless, "False".to_string()),
    ]
}

/// The renderer, HRTF, frame rate limit and screen mode state as the
/// installed `UnrealTournament.ini` has them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameSettings {
    /// `GameRenderDevice`, `WindowedRenderDevice` and `RenderDevice` of
    /// `[Engine.Engine]`, in that order, trimmed; `None` for an absent key.
    pub render_devices: [Option<String>; 3],
    /// `UseHRTF` of `[ALAudio.ALAudioSubsystem]`, trimmed; `None` when
    /// absent.
    pub hrtf: Option<String>,
    /// `ViewportManager` of `[Engine.Engine]`, trimmed: the client section
    /// the game reads its window settings from.
    pub viewport_manager: Option<String>,
    /// `FrameRateLimit` of `[WinDrv.WindowsClient]` and of
    /// `[SDLDrv.SDLClient]`, in that order, trimmed.
    pub frame_rate_limits: [Option<String>; 2],
    /// `StartupFullscreen` and `StartupBorderless` of
    /// `[WinDrv.WindowsClient]`, in that order, trimmed.
    pub startup: [Option<String>; 2],
    /// `WindowedViewportX` and `WindowedViewportY` of
    /// `[WinDrv.WindowsClient]`, in that order, trimmed.
    pub window_size: [Option<String>; 2],
}

impl GameSettings {
    /// Read from a parsed `UnrealTournament.ini`.
    #[must_use]
    pub fn read(doc: &IniDoc) -> Self {
        let value = |section, key| doc.get(section, key).map(|v| v.trim_ascii().to_string());
        Self {
            render_devices: RENDERER_KEYS.map(|key| value(ENGINE, key)),
            hrtf: value(AUDIO, "UseHRTF"),
            viewport_manager: value(ENGINE, "ViewportManager"),
            frame_rate_limits: [WINDOWS_CLIENT, SDL_CLIENT].map(|s| value(s, FRAME_RATE_LIMIT)),
            startup: STARTUP_KEYS.map(|key| value(WINDOWS_CLIENT, key)),
            window_size: WINDOW_SIZE_KEYS.map(|key| value(WINDOWS_CLIENT, key)),
        }
    }

    /// Read the `UnrealTournament.ini` in the folder `system`.
    ///
    /// # Errors
    ///
    /// Any I/O error reading it.
    pub fn load(system: &Path) -> io::Result<Self> {
        Ok(Self::read(&IniDoc::load(
            &system.join(SettingsFile::UnrealTournament.name()),
        )?))
    }

    /// The renderer class all three renderer keys name (ASCII case ignored),
    /// as `GameRenderDevice` spells it. `None` when a key is missing or the
    /// three disagree: no one key is taken for the renderer, since the game
    /// starts with one and falls back to, or runs windowed with, another.
    #[must_use]
    pub fn renderer(&self) -> Option<&str> {
        let [first, rest @ ..] = &self.render_devices;
        let first = first.as_deref()?;
        rest.iter()
            .all(|v| v.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(first)))
            .then_some(first)
    }

    /// The offered renderer all three renderer keys name ([`Self::renderer`]);
    /// `None` for any other state, which the tab shows as the player's own.
    #[must_use]
    pub fn offered_renderer(&self) -> Option<&'static Renderer> {
        self.renderer().and_then(renderer)
    }

    /// The "3D headphone audio" box is ticked: `UseHRTF=Enable`, nothing
    /// else (`Autodetect` included).
    #[must_use]
    pub fn headphone_audio(&self) -> bool {
        self.hrtf
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("Enable"))
    }

    /// The client section the game reads its window and input settings
    /// from: `[SDLDrv.SDLClient]` when `ViewportManager` names it, else
    /// `[WinDrv.WindowsClient]`.
    #[must_use]
    pub fn client_section(&self) -> &'static str {
        if self
            .viewport_manager
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case(SDL_CLIENT))
        {
            SDL_CLIENT
        } else {
            WINDOWS_CLIENT
        }
    }

    /// The game's own frame rate cap, from the client section the game
    /// reads ([`Self::client_section`]), rounded to whole frames; `None` for
    /// no cap (0, absent, or not a positive number).
    #[must_use]
    pub fn frame_rate_limit(&self) -> Option<u32> {
        let [windows, sdl] = &self.frame_rate_limits;
        let value = if self.client_section() == SDL_CLIENT {
            sdl
        } else {
            windows
        };
        let limit = value.as_deref()?.parse::<f64>().ok()?.round();
        // `as` saturates: a cap above u32 is one no one reaches anyway.
        (limit.is_finite() && limit >= 1.0).then_some(limit as u32)
    }

    /// How the game starts on the desktop `display`; `None` for the SDL
    /// client, whose source is not public. Worked out as the Windows client
    /// does ([`ScreenMode`]); without a desktop or window size to compare,
    /// `StartupBorderless` is taken at its word. A switch that is missing or
    /// no boolean is off, as the client starts without a default for either
    /// (`WinDrv/Src/WinClient.cpp` 40-76).
    #[must_use]
    pub fn screen_mode(&self, display: Option<&Display>) -> Option<ScreenMode> {
        if self.client_section() == SDL_CLIENT {
            return None;
        }
        let [fullscreen, borderless] = self
            .startup
            .each_ref()
            .map(|v| v.as_deref().is_some_and(is_on));
        if fullscreen {
            return Some(ScreenMode::Fullscreen);
        }
        let [x, y] = self
            .window_size
            .each_ref()
            .map(|v| v.as_deref().and_then(|v| v.parse::<u32>().ok()));
        let fills = match (x.zip(y), display) {
            (Some(window), Some(d)) => window == (d.width, d.height),
            _ => borderless,
        };
        Some(if fills {
            ScreenMode::Borderless
        } else {
            ScreenMode::Window
        })
    }
}

/// Whether the engine reads a config `bool` as on (ASCII case ignored).
fn is_on(value: &str) -> bool {
    ["True", "Yes", "On", "1"]
        .iter()
        .any(|on| value.eq_ignore_ascii_case(on))
}

/// What this PC runs at, for [`pc_edits`]. A `None` keeps the preset's
/// value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PcSettings {
    /// The primary display.
    pub display: Option<Display>,
}

impl PcSettings {
    /// Read this PC's values ([`pc::display`]). Never fails: what can't be
    /// read is `None`.
    #[must_use]
    pub fn detect() -> Self {
        Self {
            display: pc::display(),
        }
    }
}

/// The `RefreshRate` value for a display whose highest rate at the desktop
/// resolution is `max_hz`: that rate, or 0 (the desktop's current rate) when
/// it is under [`MIN_REFRESH_HZ`].
#[must_use]
pub fn refresh_rate_value(max_hz: u32) -> u32 {
    if max_hz < MIN_REFRESH_HZ {
        0
    } else {
        max_hz
    }
}

/// The edits that write `pc` into `UnrealTournament.ini`:
///
/// - the desktop resolution as the fullscreen resolution of
///   `[WinDrv.WindowsClient]`, and of `[SDLDrv.SDLClient]` when the file has
///   it;
/// - [`refresh_rate_value`] as `RefreshRate` of every offered renderer whose
///   section already has that key (another renderer's `RefreshRate`, such as
///   Glide's `60Hz`, is a value of another kind).
///
/// What `pc` does not know is left out.
#[must_use]
pub fn pc_edits(pc: &PcSettings) -> Vec<Edit<'static>> {
    let edit = |section, when, key, value: String| Edit {
        file: SettingsFile::UnrealTournament,
        section,
        when,
        key,
        value,
    };
    let mut edits = Vec::new();
    if let Some(d) = pc.display.filter(|d| d.width > 0 && d.height > 0) {
        for (section, when) in [
            (WINDOWS_CLIENT, When::Always),
            (SDL_CLIENT, When::SectionPresent),
        ] {
            edits.push(edit(
                section,
                when,
                "FullscreenViewportX",
                d.width.to_string(),
            ));
            edits.push(edit(
                section,
                when,
                "FullscreenViewportY",
                d.height.to_string(),
            ));
        }
        let refresh = refresh_rate_value(d.max_hz).to_string();
        edits.extend(
            RENDERERS
                .iter()
                .map(|r| edit(r.id, When::KeyPresent, "RefreshRate", refresh.clone())),
        );
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The shape of the preset's `UnrealTournament.ini`: CRLF, comments the
    /// game keeps (`;Key=Value`) and plain ones, renderer sections with and
    /// without `RefreshRate`, Glide's `RefreshRate` of another kind, and a
    /// second `OutputRate` in another sound driver's section.
    const GAME: &str = "[URL]\r\nPort=7777\r\n\r\n\
[Engine.Engine]\r\n\
; The renderer.\r\n\
;GameRenderDevice=VulkanDrv.VulkanRenderDevice\r\n\
GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
WindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
RenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
\r\n\
[WinDrv.WindowsClient]\r\n\
FullscreenViewportX=1920\r\n\
FullscreenViewportY=1080\r\n\
\r\n\
[SDLDrv.SDLClient]\r\n\
FullscreenViewportX=1920\r\n\
\r\n\
[ALAudio.ALAudioSubsystem]\r\n\
UseHRTF=Enable\r\n\
OutputRate=44100Hz\r\n\
\r\n\
[Galaxy.GalaxyAudioSubsystem]\r\n\
OutputRate=44100Hz\r\n\
\r\n\
[GlideDrv.GlideRenderDevice]\r\n\
RefreshRate=60Hz\r\n\
\r\n\
[OpenGLDrv.OpenGLRenderDevice]\r\n\
RefreshRate=0\r\n\
\r\n\
[D3D11Drv.D3D11RenderDevice]\r\n\
; 0 = the desktop's rate.\r\n\
RefreshRate=0\r\n\
\r\n\
[VulkanDrv.VulkanRenderDevice]\r\n\
VkExclusiveFullscreen=True\r\n";

    fn system_with(game: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("UnrealTournament.ini"), game).unwrap();
        dir
    }

    fn game_ini(dir: &tempfile::TempDir) -> String {
        fs::read_to_string(dir.path().join("UnrealTournament.ini")).unwrap()
    }

    fn pc(width: u32, height: u32, max_hz: u32) -> PcSettings {
        PcSettings {
            display: Some(Display {
                width,
                height,
                current_hz: 60,
                max_hz,
            }),
        }
    }

    /// The game folder of an install at `<dir>/root` with `game` as its
    /// `UnrealTournament.ini`; returns the `System` folder.
    fn live_with(dir: &Path, game: &str) -> PathBuf {
        let system = dir.join("root/game/System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("UnrealTournament.ini"), game).unwrap();
        system
    }

    /// [`apply_with`] on the game in use whose first try of the rename
    /// finds the file locked; `meanwhile` runs then (an editor saving it).
    fn apply_locked_once(system: &Path, meanwhile: &dyn Fn(&Path)) -> Result<(), TuneError> {
        let mut tries = 0;
        crate::ut99::boundary::testing::guarded_system(system, |inside| {
            apply_with(
                inside,
                &pc_edits(&pc(2560, 1440, 165)),
                None,
                &mut || Ok(()),
                &mut |from, to| {
                    tries += 1;
                    if tries == 1 {
                        meanwhile(to);
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    fs::rename(from, to)
                },
            )
            .map(drop)
            .map_err(|s| s.error)
        })
    }

    #[test]
    fn a_save_while_a_locked_write_waits_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let system = live_with(dir.path(), GAME);
        let err = apply_locked_once(&system, &|at| fs::write(at, "saved meanwhile").unwrap())
            .unwrap_err();
        assert!(matches!(err, TuneError::Changed { .. }), "{err:?}");
        assert_eq!(
            err.to_string(),
            "UnrealTournament.ini changed while the launcher was saving, so nothing was saved. Try again."
        );
        assert_eq!(
            fs::read_to_string(system.join("UnrealTournament.ini")).unwrap(),
            "saved meanwhile"
        );
        // No staged file is left.
        assert_eq!(fs::read_dir(&system).unwrap().count(), 1);
        // Unchanged while locked: written on the retry.
        let system = live_with(&dir.path().join("again"), GAME);
        apply_locked_once(&system, &|_| {}).unwrap();
        assert!(fs::read_to_string(system.join("UnrealTournament.ini"))
            .unwrap()
            .contains("FullscreenViewportX=2560"));
    }

    #[test]
    fn pc_values_change_only_their_lines() {
        let dir = system_with(GAME);
        apply_in_build(dir.path(), &pc_edits(&pc(2560, 1440, 165))).unwrap();
        let expected = GAME
            .replace("X=1920", "X=2560")
            .replace("FullscreenViewportY=1080", "FullscreenViewportY=1440")
            // Added to the SDL section, which lacked it, after its last line.
            .replace(
                "[SDLDrv.SDLClient]\r\nFullscreenViewportX=2560\r\n",
                "[SDLDrv.SDLClient]\r\nFullscreenViewportX=2560\r\nFullscreenViewportY=1440\r\n",
            )
            .replace("RefreshRate=0", "RefreshRate=165");
        assert_eq!(game_ini(&dir), expected);
        // Glide's rate, both sound drivers' rates and Vulkan (no key) are as
        // they were.
        assert!(expected.contains("RefreshRate=60Hz\r\n"));
        assert_eq!(expected.matches("OutputRate=44100Hz\r\n").count(), 2);
        assert!(expected.ends_with("VkExclusiveFullscreen=True\r\n"));
    }

    #[test]
    fn a_display_under_120_hz_keeps_the_preset() {
        let dir = system_with(GAME);
        apply_in_build(dir.path(), &pc_edits(&pc(1920, 1080, 75))).unwrap();
        // Only the missing SDL height is added; everything else matched.
        assert_eq!(
            game_ini(&dir),
            GAME.replace(
                "[SDLDrv.SDLClient]\r\nFullscreenViewportX=1920\r\n",
                "[SDLDrv.SDLClient]\r\nFullscreenViewportX=1920\r\nFullscreenViewportY=1080\r\n",
            )
        );
    }

    #[test]
    fn nothing_known_writes_nothing() {
        assert!(pc_edits(&PcSettings::default()).is_empty());
        // Not even a missing file is looked at.
        apply_in_build(Path::new("/nonexistent"), &[]).unwrap();
    }

    #[test]
    fn a_missing_section_is_reported_and_nothing_written() {
        let without_window = GAME.replace("[WinDrv.WindowsClient]", "[Other.Section]");
        let dir = system_with(&without_window);
        let err = apply_in_build(dir.path(), &pc_edits(&pc(2560, 1440, 240))).unwrap_err();
        assert!(
            matches!(
                &err,
                TuneError::MissingSection { section, .. } if section == "WinDrv.WindowsClient"
            ),
            "{err:?}"
        );
        assert_eq!(game_ini(&dir), without_window);
        // An optional section is left out without an error.
        let without_sdl = GAME.replace("[SDLDrv.SDLClient]", "[Other.Section]");
        let dir = system_with(&without_sdl);
        apply_in_build(dir.path(), &pc_edits(&pc(1920, 1080, 60))).unwrap();
        assert_eq!(game_ini(&dir), without_sdl);
    }

    /// A file the game lacks is never created from one key: the error sends
    /// the player to the per-file restore, and no file appears.
    #[test]
    fn a_missing_file_is_refused_and_offers_the_restore() {
        let dir = tempfile::tempdir().unwrap();
        let err = apply_in_build(dir.path(), &[hrtf_edit(true)]).unwrap_err();
        assert!(
            matches!(
                err,
                TuneError::MissingFile {
                    file: "UnrealTournament.ini"
                }
            ),
            "{err:?}"
        );
        assert_eq!(
            err.to_string(),
            "UnrealTournament.ini is missing. To add PG's, click Advanced options, Restore PG settings, UnrealTournament.ini."
        );
        assert!(!dir.path().join("UnrealTournament.ini").exists());
    }

    /// The settings check flags a setting of a file the game lacks when PG
    /// knows the game's own value for it. "Use PG's value" writes it the way
    /// the tab does (section added when missing); that write can't repair a
    /// missing file, so its message names the restore for that file, and
    /// the other files stay as they were.
    #[test]
    fn a_flag_on_a_missing_file_leads_to_the_restore() {
        use super::super::check::{self, Checked, Client, Flag, PlayerFiles};
        let dir = system_with(GAME);
        let checked = Checked {
            file: SettingsFile::InstaGibPlus,
            section: "ClientSettings".into(),
            key: "bUseOldMouseInput".into(),
            value: "False".into(),
            comment: vec!["Newer mouse handling.".into()],
            game_default: Some("True".into()),
        };
        let files = PlayerFiles::load(dir.path()).unwrap();
        let flags = check::check(std::slice::from_ref(&checked), &files, Client::Windows);
        assert!(
            flags.iter().any(|f| matches!(
                f,
                Flag::NotSet { file: "InstaGibPlus.ini", key, .. } if key == "bUseOldMouseInput"
            )),
            "{flags:?}"
        );
        let use_pg = Edit {
            file: checked.file,
            section: &checked.section,
            when: When::AddSection,
            key: &checked.key,
            value: checked.value.clone(),
        };
        let err = apply_in_build(dir.path(), &[use_pg, hrtf_edit(false)]).unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("Restore PG settings, InstaGibPlus.ini"),
            "{text}"
        );
        assert!(!dir.path().join("InstaGibPlus.ini").exists());
        assert_eq!(game_ini(&dir), GAME);
    }

    #[test]
    fn refresh_rate_rule() {
        assert_eq!(refresh_rate_value(0), 0);
        assert_eq!(refresh_rate_value(60), 0);
        assert_eq!(refresh_rate_value(119), 0);
        assert_eq!(refresh_rate_value(120), 120);
        assert_eq!(refresh_rate_value(360), 360);
    }

    /// `game` with the three renderer keys (all Direct3D 11 in [`GAME`])
    /// naming `classes`, in key order.
    fn with_render_devices(game: &str, classes: [&str; 3]) -> String {
        RENDERER_KEYS
            .iter()
            .zip(classes)
            .fold(game.to_string(), |text, (key, class)| {
                text.replace(
                    &format!("\r\n{key}=D3D11Drv.D3D11RenderDevice\r\n"),
                    &format!("\r\n{key}={class}\r\n"),
                )
            })
    }

    #[test]
    fn every_renderer_is_written_to_all_three_keys_and_nothing_else() {
        let read = |dir: &tempfile::TempDir| GameSettings::load(dir.path()).unwrap();
        for r in &RENDERERS {
            let dir = system_with(GAME);
            apply_in_build(dir.path(), &renderer_edits(r.id).unwrap()).unwrap();
            // Byte for byte: only the three value lines differ.
            assert_eq!(
                game_ini(&dir),
                with_render_devices(GAME, [r.id; 3]),
                "{}",
                r.id
            );
            assert_eq!(read(&dir).offered_renderer(), Some(r));
        }
        // The commented-out line is left alone.
        assert!(GAME.contains(";GameRenderDevice=VulkanDrv.VulkanRenderDevice\r\n"));
    }

    #[test]
    fn three_keys_that_disagree_read_as_custom_and_a_switch_sets_all_three() {
        let mixed = with_render_devices(
            GAME,
            [
                "VulkanDrv.VulkanRenderDevice",
                "D3D11Drv.D3D11RenderDevice",
                "D3D11Drv.D3D11RenderDevice",
            ],
        );
        let dir = system_with(&mixed);
        let s = GameSettings::load(dir.path()).unwrap();
        assert_eq!(s.renderer(), None);
        assert_eq!(s.offered_renderer(), None);
        apply_in_build(
            dir.path(),
            &renderer_edits("OpenGLDrv.OpenGLRenderDevice").unwrap(),
        )
        .unwrap();
        assert_eq!(
            game_ini(&dir),
            with_render_devices(GAME, ["OpenGLDrv.OpenGLRenderDevice"; 3])
        );
    }

    #[test]
    fn a_missing_renderer_key_reads_as_custom_and_a_switch_adds_it() {
        let without = GAME.replace("\r\nWindowedRenderDevice=D3D11Drv.D3D11RenderDevice", "");
        let dir = system_with(&without);
        assert_eq!(GameSettings::load(dir.path()).unwrap().renderer(), None);
        apply_in_build(
            dir.path(),
            &renderer_edits("XOpenGLDrv.XOpenGLRenderDevice").unwrap(),
        )
        .unwrap();
        // Added at the end of [Engine.Engine], after its last line.
        let class = "XOpenGLDrv.XOpenGLRenderDevice";
        assert_eq!(
            game_ini(&dir),
            GAME.replace(
                "\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
WindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
RenderDevice=D3D11Drv.D3D11RenderDevice\r\n",
                &format!(
                    "\r\nGameRenderDevice={class}\r\nRenderDevice={class}\r\nWindowedRenderDevice={class}\r\n"
                ),
            )
        );
        let s = GameSettings::load(dir.path()).unwrap();
        assert_eq!(s.offered_renderer().map(|r| r.id), Some(class));
    }

    #[test]
    fn a_renderer_off_the_list_is_refused() {
        assert!(renderer_edits("SoftDrv.SoftwareRenderDevice").is_none());
        assert!(renderer_edits("GlideDrv.GlideRenderDevice").is_none());
        assert!(renderer_edits("").is_none());
        assert!(renderer_edits("D3D11Drv.D3D11RenderDevice\r\nX=1").is_none());
        // Another spelling of a listed one writes the list's spelling.
        let edits = renderer_edits("opengldrv.openglrenderdevice").unwrap();
        assert!(edits
            .iter()
            .all(|e| e.value == "OpenGLDrv.OpenGLRenderDevice"));
    }

    #[test]
    fn hrtf_box_writes_enable_or_disable() {
        let dir = system_with(GAME);
        apply_in_build(dir.path(), &[hrtf_edit(false)]).unwrap();
        assert_eq!(
            game_ini(&dir),
            GAME.replace("UseHRTF=Enable", "UseHRTF=Disable")
        );
        apply_in_build(dir.path(), &[hrtf_edit(true)]).unwrap();
        assert_eq!(game_ini(&dir), GAME);
    }

    /// A write replaces the file (a new temp file renamed over it), so an
    /// unchanged inode means it was not written.
    #[test]
    #[cfg(unix)]
    fn an_unchanged_file_is_not_written() {
        use std::os::unix::fs::MetadataExt;
        let dir = system_with(GAME);
        let path = dir.path().join("UnrealTournament.ini");
        let inode = || fs::metadata(&path).unwrap().ino();
        let before = inode();
        apply_in_build(
            dir.path(),
            &renderer_edits("D3D11Drv.D3D11RenderDevice").unwrap(),
        )
        .unwrap();
        apply_in_build(dir.path(), &[hrtf_edit(true)]).unwrap();
        apply_in_build(dir.path(), &pc_edits(&pc(1920, 1080, 60))[..2]).unwrap();
        assert_eq!(inode(), before);
        apply_in_build(dir.path(), &[hrtf_edit(false)]).unwrap();
        assert_ne!(inode(), before);
    }

    #[test]
    fn settings_are_read_from_the_file() {
        let read = |text: &str| GameSettings::read(&IniDoc::parse(text.as_bytes()));
        let s = read(GAME);
        assert_eq!(
            s.offered_renderer().map(Renderer::name),
            Some("Direct3D 11")
        );
        assert!(s.headphone_audio());

        // A renderer of the player's own in all three keys, and Autodetect.
        let soft = "SoftDrv.SoftwareRenderDevice";
        let s = read(
            &with_render_devices(GAME, [soft; 3]).replace("UseHRTF=Enable", "UseHRTF=Autodetect"),
        );
        assert_eq!(s.renderer(), Some(soft));
        assert_eq!(s.offered_renderer(), None);
        assert_eq!(s.hrtf.as_deref(), Some("Autodetect"));
        assert!(!s.headphone_audio());

        // Another spelling of a listed renderer is that renderer; spaces
        // around a value don't count.
        let s = read(
            "[Engine.Engine]\r\nGameRenderDevice=vulkandrv.vulkanrenderdevice \r\n\
WindowedRenderDevice=VulkanDrv.VulkanRenderDevice\r\nRenderDevice=VULKANDRV.VULKANRENDERDEVICE\r\n",
        );
        assert_eq!(s.offered_renderer().map(Renderer::name), Some("Vulkan"));
        assert_eq!(s.hrtf, None);
        assert!(!s.headphone_audio());
        assert_eq!(read(""), GameSettings::default());
        assert_eq!(read("").renderer(), None);
    }

    #[test]
    fn icbind_is_listed_first_and_labelled_the_default() {
        assert_eq!(
            RENDERERS.map(|r| (r.id, r.label)),
            [
                ("ICBINDx11Drv.ICBINDx11RenderDevice", "ICBIND (default)"),
                ("VulkanDrv.VulkanRenderDevice", "Vulkan"),
                ("D3D11Drv.D3D11RenderDevice", "Direct3D 11"),
                ("OpenGLDrv.OpenGLRenderDevice", "OpenGL"),
                ("XOpenGLDrv.XOpenGLRenderDevice", "XOpenGL"),
                ("D3D9Drv.D3D9RenderDevice", "Direct3D 9"),
            ]
        );
        assert_eq!(RENDERERS[0].name(), "ICBIND");
    }

    /// The renderer is the one the file names, whichever the preset that
    /// wrote it starts with; a file that names none gets none.
    #[test]
    fn no_renderer_stands_in_for_the_one_the_file_names() {
        let read = |text: &str| GameSettings::read(&IniDoc::parse(text.as_bytes()));
        for r in &RENDERERS {
            let preset = with_render_devices(GAME, [r.id; 3]);
            assert_eq!(read(&preset).offered_renderer(), Some(r));
        }
        let none = RENDERER_KEYS.iter().fold(GAME.to_string(), |text, key| {
            text.replace(&format!("\r\n{key}=D3D11Drv.D3D11RenderDevice"), "")
        });
        assert_eq!(read(&none).offered_renderer(), None);
        assert_eq!(read(&none).renderer(), None);
    }

    /// The preset's frame rate limit lines: both client sections and a
    /// renderer section, all 0.
    const CAPPED: &str = "[Engine.Engine]\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n\
[WinDrv.WindowsClient]\r\nFullscreenViewportX=1920\r\nFrameRateLimit=0\r\nUseRawHIDInput=True\r\n\r\n\
[SDLDrv.SDLClient]\r\nFrameRateLimit=0\r\n\r\n\
[D3D9Drv.D3D9RenderDevice]\r\nFrameRateLimit=0\r\n";

    #[test]
    fn the_frame_rate_limit_is_written_to_both_client_sections_only() {
        let dir = system_with(CAPPED);
        apply_in_build(dir.path(), &frame_rate_limit_edits(240)).unwrap();
        let expected = CAPPED
            .replacen("FrameRateLimit=0", "FrameRateLimit=240", 2)
            .to_string();
        assert_eq!(game_ini(&dir), expected);
        // The renderer's own key stays.
        assert!(expected.ends_with("[D3D9Drv.D3D9RenderDevice]\r\nFrameRateLimit=0\r\n"));
        assert_eq!(
            GameSettings::load(dir.path()).unwrap().frame_rate_limit(),
            Some(240)
        );

        // 0 turns it off again: the file is as it was.
        apply_in_build(dir.path(), &frame_rate_limit_edits(0)).unwrap();
        assert_eq!(game_ini(&dir), CAPPED);
        assert_eq!(
            GameSettings::load(dir.path()).unwrap().frame_rate_limit(),
            None
        );
    }

    #[test]
    fn a_file_without_the_sdl_section_gets_only_the_windows_line() {
        let windows_only = CAPPED.replace("[SDLDrv.SDLClient]\r\nFrameRateLimit=0\r\n\r\n", "");
        let dir = system_with(&windows_only);
        apply_in_build(dir.path(), &frame_rate_limit_edits(144)).unwrap();
        assert_eq!(
            game_ini(&dir),
            windows_only.replacen("FrameRateLimit=0", "FrameRateLimit=144", 1)
        );
        // Without the Windows section nothing is written.
        let neither = CAPPED.replace("[WinDrv.WindowsClient]", "[Other.Section]");
        let dir = system_with(&neither);
        assert!(apply_in_build(dir.path(), &frame_rate_limit_edits(144)).is_err());
        assert_eq!(game_ini(&dir), neither);
    }

    #[test]
    fn the_frame_rate_limit_is_read_from_the_section_the_game_uses() {
        let read =
            |text: &str| GameSettings::read(&IniDoc::parse(text.as_bytes())).frame_rate_limit();
        assert_eq!(read(CAPPED), None);
        assert_eq!(read(""), None);
        // The first-start file writes a float.
        assert_eq!(
            read(&CAPPED.replacen("FrameRateLimit=0", "FrameRateLimit=143.600000", 1)),
            Some(144)
        );
        assert_eq!(
            read(&CAPPED.replacen("FrameRateLimit=0", "FrameRateLimit=fast", 1)),
            None
        );
        assert_eq!(
            read(&CAPPED.replacen("FrameRateLimit=0", "FrameRateLimit=-60", 1)),
            None
        );
        // The two disagree: the Windows one counts, unless the game uses SDL.
        let sdl_set = CAPPED
            .replacen("FrameRateLimit=0", "FrameRateLimit=200", 2)
            .replacen("FrameRateLimit=200", "FrameRateLimit=0", 1);
        assert_eq!(read(&sdl_set), None);
        assert_eq!(
            read(&sdl_set.replace(
                "ViewportManager=WinDrv.WindowsClient",
                "ViewportManager=SDLDrv.SDLClient"
            )),
            Some(200)
        );
        // A renderer section's key is never read.
        assert_eq!(
            read(&CAPPED.replace(
                "[D3D9Drv.D3D9RenderDevice]\r\nFrameRateLimit=0",
                "[D3D9Drv.D3D9RenderDevice]\r\nFrameRateLimit=90"
            )),
            None
        );
    }

    /// The preset's window lines, and an SDL section with the same keys.
    const SCREEN: &str = "[Engine.Engine]\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n\
[WinDrv.WindowsClient]\r\nWindowedViewportX=1280\r\nWindowedViewportY=720\r\nWindowedColorBits=32\r\n\
FullscreenViewportX=2560\r\nFullscreenViewportY=1440\r\n; The game starts in fullscreen.\r\n\
StartupFullscreen=True\r\nStartupBorderless=False\r\n\r\n\
[SDLDrv.SDLClient]\r\nWindowedViewportX=1280\r\nWindowedViewportY=720\r\nStartupFullscreen=True\r\n";

    /// [`SCREEN`] as the game's Window Mode menu leaves it after
    /// "Borderless" on a 2560 x 1440 desktop.
    fn menu_borderless() -> String {
        SCREEN
            .replacen("WindowedViewportX=1280", "WindowedViewportX=2560", 1)
            .replacen("WindowedViewportY=720", "WindowedViewportY=1440", 1)
            .replacen("StartupFullscreen=True", "StartupFullscreen=False", 1)
            .replacen("StartupBorderless=False", "StartupBorderless=True", 1)
    }

    fn mode_on(text: &str, display: Option<Display>) -> Option<ScreenMode> {
        GameSettings::read(&IniDoc::parse(text.as_bytes())).screen_mode(display.as_ref())
    }

    #[test]
    fn both_directions_write_what_the_games_menu_writes() {
        let dir = system_with(SCREEN);
        apply_in_build(dir.path(), &borderless_edits(2560, 1440)).unwrap();
        assert_eq!(game_ini(&dir), menu_borderless());
        // Back: the two switches; the window keeps the desktop's size.
        apply_in_build(dir.path(), &fullscreen_edits()).unwrap();
        assert_eq!(
            game_ini(&dir),
            SCREEN
                .replacen("WindowedViewportX=1280", "WindowedViewportX=2560", 1)
                .replacen("WindowedViewportY=720", "WindowedViewportY=1440", 1)
        );
    }

    #[test]
    fn the_screen_mode_is_the_one_the_game_starts_in() {
        use ScreenMode::{Borderless, Fullscreen, Window};
        let desktop = pc(2560, 1440, 165).display;
        let borderless = menu_borderless();
        let window = SCREEN.replacen("StartupFullscreen=True", "StartupFullscreen=False", 1);
        for display in [desktop, None] {
            assert_eq!(mode_on(SCREEN, display), Some(Fullscreen));
            assert_eq!(mode_on(&borderless, display), Some(Borderless));
            assert_eq!(mode_on(&window, display), Some(Window));
        }
        // Fullscreen wins over the other switch.
        let both = borderless.replacen("StartupFullscreen=False", "StartupFullscreen=True", 1);
        assert_eq!(mode_on(&both, desktop), Some(Fullscreen));
        // The desktop is another size now: the game opens a plain window.
        assert_eq!(
            mode_on(&borderless, pc(3840, 2160, 60).display),
            Some(Window)
        );
        // A window the size of the desktop has no border, whatever the switch
        // says.
        let filling = borderless.replacen("StartupBorderless=True", "StartupBorderless=False", 1);
        assert_eq!(mode_on(&filling, desktop), Some(Borderless));
        // Without the switches the game starts in a window.
        assert_eq!(mode_on("", desktop), Some(Window));
        // The SDL client's modes are not known.
        let sdl = SCREEN.replace(
            "ViewportManager=WinDrv.WindowsClient",
            "ViewportManager=SDLDrv.SDLClient",
        );
        assert_eq!(mode_on(&sdl, desktop), None);
    }

    /// The mouse row's Hor+ maths reads the size the game opens with from the
    /// same keys: it follows each change of the box.
    #[test]
    fn the_mouse_rows_screen_follows_the_box() {
        use crate::ut99::mouse::{viewport, Screen};
        let screen = |width, height, from_desktop| Screen {
            width,
            height,
            from_desktop,
        };
        let full = SCREEN.replacen("FullscreenViewportX=2560", "FullscreenViewportX=1920", 1);
        let dir = system_with(&full);
        let read = || {
            viewport(&IniDoc::parse(game_ini(&dir).as_bytes()), || {
                Some(screen(2560, 1080, true))
            })
        };
        assert_eq!(read(), Some(screen(1920, 1440, false)));
        apply_in_build(dir.path(), &borderless_edits(2560, 1080)).unwrap();
        assert_eq!(read(), Some(screen(2560, 1080, true)));
        apply_in_build(dir.path(), &fullscreen_edits()).unwrap();
        assert_eq!(read(), Some(screen(1920, 1440, false)));
    }

    /// The settings the launcher keeps at PG's value leave the screen mode
    /// alone, at tab open and before Play.
    #[test]
    fn the_screen_mode_is_never_set_back() {
        use crate::ut99::{boundary::testing, force};
        for edits in [
            borderless_edits(2560, 1440).to_vec(),
            fullscreen_edits().to_vec(),
        ] {
            for e in &edits {
                assert!(!force::governs(e.file, e.section, e.key), "{}", e.key);
            }
            let system = testing::System::new();
            let ini = system.path().join("UnrealTournament.ini");
            fs::write(&ini, SCREEN).unwrap();
            apply_in_build(system.path(), &edits).unwrap();
            let chosen = fs::read_to_string(&ini).unwrap();
            let fixed = testing::guarded_system(system.path(), force::enforce).unwrap();
            assert_eq!(fixed, []);
            assert_eq!(fs::read_to_string(&ini).unwrap(), chosen);
        }
    }

    /// An installed game at `<dir>/UnrealTournament99` with `game` as its
    /// `UnrealTournament.ini`; the root and the file.
    fn installed_with(dir: &tempfile::TempDir, game: &str) -> (PathBuf, PathBuf) {
        use crate::ut99::record::BuildRecord;
        let root = dir.path().join("UnrealTournament99");
        let system = crate::ut99::switch::game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        BuildRecord {
            tag: "v469f".to_string(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: ncp_manifest::Sha256Digest::from_bytes([3; 32]),
            files: Default::default(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&crate::ut99::switch::game_dir(&root))
        .unwrap();
        let ini = system.join("UnrealTournament.ini");
        fs::write(&ini, game).unwrap();
        (root, ini)
    }

    #[test]
    fn inside_the_boundary_the_game_in_use_is_written() {
        use crate::ut99::boundary::{testing::Slot, with_closed_owned_game, Ownership};
        let dir = tempfile::tempdir().unwrap();
        let (root, ini) = installed_with(&dir, GAME);
        let probe = |_: &Path| false;
        with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |g| {
            apply(g, &[hrtf_edit(false)])
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            GAME.replace("UseHRTF=Enable", "UseHRTF=Disable")
        );
    }

    /// The game is closed when the boundary is entered and starts after the
    /// file is read: the look again before the write sees it, and the file
    /// keeps its bytes.
    #[test]
    fn a_game_started_between_the_read_and_the_write_gets_nothing_written() {
        use crate::ut99::boundary::{testing::Slot, with_closed_owned_game, Ownership};
        let dir = tempfile::tempdir().unwrap();
        let (root, ini) = installed_with(&dir, GAME);
        let looks = std::cell::Cell::new(0);
        // The first look is the entry's; every later one sees the game.
        let probe = |_: &Path| {
            looks.set(looks.get() + 1);
            looks.get() > 1
        };
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |g| {
            apply(g, &[hrtf_edit(false)])
        })
        .unwrap();
        assert!(
            matches!(got, Err(TuneError::Refused(Refused::GameRunning))),
            "{got:?}"
        );
        assert_eq!(looks.get(), 2);
        assert_eq!(fs::read_to_string(&ini).unwrap(), GAME);
        let names: Vec<_> = fs::read_dir(ini.parent().unwrap()).unwrap().collect();
        assert_eq!(names.len(), 1, "no temporary file left");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_system_folder_is_never_written_through() {
        use crate::ut99::boundary::{testing::Slot, with_closed_owned_game, Ownership};
        let dir = tempfile::tempdir().unwrap();
        let (root, ini) = installed_with(&dir, GAME);
        let elsewhere = system_with(GAME);
        let system = ini.parent().unwrap().to_path_buf();
        fs::remove_dir_all(&system).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &system).unwrap();
        let probe = |_: &Path| false;
        let got = with_closed_owned_game(&root, &Slot, &probe, Ownership::Installed, |g| {
            apply(g, &[hrtf_edit(false)])
        })
        .unwrap();
        assert!(matches!(got, Err(TuneError::Io { .. })), "{got:?}");
        assert_eq!(game_ini(&elsewhere), GAME);
    }
}
