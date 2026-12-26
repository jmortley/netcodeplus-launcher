//! Signed manifest for the Unreal Tournament 2004 tab.
//!
//! Its own document, like the UT99 one ([`crate::ut99`]): its own URL, keys and
//! replay floor, and the same verification (both signatures before any
//! parsing, then schema, freshness, minimum launcher and sequence).
//!
//! UT2004 is adopted where the player already has it, never installed from
//! scratch, so the manifest names what goes on top of an install:
//!
//! - a game patch per channel ([`Ut2004Manifest::select_patch`]),
//! - competitive settings ([`Preset`]), as single ini values rather than whole
//!   files, so applying one never touches a player's name, binds or passwords,
//! - community maps and packages ([`ContentFile`]),
//! - the community's servers ([`Server`]).
//!
//! The launcher also carries a manifest of its own ([`Ut2004Manifest::parse_built_in`]),
//! trusted because it is part of the signed-for binary, so the tab works
//! before a remote one is published.

use chrono::{DateTime, Utc};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::schema::Sha256Digest;
use crate::ut99::{require_https, Artifact};
use crate::{verify_signatures, Envelope, ManifestSignatures, TrustRoot};

/// Schema version of [`Ut2004Manifest`] this crate understands.
pub const UT2004_SCHEMA_VERSION: u32 = 1;

/// Top-level UT2004 manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ut2004Manifest {
    /// On-wire schema version. Currently fixed at [`UT2004_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// When this manifest was generated. Informational only.
    pub generated_at: DateTime<Utc>,
    /// A signed manifest at or past this instant must not be acted upon.
    pub expires_at: DateTime<Utc>,
    /// Monotonic publish counter (the replay floor).
    pub sequence: u64,
    /// Oldest launcher that may act on this manifest.
    pub min_launcher_version: Version,
    /// The game patch the community's servers accept, for everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_patch: Option<Patch>,
    /// A patch still being tried, for players who ticked the testing box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub testing_patch: Option<Patch>,
    /// Competitive settings a player can apply.
    #[serde(default)]
    pub presets: Vec<Preset>,
    /// Maps and packages the community's servers use.
    #[serde(default)]
    pub content: Vec<ContentFile>,
    /// The community's servers.
    #[serde(default)]
    pub servers: Vec<Server>,
}

/// One game patch: a zip laid over the install folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patch {
    /// The release tag, shown to the player.
    pub tag: String,
    /// The zip for Windows.
    pub windows: Artifact,
    /// SHA-256 of `System/Core.dll` in the zip: how an install patched by
    /// hand is recognised. `None` when not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_sha256: Option<Sha256Digest>,
    /// One line for the player, such as what to check first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A named set of ini values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    /// Stable identifier.
    pub id: String,
    /// Name shown to the player.
    pub name: String,
    /// What it does, for the player.
    pub description: String,
    /// The values it sets.
    pub settings: Vec<Setting>,
}

/// Which of the game's two settings files a value is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum IniFile {
    /// `System/UT2004.ini`: engine, display, sound and network.
    #[serde(rename = "UT2004.ini")]
    Ut2004,
    /// `System/User.ini`: input and player.
    #[serde(rename = "User.ini")]
    User,
}

impl IniFile {
    /// Both files.
    pub const ALL: [Self; 2] = [Self::Ut2004, Self::User];

    /// The file's name in the `System` folder.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Ut2004 => "UT2004.ini",
            Self::User => "User.ini",
        }
    }
}

/// One ini key and what it is set to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    /// The file it is in.
    pub file: IniFile,
    /// The section, without brackets.
    pub section: String,
    /// The key.
    pub key: String,
    /// The value; more than one for a key the game reads as a list.
    pub values: Vec<String>,
}

/// One map or package, downloaded as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFile {
    /// Where it goes, from the install folder (`Maps/DM-Example.ut2`).
    pub path: String,
    /// The download.
    #[serde(flatten)]
    pub artifact: Artifact,
}

/// One game server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    /// Name shown before the server has answered.
    pub name: String,
    /// `host:port`, the game port.
    pub address: String,
}

impl Ut2004Manifest {
    /// The patch for this player: the testing one when they asked for it and
    /// there is one, else the stable one.
    #[must_use]
    pub fn select_patch(&self, testing: bool) -> Option<&Patch> {
        self.testing_patch
            .as_ref()
            .filter(|_| testing)
            .or(self.stable_patch.as_ref())
    }

    /// Verify a signed UT2004 manifest and return the parsed value: the
    /// contract and order of [`crate::Manifest::load_and_verify`].
    ///
    /// # Errors
    ///
    /// Every error of [`crate::Manifest::load_and_verify`] except
    /// [`Error::UnsafePakFilename`]; [`Error::InsecureUrl`] for a download
    /// that is not `https://`; [`Error::Refused`] for a content path, setting
    /// or server address the launcher would not act on.
    pub fn load_and_verify(
        json_bytes: &[u8],
        signatures: &ManifestSignatures,
        trust_root: &TrustRoot,
        now: DateTime<Utc>,
        current_launcher_version: &Version,
        min_sequence: u64,
    ) -> Result<Self> {
        verify_signatures(json_bytes, signatures, trust_root)?;
        let manifest: Self = serde_json::from_slice(json_bytes)?;
        Envelope {
            schema_version: manifest.schema_version,
            supported_schema_version: UT2004_SCHEMA_VERSION,
            expires_at: manifest.expires_at,
            min_launcher_version: &manifest.min_launcher_version,
            sequence: manifest.sequence,
        }
        .check(now, current_launcher_version, min_sequence)?;
        manifest.check_contents()?;
        Ok(manifest)
    }

    /// Parse the manifest compiled into the launcher. Never for bytes that
    /// came from anywhere else: nothing here checks a signature.
    ///
    /// # Errors
    ///
    /// [`Error::Json`], and the content rules of [`Self::load_and_verify`].
    pub fn parse_built_in(json: &str) -> Result<Self> {
        let manifest: Self = serde_json::from_str(json)?;
        manifest.check_contents()?;
        Ok(manifest)
    }

    fn check_contents(&self) -> Result<()> {
        let patches = [
            ("stable_patch", &self.stable_patch),
            ("testing_patch", &self.testing_patch),
        ];
        for (what, patch) in patches {
            if let Some(patch) = patch {
                require_https(what, &patch.windows.url)?;
            }
        }
        for preset in &self.presets {
            for s in &preset.settings {
                if is_stock_renderer(s) {
                    continue;
                }
                if let Some(reason) = refused_setting(&s.section, &s.key) {
                    return Err(Error::Refused {
                        what: format!("preset {}: [{}] {}", preset.id, s.section, s.key),
                        reason,
                    });
                }
            }
        }
        for file in &self.content {
            if !is_content_path(&file.path) {
                return Err(Error::Refused {
                    what: format!("content {:?}", file.path),
                    reason: "not a map or package in one of the game's content folders",
                });
            }
            require_https(&file.path, &file.artifact.url)?;
        }
        for server in &self.servers {
            if !is_server_address(&server.address) {
                return Err(Error::Refused {
                    what: format!("server {:?}", server.address),
                    reason: "not a host:port address",
                });
            }
        }
        Ok(())
    }
}

/// The folders content may go into, with the file types each may hold. No
/// program, library or ini file is ever content.
const CONTENT_FOLDERS: &[(&str, &[&str])] = &[
    ("animations", &["ukx"]),
    ("karmadata", &["ka"]),
    ("maps", &["ut2"]),
    ("music", &["ogg"]),
    ("sounds", &["uax"]),
    ("staticmeshes", &["usx"]),
    ("system", &["u", "ucl", "int"]),
    ("textures", &["utx"]),
];

/// Whether `path` is `Folder/file.ext` with a folder and file type of
/// [`CONTENT_FOLDERS`] and a plain file name.
#[must_use]
pub fn is_content_path(path: &str) -> bool {
    let Some((folder, name)) = path.split_once('/') else {
        return false;
    };
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let plain = |c: char| {
        !c.is_control() && !matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
    };
    !stem.trim().is_empty()
        && !stem.starts_with('.')
        && name.chars().all(plain)
        && CONTENT_FOLDERS.iter().any(|(f, types)| {
            folder.eq_ignore_ascii_case(f) && types.iter().any(|t| ext.eq_ignore_ascii_case(t))
        })
}

/// Whether `address` is `host:port`, with nothing the game or a command line
/// could read as more than that.
#[must_use]
pub fn is_server_address(address: &str) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    (1..=253).contains(&host.len())
        && host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && port.chars().all(|c| c.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// Whether `s` picks the Direct3D 9 renderer, which ships with the game: the
/// one library a preset may choose. An import never does.
fn is_stock_renderer(s: &Setting) -> bool {
    s.file == IniFile::Ut2004
        && s.section == "Engine.Engine"
        && s.key == "RenderDevice"
        && s.values == ["D3D9Drv.D3D9RenderDevice"]
}

/// Why no preset or import may set `key` in `section`, or `None` when one
/// may. What is refused is the player's own (name, passwords, stats login,
/// binds) or names a class, package or library the game loads. The one
/// exception is the main menu, which OldUnreal's patch asks to change.
#[must_use]
pub fn refused_setting(section: &str, key: &str) -> Option<&'static str> {
    let section = section.trim().to_ascii_lowercase();
    let key = key.trim().to_ascii_lowercase();
    if key.contains("password") || key.contains("cdkey") {
        return Some("a password");
    }
    if section == "defaultplayer" || section == "url" || key.starts_with("stats") {
        return Some("the player's own name and login");
    }
    if section == "engine.input" || section.starts_with("xinterface.extendedinput") {
        return Some("the player's own key bindings");
    }
    if section == "engine.gameengine" && key == "mainmenuclass" {
        return None;
    }
    let loads = key.contains("class")
        || key.contains("package")
        || key == "serveractors"
        || key.ends_with("device")
        || key.ends_with("driver")
        || section == "core.system"
        || (section == "engine.engine" && key != "cachesizemegs");
    loads.then_some("names code or files for the game to load")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_stays_in_the_content_folders() {
        for ok in [
            "Maps/DM-Rankin.ut2",
            "maps/ONS A.UT2",
            "System/WS3SPN_V21.u",
        ] {
            assert!(is_content_path(ok), "{ok}");
        }
        for bad in [
            "DM-Rankin.ut2",
            "Maps/../System/Core.u",
            "Maps/sub/DM.ut2",
            "System/Core.dll",
            "System/User.ini",
            "System/evil.exe",
            "Maps/x.u",
            "../Maps/x.ut2",
            "Maps/.ut2",
            r"Maps/a\b.ut2",
            "C:/x.ut2",
        ] {
            assert!(!is_content_path(bad), "{bad}");
        }
    }

    #[test]
    fn server_addresses_are_only_host_and_port() {
        for ok in ["74.91.119.155:7777", "tam.example.com:5555"] {
            assert!(is_server_address(ok), "{ok}");
        }
        for bad in [
            "74.91.119.155",
            "1.2.3.4:0",
            "1.2.3.4:99999",
            "1.2.3.4:7777?password=x",
            "-log:7777",
            "a b:7777",
            ":7777",
        ] {
            assert!(!is_server_address(bad), "{bad}");
        }
    }

    #[test]
    fn personal_and_loading_settings_are_refused() {
        for (section, key) in [
            ("Engine.Engine", "SavedPasswords"),
            ("Engine.PlayerController", "StatsUsername"),
            ("Engine.PlayerController", "StatsPassword"),
            ("DefaultPlayer", "Name"),
            ("Engine.Input", "Aliases[0]"),
            ("Engine.GameEngine", "ServerPackages"),
            ("Engine.GameEngine", "ServerActors"),
            ("Engine.Engine", "RenderDevice"),
            ("Engine.Engine", "Console"),
            ("Core.System", "Paths"),
        ] {
            assert!(refused_setting(section, key).is_some(), "{section} {key}");
        }
        for (section, key) in [
            ("D3DDrv.D3DRenderDevice", "HighDetailActors"),
            ("WinDrv.WindowsClient", "Decals"),
            ("Engine.PlayerInput", "MouseSmoothingMode"),
            ("IpDrv.MasterServerLink", "MasterServerList"),
            ("Engine.GameEngine", "MainMenuClass"),
            ("Engine.GameEngine", "CacheSizeMegs"),
        ] {
            assert!(refused_setting(section, key).is_none(), "{section} {key}");
        }
    }

    #[test]
    fn only_the_stock_renderer_may_be_picked() {
        let pick = |value: &str| Setting {
            file: IniFile::Ut2004,
            section: "Engine.Engine".into(),
            key: "RenderDevice".into(),
            values: vec![value.into()],
        };
        assert!(is_stock_renderer(&pick("D3D9Drv.D3D9RenderDevice")));
        assert!(!is_stock_renderer(&pick("Evil.D3D9RenderDevice")));
        assert!(refused_setting("Engine.Engine", "RenderDevice").is_some());
    }
}
