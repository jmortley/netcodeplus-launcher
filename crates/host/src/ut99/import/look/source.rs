//! Reading the look of the old install's active renderer from its
//! `UnrealTournament.ini`, with that renderer's own formulas and defaults.
//!
//! A key that is missing takes the default its renderer registers (in the
//! 469f RC7 source); a unit whose key has no such default, or whose value
//! is not one the setting takes, is not read.
//!
//! A value the unit's formula doesn't use ([`Section::unused`]): from a
//! folder it still stops the unit, as it always did; from an export file it
//! is passed over on its own and named ([`Look::skipped`]).

use std::cell::RefCell;

use super::model::{
    Aa, Bloom, Curve, Filter, Inputs, Light, Look, Platform, Profile, Raw11, Renderer, Tone, Unit,
    World,
};
use super::tone::{colour_pre, w_of};
use crate::ut99::import::read::OldFile;

/// One section of the old file, read as the game reads it.
struct Section<'a> {
    file: &'a OldFile,
    name: &'a str,
    /// A value the formula doesn't use stops the unit when it can't be read.
    strict: bool,
    /// The keys passed over because their value couldn't be read.
    skipped: &'a RefCell<Vec<&'static str>>,
    /// The keys a formula reads (lower case), outside [`Self::unused`].
    used: &'a RefCell<Vec<String>>,
    /// Every (section, key) read (lower case), those a formula doesn't use
    /// included: what a unit's reading rests on.
    touched: &'a RefCell<Vec<(String, String)>>,
}

/// A value that is there but not one the setting takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bad;

type Got<T> = Result<Option<T>, Bad>;

impl Section<'_> {
    fn raw(&self, key: &str) -> Option<String> {
        self.used.borrow_mut().push(key.to_ascii_lowercase());
        self.touched
            .borrow_mut()
            .push((self.name.to_ascii_lowercase(), key.to_ascii_lowercase()));
        self.file.get(self.name, key).map(|v| v.trim().to_string())
    }

    /// A `FLOAT`: a finite number a 32-bit float holds.
    fn number(&self, key: &str) -> Got<f64> {
        self.raw(key)
            .map(|v| {
                v.parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && n.abs() <= f64::from(f32::MAX))
                    .ok_or(Bad)
            })
            .transpose()
    }

    /// An `INT`: a whole number a 32-bit integer holds.
    fn int32(&self, key: &str) -> Got<i64> {
        self.int(key, i64::from(i32::MIN), i64::from(i32::MAX))
    }

    fn int(&self, key: &str, lo: i64, hi: i64) -> Got<i64> {
        self.raw(key)
            .map(|v| {
                v.parse::<i64>()
                    .ok()
                    .filter(|n| (lo..=hi).contains(n))
                    .ok_or(Bad)
            })
            .transpose()
    }

    fn flag(&self, key: &str) -> Got<bool> {
        self.raw(key)
            .map(|v| match v.to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" | "1" => Ok(true),
                "false" | "no" | "off" | "0" => Ok(false),
                _ => Err(Bad),
            })
            .transpose()
    }

    /// Keys this formula doesn't use, each checked with `check`. A value
    /// that can't be read stops the unit when [`Self::strict`]; otherwise
    /// the key is only noted in [`Self::skipped`], and the unit's reading
    /// doesn't rest on it: it isn't one of the unit's inputs.
    fn unused<T>(
        &self,
        keys: &[&'static str],
        check: impl Fn(&Self, &str) -> Got<T>,
    ) -> Result<(), Bad> {
        for key in keys {
            // A key read here is one the formula doesn't use.
            let mark = self.used.borrow().len();
            let read = self.touched.borrow().len();
            let bad = check(self, key).is_err();
            self.used.borrow_mut().truncate(mark);
            if !self.strict {
                self.touched.borrow_mut().truncate(read);
            }
            if bad {
                if self.strict {
                    return Err(Bad);
                }
                self.skipped.borrow_mut().push(key);
            }
        }
        Ok(())
    }

    /// An enum by its registered names, or by number.
    fn choice(&self, key: &str, names: &[&str]) -> Got<usize> {
        self.raw(key)
            .map(|v| {
                names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(&v))
                    .or_else(|| v.parse::<usize>().ok().filter(|i| *i < names.len()))
                    .ok_or(Bad)
            })
            .transpose()
    }
}

/// `got`, or `default` when the key is missing.
fn or<T>(got: Got<T>, default: T) -> Result<T, Bad> {
    got.map(|v| v.unwrap_or(default))
}

/// `got` when the key is there; a missing key has no default.
fn needed<T>(got: Got<T>) -> Result<T, Bad> {
    got.and_then(|v| v.ok_or(Bad))
}

fn unit<T>(read: Result<T, Bad>) -> Unit<T> {
    read.map_or(Unit::Unreadable, Unit::Read)
}

/// The renderer the old install was set to use: `[Engine.Engine]
/// GameRenderDevice`. `Err` with the value when it is not one of the six.
pub fn active(file: &OldFile) -> Option<Result<Renderer, String>> {
    let device = file.get("Engine.Engine", "GameRenderDevice")?;
    let device = device.trim().to_string();
    Some(Renderer::from_section(&device).ok_or(device))
}

/// The look of `renderer` (of the build `profile`, for `platform`) in the
/// old `UnrealTournament.ini` of a folder.
#[must_use]
pub fn read(file: &OldFile, renderer: Renderer, profile: Profile, platform: Platform) -> Look {
    read_with(file, renderer, profile, platform, true)
}

/// [`read`] for an export file: a value a formula doesn't use is passed over.
#[must_use]
pub fn read_export(
    file: &OldFile,
    renderer: Renderer,
    profile: Profile,
    platform: Platform,
) -> Look {
    read_with(file, renderer, profile, platform, false)
}

fn read_with(
    file: &OldFile,
    renderer: Renderer,
    profile: Profile,
    platform: Platform,
    strict: bool,
) -> Look {
    let skipped = RefCell::new(Vec::new());
    let used = RefCell::new(Vec::new());
    let touched = RefCell::new(Vec::new());
    let s = Section {
        file,
        name: renderer.section(),
        strict,
        skipped: &skipped,
        used: &used,
        touched: &touched,
    };
    let client = client_section(file, platform);
    // What each unit read, taken off after it.
    let since = |mark: &mut usize| {
        let all = touched.borrow();
        let read = all[*mark..].to_vec();
        *mark = all.len();
        read
    };
    let mut mark = 0;
    let tone = unit(tone(file, &s, &client, renderer, profile));
    let tone_inputs = since(&mut mark);
    let light = unit(light(&s, renderer));
    let light_inputs = since(&mut mark);
    let aa = unit(aa(&s, renderer, profile));
    let aa_inputs = since(&mut mark);
    let filter = unit(filter(&s, renderer, profile));
    let filter_inputs = since(&mut mark);
    let bloom = match renderer {
        Renderer::D3d11 | Renderer::Vulkan => unit(bloom(&s)),
        _ => Unit::Absent,
    };
    let bloom_inputs = since(&mut mark);
    Look {
        renderer,
        profile,
        tone,
        light,
        aa,
        filter,
        bloom,
        client,
        skipped: skipped.into_inner(),
        used: used.into_inner(),
        inputs: Inputs {
            tone: tone_inputs,
            light: light_inputs,
            aa: aa_inputs,
            filter: filter_inputs,
            bloom: bloom_inputs,
        },
    }
}

/// The client section the game reads `Brightness` and `StartupFullscreen`
/// from: the one `[Engine.Engine] ViewportManager` names, else the native
/// client of the system the renderer binary is built for. The list shows
/// the value of this same section, so what it shows is what is converted.
fn client_section(file: &OldFile, platform: Platform) -> String {
    file.get("Engine.Engine", "ViewportManager")
        .map(|m| m.trim().to_string())
        .unwrap_or_else(|| {
            match platform {
                Platform::Windows => "WinDrv.WindowsClient",
                Platform::Linux => "SDLDrv.SDLClient",
            }
            .to_string()
        })
}

/// An exponent the import can carry.
fn exponent(k: f64) -> Result<f64, Bad> {
    if k.is_finite() && (0.01..=20.0).contains(&k) {
        Ok(k)
    } else {
        Err(Bad)
    }
}

fn exponents(k: [f64; 3]) -> Result<[f64; 3], Bad> {
    Ok([exponent(k[0])?, exponent(k[1])?, exponent(k[2])?])
}

/// The exponent of the lift modes from `s = GammaOffset + channel`.
fn lift_exponent(s: f64) -> Result<f64, Bad> {
    if s > -1.0 {
        exponent(s + 1.0)
    } else if s <= -2.0 {
        Ok(1.0)
    } else {
        Err(Bad)
    }
}

const CHANNEL_OFFSETS: [&str; 3] = ["GammaOffsetRed", "GammaOffsetGreen", "GammaOffsetBlue"];

fn offset(s: &Section<'_>) -> Result<f64, Bad> {
    or(s.number("GammaOffset"), 0.0)
}

fn channel_offsets(s: &Section<'_>) -> Result<[f64; 3], Bad> {
    Ok([
        or(s.number(CHANNEL_OFFSETS[0]), 0.0)?,
        or(s.number(CHANNEL_OFFSETS[1]), 0.0)?,
        or(s.number(CHANNEL_OFFSETS[2]), 0.0)?,
    ])
}

fn offsets(s: &Section<'_>) -> Result<(f64, [f64; 3]), Bad> {
    Ok((offset(s)?, channel_offsets(s)?))
}

/// The offsets a formula doesn't use ([`Section::unused`]).
fn unused_channels(s: &Section<'_>) -> Result<(), Bad> {
    s.unused(&CHANNEL_OFFSETS, Section::number)
}

fn unused_offsets(s: &Section<'_>) -> Result<(), Bad> {
    s.unused(&["GammaOffset"], Section::number)?;
    unused_channels(s)
}

/// `client` is the client section (see [`client_section`]).
fn tone(
    file: &OldFile,
    s: &Section<'_>,
    client: &str,
    renderer: Renderer,
    profile: Profile,
) -> Result<Tone, Bad> {
    // Only the renderer's own section's keys count as used.
    let elsewhere = RefCell::new(Vec::new());
    let client = Section {
        file,
        name: client,
        strict: s.strict,
        skipped: s.skipped,
        used: &elsewhere,
        touched: s.touched,
    };
    let b = needed(client.number("Brightness"))?;
    let w = w_of(b);
    let plain = |curve| Tone {
        b,
        contrast: 1.0,
        add: 0.0,
        curve,
        raw11: None,
    };
    match renderer {
        Renderer::D3d11 | Renderer::Vulkan => {
            let (o, oi) = offsets(s)?;
            let xopengl = or(s.choice("GammaMode", &["D3D9", "XOpenGL"]), 0)? == 1;
            let byte =
                |key, default| -> Result<u8, Bad> { Ok(or(s.int(key, 0, 255), default)? as u8) };
            let raw = Raw11 {
                xopengl,
                offset: o,
                channels: oi,
                linear: byte("LinearBrightness", 128)?,
                contrast: byte("Contrast", 128)?,
                saturation: byte("Saturation", 255)?,
                gray: or(s.int("GrayFormula", 0, 2), 1)? as u8,
            };
            let (contrast, add) = colour_pre(raw.linear, raw.contrast);
            let curve = if xopengl {
                if profile == Profile::Rc7NoClampProof {
                    return Err(Bad);
                }
                Curve::Lift {
                    w,
                    k: [
                        lift_exponent(o + oi[0])?,
                        lift_exponent(o + oi[1])?,
                        lift_exponent(o + oi[2])?,
                    ],
                }
            } else {
                Curve::Power(exponents(oi.map(|x| w + o + x))?)
            };
            Ok(Tone {
                b,
                contrast,
                add,
                curve,
                raw11: Some(raw),
            })
        }
        Renderer::Icbind => {
            // ICBIND keeps its default for a name it doesn't know.
            let mode = s
                .raw("GammaMode")
                .and_then(|v| {
                    ["XOpenGL", "DX9", "None"]
                        .iter()
                        .position(|n| n.eq_ignore_ascii_case(&v))
                })
                .unwrap_or(0);
            let k = match mode {
                0 => {
                    let o = offset(s)?;
                    unused_channels(s)?;
                    [exponent(2.0 * b + o)?; 3]
                }
                1 => {
                    let (o, oi) = offsets(s)?;
                    exponents(oi.map(|x| 1.25 * (2.0 * b + o + x)))?
                }
                _ => {
                    unused_offsets(s)?;
                    [1.0; 3]
                }
            };
            Ok(plain(Curve::Power(k)))
        }
        Renderer::OpenGl => {
            if or(s.flag("UseShaderGamma"), false)? {
                let (o, oi) = offsets(s)?;
                // Green is drawn with GammaOffsetBlue, blue with GammaOffsetGreen.
                Ok(plain(Curve::Lift {
                    w,
                    k: [
                        lift_exponent(o + oi[0])?,
                        lift_exponent(o + oi[2])?,
                        lift_exponent(o + oi[1])?,
                    ],
                }))
            } else {
                unused_offsets(s)?;
                Ok(plain(Curve::Lift {
                    w,
                    k: [exponent(1.0 / (1.05 - 0.25 * w))?; 3],
                }))
            }
        }
        Renderer::XOpenGl => {
            unused_offsets(s)?;
            let gm = or(s.number("GammaMultiplier"), 1.75)?;
            Ok(plain(Curve::Power([exponent((b + 0.1) * gm)?; 3])))
        }
        Renderer::D3d9 => {
            // Shader gamma came with 469e; an older Direct3D 9 always uses
            // the ramp, whatever the file says, so its value isn't read.
            let (o, oi) = offsets(s)?;
            let capable = profile != Profile::D3d9Pre469e;
            let fragment = capable && or(s.flag("UseFragmentProgram"), false)?;
            let modes = ["Never", "Non-fullscreen", "Always"];
            let mode = if fragment {
                or(s.choice("UseShaderGamma", &modes), 0)?
            } else {
                if capable {
                    s.unused(&["UseShaderGamma"], |s, k| s.choice(k, &modes))?;
                }
                0
            };
            let shader = fragment
                && match mode {
                    2 => true,
                    1 => !needed(client.flag("StartupFullscreen"))?,
                    _ => false,
                };
            let brightness = or(s.int32("Brightness"), 0)?.clamp(-50, 50);
            let k = if b + o > 0.0 {
                oi.map(|x| (2.5 * (b + o + x)).max(0.0001))
            } else if shader {
                oi.map(|x| (2.5 * (0.1 + x)).max(0.0001))
            } else {
                // The ramp is then not set at all.
                return Err(Bad);
            };
            if shader && brightness < 0 {
                // The shader folds the darkest shades back up; nothing here
                // draws that.
                return Err(Bad);
            }
            Ok(Tone {
                b,
                contrast: 1.0,
                add: brightness as f64 / 255.0,
                curve: Curve::Power(exponents(k)?),
                raw11: None,
            })
        }
    }
}

/// The most anisotropic filtering a graphics card does: a request above
/// it gets this.
const MAX_AF: i64 = 16;

fn light(s: &Section<'_>, renderer: Renderer) -> Result<Light, Bad> {
    let flag = |key, default| or(s.flag(key), default);
    Ok(match renderer {
        Renderer::D3d11 | Renderer::Vulkan => {
            match or(
                s.choice("LightMode", &["Normal", "OneXBlending", "BrighterActors"]),
                0,
            )? {
                1 => Light {
                    world: World::OneX,
                    bright_actors: false,
                },
                2 => Light {
                    world: World::TwoX,
                    bright_actors: true,
                },
                _ => Light {
                    world: World::TwoX,
                    bright_actors: false,
                },
            }
        }
        Renderer::Icbind => Light {
            world: if flag("bOneXLightmaps", false)? {
                World::OneX
            } else {
                World::TwoX
            },
            bright_actors: false,
        },
        Renderer::OpenGl | Renderer::D3d9 => Light {
            world: if flag("OneXBlending", false)? {
                World::OneX
            } else {
                World::TwoX
            },
            bright_actors: false,
        },
        // XOpenGL's `OneXBlending=True` is everyone else's normal light.
        Renderer::XOpenGl => Light {
            world: if flag("OneXBlending", true)? {
                World::TwoX
            } else {
                World::FourX
            },
            bright_actors: !flag("ActorXBlending", true)?,
        },
    })
}

fn msaa(n: i64) -> Aa {
    if n >= 2 {
        Aa::Msaa(n.min(64) as u32)
    } else {
        Aa::Off
    }
}

fn aa(s: &Section<'_>, renderer: Renderer, profile: Profile) -> Result<Aa, Bad> {
    let samples = |default| or(s.int32("NumAASamples"), default);
    Ok(match renderer {
        Renderer::D3d11 | Renderer::Vulkan => {
            match or(s.choice("AntialiasMode", &["Off", "MSAA_2x", "MSAA_4x"]), 0)? {
                1 => Aa::Msaa(2),
                2 => Aa::Msaa(4),
                _ => Aa::Off,
            }
        }
        Renderer::Icbind => {
            let scale = or(s.number("ResolutionScale"), 1.0)?.clamp(0.1, 10.0);
            if scale > 1.0 {
                Aa::Super(scale)
            } else if scale < 1.0 {
                Aa::Below(scale)
            } else {
                msaa(samples(8)?)
            }
        }
        Renderer::OpenGl if profile == Profile::OpenGlPre469f => {
            if needed(s.flag("UseAA"))? {
                msaa(samples(4)?)
            } else {
                Aa::Off
            }
        }
        Renderer::OpenGl => {
            match or(
                s.choice(
                    "AntiAliasingMode",
                    &["Disabled", "MSAA", "CMAA_Intel", "CMAA2", "SSAA"],
                ),
                0,
            )? {
                1 => {
                    let n = samples(4)?;
                    // A count that is not a power of two up to 16 becomes 2.
                    let n = if (1..=16).contains(&n) && (n & (n - 1)) == 0 {
                        n
                    } else {
                        2
                    };
                    msaa(n)
                }
                2 => Aa::PostEdge(false),
                3 => Aa::PostEdge(true),
                4 => Aa::Super(2.0),
                _ => Aa::Off,
            }
        }
        Renderer::XOpenGl => {
            if or(s.flag("UseAA"), true)? {
                Aa::Msaa(samples(4)?.clamp(2, 64) as u32)
            } else {
                Aa::Off
            }
        }
        Renderer::D3d9 => {
            if or(s.flag("UseAA"), false)? {
                msaa(samples(4)?.clamp(0, 16))
            } else {
                Aa::Off
            }
        }
    })
}

fn filter(s: &Section<'_>, renderer: Renderer, profile: Profile) -> Result<Filter, Bad> {
    let flag = |key, default| or(s.flag(key), default);
    Ok(match renderer {
        Renderer::D3d11 | Renderer::Vulkan => Filter {
            af: 8.0,
            trilinear: true,
            off: false,
        },
        Renderer::Icbind => Filter {
            af: or(s.int32("NumAFSamples"), 16)?.clamp(0, 16) as f64,
            trilinear: true,
            off: false,
        },
        Renderer::OpenGl => {
            let af = or(s.int32("MaxAnisotropy"), 16)?.clamp(0, MAX_AF) as f64;
            let no_smooth = flag("ForceNoSmooth", false)?;
            if profile == Profile::OpenGlPre469f {
                Filter {
                    af,
                    trilinear: flag("UseTrilinear", true)?,
                    off: no_smooth || flag("NoFiltering", false)?,
                }
            } else {
                Filter {
                    af,
                    trilinear: true,
                    off: no_smooth,
                }
            }
        }
        Renderer::XOpenGl => {
            let af = or(s.number("MaxAnisotropy"), 4.0)?.clamp(0.0, MAX_AF as f64);
            Filter {
                af,
                // Anisotropic filtering turns blending on.
                trilinear: if af > 0.0 {
                    s.unused(&["UseTrilinear"], Section::flag)?;
                    true
                } else {
                    flag("UseTrilinear", true)?
                },
                off: flag("NoFiltering", false)?,
            }
        }
        Renderer::D3d9 => Filter {
            af: or(s.int32("MaxAnisotropy"), 0)?.clamp(0, MAX_AF) as f64,
            trilinear: flag("UseTrilinear", false)?,
            off: flag("NoFiltering", false)?,
        },
    })
}

fn bloom(s: &Section<'_>) -> Result<Bloom, Bad> {
    Ok(Bloom {
        on: or(s.flag("Bloom"), false)?,
        amount: or(s.int("BloomAmount", 0, 255), 128)? as u8,
    })
}
