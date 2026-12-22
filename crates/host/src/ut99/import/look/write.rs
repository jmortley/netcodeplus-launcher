//! What each unit of the look writes into the six renderer sections (and,
//! for brightness, the two client sections), with one line per renderer
//! that can't draw it exactly.

use super::model::{Aa, Bloom, Filter, Light, Renderer, Tone, World};
use super::tone::{self, fmt6, written_b, D3d9Gamma};

/// The client sections the game reads `Brightness` from.
pub const CLIENTS: [&str; 2] = ["WinDrv.WindowsClient", "SDLDrv.SDLClient"];

/// Keys the look never writes, whatever the old install has: what PG keeps
/// for low input lag, what depends on the hardware or the driver, forced
/// settings, and picture settings that stay PG's.
pub const NEVER: [&str; 38] = [
    // Input lag: sync, frame limits, buffering, fullscreen kinds.
    "UseVSync",
    "SwapInterval",
    "VSyncMode",
    "AdaptiveVSyncNumSamples",
    "AdaptiveVSyncCutoff",
    "DisableFreeGSync",
    "FrameRateLimit",
    "ReduceMouseLag",
    "NumAdditionalBuffers",
    "UseTripleBuffering",
    "UseLowLatencySwapchain",
    "VkLowLatency",
    "VkExclusiveFullscreen",
    "RequestDoubleBuffer",
    "UseExclusiveFullscreen",
    "RefreshRate",
    "StartupFullscreen",
    "StartupBorderless",
    // Hardware, driver, output format.
    "MinDepthBits",
    "OpenGLLibName",
    "Hdr",
    "HdrScale",
    "ScreenFormat",
    "AdditionalHDRExpansion",
    "HDRWhiteBalanceNits",
    "AutodetectedWhiteBalance",
    "FramebufferBpc",
    "ColorCorrectionMode",
    "UseFragmentProgram",
    // Forced at PG's value. `LODBias` (held at most 0) comes over by its
    // own row instead ([`super::lod`]).
    "MaxLogTextureSize",
    // PG's own picture settings.
    "HighDetailActors",
    "TextureDetail",
    "SkinDetail",
    "Decals",
    "DetailTextures",
    "DetailMax",
    // The renderer choice.
    "GameRenderDevice",
    "WindowedRenderDevice",
];

/// Every key the look may write, by section; the two client sections get
/// `Brightness` only. [`allowed`] refuses anything else. `LODBias` is
/// listed for the renderers that read it ([`super::lod`]).
pub const ALLOWED: [(Renderer, &[&str]); 6] = [
    (
        Renderer::D3d11,
        &[
            "GammaMode",
            "GammaOffset",
            "GammaOffsetRed",
            "GammaOffsetGreen",
            "GammaOffsetBlue",
            "LinearBrightness",
            "Contrast",
            "Saturation",
            "GrayFormula",
            "LightMode",
            "AntialiasMode",
            "Bloom",
            "BloomAmount",
            "LODBias",
        ],
    ),
    (
        Renderer::Vulkan,
        &[
            "GammaMode",
            "GammaOffset",
            "GammaOffsetRed",
            "GammaOffsetGreen",
            "GammaOffsetBlue",
            "LinearBrightness",
            "Contrast",
            "Saturation",
            "GrayFormula",
            "LightMode",
            "AntialiasMode",
            "Bloom",
            "BloomAmount",
            "LODBias",
        ],
    ),
    (
        Renderer::Icbind,
        &[
            "GammaMode",
            "GammaOffset",
            "GammaOffsetRed",
            "GammaOffsetGreen",
            "GammaOffsetBlue",
            "bOneXLightmaps",
            "NumAASamples",
            "ResolutionScale",
            "NumAFSamples",
        ],
    ),
    (
        Renderer::OpenGl,
        &[
            "UseShaderGamma",
            "GammaOffset",
            "GammaOffsetRed",
            "GammaOffsetGreen",
            "GammaOffsetBlue",
            "OneXBlending",
            "AntiAliasingMode",
            "NumAASamples",
            "MaxAnisotropy",
            "ForceNoSmooth",
            "LODBias",
        ],
    ),
    (
        Renderer::XOpenGl,
        &[
            "GammaMultiplier",
            "OneXBlending",
            "ActorXBlending",
            "UseAA",
            "NumAASamples",
            "MaxAnisotropy",
            "UseTrilinear",
            "NoFiltering",
            "LODBias",
        ],
    ),
    (
        Renderer::D3d9,
        &[
            "GammaOffset",
            "GammaOffsetRed",
            "GammaOffsetGreen",
            "GammaOffsetBlue",
            "Brightness",
            "OneXBlending",
            "UseAA",
            "NumAASamples",
            "MaxAnisotropy",
            "UseTrilinear",
            "NoFiltering",
            "LODBias",
        ],
    ),
];

/// Whether the look may write `key` in `section`: a key of [`ALLOWED`] for
/// that renderer's section, or `Brightness` of a client section, and never
/// one of [`never`].
#[must_use]
pub fn allowed(section: &str, key: &str) -> bool {
    let listed = if CLIENTS.iter().any(|c| c.eq_ignore_ascii_case(section)) {
        key.eq_ignore_ascii_case("Brightness")
    } else {
        Renderer::from_section(section).is_some_and(|r| {
            ALLOWED
                .iter()
                .any(|(a, keys)| *a == r && keys.iter().any(|k| k.eq_ignore_ascii_case(key)))
        })
    };
    listed && !never(section, key)
}

/// Whether the look may never write `key` in `section`: a key of
/// [`NEVER`]; Direct3D 9's `UseShaderGamma` (an extra drawing step); any
/// client key but `Brightness`; any section but the six renderers' and the
/// two clients'.
#[must_use]
pub fn never(section: &str, key: &str) -> bool {
    let is = |name: &str| name.eq_ignore_ascii_case(key);
    if NEVER.iter().any(|n| is(n)) {
        return true;
    }
    if CLIENTS.iter().any(|c| c.eq_ignore_ascii_case(section)) {
        return !is("Brightness");
    }
    match Renderer::from_section(section) {
        Some(Renderer::D3d9) => is("UseShaderGamma"),
        Some(_) => false,
        None => true,
    }
}

/// One value a unit writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    /// The section of `UnrealTournament.ini`.
    pub section: &'static str,
    /// The key.
    pub key: &'static str,
    /// The value.
    pub value: String,
}

/// Why a renderer can't draw a unit exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The brightness curve is the nearest it has.
    Curve,
    /// Direct3D 9's shader can't darken the darkest shades.
    ShaderLift,
    /// No colour saturation setting.
    Saturation,
    /// No setting for brighter players.
    NoBrightPlayers,
    /// No half-bright map lighting.
    NoHalfLight,
    /// No extra-bright map lighting.
    NoExtraLight,
    /// Half-bright map lighting and brighter players don't go together.
    NoCombine,
    /// Not that many anti-aliasing samples.
    Samples,
    /// Not that kind of anti-aliasing: 4x MSAA instead.
    Kind,
    /// Can't draw below the screen resolution.
    Below,
    /// Supersamples only at twice the screen resolution.
    SuperScale,
    /// Can't turn texture filtering off.
    FilterOff,
    /// Always blends between texture detail levels.
    AlwaysBlend,
    /// Blends between detail levels whenever anisotropic filtering is on.
    BlendWithAf,
    /// Whole numbers only for anisotropic filtering.
    AfWhole,
}

impl Why {
    /// The sentence for the renderers `list` (`many`: more than one).
    fn sentence(self, list: &str, many: bool) -> String {
        let (has, does_not, blends) = if many {
            ("have", "don't", "blend")
        } else {
            ("has", "doesn't", "blends")
        };
        match self {
            Self::Curve => format!(
                "{list} can't match this brightness exactly, so the closest {} is used.",
                if many { "they have" } else { "it has" }
            ),
            Self::ShaderLift => format!(
                "{list} in this install can draw brightness with a shader, which can't make the darkest shades darker, so the closest {} is used.",
                if many { "they have" } else { "it has" }
            ),
            Self::Saturation => format!(
                "{list} {has} no colour saturation setting, so colours are drawn at full strength there."
            ),
            Self::NoBrightPlayers => format!(
                "{list} {has} no setting for brighter players, so players are lit like everything else there."
            ),
            Self::NoHalfLight => format!(
                "{list} {has} no setting for half-bright map lighting, so the map is lit normally there."
            ),
            Self::NoExtraLight => format!(
                "{list} {has} no setting for extra-bright map lighting, so the map is lit normally there."
            ),
            Self::NoCombine => format!(
                "{list} can't combine half-bright map lighting with brighter players, so players are lit like everything else there."
            ),
            Self::Samples => format!(
                "{list} {does_not} offer this many anti-aliasing samples, so the closest number is used."
            ),
            Self::Kind => format!(
                "{list} {does_not} have this kind of anti-aliasing, so 4x MSAA is used."
            ),
            Self::Below => format!(
                "{list} can't draw below the screen resolution, so there the game is drawn at full resolution without anti-aliasing."
            ),
            Self::SuperScale => format!(
                "{list} can only draw at twice the screen resolution, so that is used."
            ),
            Self::FilterOff => format!("{list} can't turn texture filtering off."),
            Self::AlwaysBlend => {
                format!("{list} always {blends} between texture detail levels.")
            }
            Self::BlendWithAf => format!(
                "{list} always {blends} between texture detail levels while anisotropic filtering is on."
            ),
            Self::AfWhole => format!(
                "{list} {} only whole numbers for anisotropic filtering, so the closest is used.",
                if many { "take" } else { "takes" }
            ),
        }
    }
}

/// `A`, `A and B`, `A, B and C`.
fn names(renderers: &[Renderer]) -> String {
    let names: Vec<&str> = renderers.iter().map(|r| r.name()).collect();
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_string(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// What a unit writes, and which renderers can't draw it exactly.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Out {
    /// The values, in renderer order.
    pub sets: Vec<Set>,
    /// Each renderer that can't draw it exactly, with why.
    pub close: Vec<(Renderer, Why)>,
}

impl Out {
    fn set(&mut self, r: Renderer, key: &'static str, value: impl Into<String>) {
        self.sets.push(Set {
            section: r.section(),
            key,
            value: value.into(),
        });
    }

    fn close(&mut self, r: Renderer, why: Why) {
        if !self.close.contains(&(r, why)) {
            self.close.push((r, why));
        }
    }

    /// The one line under the unit's row: a sentence per reason, naming
    /// the renderers it applies to; `None` when every renderer is exact.
    #[must_use]
    pub fn line(&self) -> Option<String> {
        let mut reasons: Vec<Why> = Vec::new();
        for (_, why) in &self.close {
            if !reasons.contains(why) {
                reasons.push(*why);
            }
        }
        let sentences: Vec<String> = reasons
            .into_iter()
            .map(|why| {
                let which: Vec<Renderer> = self
                    .close
                    .iter()
                    .filter(|(_, w)| *w == why)
                    .map(|(r, _)| *r)
                    .collect();
                why.sentence(&names(&which), which.len() > 1)
            })
            .collect();
        (!sentences.is_empty()).then(|| sentences.join(" "))
    }
}

fn flag(on: bool) -> &'static str {
    if on {
        "True"
    } else {
        "False"
    }
}

/// Brightness and colours, Direct3D 9 drawing by `d3d9` (this install's
/// own choice, which is not written).
#[must_use]
pub fn tone(t: &Tone, d3d9: D3d9Gamma) -> Out {
    let b = written_b(t.b);
    let mut out = Out::default();
    for client in CLIENTS {
        out.sets.push(Set {
            section: client,
            key: "Brightness",
            value: fmt6(b),
        });
    }
    let lift_held = tone::d3d9_lift_held(t, d3d9);
    for w in tone::write(t, b, d3d9) {
        for (key, value) in &w.keys {
            out.set(w.renderer, key, value.clone());
        }
        if !w.exact() {
            let why = if w.renderer == Renderer::D3d9 && lift_held {
                Why::ShaderLift
            } else {
                Why::Curve
            };
            out.close(w.renderer, why);
        }
    }
    // Saturation is a colour-only step of Direct3D 11 and Vulkan (255 is
    // full colour, the same as no step); the grey curve above can't show it.
    if t.raw11.is_some_and(|raw| raw.saturation != 255) {
        for r in [
            Renderer::Icbind,
            Renderer::OpenGl,
            Renderer::XOpenGl,
            Renderer::D3d9,
        ] {
            out.close(r, Why::Saturation);
        }
    }
    out
}

/// Lighting style.
#[must_use]
pub fn light(l: Light) -> Out {
    let mut out = Out::default();
    let one = l.world == World::OneX;
    let four = l.world == World::FourX;
    for r in Renderer::ALL {
        match r {
            Renderer::D3d11 | Renderer::Vulkan => {
                let mode = match (l.world, l.bright_actors) {
                    (World::OneX, _) => "OneXBlending",
                    (_, true) => "BrighterActors",
                    _ => "Normal",
                };
                out.set(r, "LightMode", mode);
                if four {
                    out.close(r, Why::NoExtraLight);
                }
                if one && l.bright_actors {
                    out.close(r, Why::NoCombine);
                }
            }
            Renderer::Icbind | Renderer::OpenGl | Renderer::D3d9 => {
                let key = if r == Renderer::Icbind {
                    "bOneXLightmaps"
                } else {
                    "OneXBlending"
                };
                out.set(r, key, flag(one));
                if four {
                    out.close(r, Why::NoExtraLight);
                }
                if l.bright_actors {
                    out.close(r, Why::NoBrightPlayers);
                }
            }
            // XOpenGL's OneXBlending=True is the others' normal light; it
            // has no half-bright map light.
            Renderer::XOpenGl => {
                out.set(r, "OneXBlending", flag(!four));
                out.set(r, "ActorXBlending", flag(!l.bright_actors));
                if one {
                    out.close(r, Why::NoHalfLight);
                }
            }
        }
    }
    out
}

/// The nearest of `options`; a tie goes to the smaller.
fn nearest(n: u32, options: &[u32]) -> u32 {
    options
        .iter()
        .copied()
        .min_by_key(|o| (o.abs_diff(n), *o))
        .unwrap_or(n)
}

/// Anti-aliasing. A kind a renderer lacks becomes 4x multisampling.
#[must_use]
pub fn aa(a: Aa) -> Out {
    let mut out = Out::default();
    for r in Renderer::ALL {
        // `None`: this renderer lacks the kind, so 4x multisampling.
        let msaa = match a {
            Aa::Off | Aa::Below(_) => Some(0),
            Aa::Msaa(n) => Some(n),
            Aa::PostEdge(_) | Aa::Super(_) => None,
        };
        let own_kind = matches!(
            (r, a),
            (Renderer::OpenGl, Aa::PostEdge(_) | Aa::Super(_)) | (Renderer::Icbind, Aa::Super(_))
        );
        if msaa.is_none() && !own_kind {
            out.close(r, Why::Kind);
        }
        // Drawing below the screen resolution is ICBIND's alone.
        if matches!(a, Aa::Below(_)) && r != Renderer::Icbind {
            out.close(r, Why::Below);
        }
        let n = msaa.unwrap_or(4);
        match r {
            Renderer::D3d11 | Renderer::Vulkan => {
                let (mode, got) = match n {
                    0 | 1 => ("Off", n),
                    _ => match nearest(n, &[2, 4]) {
                        2 => ("MSAA_2x", 2),
                        _ => ("MSAA_4x", 4),
                    },
                };
                out.set(r, "AntialiasMode", mode);
                if got != n {
                    out.close(r, Why::Samples);
                }
            }
            Renderer::Icbind => match a {
                Aa::Super(s) | Aa::Below(s) => {
                    out.set(r, "NumAASamples", "1");
                    out.set(r, "ResolutionScale", fmt6(s));
                }
                _ => {
                    out.set(r, "NumAASamples", n.max(1).to_string());
                    out.set(r, "ResolutionScale", fmt6(1.0));
                }
            },
            Renderer::OpenGl => match a {
                Aa::PostEdge(v2) => {
                    out.set(
                        r,
                        "AntiAliasingMode",
                        if v2 { "CMAA2" } else { "CMAA_Intel" },
                    );
                }
                Aa::Super(s) => {
                    out.set(r, "AntiAliasingMode", "SSAA");
                    if (s - 2.0).abs() >= 1e-9 {
                        out.close(r, Why::SuperScale);
                    }
                }
                _ if n < 2 => out.set(r, "AntiAliasingMode", "Disabled"),
                _ => {
                    let got = nearest(n, &[2, 4, 8, 16]);
                    out.set(r, "AntiAliasingMode", "MSAA");
                    out.set(r, "NumAASamples", got.to_string());
                    if got != n {
                        out.close(r, Why::Samples);
                    }
                }
            },
            Renderer::XOpenGl => {
                out.set(r, "UseAA", flag(n >= 2));
                if n >= 2 {
                    out.set(r, "NumAASamples", n.to_string());
                }
            }
            Renderer::D3d9 => {
                out.set(r, "UseAA", flag(n >= 2));
                if n >= 2 {
                    let got = n.min(16);
                    out.set(r, "NumAASamples", got.to_string());
                    if got != n {
                        out.close(r, Why::Samples);
                    }
                }
            }
        }
    }
    out
}

/// Texture filtering. Direct3D 11 and Vulkan have no setting for it.
#[must_use]
pub fn filter(f: Filter) -> Out {
    let mut out = Out::default();
    let whole = f.af.round();
    let integer = (f.af - whole).abs() < 1e-9;
    for r in Renderer::ALL {
        match r {
            Renderer::D3d11 | Renderer::Vulkan => continue,
            Renderer::Icbind => {
                let got = whole.clamp(1.0, 16.0);
                out.set(r, "NumAFSamples", format!("{got:.0}"));
                if f.off {
                    out.close(r, Why::FilterOff);
                }
                if !f.trilinear {
                    out.close(r, Why::AlwaysBlend);
                }
            }
            Renderer::OpenGl => {
                out.set(r, "MaxAnisotropy", format!("{whole:.0}"));
                out.set(r, "ForceNoSmooth", flag(f.off));
                if !f.trilinear {
                    out.close(r, Why::AlwaysBlend);
                }
            }
            Renderer::XOpenGl => {
                out.set(r, "MaxAnisotropy", fmt6(f.af));
                out.set(r, "UseTrilinear", flag(f.trilinear));
                out.set(r, "NoFiltering", flag(f.off));
                // XOpenGL blends detail levels whenever anisotropic
                // filtering is on (CheckExtensions.cpp).
                if f.af > 0.0 && !f.trilinear {
                    out.close(r, Why::BlendWithAf);
                }
                continue;
            }
            Renderer::D3d9 => {
                out.set(r, "MaxAnisotropy", format!("{whole:.0}"));
                out.set(r, "UseTrilinear", flag(f.trilinear));
                out.set(r, "NoFiltering", flag(f.off));
            }
        }
        if !integer {
            out.close(r, Why::AfWhole);
        }
    }
    out
}

/// Bloom: the same setting in Direct3D 11 and Vulkan.
#[must_use]
pub fn bloom(b: Bloom) -> Out {
    let mut out = Out::default();
    for r in [Renderer::D3d11, Renderer::Vulkan] {
        out.set(r, "Bloom", flag(b.on));
        out.set(r, "BloomAmount", b.amount.to_string());
    }
    out
}
