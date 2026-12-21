//! Brightness and colours: the old renderer's grey transfer, and the keys
//! of each renderer here that draw it, exactly or as near as they can.
//!
//! The source is read as a pre-transform per channel
//! (`p = max(C·c − (C − 1)/2 + a, 0)`) and a [`Curve`]. Each target is
//! first given the keys that would draw the same curve by its own formula;
//! the keys are written with six decimals, read back through that formula
//! and compared on the 256 grey levels `c = i/255`, source and target both
//! clamped to 0..1: at most 0.001 of a level apart is exact. Otherwise the
//! target's free exponent per channel (one for all three in XOpenGL) is
//! chosen from `0.200, 0.201, … 6.000` by the smallest largest difference;
//! a tie (the largest difference fixed by a shade no exponent reaches) goes
//! to the smaller mean difference, then the smaller exponent. Integer keys
//! (`LinearBrightness`, `Contrast`, Direct3D 9's `Brightness`) are rounded
//! first and stay.

use super::model::{Curve, Raw11, Renderer, Tone};

/// One grey ramp: 256 levels.
pub type Ramp = [f64; 256];

/// The smallest and largest exponent the fit tries, in thousandths.
const GRID: std::ops::RangeInclusive<u32> = 200..=6000;

/// A difference of at most this many levels counts as the same.
pub const EXACT: f64 = 0.001;

/// The client `Brightness` written: the menu's range is 0.2 to 1.0.
#[must_use]
pub fn written_b(b: f64) -> f64 {
    read_back(&fmt6(b.clamp(0.2, 1.0)))
}

/// `x` with six decimals, as the launcher writes floats (never `-0.000000`).
#[must_use]
pub fn fmt6(x: f64) -> String {
    let text = format!("{x:.6}");
    if text == "-0.000000" {
        "0.000000".into()
    } else {
        text
    }
}

fn read_back(text: &str) -> f64 {
    text.parse().unwrap_or(f64::NAN)
}

/// `x` as written and read back.
fn r6(x: f64) -> f64 {
    read_back(&fmt6(x))
}

/// `2 × Brightness` as the renderers clamp it.
#[must_use]
pub fn w_of(b: f64) -> f64 {
    (2.0 * b).clamp(0.05, 2.99)
}

/// The XOpenGL-style brightness lift of one grey level `x` (0..1).
#[must_use]
pub fn lift(w: f64, x: f64) -> f64 {
    if w > 1.0 {
        let m = x.max(0.001);
        let cc = (1.0 - (2.0 * m - 1.0).powi(2)) * 0.25 * (w - 1.0);
        (x * (m + cc) / m).clamp(0.0, 1.0)
    } else if w < 1.0 {
        x * w
    } else {
        x
    }
}

fn ramp(f: impl Fn(f64) -> f64) -> Ramp {
    std::array::from_fn(|i| f(i as f64 / 255.0).clamp(0.0, 1.0))
}

fn power(x: f64, k: f64) -> f64 {
    x.clamp(0.0, 1.0).powf(1.0 / k)
}

/// `Contrast` and `LinearBrightness` of Direct3D 11 and Vulkan as their
/// `(C, a)`.
#[must_use]
pub fn colour_pre(linear: u8, contrast: u8) -> (f64, f64) {
    let c = if contrast >= 128 {
        1.0 + f64::from(contrast - 128) / 127.0 * 3.0
    } else {
        (f64::from(contrast) / 128.0).max(0.1)
    };
    let brightness = if linear >= 128 {
        f64::from(linear - 128) / 127.0 * 1.8
    } else {
        f64::from(128 - linear) / 128.0 * -1.8
    };
    (c, brightness / 2.0)
}

fn pre(c: f64, a: f64, x: f64) -> f64 {
    (c * x - (c - 1.0) / 2.0 + a).max(0.0)
}

/// The old renderer's three grey ramps.
#[must_use]
pub fn source(tone: &Tone) -> [Ramp; 3] {
    let k = tone.curve.k();
    std::array::from_fn(|i| {
        ramp(|x| {
            let p = pre(tone.contrast, tone.add, x);
            match tone.curve {
                Curve::Power(_) => power(p, k[i]),
                Curve::Lift { w, .. } => lift(w, p.min(1.0)).powf(1.0 / k[i]),
            }
        })
    })
}

/// Largest and mean difference of `a` from `b`, in grey levels.
#[must_use]
pub fn diff(a: &[Ramp], b: &[Ramp]) -> (f64, f64) {
    let d: Vec<f64> = a
        .iter()
        .zip(b)
        .flat_map(|(x, y)| x.iter().zip(y).map(|(p, q)| (p - q).abs() * 255.0))
        .collect();
    let max = d.iter().copied().fold(0.0, f64::max);
    (max, d.iter().sum::<f64>() / d.len() as f64)
}

/// The exponent of [`GRID`] whose ramp is nearest `src` (see the module
/// docs). `f` draws all channels the exponent stands for.
fn fit(src: &[Ramp], f: impl Fn(f64) -> Vec<Ramp>) -> f64 {
    let mut best: Option<(f64, f64, f64)> = None;
    for i in GRID {
        let k = f64::from(i) / 1000.0;
        let (max, mean) = diff(&f(k), src);
        let better = match best {
            None => true,
            Some((bmax, bmean, _)) => {
                max < bmax - 1e-9 || ((max - bmax).abs() <= 1e-9 && mean < bmean - 1e-12)
            }
        };
        if better {
            best = Some((max, mean, k));
        }
    }
    best.map_or(1.0, |(_, _, k)| k)
}

/// The keys one renderer gets, with how near its picture comes.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    /// The renderer.
    pub renderer: Renderer,
    /// Key and value, in its section.
    pub keys: Vec<(&'static str, String)>,
    /// Largest difference from the old renderer, in grey levels.
    pub max: f64,
    /// Mean difference.
    pub mean: f64,
}

impl Written {
    /// The same picture.
    #[must_use]
    pub fn exact(&self) -> bool {
        self.max <= EXACT
    }
}

const CHANNELS: [&str; 3] = ["GammaOffsetRed", "GammaOffsetGreen", "GammaOffsetBlue"];

fn min3(k: [f64; 3]) -> f64 {
    k[0].min(k[1]).min(k[2])
}

/// How Direct3D 9 draws its gamma in this install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum D3d9Gamma {
    /// Through the gamma ramp only: `Brightness` is added and the sum
    /// clamped at 0 before the curve.
    Ramp,
    /// Possibly through the pixel shader (D3D9.cpp `SetGamma`). Its `pow`
    /// takes the absolute value of its input, so a negative `Brightness`
    /// folds the darkest shades back up instead of clamping them to black.
    Shader,
}

/// The tone keys of every renderer for `tone`, with the client brightness
/// `b` written (see [`written_b`]), Direct3D 9 drawing by `d3d9`.
#[must_use]
pub fn write(tone: &Tone, b: f64, d3d9: D3d9Gamma) -> Vec<Written> {
    let src = source(tone);
    Renderer::ALL
        .into_iter()
        .map(|r| match r {
            Renderer::D3d11 | Renderer::Vulkan => to_d3d11(r, tone, &src, b),
            Renderer::Icbind => to_icbind(tone, &src, b),
            Renderer::OpenGl => to_opengl(tone, &src, b),
            Renderer::XOpenGl => to_xopengl(tone, &src, b),
            Renderer::D3d9 => to_d3d9(tone, &src, b, d3d9),
        })
        .collect()
}

/// Pick the closed-form keys when they are exact, else the fitted ones.
fn settle(
    renderer: Renderer,
    src: &[Ramp; 3],
    closed: Option<[f64; 3]>,
    encode: impl Fn([f64; 3]) -> (Vec<(&'static str, String)>, [Ramp; 3]),
    fitted: impl FnOnce() -> [f64; 3],
) -> Written {
    if let Some(k) = closed {
        let (keys, got) = encode(k);
        let (max, mean) = diff(&got, src);
        if max <= EXACT {
            return Written {
                renderer,
                keys,
                max,
                mean,
            };
        }
    }
    let (keys, got) = encode(fitted());
    let (max, mean) = diff(&got, src);
    Written {
        renderer,
        keys,
        max,
        mean,
    }
}

/// Direct3D 11 or Vulkan as their own formula draws `keys`.
#[must_use]
pub fn decode_d3d11(raw: &Raw11, b: f64) -> [Ramp; 3] {
    let w = w_of(b);
    let (c, a) = colour_pre(raw.linear, raw.contrast);
    std::array::from_fn(|i| {
        let s = raw.offset + raw.channels[i];
        ramp(|x| {
            let p = pre(c, a, x);
            if raw.xopengl {
                let k = if s + 2.0 > 0.0 { s + 1.0 } else { 1.0 };
                lift(w, p.min(1.0)).powf(1.0 / k)
            } else {
                p.powf(1.0 / (w + s).max(0.001))
            }
        })
    })
}

fn raw11_keys(raw: &Raw11) -> Vec<(&'static str, String)> {
    let mut keys = vec![
        (
            "GammaMode",
            if raw.xopengl { "XOpenGL" } else { "D3D9" }.to_string(),
        ),
        ("GammaOffset", fmt6(raw.offset)),
    ];
    keys.extend(
        CHANNELS
            .iter()
            .zip(raw.channels)
            .map(|(k, v)| (*k, fmt6(v))),
    );
    keys.extend([
        ("LinearBrightness", raw.linear.to_string()),
        ("Contrast", raw.contrast.to_string()),
        ("Saturation", raw.saturation.to_string()),
        ("GrayFormula", raw.gray.to_string()),
    ]);
    keys
}

fn to_d3d11(renderer: Renderer, tone: &Tone, src: &[Ramp; 3], b: f64) -> Written {
    let w = w_of(b);
    let base = tone.raw11.unwrap_or_else(|| {
        let a2 = 2.0 * tone.add;
        let linear = if a2 >= 0.0 {
            128.0 + a2 / 1.8 * 127.0
        } else {
            128.0 + a2 / 1.8 * 128.0
        };
        let contrast = if tone.contrast >= 1.0 {
            128.0 + (tone.contrast - 1.0) * 127.0 / 3.0
        } else {
            tone.contrast * 128.0
        };
        Raw11 {
            xopengl: matches!(tone.curve, Curve::Lift { .. }),
            offset: 0.0,
            channels: [0.0; 3],
            linear: linear.round().clamp(0.0, 255.0) as u8,
            contrast: contrast.round().clamp(0.0, 255.0) as u8,
            saturation: 255,
            gray: 1,
        }
    });
    let from_k = |k: [f64; 3]| {
        let lo = min3(k);
        Raw11 {
            offset: r6(if base.xopengl { lo - 1.0 } else { lo - w }),
            channels: k.map(|x| r6(x - lo)),
            ..base
        }
    };
    let encode = |k: [f64; 3]| {
        let raw = from_k(k);
        (raw11_keys(&raw), decode_d3d11(&raw, b))
    };
    let closed = match tone.raw11 {
        // The old Direct3D 11 or Vulkan keys as they are.
        Some(raw) => {
            let keys = raw11_keys(&raw);
            let got = decode_d3d11(&raw, b);
            let (max, mean) = diff(&got, src);
            if max <= EXACT {
                return Written {
                    renderer,
                    keys,
                    max,
                    mean,
                };
            }
            None
        }
        None => Some(tone.curve.k()),
    };
    settle(renderer, src, closed, encode, || {
        std::array::from_fn(|i| {
            fit(&src[i..=i], |k| {
                let raw = Raw11 {
                    offset: if base.xopengl { k - 1.0 } else { k - w },
                    channels: [0.0; 3],
                    ..base
                };
                vec![decode_d3d11(&raw, b)[0]]
            })
        })
    })
}

/// ICBIND as its own formula draws `xopengl`, `offset` and `channels`.
#[must_use]
pub fn decode_icbind(xopengl: bool, offset: f64, channels: [f64; 3], b: f64) -> [Ramp; 3] {
    std::array::from_fn(|i| {
        let k = if xopengl {
            2.0 * b + offset
        } else {
            1.25 * (2.0 * b + offset + channels[i])
        };
        ramp(|x| power(x, k))
    })
}

fn to_icbind(tone: &Tone, src: &[Ramp; 3], b: f64) -> Written {
    let encode = |k: [f64; 3]| {
        let lo = min3(k);
        let one = (k[0] - k[1]).abs() < 1e-12 && (k[0] - k[2]).abs() < 1e-12;
        let (offset, channels) = if one {
            (r6(lo - 2.0 * b), [0.0; 3])
        } else {
            (r6(0.8 * lo - 2.0 * b), k.map(|x| r6(0.8 * (x - lo))))
        };
        let mut keys = vec![
            ("GammaMode", if one { "XOpenGL" } else { "DX9" }.to_string()),
            ("GammaOffset", fmt6(offset)),
        ];
        keys.extend(CHANNELS.iter().zip(channels).map(|(n, v)| (*n, fmt6(v))));
        (keys, decode_icbind(one, offset, channels, b))
    };
    let plain = tone.contrast == 1.0
        && tone.add == 0.0
        && match tone.curve {
            Curve::Power(_) => true,
            Curve::Lift { w, .. } => w == 1.0,
        };
    settle(
        Renderer::Icbind,
        src,
        plain.then(|| tone.curve.k()),
        encode,
        || std::array::from_fn(|i| fit(&src[i..=i], |k| vec![ramp(|x| power(x, k))])),
    )
}

/// OpenGL with `UseShaderGamma=True` as its own formula draws `offset` and
/// the keys `GammaOffsetRed`, `GammaOffsetGreen`, `GammaOffsetBlue` (in that
/// order). Green is drawn with `GammaOffsetBlue` and blue with
/// `GammaOffsetGreen` (OpenGL.cpp passes them in that order).
#[must_use]
pub fn decode_opengl(offset: f64, keys: [f64; 3], b: f64) -> [Ramp; 3] {
    let w = w_of(b);
    let s = [offset + keys[0], offset + keys[2], offset + keys[1]];
    std::array::from_fn(|i| {
        let k = if s[i] + 2.0 > 0.0 { s[i] + 1.0 } else { 1.0 };
        ramp(|x| lift(w, x).powf(1.0 / k))
    })
}

fn to_opengl(tone: &Tone, src: &[Ramp; 3], b: f64) -> Written {
    let w = w_of(b);
    let encode = |k: [f64; 3]| {
        let lo = min3(k);
        let offset = r6(lo - 1.0);
        // Key order Red, Green, Blue; green's exponent goes into the Blue key.
        let keys3 = [r6(k[0] - lo), r6(k[2] - lo), r6(k[1] - lo)];
        let mut keys = vec![
            ("UseShaderGamma", "True".to_string()),
            ("GammaOffset", fmt6(offset)),
        ];
        keys.extend(CHANNELS.iter().zip(keys3).map(|(n, v)| (*n, fmt6(v))));
        (keys, decode_opengl(offset, keys3, b))
    };
    settle(Renderer::OpenGl, src, Some(tone.curve.k()), encode, || {
        std::array::from_fn(|i| fit(&src[i..=i], |k| vec![ramp(|x| lift(w, x).powf(1.0 / k))]))
    })
}

/// XOpenGL as its own formula draws `GammaMultiplier=gm`.
#[must_use]
pub fn decode_xopengl(gm: f64, b: f64) -> [Ramp; 3] {
    let k = (b + 0.1) * gm;
    let one = ramp(|x| power(x, k));
    [one, one, one]
}

fn to_xopengl(tone: &Tone, src: &[Ramp; 3], b: f64) -> Written {
    let encode = |k: [f64; 3]| {
        let gm = r6(k[0] / (b + 0.1));
        (vec![("GammaMultiplier", fmt6(gm))], decode_xopengl(gm, b))
    };
    let k = tone.curve.k();
    let one = (k[0] - k[1]).abs() < 1e-12 && (k[0] - k[2]).abs() < 1e-12;
    settle(Renderer::XOpenGl, src, one.then_some(k), encode, || {
        let k = fit(src, |k| vec![ramp(|x| power(x, k)); 3]);
        [k; 3]
    })
}

/// Direct3D 9's integer `Brightness` for a lift `a`, drawn by `d3d9`: on the
/// shader a negative value would fold dark shades, so it is held at 0 there
/// and the exponents are fitted around it.
#[must_use]
pub fn d3d9_brightness(a: f64, d3d9: D3d9Gamma) -> i32 {
    let brightness = (a * 255.0).round().clamp(-50.0, 50.0) as i32;
    match d3d9 {
        D3d9Gamma::Ramp => brightness,
        D3d9Gamma::Shader => brightness.max(0),
    }
}

/// Whether Direct3D 9 drawing by `d3d9` can't take the lift of `tone`: a
/// darkening lift on the shader.
#[must_use]
pub fn d3d9_lift_held(tone: &Tone, d3d9: D3d9Gamma) -> bool {
    d3d9_brightness(tone.add, d3d9) != d3d9_brightness(tone.add, D3d9Gamma::Ramp)
}

/// Direct3D 9 as its own formula draws its keys: the gamma ramp, which with
/// a `brightness` of 0 or more is also what the shader draws.
#[must_use]
pub fn decode_d3d9(offset: f64, channels: [f64; 3], brightness: i32, b: f64) -> [Ramp; 3] {
    let a = f64::from(brightness.clamp(-50, 50)) / 255.0;
    std::array::from_fn(|i| {
        let k = (2.5 * (b + offset + channels[i])).max(0.0001);
        ramp(|x| power(x + a, k))
    })
}

fn to_d3d9(tone: &Tone, src: &[Ramp; 3], b: f64, d3d9: D3d9Gamma) -> Written {
    let brightness = d3d9_brightness(tone.add, d3d9);
    let a = f64::from(brightness) / 255.0;
    let encode = |k: [f64; 3]| {
        let lo = min3(k);
        let offset = r6(lo / 2.5 - b);
        let channels = k.map(|x| r6((x - lo) / 2.5));
        let mut keys = vec![("GammaOffset", fmt6(offset))];
        keys.extend(CHANNELS.iter().zip(channels).map(|(n, v)| (*n, fmt6(v))));
        keys.push(("Brightness", brightness.to_string()));
        (keys, decode_d3d9(offset, channels, brightness, b))
    };
    settle(Renderer::D3d9, src, Some(tone.curve.k()), encode, || {
        std::array::from_fn(|i| fit(&src[i..=i], |k| vec![ramp(|x| power(x + a, k))]))
    })
}
