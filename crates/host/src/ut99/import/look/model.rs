//! The look as the import carries it, independent of any one renderer.

/// A renderer the launcher offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Renderer {
    /// Direct3D 11 (`D3D11Drv`).
    D3d11,
    /// Vulkan (`VulkanDrv`).
    Vulkan,
    /// ICBIND (`ICBINDx11Drv`).
    Icbind,
    /// OpenGL (`OpenGLDrv`).
    OpenGl,
    /// XOpenGL (`XOpenGLDrv`).
    XOpenGl,
    /// Direct3D 9 (`D3D9Drv`).
    D3d9,
}

impl Renderer {
    /// Every renderer, in the order the import lists their settings.
    pub const ALL: [Self; 6] = [
        Self::D3d11,
        Self::Vulkan,
        Self::Icbind,
        Self::OpenGl,
        Self::XOpenGl,
        Self::D3d9,
    ];

    /// Its section in `UnrealTournament.ini`, which is also the value of
    /// `[Engine.Engine] GameRenderDevice` that selects it.
    #[must_use]
    pub const fn section(self) -> &'static str {
        match self {
            Self::D3d11 => "D3D11Drv.D3D11RenderDevice",
            Self::Vulkan => "VulkanDrv.VulkanRenderDevice",
            Self::Icbind => "ICBINDx11Drv.ICBINDx11RenderDevice",
            Self::OpenGl => "OpenGLDrv.OpenGLRenderDevice",
            Self::XOpenGl => "XOpenGLDrv.XOpenGLRenderDevice",
            Self::D3d9 => "D3D9Drv.D3D9RenderDevice",
        }
    }

    /// Its package: the binary is `<package>.dll` or `<package>.so`.
    #[must_use]
    pub const fn package(self) -> &'static str {
        match self {
            Self::D3d11 => "D3D11Drv",
            Self::Vulkan => "VulkanDrv",
            Self::Icbind => "ICBINDx11Drv",
            Self::OpenGl => "OpenGLDrv",
            Self::XOpenGl => "XOpenGLDrv",
            Self::D3d9 => "D3D9Drv",
        }
    }

    /// What a player calls it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::D3d11 => "Direct3D 11",
            Self::Vulkan => "Vulkan",
            Self::Icbind => "ICBIND",
            Self::OpenGl => "OpenGL",
            Self::XOpenGl => "XOpenGL",
            Self::D3d9 => "Direct3D 9",
        }
    }

    /// The renderer whose section is `section`, in any ASCII case.
    #[must_use]
    pub fn from_section(section: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|r| r.section().eq_ignore_ascii_case(section.trim()))
    }
}

/// The system a renderer binary is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Windows (`.dll`).
    Windows,
    /// Linux (`.so`).
    Linux,
}

/// The processor a renderer binary is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    /// 32-bit x86.
    X86,
    /// 64-bit x86.
    X64,
    /// 64-bit ARM.
    Arm64,
}

/// Which formulas a renderer build uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Those of the 469f RC7 source.
    Rc7,
    /// Direct3D 11 or Vulkan of 469e RC1 to RC3: as RC7, but whether the
    /// XOpenGL gamma mode clamps its input can't be checked, so that mode is
    /// not read.
    Rc7NoClampProof,
    /// OpenGL before 469f: as RC7, but anti-aliasing is `UseAA` with
    /// `NumAASamples`, and `UseTrilinear` and `NoFiltering` still count.
    OpenGlPre469f,
    /// Direct3D 9 before 469e: as RC7, but without shader gamma (always the
    /// gamma ramp; `UseShaderGamma` is not read).
    D3d9Pre469e,
}

impl Profile {
    /// The formulas whose reading of `renderer` was checked against the
    /// newest renderer sources audited (469f RC7; the table gives the 469f
    /// RC8 builds the same formulas). An old file of a build of `renderer`
    /// the table doesn't know is read as the build installed here reads it;
    /// only when that one isn't known either, with these. Change it only
    /// together with a source audit of a newer build. The same on every
    /// platform: the audited builds don't differ by platform.
    #[must_use]
    pub const fn latest_audited(renderer: Renderer) -> Self {
        match renderer {
            Renderer::D3d11 => Self::Rc7,
            Renderer::Vulkan => Self::Rc7,
            Renderer::Icbind => Self::Rc7,
            Renderer::OpenGl => Self::Rc7,
            Renderer::XOpenGl => Self::Rc7,
            Renderer::D3d9 => Self::Rc7,
        }
    }
}

/// The grey transfer of the source, per colour channel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    /// `out = p^(1/k)`.
    Power([f64; 3]),
    /// The XOpenGL-style brightness lift by `w`, then `^(1/k)`.
    Lift {
        /// The lift (`2 × Brightness`, clamped 0.05 to 2.99).
        w: f64,
        /// The exponents.
        k: [f64; 3],
    },
}

impl Curve {
    /// The exponents.
    #[must_use]
    pub const fn k(&self) -> [f64; 3] {
        match self {
            Self::Power(k) | Self::Lift { k, .. } => *k,
        }
    }
}

/// Direct3D 11 and Vulkan's own tone keys, copied between the two as they
/// are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Raw11 {
    /// `GammaMode=XOpenGL` (otherwise `D3D9`).
    pub xopengl: bool,
    /// `GammaOffset`.
    pub offset: f64,
    /// `GammaOffsetRed`, `GammaOffsetGreen`, `GammaOffsetBlue`.
    pub channels: [f64; 3],
    /// `LinearBrightness`, 0 to 255.
    pub linear: u8,
    /// `Contrast`, 0 to 255.
    pub contrast: u8,
    /// `Saturation`, 0 to 255.
    pub saturation: u8,
    /// `GrayFormula`, 0 to 2.
    pub gray: u8,
}

/// Brightness and colours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    /// The client `Brightness` the old install used.
    pub b: f64,
    /// Contrast before the curve: `p = C·c − (C − 1)/2 + a`.
    pub contrast: f64,
    /// The lift added before the curve (`a`).
    pub add: f64,
    /// The curve.
    pub curve: Curve,
    /// Direct3D 11 or Vulkan's keys, when the old renderer was one of them.
    pub raw11: Option<Raw11>,
}

/// How bright the map's own lighting is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum World {
    /// Half of the usual brightness ("1x").
    OneX,
    /// The usual brightness ("2x").
    TwoX,
    /// XOpenGL's twice-as-bright mode ("4x").
    FourX,
}

/// Lighting style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Light {
    /// The map's lighting.
    pub world: World,
    /// Players and objects drawn 1.5 times as bright.
    pub bright_actors: bool,
}

/// Anti-aliasing, as asked for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Aa {
    /// None.
    Off,
    /// Multisampling with this many samples (2 or more).
    Msaa(u32),
    /// OpenGL's `CMAA_Intel` (false) or `CMAA2` (true).
    PostEdge(bool),
    /// Drawing at this many times the screen resolution (OpenGL's `SSAA` is
    /// 2, ICBIND's `ResolutionScale` above 1).
    Super(f64),
    /// ICBIND drawing below the screen resolution, at this scale.
    Below(f64),
}

/// Texture filtering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Filter {
    /// Anisotropic filtering level; 0 is none.
    pub af: f64,
    /// Blending between texture detail levels (trilinear).
    pub trilinear: bool,
    /// Texture filtering turned off.
    pub off: bool,
}

/// Bloom (Direct3D 11 and Vulkan).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bloom {
    /// `Bloom`.
    pub on: bool,
    /// `BloomAmount`, 0 to 255.
    pub amount: u8,
}

/// What came of reading one unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Unit<T> {
    /// Read.
    Read(T),
    /// The old renderer has no such setting.
    Absent,
    /// It couldn't be read.
    Unreadable,
}

/// The look of the old install's active renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    /// The renderer it was read from.
    pub renderer: Renderer,
    /// The formulas of that build.
    pub profile: Profile,
    /// The client section the game read `Brightness` (and
    /// `StartupFullscreen`) from.
    pub client: String,
    /// Brightness and colours.
    pub tone: Unit<Tone>,
    /// Lighting style.
    pub light: Unit<Light>,
    /// Anti-aliasing.
    pub aa: Unit<Aa>,
    /// Texture filtering.
    pub filter: Unit<Filter>,
    /// Bloom.
    pub bloom: Unit<Bloom>,
    /// Keys of an export file passed over: their value can't be read and the
    /// formula doesn't use them.
    pub skipped: Vec<&'static str>,
    /// Keys of the renderer's section its formulas read (lower case),
    /// whether the file has them or not: what the conversion rests on, so
    /// never passed over.
    pub used: Vec<String>,
    /// What each unit's reading looked at.
    pub inputs: Inputs,
}

/// The settings each unit of a [`Look`] was read from: (section, key),
/// lower case, in the order read, the client section's included. Two
/// readings with the same formulas and the same values at these read the
/// same way, whatever any other line holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inputs {
    /// Brightness and colours.
    pub tone: Vec<(String, String)>,
    /// Lighting style.
    pub light: Vec<(String, String)>,
    /// Anti-aliasing.
    pub aa: Vec<(String, String)>,
    /// Texture filtering.
    pub filter: Vec<(String, String)>,
    /// Bloom.
    pub bloom: Vec<(String, String)>,
}
