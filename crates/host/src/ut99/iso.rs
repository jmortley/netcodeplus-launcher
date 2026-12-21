//! Reading the game's files out of the original CD image (`UT_GOTY_CD1.ISO`).
//!
//! The install copies the game's data folders (`Maps`, `Music`, `Sounds`,
//! `Textures`, `System`, `Help`, `Web`) straight off the first GOTY CD. On
//! that disc they are ordinary files in ordinary directories. The volume
//! descriptors and directory records are parsed by `hadris-iso`; this module
//! decides which tree to walk, turns the records into a list of safe relative
//! paths, and copies the selected files itself:
//!
//! - The Joliet tree when the image has one, which is what gives the files
//!   their real names (`System/BotPack.u`, `Maps/CTF-Face.unr.uz`). Without
//!   it the primary tree is used and the names are the disc's 8.3 upper-case
//!   ones.
//! - File data is copied with `Seek` + `Read` through a fixed buffer, by the
//!   offset and length the directory record gives; neither the image nor a
//!   whole file is ever held in memory.
//!
//! Files split into several extents and files with extended attribute records
//! are refused with [`IsoError::Unsupported`] rather than read wrong; the
//! library itself refuses interleaved files. Rock Ridge names are ignored.
//!
//! # Safety
//!
//! The image is SHA-256-verified before this module sees it, but its layout is
//! still treated as hostile, in the same spirit as [`crate::zip_safety`], and
//! none of that is left to the library: every name is checked before it can
//! become a path, every extent must lie inside the image, and the directory
//! walk is bounded in depth and reads each directory once, so a crafted image
//! can neither write outside the destination nor send the walk round in
//! circles.

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hadris_iso::directory::DirectoryRef;
use hadris_iso::file::EntryType;
use hadris_iso::read::{DirEntry, IsoImage as Disc};
use thiserror::Error;

use crate::zip_safety::joined_is_within;

/// Size of a logical block. `hadris-iso` refuses images with any other.
const BLOCK: u64 = 2048;

/// Deepest directory nesting accepted below the root. ISO 9660 itself allows
/// eight levels; the GOTY CD uses four.
const MAX_DEPTH: usize = 8;

/// Largest directory accepted. The library reads a directory into memory in
/// one piece, so this bounds what a crafted record can make it allocate. The
/// GOTY CD's largest directory is a few blocks.
const MAX_DIRECTORY: usize = 1 << 20;

/// Copy buffer for [`IsoImage::extract`].
const COPY_BUFFER: usize = 64 * 1024;

/// How often [`IsoImage::extract`] reports progress, matching
/// [`crate::extract`].
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Why an image could not be read or extracted.
#[derive(Debug, Error)]
pub enum IsoError {
    /// Reading the image or writing an extracted file failed.
    #[error("{action} {}: {source}", path.display())]
    Io {
        /// The step that failed.
        action: &'static str,
        /// The file it failed on.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },

    /// The file has no usable ISO 9660 volume descriptor set.
    #[error("not an ISO 9660 image: {source}")]
    NotIso {
        /// What `hadris-iso` found wrong with it.
        #[source]
        source: hadris_iso::Error,
    },

    /// `hadris-iso` could not parse a directory of the image.
    #[error("unreadable directory {entry:?} in the image: {source}")]
    Directory {
        /// Path of the directory within the image (empty for the root).
        entry: String,
        /// What `hadris-iso` found wrong with it.
        #[source]
        source: hadris_iso::Error,
    },

    /// The image uses a part of the format this reader does not implement.
    #[error("{entry:?} in the image uses {feature}, which is not supported")]
    Unsupported {
        /// Path of the entry within the image.
        entry: String,
        /// The feature it uses.
        feature: &'static str,
    },

    /// A name in the image that is not a single plain path component, so it
    /// could not be written safely under the destination.
    #[error("unsafe name in the image: {entry:?}")]
    UnsafeName {
        /// Path of the entry within the image, the offending name last.
        entry: String,
    },

    /// An entry whose data would run past the end of the image.
    #[error("{entry:?} points past the end of the image")]
    ExtentOutOfRange {
        /// Path of the entry within the image.
        entry: String,
    },

    /// Directory structure that no valid image has: a directory read twice,
    /// nesting past the limit, a directory too large to be real.
    #[error("malformed image at {entry:?}: {reason}")]
    Malformed {
        /// Path of the directory within the image (empty for the root).
        entry: String,
        /// What is wrong with it.
        reason: &'static str,
    },
}

/// One file in the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoEntry {
    path: String,
    size: u64,
    offset: u64,
}

impl IsoEntry {
    /// The file's path relative to the image root, components joined with
    /// `/` (e.g. `Maps/CTF-Face.unr.uz`). Every component has passed the name
    /// check, so none is empty, `.` or `..`, or holds a separator.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The file's size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether the file lies under the top-level directory `dir`, compared
    /// ASCII case-insensitively.
    fn is_under(&self, dir: &str) -> bool {
        self.path
            .split_once('/')
            .is_some_and(|(top, _)| top.eq_ignore_ascii_case(dir))
    }
}

/// What [`IsoImage::extract`] wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractSummary {
    /// Files written.
    pub files: u64,
    /// Bytes written, over all files.
    pub bytes: u64,
}

/// An open ISO 9660 image and the list of files in it.
#[derive(Debug)]
pub struct IsoImage {
    file: File,
    path: PathBuf,
    entries: Vec<IsoEntry>,
}

impl IsoImage {
    /// Open the image at `path` and read its directory tree. Uses the Joliet
    /// tree when the image has one, else the primary one.
    ///
    /// # Errors
    ///
    /// [`IsoError::Io`] if the file cannot be opened or read,
    /// [`IsoError::NotIso`] if `hadris-iso` finds no usable volume descriptor
    /// set, and the other variants for a tree this reader will not trust or
    /// cannot read.
    pub fn open(path: &Path) -> Result<Self, IsoError> {
        let file = File::open(path).map_err(io_error("open ISO image", path))?;
        Self::from_file(file, path)
    }

    /// [`Self::open`] on an image already open as `file`, found at `path`
    /// (for messages): one whose digest was checked through that handle.
    ///
    /// # Errors
    ///
    /// As [`Self::open`].
    pub fn from_file(file: File, path: &Path) -> Result<Self, IsoError> {
        let len = file
            .metadata()
            .map_err(io_error("read ISO image metadata", path))?
            .len();
        let entries = read_tree(&file, path, len)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            entries,
        })
    }

    /// Every file in the image, in directory order. Directories are not
    /// listed; they are implied by the paths.
    #[must_use]
    pub fn entries(&self) -> &[IsoEntry] {
        &self.entries
    }

    /// Copy every file under the top-level directories named in
    /// `top_level_dirs` (compared ASCII case-insensitively) into `dest`,
    /// keeping the image's directory layout and creating directories as
    /// needed. Existing files are overwritten. A name that matches nothing
    /// copies nothing; check the returned counts.
    ///
    /// `on_progress(done, total)` is called with bytes written so far and the
    /// total to write: once at the start, throttled while copying, and once
    /// at the end with `done == total`.
    ///
    /// # Errors
    ///
    /// [`IsoError::Io`] if reading the image or writing a file fails, and
    /// [`IsoError::UnsafeName`] if a path would leave `dest` (which the
    /// checks in [`IsoImage::open`] already rule out). Whatever was written
    /// before the error is left for the caller to clean up.
    pub fn extract(
        &mut self,
        top_level_dirs: &[&str],
        dest: &Path,
        mut on_progress: impl FnMut(u64, u64),
    ) -> Result<ExtractSummary, IsoError> {
        let selected = |entry: &&IsoEntry| top_level_dirs.iter().any(|dir| entry.is_under(dir));
        let total = self
            .entries
            .iter()
            .filter(selected)
            .map(IsoEntry::size)
            .sum();

        fs::create_dir_all(dest).map_err(io_error("create directory", dest))?;
        let mut summary = ExtractSummary::default();
        let mut buffer = vec![0u8; COPY_BUFFER];
        let mut last = Instant::now();
        on_progress(0, total);

        for entry in self.entries.iter().filter(selected) {
            let Some(out_path) = joined_is_within(dest, &entry.path) else {
                return Err(IsoError::UnsafeName {
                    entry: entry.path.clone(),
                });
            };
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(io_error("create directory", parent))?;
            }
            let mut out = File::create(&out_path).map_err(io_error("create file", &out_path))?;
            self.file
                .seek(SeekFrom::Start(entry.offset))
                .map_err(io_error("seek in ISO image", &self.path))?;

            let mut left = entry.size;
            while left > 0 {
                let n = buffer
                    .len()
                    .min(usize::try_from(left).unwrap_or(usize::MAX));
                self.file
                    .read_exact(&mut buffer[..n])
                    .map_err(io_error("read ISO image", &self.path))?;
                out.write_all(&buffer[..n])
                    .map_err(io_error("write file", &out_path))?;
                left -= n as u64;
                summary.bytes += n as u64;
                if last.elapsed() >= PROGRESS_INTERVAL {
                    on_progress(summary.bytes, total);
                    last = Instant::now();
                }
            }
            summary.files += 1;
        }
        on_progress(summary.bytes, total);
        Ok(summary)
    }
}

/// Read the directory tree of the image `file` (at `image`, `len` bytes
/// long): the Joliet tree when there is one, else the primary tree.
fn read_tree(file: &File, image: &Path, len: u64) -> Result<Vec<IsoEntry>, IsoError> {
    let failure = Cell::new(None);
    let disc = Disc::open(Source {
        file,
        failure: &failure,
    })
    .map_err(|source| match failure.take() {
        Some(error) => io_error("read ISO image", image)(error),
        None => IsoError::NotIso { source },
    })?;

    let roots = disc.root_dirs();
    let joliet = roots
        .iter()
        .find(|root| matches!(root.entry_type(), EntryType::Joliet { .. }));
    let Some(root) = joliet.or_else(|| roots.iter().next()) else {
        return Err(IsoError::Malformed {
            entry: String::new(),
            reason: "the image has no directory tree",
        });
    };
    let mut walk = Walk {
        disc: &disc,
        failure: &failure,
        image,
        len,
        joliet: joliet.is_some(),
        seen: HashSet::new(),
        entries: Vec::new(),
    };
    walk.directory(root.dir_ref(), &mut Vec::new())?;
    Ok(walk.entries)
}

/// The image file as `hadris-iso` reads it.
///
/// The library's I/O errors carry only a kind, so the `io::Error` behind a
/// failed read or seek is kept in `failure`. A library error with a failure
/// recorded is reported as [`IsoError::Io`]; one without is the library's
/// verdict on the image's contents (a short file reads as end of input, not
/// as a failure).
struct Source<'a> {
    file: &'a File,
    failure: &'a Cell<Option<io::Error>>,
}

impl Source<'_> {
    /// Record `error` and turn it into the library's error type. An
    /// interrupted call is passed on as such, which the library retries.
    fn fail(&self, error: io::Error) -> hadris_iso::Error {
        if error.kind() == io::ErrorKind::Interrupted {
            return hadris_iso::Error::from_kind(hadris_iso::ErrorKind::Interrupted);
        }
        self.failure.set(Some(error));
        hadris_iso::Error::from_kind(hadris_iso::ErrorKind::Other)
    }
}

impl hadris_iso::Read for Source<'_> {
    type Error = hadris_iso::ErrorKind;

    fn read(&mut self, buf: &mut [u8]) -> hadris_iso::IoResult<usize> {
        self.file.read(buf).map_err(|error| self.fail(error))
    }
}

impl hadris_iso::Seek for Source<'_> {
    type Error = hadris_iso::ErrorKind;

    fn seek(&mut self, pos: hadris_iso::SeekFrom) -> hadris_iso::IoResult<u64> {
        let pos = match pos {
            hadris_iso::SeekFrom::Start(offset) => SeekFrom::Start(offset),
            hadris_iso::SeekFrom::End(offset) => SeekFrom::End(offset),
            hadris_iso::SeekFrom::Current(offset) => SeekFrom::Current(offset),
        };
        self.file.seek(pos).map_err(|error| self.fail(error))
    }
}

/// State of the directory walk in [`read_tree`].
struct Walk<'a, 'f> {
    disc: &'a Disc<Source<'f>>,
    failure: &'f Cell<Option<io::Error>>,
    image: &'a Path,
    len: u64,
    joliet: bool,
    /// Extents of every directory read so far. A directory reached twice
    /// means a loop or a shared subtree, neither of which a valid image has.
    seen: HashSet<usize>,
    entries: Vec<IsoEntry>,
}

impl Walk<'_, '_> {
    /// Read the directory `dir`, whose path is `path`, adding its files to
    /// the list and descending into its subdirectories.
    fn directory(&mut self, dir: DirectoryRef, path: &mut Vec<String>) -> Result<(), IsoError> {
        let here = path.join("/");
        if path.len() > MAX_DEPTH {
            return Err(IsoError::Malformed {
                entry: here,
                reason: "directories are nested more than 8 deep",
            });
        }
        if dir.size > MAX_DIRECTORY {
            return Err(IsoError::Malformed {
                entry: here,
                reason: "a directory is larger than 1 MiB",
            });
        }
        self.check_extent(dir.extent.0 as u64, dir.size as u64, &here)?;
        if !self.seen.insert(dir.extent.0) {
            return Err(IsoError::Malformed {
                entry: here,
                reason: "a directory points back at one already read",
            });
        }

        let records = self
            .disc
            .open_dir(dir)
            .read_entries()
            .map_err(|source| self.library_error(source, &here))?;
        for record in records.iter().filter(|record| !record.is_special()) {
            self.record(record, path, &here)?;
        }
        Ok(())
    }

    /// Handle one record of the directory at `path` (`here` joined).
    fn record(
        &mut self,
        record: &DirEntry,
        path: &mut Vec<String>,
        here: &str,
    ) -> Result<(), IsoError> {
        let is_dir = record.is_directory();
        let child = |name: &str| {
            if here.is_empty() {
                name.to_owned()
            } else {
                format!("{here}/{name}")
            }
        };
        let name = match decode_name(record.name(), self.joliet, is_dir) {
            Some(name) if is_safe_component(&name) => name,
            Some(name) => {
                return Err(IsoError::UnsafeName {
                    entry: child(&name),
                })
            }
            None => {
                return Err(IsoError::UnsafeName {
                    entry: child(&format!("{:02x?}", record.name())),
                })
            }
        };
        let entry = child(&name);
        if record.is_multi_extent() {
            return Err(IsoError::Unsupported {
                entry,
                feature: "a file split over several extents",
            });
        }
        if record.extended_attr_len().is_some() {
            return Err(IsoError::Unsupported {
                entry,
                feature: "extended attribute records",
            });
        }

        if is_dir {
            let dir = record
                .as_dir_ref(self.disc)
                .map_err(|source| self.library_error(source, &entry))?;
            path.push(name);
            self.directory(dir, path)?;
            path.pop();
        } else {
            let header = record.header();
            let size = u64::from(header.data_len.read());
            let offset = self.check_extent(u64::from(header.extent.read()), size, &entry)?;
            self.entries.push(IsoEntry {
                path: entry,
                size,
                offset,
            });
        }
        Ok(())
    }

    /// Byte offset of block `extent`, once `size` bytes from there are known
    /// to lie inside the image.
    fn check_extent(&self, extent: u64, size: u64, entry: &str) -> Result<u64, IsoError> {
        let offset = extent * BLOCK;
        if offset + size > self.len {
            return Err(IsoError::ExtentOutOfRange {
                entry: entry.to_owned(),
            });
        }
        Ok(offset)
    }

    /// [`IsoError::Io`] if reading the image failed under the library, else
    /// [`IsoError::Directory`] for what it found wrong at `entry`.
    fn library_error(&self, source: hadris_iso::Error, entry: &str) -> IsoError {
        match self.failure.take() {
            Some(error) => io_error("read ISO image", self.image)(error),
            None => IsoError::Directory {
                entry: entry.to_owned(),
                source,
            },
        }
    }
}

/// Decode a record's name: UCS-2 big-endian for Joliet, else one character
/// per byte. A file name loses its `;1` version suffix and then a trailing
/// `.` (which ISO 9660 writes for a name without an extension). `None` for a
/// Joliet name that is not valid UCS-2.
///
/// The library's own Joliet decoding replaces invalid code units instead of
/// failing, which would let two different names decode to the same path.
fn decode_name(raw: &[u8], joliet: bool, is_dir: bool) -> Option<String> {
    let name: String = if joliet {
        if !raw.len().is_multiple_of(2) {
            return None;
        }
        let units = raw
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]));
        char::decode_utf16(units).collect::<Result<_, _>>().ok()?
    } else {
        raw.iter().copied().map(char::from).collect()
    };
    if is_dir {
        return Some(name);
    }
    let stem = match name.rsplit_once(';') {
        Some((stem, version))
            if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) =>
        {
            stem
        }
        _ => &name,
    };
    Some(stem.strip_suffix('.').unwrap_or(stem).to_owned())
}

/// Whether `name` is safe as one path component under the destination: not
/// empty, `.` or `..`, and free of separators, drive colons and control
/// characters.
fn is_safe_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

/// Map an `io::Error` to [`IsoError::Io`] for `action` on `path`.
fn io_error<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> IsoError + 'a {
    move |source| IsoError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// [`BLOCK`] as a buffer length.
    const BLOCK_LEN: usize = 2048;
    /// Record flag: the record is a directory.
    const FLAG_DIRECTORY: u8 = 0x02;
    /// Record flag: the file continues in the next record.
    const FLAG_MULTI_EXTENT: u8 = 0x80;

    /// A file or directory in a synthetic image, with its real-case name.
    enum Node {
        File(String, Vec<u8>),
        Dir(String, Vec<Node>),
    }

    fn file(name: &str, data: &[u8]) -> Node {
        Node::File(name.to_owned(), data.to_vec())
    }

    fn dir(name: &str, children: Vec<Node>) -> Node {
        Node::Dir(name.to_owned(), children)
    }

    /// The tree most tests use: two top-level directories, one with a
    /// subdirectory, and a file at the root.
    fn sample_tree() -> Vec<Node> {
        vec![
            dir(
                "Maps",
                vec![
                    file("CTF-Face.unr", b"face map bytes"),
                    dir("Extra", vec![file("DM-Deck16][.unr", &[7u8; 3000])]),
                ],
            ),
            dir("Help", vec![file("ReadMe.txt", b"read me")]),
            file("Setup.exe", b"MZ"),
        ]
    }

    /// A directory record with both halves of its both-endian fields filled.
    fn record(name: &[u8], extent: u32, size: u32, flags: u8) -> Vec<u8> {
        let len = 33 + name.len() + (name.len() + 1) % 2;
        let mut r = vec![0u8; len];
        r[0] = u8::try_from(len).unwrap();
        r[2..6].copy_from_slice(&extent.to_le_bytes());
        r[6..10].copy_from_slice(&extent.to_be_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[14..18].copy_from_slice(&size.to_be_bytes());
        r[25] = flags;
        r[28..30].copy_from_slice(&1u16.to_le_bytes());
        r[30..32].copy_from_slice(&1u16.to_be_bytes());
        r[32] = u8::try_from(name.len()).unwrap();
        r[33..33 + name.len()].copy_from_slice(name);
        r
    }

    /// A record name as the primary (upper case) or Joliet (UCS-2) tree
    /// writes it, with a `;1` version on files.
    fn encode_name(name: &str, joliet: bool, is_file: bool) -> Vec<u8> {
        let mut name = if joliet {
            name.to_owned()
        } else {
            name.to_ascii_uppercase()
        };
        if is_file {
            name.push_str(";1");
        }
        if joliet {
            name.encode_utf16().flat_map(u16::to_be_bytes).collect()
        } else {
            name.into_bytes()
        }
    }

    /// Builds an image block by block.
    struct Builder {
        image: Vec<u8>,
    }

    impl Builder {
        fn alloc(&mut self, blocks: usize) -> u32 {
            let at = self.image.len() / BLOCK_LEN;
            self.image.resize(self.image.len() + blocks * BLOCK_LEN, 0);
            u32::try_from(at).unwrap()
        }

        /// Lay out the directory holding `nodes` and everything under it,
        /// packing its records so none crosses a block. Returns its extent
        /// and size.
        fn directory(&mut self, nodes: &[Node], parent: Option<u32>, joliet: bool) -> (u32, u32) {
            let names: Vec<Vec<u8>> = nodes
                .iter()
                .map(|node| match node {
                    Node::File(name, _) => encode_name(name, joliet, true),
                    Node::Dir(name, _) => encode_name(name, joliet, false),
                })
                .collect();
            let lens = [&[0u8][..], &[1u8][..]]
                .into_iter()
                .chain(names.iter().map(Vec::as_slice))
                .map(|name| record(name, 0, 0, 0).len());
            let mut blocks = 1;
            let mut used = 0;
            for len in lens {
                if used + len > BLOCK_LEN {
                    blocks += 1;
                    used = 0;
                }
                used += len;
            }
            let extent = self.alloc(blocks);
            let size = u32::try_from(blocks * BLOCK_LEN).unwrap();
            let parent = parent.unwrap_or(extent);

            let mut records = vec![
                record(&[0], extent, size, FLAG_DIRECTORY),
                record(&[1], parent, BLOCK_LEN as u32, FLAG_DIRECTORY),
            ];
            for (node, name) in nodes.iter().zip(&names) {
                records.push(match node {
                    Node::File(_, data) => {
                        let at = self.alloc(data.len().div_ceil(BLOCK_LEN));
                        let start = at as usize * BLOCK_LEN;
                        self.image[start..start + data.len()].copy_from_slice(data);
                        record(name, at, u32::try_from(data.len()).unwrap(), 0)
                    }
                    Node::Dir(_, children) => {
                        let (at, len) = self.directory(children, Some(extent), joliet);
                        record(name, at, len, FLAG_DIRECTORY)
                    }
                });
            }

            let mut pos = extent as usize * BLOCK_LEN;
            let mut block_end = pos + BLOCK_LEN;
            for r in records {
                if pos + r.len() > block_end {
                    pos = block_end;
                    block_end += BLOCK_LEN;
                }
                self.image[pos..pos + r.len()].copy_from_slice(&r);
                pos += r.len();
            }
            (extent, size)
        }
    }

    /// A volume descriptor of `kind` whose root directory is `root`, in an
    /// image of `blocks` blocks. Every both-endian field has both halves
    /// filled; `hadris-iso` refuses a primary descriptor whose halves differ.
    fn descriptor(
        kind: u8,
        root: Option<(u32, u32)>,
        escape: Option<&[u8]>,
        blocks: u32,
    ) -> Vec<u8> {
        let mut d = vec![0u8; BLOCK_LEN];
        d[0] = kind;
        d[1..6].copy_from_slice(b"CD001");
        d[6] = 1;
        if let Some(escape) = escape {
            d[88..88 + escape.len()].copy_from_slice(escape);
        }
        if let Some((extent, size)) = root {
            d[80..84].copy_from_slice(&blocks.to_le_bytes());
            d[84..88].copy_from_slice(&blocks.to_be_bytes());
            // Volume set size and volume sequence number: disc 1 of 1.
            for at in [120, 124] {
                d[at..at + 2].copy_from_slice(&1u16.to_le_bytes());
                d[at + 2..at + 4].copy_from_slice(&1u16.to_be_bytes());
            }
            d[128..130].copy_from_slice(&2048u16.to_le_bytes());
            d[130..132].copy_from_slice(&2048u16.to_be_bytes());
            // Path table size stays zero: nothing here reads the path table.
            d[156..190].copy_from_slice(&record(&[0], extent, size, FLAG_DIRECTORY));
        }
        d
    }

    /// An image of `tree` with a primary descriptor and, when `joliet`, a
    /// Joliet descriptor over a second copy of the tree.
    fn build_image(tree: &[Node], joliet: bool) -> Vec<u8> {
        let mut b = Builder {
            image: vec![0u8; 20 * BLOCK_LEN],
        };
        let primary = b.directory(tree, None, false);
        let joliet = joliet.then(|| b.directory(tree, None, true));
        let blocks = u32::try_from(b.image.len() / BLOCK_LEN).unwrap();
        let mut descriptors = vec![descriptor(1, Some(primary), None, blocks)];
        if let Some(root) = joliet {
            descriptors.push(descriptor(2, Some(root), Some(b"%/E"), blocks));
        }
        descriptors.push(descriptor(255, None, None, blocks));
        for (i, d) in descriptors.iter().enumerate() {
            let at = (16 + i) * BLOCK_LEN;
            b.image[at..at + BLOCK_LEN].copy_from_slice(d);
        }
        b.image
    }

    /// Overwrite the flags and extent (both halves) of the record named
    /// `name` (as encoded in the image) at every place it occurs.
    fn patch_record(image: &mut [u8], name: &[u8], extent: Option<u32>, flags: Option<u8>) {
        let mut needle = vec![u8::try_from(name.len()).unwrap()];
        needle.extend_from_slice(name);
        let hits: Vec<usize> = image
            .windows(needle.len())
            .enumerate()
            .filter(|(_, w)| *w == needle.as_slice())
            .map(|(i, _)| i - 32)
            .collect();
        assert!(!hits.is_empty(), "no record named {name:?}");
        for start in hits {
            if let Some(extent) = extent {
                image[start + 2..start + 6].copy_from_slice(&extent.to_le_bytes());
                image[start + 6..start + 10].copy_from_slice(&extent.to_be_bytes());
            }
            if let Some(flags) = flags {
                image[start + 25] = flags;
            }
        }
    }

    fn write_image(tmp: &TempDir, image: &[u8]) -> PathBuf {
        let path = tmp.path().join("image.iso");
        fs::write(&path, image).unwrap();
        path
    }

    fn open(image: &[u8]) -> (TempDir, Result<IsoImage, IsoError>) {
        let tmp = TempDir::new().unwrap();
        let path = write_image(&tmp, image);
        let result = IsoImage::open(&path);
        (tmp, result)
    }

    fn paths(iso: &IsoImage) -> Vec<(&str, u64)> {
        iso.entries().iter().map(|e| (e.path(), e.size())).collect()
    }

    #[test]
    fn lists_files_of_the_primary_tree_without_versions() {
        let (_tmp, iso) = open(&build_image(&sample_tree(), false));
        assert_eq!(
            paths(&iso.unwrap()),
            [
                ("MAPS/CTF-FACE.UNR", 14),
                ("MAPS/EXTRA/DM-DECK16][.UNR", 3000),
                ("HELP/README.TXT", 7),
                ("SETUP.EXE", 2),
            ]
        );
    }

    #[test]
    fn prefers_the_joliet_tree_and_its_real_case_names() {
        let (_tmp, iso) = open(&build_image(&sample_tree(), true));
        assert_eq!(
            paths(&iso.unwrap()),
            [
                ("Maps/CTF-Face.unr", 14),
                ("Maps/Extra/DM-Deck16][.unr", 3000),
                ("Help/ReadMe.txt", 7),
                ("Setup.exe", 2),
            ]
        );
    }

    #[test]
    fn strips_a_trailing_dot_from_a_primary_file_name() {
        let (_tmp, iso) = open(&build_image(&[file("Readme.", b"x")], false));
        assert_eq!(paths(&iso.unwrap()), [("README", 1)]);
    }

    #[test]
    fn reads_a_directory_that_spans_several_blocks() {
        let many: Vec<Node> = (0..100u8)
            .map(|i| file(&format!("File{i:03}.txt"), &[i]))
            .collect();
        let (_tmp, iso) = open(&build_image(&[dir("Many", many)], true));
        let iso = iso.unwrap();
        assert_eq!(iso.entries().len(), 100);
        assert_eq!(iso.entries()[99].path(), "Many/File099.txt");

        let tmp = TempDir::new().unwrap();
        let mut iso = iso;
        iso.extract(&["many"], tmp.path(), |_, _| {}).unwrap();
        assert_eq!(fs::read(tmp.path().join("Many/File042.txt")).unwrap(), [42]);
    }

    #[test]
    fn extracts_selected_directories_byte_for_byte() {
        let (tmp, iso) = open(&build_image(&sample_tree(), true));
        let mut iso = iso.unwrap();
        let dest = tmp.path().join("out");
        let mut calls = Vec::new();
        let summary = iso
            .extract(&["MAPS"], &dest, |done, total| calls.push((done, total)))
            .unwrap();

        assert_eq!(
            summary,
            ExtractSummary {
                files: 2,
                bytes: 3014
            }
        );
        assert_eq!(
            fs::read(dest.join("Maps/CTF-Face.unr")).unwrap(),
            b"face map bytes"
        );
        assert_eq!(
            fs::read(dest.join("Maps/Extra/DM-Deck16][.unr")).unwrap(),
            [7u8; 3000]
        );
        assert_eq!(calls.first(), Some(&(0, 3014)));
        assert_eq!(calls.last(), Some(&(3014, 3014)));
    }

    #[test]
    fn directories_not_selected_are_not_written() {
        let (tmp, iso) = open(&build_image(&sample_tree(), false));
        let dest = tmp.path().join("out");
        let summary = iso
            .unwrap()
            .extract(&["help", "Textures"], &dest, |_, _| {})
            .unwrap();

        assert_eq!(summary, ExtractSummary { files: 1, bytes: 7 });
        assert_eq!(fs::read(dest.join("HELP/README.TXT")).unwrap(), b"read me");
        assert!(!dest.join("MAPS").exists());
        assert!(!dest.join("SETUP.EXE").exists());
    }

    #[test]
    fn rejects_a_parent_directory_name() {
        let tree = [dir("..", vec![file("Evil.txt", b"x")])];
        let (_tmp, iso) = open(&build_image(&tree, false));
        assert!(matches!(iso, Err(IsoError::UnsafeName { entry }) if entry == ".."));
    }

    #[test]
    fn rejects_names_with_separators_or_control_characters() {
        for bad in ["a\\b", "c:x", "new\nline"] {
            let (_tmp, iso) = open(&build_image(&[dir(bad, vec![])], true));
            assert!(
                matches!(iso, Err(IsoError::UnsafeName { .. })),
                "should reject {bad:?}"
            );
        }
    }

    #[test]
    fn rejects_an_extent_past_the_end_of_the_image() {
        let mut image = build_image(&sample_tree(), false);
        patch_record(&mut image, b"README.TXT;1", Some(100_000), None);
        let (_tmp, iso) = open(&image);
        assert!(matches!(
            iso,
            Err(IsoError::ExtentOutOfRange { entry }) if entry == "HELP/README.TXT"
        ));
    }

    #[test]
    fn rejects_a_directory_that_loops_back_to_an_ancestor() {
        let mut image = build_image(&sample_tree(), false);
        // Point MAPS/EXTRA at MAPS itself.
        let maps = image
            .windows(5)
            .position(|w| w == b"\x04MAPS")
            .map(|at| u32::from_le_bytes(image[at - 30..at - 26].try_into().unwrap()))
            .unwrap();
        patch_record(&mut image, b"EXTRA", Some(maps), None);
        let (_tmp, iso) = open(&image);
        assert!(matches!(
            iso,
            Err(IsoError::Malformed { entry, reason })
                if entry == "MAPS/EXTRA" && reason.contains("points back")
        ));
    }

    #[test]
    fn rejects_a_multi_extent_file() {
        // Two records with one name, the first flagged as continued: one file
        // in two extents.
        let tree = [file("Split.bin", b"first"), file("Split.bin", b"second")];
        let mut image = build_image(&tree, false);
        let first = image
            .windows(12)
            .position(|w| w == b"\x0bSPLIT.BIN;1")
            .unwrap();
        image[first - 32 + 25] = FLAG_MULTI_EXTENT;
        let (_tmp, iso) = open(&image);
        assert!(matches!(
            iso,
            Err(IsoError::Unsupported { entry, .. }) if entry == "SPLIT.BIN"
        ));
    }

    #[test]
    fn opening_a_truncated_image_fails_without_panicking() {
        let image = build_image(&sample_tree(), true);
        for len in (0..image.len()).step_by(256) {
            let (_tmp, iso) = open(&image[..len]);
            if len < image.len() - BLOCK_LEN {
                assert!(iso.is_err(), "opened an image cut at {len} bytes");
            }
        }
    }

    #[test]
    fn rejects_a_file_that_is_not_an_iso_image() {
        let (_tmp, iso) = open(&vec![0u8; 40 * BLOCK_LEN]);
        assert!(matches!(iso, Err(IsoError::NotIso { .. })));
        let (_tmp, iso) = open(b"MZ not a disc");
        assert!(matches!(iso, Err(IsoError::NotIso { .. })));
    }

    #[test]
    #[ignore = "needs the UT GOTY CD image; set UT99_ISO to its path"]
    fn reads_the_real_goty_cd_image() {
        let path = PathBuf::from(std::env::var_os("UT99_ISO").expect("UT99_ISO is not set"));
        let mut iso = IsoImage::open(&path).unwrap();
        let entries = iso.entries();
        assert!(entries.iter().any(|e| e.path() == "System/BotPack.u"));
        assert!(entries.iter().any(|e| e.path() == "Maps/CTF-Face.unr.uz"));
        assert!(entries.iter().filter(|e| e.is_under("Maps")).count() >= 80);
        assert_eq!(entries.len(), 796);

        let help: Vec<IsoEntry> = entries
            .iter()
            .filter(|e| e.is_under("Help"))
            .cloned()
            .collect();
        let help_bytes: u64 = help.iter().map(|e| e.size()).sum();
        let help_files = help.len() as u64;

        let tmp = TempDir::new().unwrap();
        let summary = iso.extract(&["help"], tmp.path(), |_, _| {}).unwrap();
        assert_eq!(
            summary,
            ExtractSummary {
                files: help_files,
                bytes: help_bytes
            }
        );
        assert_eq!(
            summary,
            ExtractSummary {
                files: 14,
                bytes: 1_592_892
            }
        );
        let on_disk: u64 = help
            .iter()
            .map(|e| fs::metadata(tmp.path().join(e.path())).unwrap().len())
            .sum();
        assert_eq!(on_disk, help_bytes);
    }
}
