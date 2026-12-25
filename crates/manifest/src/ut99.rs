//! Signed manifest for the Unreal Tournament (1999) tab, published by PG
//! (PassionateGaming).
//!
//! A **separate** manifest from the UT4 [`crate::Manifest`]: it is published at
//! its own URL, signed with its own keys and tracked with its own replay floor,
//! so neither community's publishing can block or break the other's. It shares
//! the verification rules: the same two signatures (minisign Ed25519 and
//! SLH-DSA, see [`crate::TrustRoot`]) checked by the same code before any
//! parsing, then freshness, minimum launcher and sequence.
//!
//! What it describes is small. The base game never changes: one CD image,
//! downloaded from OldUnreal's own mirrors. On top of it goes one OldUnreal
//! patch build, chosen by channel ([`Ut99Manifest::stable`] or
//! [`Ut99Manifest::testing`]) and by architecture ([`Arch`]). The manifest only
//! *names* the patch archives; they are downloaded from OldUnreal's release
//! page and checked against the digests signed here.

use chrono::{DateTime, Utc};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::schema::Sha256Digest;
use crate::{verify_signatures, Envelope, ManifestSignatures, TrustRoot};

/// Schema version of [`Ut99Manifest`] this crate understands.
pub const UT99_SCHEMA_VERSION: u32 = 1;

/// Top-level signed UT99 manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ut99Manifest {
    /// On-wire schema version. Currently fixed at [`UT99_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// When this manifest was generated. Informational only.
    pub generated_at: DateTime<Utc>,
    /// A manifest at or past this instant must not be acted upon.
    pub expires_at: DateTime<Utc>,
    /// Monotonic publish counter; the replay / downgrade floor is kept per
    /// manifest source, apart from the UT4 manifest's.
    pub sequence: u64,
    /// Oldest launcher that may act on this manifest.
    pub min_launcher_version: Version,
    /// The unpatched game image every install starts from.
    pub base_game: BaseGame,
    /// The build the community approves for everyone: the default. It is the
    /// community's choice among the releases its servers accept, and may be a
    /// release candidate (the field name is about the channel, not about
    /// OldUnreal calling the release final).
    pub stable: Build,
    /// A newer build being tried before it is approved for everyone, offered
    /// to players who ticked the testing box. `None` when there is none;
    /// those players then get [`Self::stable`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub testing: Option<Build>,
    /// Microsoft's Visual C++ runtime installer for 64-bit Windows. The 64-bit
    /// build needs that runtime and the patch archive does not ship it, so it
    /// is run when the 64-bit build is installed and the runtime is missing.
    /// The URL is **untrusted** like every other; the digest is what counts.
    /// `None` when none is published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vc_redist_amd64: Option<Artifact>,
    /// A zip of Microsoft's three Visual C++ runtime DLLs for 64-bit Windows
    /// (`msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`), put next
    /// to the game when the system folder holds Wine's built-in stand-ins of
    /// them, where the installer above would not help. Like the installer, the
    /// launcher unpacks only a zip whose digest it was built with: this entry
    /// says where to download it, never what to load. `None` when none is
    /// published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vc_runtime_files_amd64: Option<Artifact>,
    /// PG's help for the tab: a snapshot of the plain HTML of the website's
    /// `/launcher` page (headings, paragraphs, lists, tables, links). The
    /// launcher checks its digest and copies only plain elements into the
    /// tab, never running anything from it. `None` when none is published;
    /// manifests signed before it existed have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<Artifact>,
    /// PG's content index: the maps and server packages the launcher puts
    /// into the game's normal folders, one entry per file with its digest
    /// and download. Game-wide, not per build. The launcher checks the index
    /// against this digest before reading it. `None` when none is published;
    /// manifests signed before it existed have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Artifact>,
}

/// The unpatched game image (the GOTY CD image OldUnreal's own installers use).
///
/// It never changes, so only where it can be fetched from does: `urls` are
/// mirrors of the same bytes, tried in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseGame {
    /// HTTPS mirrors of the image, in the order to try them. **Untrusted** —
    /// integrity comes from [`Self::sha256`].
    pub urls: Vec<String>,
    /// SHA-256 digest of the image.
    pub sha256: Sha256Digest,
    /// Size of the image in bytes; a download of another length is aborted.
    pub size_bytes: u64,
}

/// One OldUnreal patch release, with the archive for each architecture it
/// ships for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// OldUnreal's release tag (e.g. `"v469e"`, `"v469f-rc7"`). Identifies the
    /// build an install is on; compared for equality only.
    pub tag: String,
    /// 64-bit Windows archive, when the release has one (469f and later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_amd64: Option<Artifact>,
    /// 32-bit Windows archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_x86: Option<Artifact>,
    /// PG's settings preset for this build: a zip of the game's settings
    /// files (and any texture or sound package they name that the game does
    /// not ship), written into a new install before its first start. One
    /// preset serves both architectures. `None` when there is none; a new
    /// install then starts with the game's own settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<Artifact>,
    /// The settings index of [`Self::preset`]: a JSON list of every setting
    /// the preset sets, with the text PG wrote for it, and which of them the
    /// launcher compares with the player's own files. Read only, never run;
    /// the launcher checks it against this digest before reading it. `None`
    /// when none is published; manifests signed before it existed have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_settings: Option<Artifact>,
    /// PG's list of every file a tree built from [`Self::windows_amd64`]
    /// holds, with its size and SHA-256: a JSON document the launcher
    /// compares a freshly built tree with before it is put in use, and an
    /// installed tree with on Verify. Read only, never run; checked against
    /// this digest before reading it. `None` when none is published;
    /// manifests signed before it existed have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_amd64_tree: Option<Artifact>,
    /// The same list for a tree built from [`Self::windows_x86`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_x86_tree: Option<Artifact>,
}

/// One downloadable archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// HTTPS URL to download from. **Untrusted** — integrity comes from
    /// [`Self::sha256`].
    pub url: String,
    /// SHA-256 digest of the archive; a download that does not produce this
    /// digest is rejected.
    pub sha256: Sha256Digest,
    /// Declared size in bytes; a download whose length differs is aborted.
    pub size_bytes: u64,
}

/// Architecture of a game build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arch {
    /// 64-bit Windows.
    WindowsAmd64,
    /// 32-bit Windows.
    WindowsX86,
}

/// The build [`Ut99Manifest::select_build`] chose for a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectedBuild<'a> {
    /// The release it belongs to.
    pub build: &'a Build,
    /// Which architecture's archive was chosen.
    pub arch: Arch,
    /// The archive to download.
    pub artifact: &'a Artifact,
}

impl Build {
    fn artifact(&self, arch: Arch) -> Option<&Artifact> {
        match arch {
            Arch::WindowsAmd64 => self.windows_amd64.as_ref(),
            Arch::WindowsX86 => self.windows_x86.as_ref(),
        }
    }

    /// PG's file list of a tree built from this release's archive for
    /// `arch` ([`Self::windows_amd64_tree`], [`Self::windows_x86_tree`]).
    #[must_use]
    pub fn tree(&self, arch: Arch) -> Option<&Artifact> {
        match arch {
            Arch::WindowsAmd64 => self.windows_amd64_tree.as_ref(),
            Arch::WindowsX86 => self.windows_x86_tree.as_ref(),
        }
    }
}

impl Ut99Manifest {
    /// The build of this manifest (stable or testing) whose tag is `tag`:
    /// what the manifest says about an installed build.
    #[must_use]
    pub fn build_by_tag(&self, tag: &str) -> Option<&Build> {
        [Some(&self.stable), self.testing.as_ref()]
            .into_iter()
            .flatten()
            .find(|build| build.tag == tag)
    }

    /// The patch archive of this manifest (stable or testing) whose release
    /// tag is `tag`, for `arch`, with the digest `sha256`: the exact patch an
    /// installed build was made from, when the manifest still offers it.
    #[must_use]
    pub fn patch_offered(&self, tag: &str, arch: Arch, sha256: &Sha256Digest) -> Option<&Artifact> {
        [Some(&self.stable), self.testing.as_ref()]
            .into_iter()
            .flatten()
            .filter(|build| build.tag == tag)
            .filter_map(|build| build.artifact(arch))
            .find(|artifact| artifact.sha256 == *sha256)
    }

    /// Choose the build to install.
    ///
    /// `testing` is the player's testing-channel choice; it selects
    /// [`Self::testing`] when one is published and [`Self::stable`] otherwise.
    /// `allow_64bit` is `true` when the machine can run 64-bit programs and the
    /// player has not asked for the 32-bit build: the 64-bit archive is then
    /// preferred, and the 32-bit one is the fallback when the release has no
    /// 64-bit archive.
    ///
    /// Returns `None` when the release has no archive this machine can run
    /// (a 64-bit-only release on a machine limited to 32-bit).
    #[must_use]
    pub fn select_build(&self, testing: bool, allow_64bit: bool) -> Option<SelectedBuild<'_>> {
        let build = self
            .testing
            .as_ref()
            .filter(|_| testing)
            .unwrap_or(&self.stable);
        let preference: &[Arch] = if allow_64bit {
            &[Arch::WindowsAmd64, Arch::WindowsX86]
        } else {
            &[Arch::WindowsX86]
        };
        preference.iter().find_map(|&arch| {
            build.artifact(arch).map(|artifact| SelectedBuild {
                build,
                arch,
                artifact,
            })
        })
    }

    /// Verify a signed UT99 manifest and return the parsed value.
    ///
    /// Same contract and order as [`crate::Manifest::load_and_verify`]: both
    /// `signatures` must verify against `trust_root` over the raw bytes before
    /// any JSON parsing, then schema version, freshness, minimum launcher and
    /// replay sequence. `trust_root` holds the UT99 keys, never the UT4 ones.
    /// `min_sequence` is the highest sequence previously accepted **from this
    /// manifest source**; pass `0` on first run.
    ///
    /// # Errors
    ///
    /// Every error of [`crate::Manifest::load_and_verify`] except
    /// [`Error::UnsafePakFilename`], plus:
    ///
    /// - [`Error::InsecureUrl`] if any download URL (a settings preset's and
    ///   its settings index's, the help's and the content index's included)
    ///   is not `https://`.
    /// - [`Error::NoArtifact`] if the base game has no mirror, or a build has
    ///   no archive for any architecture.
    /// - [`Error::AmbiguousBuild`] if stable and testing share a tag but not
    ///   everything the launcher looks up by that tag ([`Build::same_files`]).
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
            supported_schema_version: UT99_SCHEMA_VERSION,
            expires_at: manifest.expires_at,
            min_launcher_version: &manifest.min_launcher_version,
            sequence: manifest.sequence,
        }
        .check(now, current_launcher_version, min_sequence)?;
        manifest.check_downloads()?;
        manifest.check_tags()?;
        Ok(manifest)
    }

    /// Reject a manifest that names nothing to download, or names a download
    /// over plain HTTP. Behind the signature, like the pak-filename guard: a
    /// mistaken signing run must not leave players with an install that cannot
    /// be built.
    fn check_downloads(&self) -> Result<()> {
        if self.base_game.urls.is_empty() {
            return Err(Error::NoArtifact {
                what: "base_game".to_string(),
            });
        }
        for url in &self.base_game.urls {
            require_https("base_game", url)?;
        }
        let builds = [
            ("stable", Some(&self.stable)),
            ("testing", self.testing.as_ref()),
        ];
        for (name, build) in builds {
            let Some(build) = build else { continue };
            let artifacts = [
                ("windows_amd64", build.windows_amd64.as_ref()),
                ("windows_x86", build.windows_x86.as_ref()),
            ];
            if artifacts.iter().all(|(_, artifact)| artifact.is_none()) {
                return Err(Error::NoArtifact {
                    what: name.to_string(),
                });
            }
            for (arch, artifact) in artifacts {
                if let Some(artifact) = artifact {
                    require_https(&format!("{name}.{arch}"), &artifact.url)?;
                }
            }
            if let Some(preset) = &build.preset {
                require_https(&format!("{name}.preset"), &preset.url)?;
            }
            if let Some(index) = &build.preset_settings {
                require_https(&format!("{name}.preset_settings"), &index.url)?;
            }
            for (arch, tree) in [
                ("windows_amd64_tree", build.windows_amd64_tree.as_ref()),
                ("windows_x86_tree", build.windows_x86_tree.as_ref()),
            ] {
                if let Some(tree) = tree {
                    require_https(&format!("{name}.{arch}"), &tree.url)?;
                }
            }
        }
        if let Some(redist) = &self.vc_redist_amd64 {
            require_https("vc_redist_amd64", &redist.url)?;
        }
        if let Some(files) = &self.vc_runtime_files_amd64 {
            require_https("vc_runtime_files_amd64", &files.url)?;
        }
        if let Some(help) = &self.help {
            require_https("help", &help.url)?;
        }
        if let Some(content) = &self.content {
            require_https("content", &content.url)?;
        }
        Ok(())
    }
}

impl Ut99Manifest {
    /// Reject a manifest whose stable and testing builds share a tag but
    /// differ in what the launcher looks up by that tag
    /// ([`Self::build_by_tag`] finds stable first): an install of the
    /// testing build would be checked against stable's file list, or its
    /// settings against stable's preset.
    fn check_tags(&self) -> Result<()> {
        match &self.testing {
            Some(testing) if testing.tag == self.stable.tag && !self.stable.same_files(testing) => {
                Err(Error::AmbiguousBuild {
                    tag: testing.tag.clone(),
                })
            }
            _ => Ok(()),
        }
    }
}

impl Build {
    /// Whether `other` names the same files as this build for everything
    /// looked up by tag: each architecture's archive (digest and size; the
    /// URL may be another mirror), and its file list and the settings preset
    /// and settings index whole, each present in both or in neither.
    fn same_files(&self, other: &Self) -> bool {
        let archive = |a: Option<&Artifact>| a.map(|a| (a.sha256, a.size_bytes));
        [Arch::WindowsAmd64, Arch::WindowsX86]
            .into_iter()
            .all(|arch| {
                archive(self.artifact(arch)) == archive(other.artifact(arch))
                    && self.tree(arch) == other.tree(arch)
            })
            && self.preset == other.preset
            && self.preset_settings == other.preset_settings
    }
}

pub(crate) fn require_https(what: &str, url: &str) -> Result<()> {
    if url.starts_with("https://") {
        Ok(())
    } else {
        Err(Error::InsecureUrl {
            what: what.to_string(),
            url: url.to_string(),
        })
    }
}
