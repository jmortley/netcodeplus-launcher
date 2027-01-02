//! What the downloads ask for, and how the answers are read.
//!
//! As in the sign-in's `wire.rs`, every address is made here. The one address
//! that comes from outside is the storage link, and it is only used when it is
//! exactly the place this launcher would have asked for, with a signature
//! added.

use std::borrow::Cow;
use std::time::Duration;

use ncp_manifest::Sha256Digest;
use ncp_net::StrictMethod;
use serde::Serialize;

use super::super::wire::{self as access, ChannelToken, Reply, TOKEN_HEADER};

/// The three published files, by the inventory's address.
const MANIFEST_URL: &str = "https://ut4stats.com/api/test_channel/elim-s6/manifest.json";
/// Asked for one link: this, the digest and a slash.
const LINK_URL: &str = "https://ut4stats.com/api/season/download/";
/// Where the season's objects are: this, two digits and a slash, the digest.
const STORAGE_URL: &str =
    "https://c4b0226e4f0ae342a91b10def20394c1.r2.cloudflarestorage.com/ut4-elim-s6/objects/";

const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
/// An SLH-DSA signature is 40 KB of text.
const MAX_SIGNATURE: u64 = 64 * 1024;
const MAX_LINK_ANSWER: u64 = 16 * 1024;
/// Real links are about 500 characters.
const MAX_LINK: usize = 4096;
/// The longest a link may say it works.
const MAX_LIFETIME: u64 = 3600;

/// One of the published files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum File {
    Manifest,
    Minisig,
    SlhDsa,
}

/// The requests to ut4stats.
#[derive(Debug, Clone, Copy)]
pub(super) enum Ask<'a> {
    File(File, &'a ChannelToken),
    /// A link for the object with this digest.
    Link(&'a Sha256Digest, &'a ChannelToken),
}

impl<'a> Ask<'a> {
    pub(super) fn method(self) -> StrictMethod {
        match self {
            Ask::File(..) => StrictMethod::Get,
            Ask::Link(..) => StrictMethod::Post,
        }
    }

    pub(super) fn url(self) -> Cow<'static, str> {
        match self {
            Ask::File(File::Manifest, _) => MANIFEST_URL.into(),
            Ask::File(File::Minisig, _) => format!("{MANIFEST_URL}.minisig").into(),
            Ask::File(File::SlhDsa, _) => format!("{MANIFEST_URL}.slhdsa").into(),
            Ask::Link(digest, _) => format!("{LINK_URL}{digest}/").into(),
        }
    }

    pub(super) fn header(self) -> (&'static str, &'a str) {
        match self {
            Ask::File(_, token) | Ask::Link(_, token) => (TOKEN_HEADER, token.expose()),
        }
    }

    /// The longest answer that is read.
    pub(super) fn limit(self) -> u64 {
        match self {
            Ask::File(File::Manifest, _) => MAX_MANIFEST,
            Ask::File(..) => MAX_SIGNATURE,
            Ask::Link(..) => MAX_LINK_ANSWER,
        }
    }
}

/// Why there is no verified release, or no more of it than there is. The page
/// has its own words for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Notice {
    /// This build has no season keys, so it can't check a release.
    NoKeys,
    /// Nothing is published.
    Unpublished,
    /// Published without one of its signatures.
    Incomplete,
    /// The signatures or the contents are not what they have to be.
    Unverified,
    /// Published for a newer launcher.
    LauncherTooOld,
    /// The release's own end date is past.
    Expired,
    /// Older than one this launcher has accepted, or not the same under the
    /// same number.
    RolledBack,
    /// Another release was published since the player looked.
    Changed,
    /// Too many requests.
    RateLimited,
    /// No answer, or a passing problem.
    Unavailable,
    /// An answer that is not what the service should send.
    BadReply,
    /// The storage did not accept fresh links.
    Refused,
    /// A file of the release is not on the server.
    Missing,
    /// A file arrived complete and wrong, twice.
    Corrupt,
    /// Not enough room.
    NoSpace,
    /// The download folder can't be read or written.
    Disk,
    /// Another launcher uses the download folder.
    InUse,
    /// The record of the newest accepted release can't be read or written, so
    /// an old one could not be told from a new one.
    Record,
    /// The download folder is a link to somewhere else.
    Linked,
    /// The player gave up on the download or the installation.
    Cancelled,
    /// Neither game runs on this PC.
    Unsupported,
    /// The release has no game for this system.
    NoTarget,
    /// The archive is not what the signed list says.
    BadPackage,
    /// In the chosen folder is another one of the name the launcher uses.
    FolderTaken,
    /// The game can't be put into the chosen folder.
    FolderUnsuitable,
    /// The chosen folder is too deep.
    FolderTooLong,
    /// The chosen folder isn't there.
    FolderMissing,
    /// The launcher may not write into the chosen folder.
    FolderNoAccess,
    /// The chosen folder can't be read or written.
    FolderDisk,
    /// Another launcher works in the chosen folder.
    FolderInUse,
    /// The way to the chosen folder leads through a link that wasn't there.
    FolderLinked,
    /// The drive of the chosen folder doesn't let programs run.
    FolderNoPrograms,
    /// Files of the installed game are damaged, and its archive isn't here any
    /// more. What a repair would download is shown, and nothing was.
    BaseDamaged,
    /// The archive of the game was on this PC and isn't any more, or it is
    /// damaged. What is to be downloaded now is shown, and nothing was.
    ArchiveLost,
    /// Files that no patch put there are where the files of this one go.
    InTheWay,
    /// A game that runs can't be updated.
    CloseToUpdate,
    /// Files where the patch goes had been changed, and were moved.
    SetAside,
    /// The characters for Force Models couldn't be added to the settings.
    Roster,
    /// They are added once the game has taken over older settings.
    RosterLater,
    /// Every file of the installation is right.
    Intact,
    /// Installed. The one before had files that aren't the launcher's.
    Leftover,
    /// The installation isn't there any more.
    Gone,
    /// The installation is older than what is published.
    Outdated,
    /// The installation was not made or checked by this launcher.
    Unproven,
    /// Something is missing from the installation.
    Damaged,
    /// There are game PAKs that don't belong to the game.
    ExtraPaks,
    /// The game's own settings folder can't be used.
    Profile,
    /// The game runs already.
    Running,
    /// Started, but there may be no Vulkan on this PC.
    NoVulkan,
    /// Libraries the game needs are missing.
    Libraries,
    /// The system doesn't let the game's program run.
    GameForbidden,
    /// The game ended at once.
    GameEnded,
    /// The game could not be started.
    GameFailed,
    /// The choice of a renderer could not be written, so it is the one before.
    RendererUnsaved,
    /// One of the two games runs, and its settings are about to be read or
    /// written.
    GamesRunning,
    /// The settings are not as they were shown. Nothing was written, and they
    /// are shown as they are now.
    ImportChanged,
}

impl Notice {
    /// Whether the release that was shown can't be used any more.
    pub(super) fn ends_release(self) -> bool {
        matches!(
            self,
            Self::NoKeys
                | Self::Unpublished
                | Self::Incomplete
                | Self::Unverified
                | Self::LauncherTooOld
                | Self::Expired
                | Self::RolledBack
        )
    }
}

/// A problem that may pass by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Trouble {
    pub notice: Notice,
    /// How long the server asked to be left alone, if it did.
    pub wait: Option<Duration>,
}

impl From<access::Trouble> for Trouble {
    fn from(trouble: access::Trouble) -> Self {
        Self {
            notice: match trouble.notice {
                access::Notice::RateLimited => Notice::RateLimited,
                access::Notice::BadReply => Notice::BadReply,
                _ => Notice::Unavailable,
            },
            wait: trouble.wait,
        }
    }
}

/// Why ut4stats did not give what was asked for.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Denied {
    /// The session is over.
    Refused,
    /// It isn't there.
    Missing,
    Trouble(Trouble),
}

fn denied(reply: &Reply) -> Denied {
    match reply {
        Some(answer) if answer.status == 401 => Denied::Refused,
        Some(answer) if answer.status == 404 => Denied::Missing,
        _ => Denied::Trouble(access::trouble(reply).into()),
    }
}

/// The bytes of a published file, exactly as they came.
pub(super) fn read_file(reply: Reply) -> Result<Vec<u8>, Denied> {
    match reply {
        Some(answer) if answer.status == 200 => Ok(answer.body),
        reply => Err(denied(&reply)),
    }
}

/// An address that lets anybody who has it download one object. It is kept in
/// memory, for the one download it was made for.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Link(String);

impl Link {
    /// `url`, if it is the object's own place with a signature added.
    fn parse(url: &str, digest: &Sha256Digest) -> Option<Self> {
        let name = digest.to_string();
        let query = url
            .strip_prefix(STORAGE_URL)?
            .strip_prefix(&name[..2])?
            .strip_prefix('/')?
            .strip_prefix(&name)?
            .strip_prefix('?')?;
        // Everything a signing library leaves in a query. A `#` would hide the
        // rest from the server, and anything else would be sent changed.
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~%=&".contains(&b);
        let signed = query.split('&').any(|part| {
            part.strip_prefix("X-Amz-Signature=")
                .is_some_and(|signature| !signature.is_empty())
        });
        (url.len() <= MAX_LINK && signed && query.bytes().all(plain)).then(|| Self(url.into()))
    }

    /// The address itself, for the one request.
    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

// Never the value.
impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Link(hidden)")
    }
}

/// A link, and how long the server says it works.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Offer {
    pub link: Link,
    pub lifetime: Duration,
}

/// Read the answer to [`Ask::Link`]. The digest and size must be the ones that
/// were signed.
pub(super) fn read_link(reply: &Reply, digest: &Sha256Digest, size: u64) -> Result<Offer, Denied> {
    let answer = match reply {
        Some(answer) if answer.status == 200 => answer,
        _ => return Err(denied(reply)),
    };
    let body = access::json(answer);
    let offer = || {
        let lifetime = body["expires_in"].as_u64()?;
        let same = body["sha256"].as_str()? == digest.to_string()
            && body["size_bytes"].as_u64()? == size
            && (1..=MAX_LIFETIME).contains(&lifetime);
        Some(Offer {
            link: Link::parse(body["url"].as_str()?, digest).filter(|_| same)?,
            lifetime: Duration::from_secs(lifetime),
        })
    };
    offer().ok_or_else(|| denied(reply))
}
