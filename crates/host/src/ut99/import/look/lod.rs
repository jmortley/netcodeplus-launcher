//! Texture sharpness (`LODBias`): the texture mip level bias of the renderer
//! the old install played with, set for every renderer here that reads it.
//!
//! Every renderer the launcher offers but ICBIND reads `LODBias` as its
//! own config setting and hands it to the graphics API as the texture mip
//! LOD bias (469f sources):
//!
//! - Direct3D 9: `D3D9Drv/Src/D3D9.cpp:1276` (setting, 0 without it),
//!   `:8193-8194` (`D3DSAMP_MIPMAPLODBIAS`).
//! - Direct3D 11: `UT99VulkanDrv/D3D11Drv/UD3D11RenderDevice.cpp:74` (0),
//!   `:143` (setting), `:1257` and `:1265` (`MinLOD` and `MipLODBias` both
//!   moved by the same dummy mip count, so the bias is `LODBias`).
//! - Vulkan: `UT99VulkanDrv/VulkanDrv/UVulkanRenderDevice.cpp:116` (0),
//!   `:147` (setting), `SamplerManager.cpp:35` (`mipLodBias`).
//! - OpenGL: `UTGLROpenGLDrv/Src/OpenGL.cpp:198` (setting, 0 without it),
//!   `OpenGL_Sampler.cpp:63` (`GL_TEXTURE_LOD_BIAS`).
//! - XOpenGL: `XOpenGLDrv/Src/XOpenGL.cpp:155` (setting), `:226` (0),
//!   `SetTexture.cpp:236-237`: only whole numbers, `appRound(LODBias)`
//!   (`Core/Inc/UnFile.h:898-902`, `floor(x + 0.5)`).
//!
//! ICBIND has no such setting: its samplers always use 0
//! (`ICBINDx11Drv/Src/UnICBINDDx11Drv.cpp:3047`, `:3102`), so the old
//! game drew with 0 there whatever its section says.
//!
//! The value is the old renderer's, like the rest of the picture: a value
//! at most PG's comes over as it is; a value above it, one that isn't a
//! number, or none (the game then starts at 0) becomes PG's value. The
//! built-in rule keeps it at most PG's ([`force::RULES`]), so the value
//! the import writes always keeps the rule.

use super::model::Renderer;
use super::write;
use crate::ut99::check::{as_number, as_read, same};
use crate::ut99::force::{self, Kind, Rule, Sections};
use crate::ut99::import::plan::{Entry, Row, Target};
use crate::ut99::import::policy::{Group, Key};
use crate::ut99::import::read::OldFolder;
use crate::ut99::preset::SettingsFile;

/// The id of the row.
pub const ID: &str = "look:lodbias";
/// Its label.
const LABEL: &str = "Texture sharpness";
/// The key.
pub const KEY: &str = "LODBias";
/// What every renderer that reads it uses without the key (see the module
/// docs).
const GAME_DEFAULT: &str = "0";
/// The lowest value taken. Direct3D 11's sampler bias range starts at -16
/// (`D3D11_MIP_LOD_BIAS_MIN`, Windows SDK `d3d11.h`), and a sampler it
/// refuses stops the game (`UD3D11RenderDevice.cpp:1270-1271`,
/// `ThrowIfFailed`). No renderer limits it in its own code.
const LOWEST: f64 = -16.0;

/// The rule that holds the key: at most PG's value, in every renderer's
/// section. `None` would mean the rule changed kind, and then the key
/// doesn't come over.
fn rule() -> Option<&'static Rule> {
    force::RULES.iter().find(|r| {
        r.file == SettingsFile::UnrealTournament
            && r.key.eq_ignore_ascii_case(KEY)
            && r.kind == Kind::AtMost
            && r.sections == Sections::Renderers
    })
}

/// The renderers here that read the key: those the look may write it for.
fn readers() -> impl Iterator<Item = Renderer> {
    Renderer::ALL
        .into_iter()
        .filter(|r| write::allowed(r.section(), KEY))
}

/// What the old renderer's section holds.
#[derive(Debug, Clone, PartialEq)]
enum Old {
    /// A number the rule allows and the renderers take.
    Kept(f64),
    /// No line, or a renderer that doesn't read it: the game used 0.
    Absent,
    /// The renderer has no such setting.
    NotRead,
    /// Above PG's value.
    Above(String),
    /// Not a number.
    NotNumber(String),
    /// Lower than the renderers take.
    TooLow(String),
}

fn old_value(raw: Option<String>, renderer: Renderer, rule: &Rule) -> Old {
    if !readers().any(|r| r == renderer) {
        return Old::NotRead;
    }
    let Some(raw) = raw else {
        return Old::Absent;
    };
    match as_number(as_read(&raw)) {
        None => Old::NotNumber(raw),
        Some(_) if !rule.kind.allows(&raw, rule.value) => Old::Above(raw),
        Some(v) if v < LOWEST => Old::TooLow(raw),
        Some(v) => Old::Kept(v),
    }
}

/// The value the game reads in `section`, or its own without the key.
fn effective(value: Option<String>) -> String {
    value.unwrap_or_else(|| GAME_DEFAULT.to_string())
}

/// The row and the "Kept as it is" line, if any.
#[derive(Debug, Default)]
pub struct Listed {
    pub row: Option<Row>,
    pub kept: Option<String>,
}

/// The row for `old`, whose settings were played with `renderer` (one the
/// launcher offers), against this install's `target` (with the renderer
/// switch made, for an export file). An export file whose value equals
/// this install's in every renderer that reads it has nothing to carry
/// over. The row lists the renderers whose value changes; none: no row.
#[must_use]
pub fn list(old: &OldFolder, renderer: Renderer, target: &Target, export: bool) -> Listed {
    let mut listed = Listed::default();
    let (Some(rule), Some(file)) = (rule(), old.file(SettingsFile::UnrealTournament)) else {
        return listed;
    };
    let here = |section: &'static str| {
        target.get(&Key {
            file: SettingsFile::UnrealTournament,
            section,
            key: KEY.to_string(),
        })
    };
    if export
        && readers().all(|r| {
            same(
                &effective(file.get(r.section(), KEY)),
                &effective(here(r.section())),
            )
        })
    {
        return listed;
    }
    let raw = file.get(renderer.section(), KEY);
    let reading = old_value(raw.clone(), renderer, rule);
    let after = match &reading {
        Old::TooLow(raw) => {
            listed.kept = Some(format!(
                "{LABEL} stays as it is here: the old value ({raw}) is lower than the renderers take."
            ));
            return listed;
        }
        Old::Kept(v) => super::tone::fmt6(*v),
        Old::Absent | Old::NotRead | Old::Above(_) | Old::NotNumber(_) => rule.value.to_string(),
    };
    let entries: Vec<Entry> = readers()
        .filter_map(|r| {
            let now = here(r.section());
            (!same(&effective(now.clone()), &after)).then(|| Entry {
                file: SettingsFile::UnrealTournament.name().to_string(),
                section: r.section().to_string(),
                key: KEY.to_string(),
                now,
                old: (r == renderer).then(|| raw.clone()).flatten(),
                yours: after.clone(),
            })
        })
        .collect();
    if entries.is_empty() {
        if matches!(reading, Old::Above(_)) {
            listed.kept = Some(rule.sentence.to_string());
        }
        return listed;
    }
    let picked = old.from.picked();
    let line = match &reading {
        Old::Kept(v) if v.fract() != 0.0 && readers().any(|r| r == Renderer::XOpenGl) => {
            Some(format!(
                "XOpenGL takes whole numbers only, so it uses {}.",
                (v + 0.5).floor()
            ))
        }
        Old::Kept(_) | Old::TooLow(_) => None,
        Old::Absent => Some(format!(
            "{}{} doesn't set it for {}, so it is set to 0, as the game starts it.",
            picked[..1].to_ascii_uppercase(),
            &picked[1..],
            renderer.name()
        )),
        Old::NotRead => Some(format!(
            "{} has no setting for it and always draws at 0, so it is set to 0.",
            renderer.name()
        )),
        Old::Above(raw) => Some(format!(
            "The old value ({raw}) is above 0. {}",
            rule.sentence
        )),
        Old::NotNumber(raw) => Some(format!(
            "The old value ({raw}) isn't a number, so it is set to 0."
        )),
    };
    listed.row = Some(Row {
        id: ID.to_string(),
        group: Group::Picture,
        label: LABEL.to_string(),
        unit: true,
        entries,
        ticked: true,
        note: None,
        packs: Vec::new(),
        left_out: Vec::new(),
        lines: line.into_iter().collect(),
        question: None,
    });
    listed
}
