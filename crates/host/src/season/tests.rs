//! Packages, installations and starts, on folders of the test's own.
//!
//! No real package is in here. The small ones are made by the libraries other
//! tools use too, the odd ones byte by byte, and the ones of many gigabytes
//! exist only as a reader that makes up what is between their headers.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use ncp_manifest::season::{PackageFile, SeasonPackage, SeasonRelease, Target};
use ncp_manifest::{ManifestSignatures, Sha256Digest};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

use super::play::{self, NotReady, NotStarted, PlayerName, Renderer};
use super::site::{OpenSite, Proof, Receipt, Setup, Site, SiteError};
use super::unpack::{examine, unpack, UnpackError};
use crate::vault::VaultError;

const CHANNEL: &str = "elim-s6";
const BOTH: [Target; 2] = [Target::Windows, Target::Linux];
const GIB: u64 = 1 << 30;

type Files = Vec<(String, Vec<u8>)>;

fn digest(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(bytes).into())
}

/// A small game with everything one needs, a file of the engine's browser and
/// two that are only there to be there.
fn game(target: Target) -> Files {
    let mut names = vec![target.program().to_string()];
    names.extend(target.paks().map(String::from));
    names.extend(target.programs().iter().map(ToString::to_string));
    names.push("Engine/Binaries/ThirdParty/CEF3/Resources/en-US.pak".into());
    names.push("Engine/Config/With a space.ini".into());
    names.sort();
    names.dedup();
    let mut files: Files = names
        .into_iter()
        .map(|name| {
            let bytes = format!("{name} of {target:?}\n").repeat(9).into_bytes();
            (name, bytes)
        })
        .collect();
    files.push(("Engine/Config/Empty.ini".into(), Vec::new()));
    files
}

fn listed(target: Target, files: &Files, archive: &[u8]) -> SeasonPackage {
    SeasonPackage {
        archive_format: target.format(),
        sha256: digest(archive),
        size_bytes: archive.len() as u64,
        unpacked_size_bytes: files.iter().map(|(_, bytes)| bytes.len() as u64).sum(),
        files: files
            .iter()
            .map(|(path, bytes)| PackageFile {
                path: path.clone(),
                content_sha256: digest(bytes),
                unpacked_bytes: bytes.len() as u64,
            })
            .collect(),
    }
}

/// Packed by the libraries, folders and all.
fn packed(target: Target, files: &Files) -> Vec<u8> {
    let root = target.package_root();
    match target {
        Target::Windows => {
            use zip::write::SimpleFileOptions;
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.add_directory(root, SimpleFileOptions::default())
                .unwrap();
            for (n, (path, bytes)) in files.iter().enumerate() {
                let options = SimpleFileOptions::default()
                    .large_file(n == 0)
                    .compression_method(if n % 2 == 0 {
                        zip::CompressionMethod::Stored
                    } else {
                        zip::CompressionMethod::Deflated
                    });
                zip.start_file(format!("{root}/{path}"), options).unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap().into_inner()
        }
        Target::Linux => {
            let mut tar = tar::Builder::new(Vec::new());
            for (path, bytes) in files {
                let mut header = tar::Header::new_ustar();
                header.set_size(bytes.len() as u64);
                // Not what they get.
                header.set_mode(0o4777);
                let path = format!("{root}/{path}");
                tar.append_data(&mut header, path, &bytes[..]).unwrap();
            }
            tar.into_inner().unwrap()
        }
    }
}

// ---- Archives byte by byte ---------------------------------------------------

/// A file of any length: some bytes here and there, and zeros between.
#[derive(Default, Clone)]
struct Sparse {
    parts: BTreeMap<u64, Vec<u8>>,
    len: u64,
    at: u64,
}

impl Sparse {
    fn push(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parts.insert(self.len, bytes.to_vec());
            self.len += bytes.len() as u64;
        }
    }

    /// `bytes`, and zeros up to `size`.
    fn push_sized(&mut self, bytes: &[u8], size: u64) {
        let end = self.len + size;
        self.push(bytes);
        self.len = end;
    }

    fn bytes(mut self) -> Vec<u8> {
        self.at = 0;
        let mut all = Vec::new();
        self.read_to_end(&mut all).unwrap();
        all
    }
}

impl Read for Sparse {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.len.saturating_sub(self.at)).unwrap_or(usize::MAX);
        let mut many = to.len().min(left);
        let part = self.parts.range(..=self.at).next_back();
        let inside =
            part.and_then(|(start, bytes)| bytes.get(usize::try_from(self.at - start).ok()?..));
        if let Some(bytes) = inside.filter(|bytes| !bytes.is_empty()) {
            many = many.min(bytes.len());
            to[..many].copy_from_slice(&bytes[..many]);
        } else {
            if let Some((next, _)) = self.parts.range(self.at + 1..).next() {
                many = many.min(usize::try_from(next - self.at).unwrap_or(usize::MAX));
            }
            to[..many].fill(0);
        }
        self.at += many as u64;
        Ok(many)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = to.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// One entry of an archive, as odd as it gets.
#[derive(Clone)]
struct Entry {
    name: Vec<u8>,
    bytes: Vec<u8>,
    /// Longer than `bytes` for one that is only said to be.
    size: u64,
    /// What a ZIP says about it in its second list only.
    attributes: u32,
    flags: u16,
    local_name: Option<Vec<u8>>,
    /// What a TAR says it is, and what is said about it before.
    kind: u8,
    records: Vec<(String, String)>,
}

impl Entry {
    fn new(name: impl Into<Vec<u8>>, bytes: &[u8]) -> Self {
        Self {
            name: name.into(),
            bytes: bytes.to_vec(),
            size: bytes.len() as u64,
            attributes: 0o100_666 << 16,
            flags: 0,
            local_name: None,
            kind: b'0',
            records: Vec::new(),
        }
    }
}

fn entries(target: Target, files: &Files) -> Vec<Entry> {
    files
        .iter()
        .map(|(path, bytes)| Entry::new(format!("{}/{path}", target.package_root()), bytes))
        .collect()
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// A ZIP without compression. Everything in the 64-bit form, which any entry
/// may have.
fn raw_zip(entries: &[Entry]) -> Sparse {
    fn put(to: &mut Vec<u8>, numbers: &[(u64, usize)]) {
        for (number, bytes) in numbers {
            to.extend(&number.to_le_bytes()[..*bytes]);
        }
    }
    const SEE_BELOW: u64 = 0xFFFF_FFFF;
    let mut all = Sparse::default();
    let mut list = Vec::new();
    for entry in entries {
        let (at, crc, size) = (all.len, crc32(&entry.bytes).into(), entry.size);
        let name = entry.local_name.as_ref().unwrap_or(&entry.name);
        let flags = entry.flags.into();
        let mut head = Vec::new();
        put(
            &mut head,
            &[
                (0x0403_4b50, 4),
                (45, 2),
                (flags, 2),
                (0, 2),
                (0x21 << 16, 4),
            ],
        );
        put(&mut head, &[(crc, 4), (SEE_BELOW, 4), (SEE_BELOW, 4)]);
        put(&mut head, &[(name.len() as u64, 2), (20, 2)]);
        head.extend(name);
        put(&mut head, &[(1, 2), (16, 2), (size, 8), (size, 8)]);
        all.push(&head);
        all.push_sized(&entry.bytes, size);

        put(
            &mut list,
            &[
                (0x0201_4b50, 4),
                (45, 2),
                (45, 2),
                (flags, 2),
                (0, 2),
                (0x21 << 16, 4),
            ],
        );
        put(&mut list, &[(crc, 4), (SEE_BELOW, 4), (SEE_BELOW, 4)]);
        put(
            &mut list,
            &[
                (entry.name.len() as u64, 2),
                (28, 2),
                (0, 2),
                (0, 2),
                (0, 2),
            ],
        );
        put(&mut list, &[(entry.attributes.into(), 4), (SEE_BELOW, 4)]);
        list.extend(&entry.name);
        put(&mut list, &[(1, 2), (24, 2), (size, 8), (size, 8), (at, 8)]);
    }
    let (start, many) = (all.len, entries.len() as u64);
    all.push(&list);
    let mut end = Vec::new();
    put(
        &mut end,
        &[(0x0606_4b50, 4), (44, 8), (45, 2), (45, 2), (0, 4), (0, 4)],
    );
    put(
        &mut end,
        &[(many, 8), (many, 8), (list.len() as u64, 8), (start, 8)],
    );
    put(&mut end, &[(0x0706_4b50, 4), (0, 4), (all.len, 8), (1, 4)]);
    put(
        &mut end,
        &[(0x0605_4b50, 4), (0, 2), (0, 2), (0xFFFF, 2), (0xFFFF, 2)],
    );
    put(&mut end, &[(SEE_BELOW, 4), (SEE_BELOW, 4), (0, 2)]);
    all.push(&end);
    all
}

/// A TAR whose headers say what they are told to.
fn raw_tar(entries: &[Entry]) -> Sparse {
    fn add(to: &mut Sparse, name: &[u8], kind: u8, bytes: &[u8], size: u64, said: u64) {
        let mut header = tar::Header::new_ustar();
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.set_entry_type(tar::EntryType::new(kind));
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_size(said);
        header.set_cksum();
        to.push(header.as_bytes());
        to.push_sized(bytes, size.next_multiple_of(512));
    }
    let mut all = Sparse::default();
    for entry in entries {
        let mut records = Vec::new();
        for (key, value) in &entry.records {
            // The length counts itself.
            let rest = format!(" {key}={value}\n");
            let mut len = rest.len() + 1;
            while len != rest.len() + len.to_string().len() {
                len = rest.len() + len.to_string().len();
            }
            records.extend(format!("{len}{rest}").bytes());
        }
        if !records.is_empty() {
            let size = records.len() as u64;
            add(&mut all, b"PaxHeaders/x", b'x', &records, size, size);
        }
        let own = entry.records.iter().any(|(key, _)| key == "size");
        let said = if own { 0 } else { entry.size };
        let short = &entry.name[..entry.name.len().min(100)];
        add(&mut all, short, entry.kind, &entry.bytes, entry.size, said);
    }
    all.push_sized(&[], 1024);
    all
}

fn raw(target: Target, entries: &[Entry]) -> Sparse {
    match target {
        Target::Windows => raw_zip(entries),
        Target::Linux => raw_tar(entries),
    }
}

// ---- Folders -------------------------------------------------------------------

fn no_signatures() -> ManifestSignatures {
    ManifestSignatures {
        minisig: String::new(),
        slh_dsa: String::new(),
    }
}

fn begin(open: &OpenSite) -> Setup {
    let proof = Proof {
        bytes: b"{}",
        signatures: &no_signatures(),
    };
    open.begin(proof).expect("a new installation")
}

/// A place to unpack to, with a space in it.
struct Desk {
    dir: TempDir,
    target: Target,
}

impl Desk {
    fn new(target: Target) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("a place to unpack ")
            .tempdir()
            .expect("a folder");
        Self { dir, target }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The site as if it had been chosen.
    fn site(&self) -> Site {
        Site::choose(self.dir.path(), self.target, CHANNEL, &[]).expect("a good folder")
    }

    /// Unpack, and say how that went and where to.
    fn unpack(
        &self,
        archive: impl Read + Seek,
        package: &SeasonPackage,
        tick: &mut dyn FnMut(u64) -> Result<(), UnpackError>,
    ) -> (Result<(), UnpackError>, PathBuf) {
        let open = self.site().open().expect("a free site");
        let mut setup = begin(&open);
        let done = unpack(archive, self.target, package, &mut setup, tick);
        (done, setup.game().to_path_buf())
    }
}

fn tree(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut waiting = vec![folder.to_path_buf()];
    while let Some(next) = waiting.pop() {
        for entry in fs::read_dir(&next).expect("a folder") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                waiting.push(path);
            } else {
                let name = path.strip_prefix(folder).unwrap().to_str().unwrap();
                found.insert(name.replace('\\', "/"), fs::read(&path).unwrap());
            }
        }
    }
    found
}

/// A link to the folder `to`, made as a player without rights can: on Windows a
/// junction.
fn link_folder(to: &Path, at: &Path) {
    #[cfg(windows)]
    {
        // `mklink` takes a forward slash for the start of a switch.
        let own = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([own(at), own(to)])
            .output()
            .expect("cmd runs");
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, at).expect("a link");
}

// ---- Unpacking ---------------------------------------------------------------

#[test]
fn a_package_comes_out_as_it_was_signed() {
    for target in BOTH {
        let files = game(target);
        let archive = packed(target, &files);
        let package = listed(target, &files, &archive);
        let desk = Desk::new(target);
        let mut seen = 0;
        let (done, game) = desk.unpack(Cursor::new(&archive), &package, &mut |bytes| {
            seen += bytes;
            Ok(())
        });
        assert_eq!(done, Ok(()), "{target:?}");
        assert_eq!(seen, package.unpacked_size_bytes);
        let expected: BTreeMap<_, _> = files.into_iter().collect();
        assert_eq!(tree(&game), expected);

        let mut read = 0;
        let found = examine(&game, target, &package, &mut |bytes| {
            read += bytes;
            Ok(())
        })
        .expect("readable");
        assert_eq!((found.wrong, found.extra, read), (0, 0, seen));

        // The same bytes over the reader the odd archives come from.
        let raw = raw(target, &entries(target, &expected.into_iter().collect()));
        let desk = Desk::new(target);
        let (done, again) = desk.unpack(raw, &package, &mut |_| Ok(()));
        assert_eq!(done, Ok(()), "{target:?}");
        assert_eq!(tree(&again), tree(&game));
    }
}

/// The marks for programs are this launcher's, whatever the archive says.
#[cfg(unix)]
#[test]
fn only_the_three_programs_are_programs() {
    use std::os::unix::fs::PermissionsExt as _;
    let target = Target::Linux;
    let files = game(target);
    let archive = packed(target, &files);
    let package = listed(target, &files, &archive);
    let desk = Desk::new(target);
    let (done, game) = desk.unpack(Cursor::new(&archive), &package, &mut |_| Ok(()));
    assert_eq!(done, Ok(()));
    let mode = |path: &str| {
        let meta = fs::metadata(game.join(path)).unwrap();
        meta.permissions().mode() & 0o7777
    };
    for (path, _) in &files {
        let program = target.programs().contains(&path.as_str());
        assert_eq!(mode(path), if program { 0o755 } else { 0o644 }, "{path}");
    }
    // Checking puts them right again.
    let path = target.program();
    fs::set_permissions(game.join(path), fs::Permissions::from_mode(0o600)).unwrap();
    let found = examine(&game, target, &package, &mut |_| Ok(())).unwrap();
    assert_eq!((found.wrong, mode(path)), (0, 0o755));
}

/// Every one of these is refused before a single file is made.
#[test]
fn an_archive_with_anything_else_in_it_makes_no_file() {
    type Change = Box<dyn Fn(&mut Vec<Entry>)>;
    fn change(change: impl Fn(&mut Vec<Entry>) + 'static) -> Change {
        Box::new(change)
    }
    fn more(name: &'static str) -> (&'static str, Change) {
        (name, change(move |all| all.push(Entry::new(name, b"x"))))
    }
    /// The name of the first entry, which is a file of the engine.
    fn renamed(name: &'static str) -> (&'static str, Change) {
        (name, change(move |all| all[0].name = name.into()))
    }
    for target in BOTH {
        let root = target.package_root();
        let mut changes: Vec<(&str, Change)> = vec![
            more("extra"),
            more("../extra"),
            more("/etc/extra"),
            more("C:\\extra"),
            more("\\\\host\\share\\extra"),
            more("UT4-Season6"),
            more("UT4-Season6-Linux"),
            more("UT4-Season6/extra"),
            more("UT4-Season6-Linux/extra"),
            more("UT4-Season6/../UT4-Season6/extra"),
            more("UT4-Season6-Linux/UnrealTournament/Content/Paks/More.pak"),
            more(""),
            renamed("Engine/Config/With a space.ini"),
            renamed("UT4-SEASON6/Engine/Binaries/x"),
            (
                "another case",
                change(|all| {
                    all[0].name.make_ascii_uppercase();
                }),
            ),
            (
                "a backslash",
                change(|all| {
                    let slash = all[0].name.iter().rposition(|byte| *byte == b'/').unwrap();
                    all[0].name[slash] = b'\\';
                }),
            ),
            (
                "a dot folder",
                change(|all| {
                    let slash = all[0].name.iter().rposition(|byte| *byte == b'/').unwrap();
                    all[0].name.splice(slash..=slash, *b"/./");
                }),
            ),
            (
                "two slashes",
                change(|all| {
                    let slash = all[0].name.iter().rposition(|byte| *byte == b'/').unwrap();
                    all[0].name.insert(slash, b'/');
                }),
            ),
            ("another stream", change(|all| all[0].name.extend(b":s"))),
            ("a dot at the end", change(|all| all[0].name.push(b'.'))),
            ("not text", change(|all| all[0].name.push(0xFF))),
            (
                "one missing",
                change(|all| {
                    all.remove(0);
                }),
            ),
            ("nothing", change(Vec::clear)),
            (
                "one twice",
                change(|all| {
                    let again = all[0].clone();
                    all.push(again);
                }),
            ),
            (
                "one byte more",
                change(|all| {
                    all[0].bytes.push(b'x');
                    all[0].size += 1;
                }),
            ),
            (
                "one byte less",
                change(|all| {
                    all[0].bytes.pop();
                    all[0].size -= 1;
                }),
            ),
        ];
        if target == Target::Windows {
            for (what, attributes) in [
                ("a link", 0o120_777 << 16),
                ("a device", 0o020_666 << 16),
                ("a folder's name on a file", 0o040_755 << 16),
                ("a DOS folder", 0x10),
                ("a reparse point", 0x400),
            ] {
                changes.push((what, change(move |all| all[0].attributes = attributes)));
            }
            changes.push(("an encrypted one", change(|all| all[0].flags = 1)));
            // In a TAR the field ends there, so it is the right name.
            changes.push((
                "a zero in the name",
                change(|all| all[0].name.extend(b"\0x")),
            ));
            changes.push((
                "another name in front of it",
                change(|all| {
                    let mut name = all[0].name.clone();
                    *name.last_mut().unwrap() ^= 1;
                    all[0].local_name = Some(name);
                }),
            ));
        } else {
            for kind in *b"1234567LKSgV" {
                changes.push(("a TAR's other kinds", change(move |all| all[0].kind = kind)));
            }
            for (key, value) in [
                ("path", "../extra"),
                ("path", "UT4-Season6-Linux/extra"),
                ("size", "1"),
                ("linkpath", "/etc/passwd"),
                ("GNU.sparse.major", "1"),
                ("SCHILY.xattr.user.x", "1"),
            ] {
                changes.push((
                    key,
                    change(move |all| {
                        all[0].records.push((key.into(), value.into()));
                    }),
                ));
            }
        }
        for name in [
            "extra/",
            "Engine/Other/",
            "Engine/../",
            "Engine/Config/With a space.ini/",
        ] {
            changes.push((
                name,
                change(move |all| {
                    let mut folder = Entry::new(format!("{root}/{name}"), b"");
                    (folder.attributes, folder.kind) = (0o040_755 << 16, b'5');
                    all.push(folder);
                }),
            ));
        }
        changes.push((
            "a folder with something in it",
            change(move |all| {
                let mut folder = Entry::new(format!("{root}/Engine/"), b"x");
                (folder.attributes, folder.kind) = (0, b'5');
                all.push(folder);
            }),
        ));

        let files = game(target);
        let package = listed(target, &files, b"");
        for (what, change) in changes {
            let mut all = entries(target, &files);
            change(&mut all);
            let desk = Desk::new(target);
            let (done, game) = desk.unpack(raw(target, &all), &package, &mut |_| Ok(()));
            assert!(
                matches!(done, Err(UnpackError::Package(_))),
                "{target:?} {what}: {done:?}"
            );
            assert_eq!(tree(&game), BTreeMap::new(), "{target:?} {what}");
            // Nor anywhere else: the mark, the lock and the signed list.
            assert_eq!(tree(desk.dir.path()).len(), 5, "{target:?} {what}");
        }
    }
}

#[test]
fn bytes_around_the_entries_are_refused() {
    for target in BOTH {
        let files = game(target);
        let package = listed(target, &files, b"");
        let good = raw(target, &entries(target, &files)).bytes();
        let with = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = good.clone();
            change(&mut bytes);
            let desk = Desk::new(target);
            let (done, game) = desk.unpack(Cursor::new(bytes), &package, &mut |_| Ok(()));
            assert_eq!(done.is_ok(), !tree(&game).is_empty());
            done
        };
        assert_eq!(with(&|_| ()), Ok(()));
        let refused = |done| matches!(done, Err(UnpackError::Package(_)));
        assert!(refused(with(&|bytes| {
            bytes.splice(0..0, *b"MZ, a program in front");
        })));
        assert!(refused(with(&|bytes| bytes.truncate(bytes.len() / 2))));
        assert!(refused(with(&Vec::clear)));
        match target {
            // An entry the list at the end says nothing about.
            Target::Windows => {
                let hidden = raw_zip(&[Entry::new("hidden", b"x")]).bytes();
                let mut all = entries(target, &files);
                all.insert(1, Entry::new("hidden", b"x"));
                let both = raw_zip(&all).bytes();
                // Its line in the list, which is as long as in one of its own.
                let start = |bytes: &[u8]| {
                    let sign = 0x0201_4b50_u32.to_le_bytes();
                    let is_it = |at: &usize| {
                        bytes[*at..].starts_with(&sign) && bytes[at + 46..].starts_with(b"hidden")
                    };
                    (0..bytes.len() - 52).find(is_it).expect("its line")
                };
                let len = 46 + 6 + 28;
                assert_eq!(hidden[start(&hidden) + 28], 6);
                let at = start(&both);
                let cut = |bytes: &mut Vec<u8>| {
                    *bytes = both.clone();
                    bytes.drain(at..at + len);
                    // One less, and that much shorter.
                    let end = bytes.len() - 22 - 20 - 56;
                    for (at, less) in [(24, 1), (32, 1), (40, len as u64)] {
                        let there = &mut bytes[end + at..end + at + 8];
                        let was = u64::from_le_bytes(there.try_into().unwrap());
                        there.copy_from_slice(&(was - less).to_le_bytes());
                    }
                    let there = bytes.len() - 22 - 20 + 8;
                    bytes[there..there + 8].copy_from_slice(&(end as u64).to_le_bytes());
                };
                assert!(refused(with(&cut)));
            }
            Target::Linux => {
                // Behind the empty block every reader stops at.
                assert!(refused(with(&|bytes| {
                    bytes.extend(raw_tar(&[Entry::new("hidden", b"x")]).bytes());
                })));
                assert!(refused(with(&|bytes| *bytes.last_mut().unwrap() = 1)));
                assert!(refused(with(
                    &|bytes| bytes.resize(bytes.len() + (2 << 20), 0)
                )));
                // Tools fill up their last block, so some zeros are fine.
                assert_eq!(with(&|bytes| bytes.resize(bytes.len() + 10_240, 0)), Ok(()));
            }
        }
    }
}

#[test]
fn a_file_with_the_wrong_bytes_ends_it() {
    for target in BOTH {
        let files = game(target);
        let package = listed(target, &files, b"");
        for wrong in 0..files.len() - 1 {
            let mut all = entries(target, &files);
            all[wrong].bytes[3] ^= 1;
            let desk = Desk::new(target);
            let (done, game) = desk.unpack(raw(target, &all), &package, &mut |_| Ok(()));
            assert!(matches!(done, Err(UnpackError::Package(_))), "{done:?}");
            // It stops there: what follows isn't written any more.
            assert_eq!(tree(&game).len(), wrong + 1);
        }
    }
}

/// A few bytes that become many: the ZIP says itself how long the file will be,
/// and it is longer. Nothing past the signed size is written.
#[test]
fn a_file_that_grows_while_unpacking_is_cut_off() {
    use zip::write::SimpleFileOptions;
    let target = Target::Windows;
    let mut files = game(target);
    let odd = files.len();
    files.push(("Engine/odd.bin".into(), vec![0; 100]));
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let long = 40 << 20;
    for (path, bytes) in &files {
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let name = format!("{}/{path}", target.package_root());
        zip.start_file(name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.write_all(&vec![0; long - 100]).unwrap();
    let mut archive = zip.finish().unwrap().into_inner();
    // Both places that say how long it gets.
    let said = u32::try_from(long).unwrap().to_le_bytes();
    let places: Vec<_> = (0..archive.len() - 4)
        .filter(|at| archive[*at..*at + 4] == said)
        .collect();
    assert_eq!(places.len(), 2);
    for at in places {
        archive[at..at + 4].copy_from_slice(&100_u32.to_le_bytes());
    }
    let package = listed(target, &files, &archive);
    let desk = Desk::new(target);
    let mut written = 0;
    let (done, game) = desk.unpack(Cursor::new(archive), &package, &mut |bytes| {
        written += bytes;
        Ok(())
    });
    assert!(matches!(done, Err(UnpackError::Package(_))), "{done:?}");
    assert!(written <= package.unpacked_size_bytes, "{written}");
    assert!(tree(&game)[&files[odd].0].len() <= 100);
}

/// Said to be longer than it is, by a list that was signed that way: nothing
/// past the archive's own end is made up.
#[test]
fn an_archive_that_ends_in_a_file_is_refused() {
    let target = Target::Linux;
    let files = game(target);
    let package = listed(target, &files, b"");
    let mut all = raw_tar(&entries(target, &files));
    all.len -= 1024 + 512;
    let desk = Desk::new(target);
    let (done, _) = desk.unpack(all, &package, &mut |_| Ok(()));
    assert!(matches!(done, Err(UnpackError::Package(_))), "{done:?}");
}

#[test]
fn unpacking_ends_when_it_is_told_to_or_the_drive_is_full() {
    let target = Target::Windows;
    let files = game(target);
    let archive = packed(target, &files);
    let package = listed(target, &files, &archive);
    for error in [
        UnpackError::Stopped,
        UnpackError::Disk(VaultError::Full),
        UnpackError::NoPrograms,
    ] {
        let mut left = 3;
        let mut tick = |_| {
            left -= 1;
            if left == 0 {
                Err(error)
            } else {
                Ok(())
            }
        };
        let desk = Desk::new(target);
        let (done, game) = desk.unpack(Cursor::new(&archive), &package, &mut tick);
        assert_eq!(done, Err(error));
        assert!(tree(&game).len() < files.len());
    }
}

/// The sizes of the real packages: a file over 4 GiB, one over 8 GiB, which is
/// more than a TAR's own field can say, and small files behind them. Nothing of
/// that size is written: it stops at the first piece of the first large one,
/// when everything has been listed and a small file has come out from in front.
#[test]
fn files_of_many_gigabytes_are_listed_and_read_at_the_right_place() {
    for target in BOTH {
        for huge in [4 * GIB, 5 * GIB + 1, 9 * GIB, 40 * GIB + 511] {
            let [base, season] = target.paks();
            let mut files = game(target);
            files.retain(|(path, _)| path != base && path != season);
            let small = files.len();
            files.push((base.into(), b"the base".to_vec()));
            files.push((season.into(), b"the season's".to_vec()));
            files.push(("Engine/Last.ini".into(), b"behind them".to_vec()));
            let mut all = entries(target, &files);
            let mut package = listed(target, &files, b"");
            for at in [small, small + 1] {
                all[at].size = huge;
                all[at].records.push(("size".into(), huge.to_string()));
                package.files[at].unpacked_bytes = huge;
            }
            package.unpacked_size_bytes = package.files.iter().map(|f| f.unpacked_bytes).sum();
            assert!(package.unpacked_size_bytes > 2 * huge);
            let archive = raw(target, &all);
            assert!(archive.len > 2 * huge);

            let before: u64 = files[..small].iter().map(|(_, b)| b.len() as u64).sum();
            let mut seen = 0;
            let desk = Desk::new(target);
            let (done, game) = desk.unpack(archive.clone(), &package, &mut |bytes| {
                seen += bytes;
                if seen > before {
                    Err(UnpackError::Stopped)
                } else {
                    Ok(())
                }
            });
            assert_eq!(done, Err(UnpackError::Stopped), "{target:?} {huge}");
            assert_eq!(tree(&game).len(), small + 1, "{target:?} {huge}");

            // The last one is where it should be too: with a wrong size there,
            // it is that one that is found.
            package.files.last_mut().unwrap().unpacked_bytes += 1;
            let desk = Desk::new(target);
            let (done, game) = desk.unpack(archive, &package, &mut |_| Ok(()));
            assert!(matches!(done, Err(UnpackError::Package(_))));
            assert!(tree(&game).is_empty());
        }
    }
}

/// Names longer than a TAR's own field come as a record too.
#[test]
fn a_long_name_in_a_record_is_the_one_that_counts() {
    let target = Target::Linux;
    let long = format!("Engine/{}a.ini", "long/".repeat(18));
    let mut files = game(target);
    files.push((long.clone(), b"far down".to_vec()));
    let package = listed(target, &files, b"");
    let mut all = entries(target, &files);
    let last = all.last_mut().unwrap();
    let name = String::from_utf8(last.name.clone()).unwrap();
    assert!(name.len() > 100);
    last.records.push(("path".into(), name));
    last.records.push(("mtime".into(), "1767225600.5".into()));
    let desk = Desk::new(target);
    let (done, game) = desk.unpack(raw_tar(&all), &package, &mut |_| Ok(()));
    assert_eq!(done, Ok(()));
    assert_eq!(fs::read(game.join(long)).unwrap(), b"far down");
}

#[test]
fn checking_finds_what_changed() {
    let target = Target::Windows;
    let files = game(target);
    let archive = packed(target, &files);
    let package = listed(target, &files, &archive);
    let desk = Desk::new(target);
    let (done, game) = desk.unpack(Cursor::new(&archive), &package, &mut |_| Ok(()));
    assert_eq!(done, Ok(()));
    let look = || {
        let mut read = 0;
        let found = examine(&game, target, &package, &mut |bytes| {
            read += bytes;
            Ok(())
        })
        .expect("readable");
        // The bar gets to its end either way.
        assert_eq!(read, package.unpacked_size_bytes);
        (found.wrong, found.extra)
    };
    assert_eq!(look(), (0, 0));

    let path = game.join(target.paks()[1]);
    let good = fs::read(&path).unwrap();
    let mut bad = good.clone();
    bad[5] ^= 1;
    fs::write(&path, &bad).unwrap();
    assert_eq!(look(), (1, 0), "a changed byte");
    fs::write(&path, &good[1..]).unwrap();
    assert_eq!(look(), (1, 0), "another length");
    fs::remove_file(&path).unwrap();
    assert_eq!(look(), (1, 0), "none");
    fs::create_dir(&path).unwrap();
    assert_eq!(look(), (1, 0), "a folder of its name");
    fs::remove_dir(&path).unwrap();
    // With a second name somewhere else, whoever writes there changes it.
    fs::write(desk.at("mine"), &good).unwrap();
    fs::hard_link(desk.at("mine"), &path).unwrap();
    assert_eq!(look(), (1, 0), "a file with two names");
    fs::remove_file(&path).unwrap();
    fs::write(&path, &good).unwrap();
    fs::write(game.join("mine.txt"), "mine").unwrap();
    assert_eq!(look(), (0, 1), "one more");
    fs::create_dir(desk.at("elsewhere")).unwrap();
    fs::write(desk.at("elsewhere").join("a"), "a").unwrap();
    link_folder(&desk.at("elsewhere"), &game.join("linked"));
    assert_eq!(look(), (0, 2), "a link, and nothing behind it");
}

// ---- The folder ----------------------------------------------------------------

/// A release to finish an installation with. Nothing here looks at its
/// signatures.
fn release(package: &SeasonPackage, target: Target) -> SeasonRelease {
    let manifest = serde_json::json!({
        "purpose": "ut4-season-client", "channel": CHANNEL, "schema_version": 1,
        "sequence": 7, "build_id": "s6-test-7", "compatibility": 1, "map_set": "maps",
        "generated_at": "2027-01-04T18:00:00Z", "expires_at": "2027-04-30T00:00:00Z",
        "min_launcher_version": "2.0.1", "files": [],
    });
    let mut manifest: ncp_manifest::season::SeasonManifest =
        serde_json::from_value(manifest).unwrap();
    manifest.install = Some(ncp_manifest::season::SeasonPackages {
        profile_version: 329,
        targets: [(target, package.clone())].into(),
        patch: None,
    });
    SeasonRelease {
        manifest,
        sha256: digest(b"the list"),
    }
}

/// Unpack `files` and make that the one that is played.
fn installed(site: &Site, files: &Files) -> (Receipt, SeasonPackage) {
    let target = site.target();
    let archive = packed(target, files);
    let package = listed(target, files, &archive);
    let open = site.open().expect("a free site");
    let mut setup = begin(&open);
    unpack(
        Cursor::new(&archive),
        target,
        &package,
        &mut setup,
        &mut |_| Ok(()),
    )
    .unwrap();
    let before = site.look();
    let release = release(&package, target);
    let (receipt, pending) = open.finish(&setup, &release, &package).expect("written");
    assert_eq!(site.look(), before, "not before it is committed");
    pending.commit().expect("in its place");
    assert_eq!(site.look().as_ref(), Some(&receipt));
    (receipt, package)
}

#[test]
fn an_installation_counts_from_one_moment_on() {
    for target in BOTH {
        let desk = Desk::new(target);
        let site = desk.site();
        assert_eq!(site.look(), None);
        // Choosing leaves nothing behind.
        assert!(tree(desk.dir.path()).is_empty());

        let files = game(target);
        let (first, _) = installed(&site, &files);
        assert_eq!((first.sequence, first.target), (7, target));
        let before = tree(&site.game(&first));
        assert_eq!(before.len(), files.len());

        let (second, _) = installed(&site, &files);
        assert_ne!(site.game(&first), site.game(&second));
        // It is there next to the new one, whole, until it is cleaned up.
        assert_eq!(tree(&site.game(&first)), before);
        // The player picks the launcher's own folder: the one around it counts.
        let again = Site::choose(&site.root(), target, CHANNEL, &[]).unwrap();
        assert_eq!(again, site);
        assert_eq!(again.look(), Some(second));
    }
}

/// The two systems' games don't know of each other, even in one folder.
#[test]
fn each_system_has_its_own_installation() {
    let desk = Desk::new(Target::Windows);
    let windows = desk.site();
    let linux = Site::choose(desk.dir.path(), Target::Linux, CHANNEL, &[]).unwrap();
    let (one, _) = installed(&windows, &game(Target::Windows));
    assert_eq!(linux.look(), None);
    // Both can be worked on at once.
    let (held, _other) = (windows.open().unwrap(), linux.open().unwrap());
    drop(held);
    drop(_other);
    let (other, _) = installed(&linux, &game(Target::Linux));
    assert_eq!((windows.look(), linux.look()), (Some(one), Some(other)));
    // A receipt in the wrong place is none.
    let at = |site: &Site| site.root().join(site.target().id()).join("active.json");
    fs::copy(at(&windows), at(&linux)).unwrap();
    assert_eq!(linux.look(), None);
    // Nor is another season's.
    assert_eq!(
        Site::at(desk.dir.path(), Target::Windows, "elim-s7").look(),
        None
    );
}

#[test]
fn a_receipt_that_points_elsewhere_is_none() {
    let desk = Desk::new(Target::Windows);
    let site = desk.site();
    let (receipt, _) = installed(&site, &game(Target::Windows));
    let base = site.root().join("windows-x86_64");
    let active = base.join("active.json");
    let good = fs::read_to_string(&active).unwrap();
    assert!(good.contains("\"install-1\""));
    fs::create_dir_all(desk.at("other").join("game")).unwrap();
    link_folder(&desk.at("other"), &base.join("install-5"));
    fs::create_dir(base.join("install-6")).unwrap();
    for to in [
        "../../other",
        "..",
        "install-0",
        "install-01",
        "install-100",
        "install-1/../install-1",
        "install-5",
        "install-6",
        "install-7",
        "",
    ] {
        fs::write(&active, good.replace("install-1", to)).unwrap();
        assert_eq!(site.look(), None, "{to}");
    }
    for bad in [
        String::new(),
        good.replace("\"schema\":1", "\"schema\":2"),
        good.replacen('{', "{\"run\":\"cmd\",", 1),
        " ".repeat(5 << 20) + &good,
    ] {
        fs::write(&active, bad).unwrap();
        assert_eq!(site.look(), None);
    }
    fs::write(&active, good).unwrap();
    assert_eq!(site.look(), Some(receipt));
}

/// What a patch adds is a part of the receipt, under a number an older launcher
/// doesn't know. Without one it is written as it always was.
#[test]
fn a_receipt_says_what_a_patch_added() {
    let desk = Desk::new(Target::Windows);
    let site = desk.site();
    let (receipt, _) = installed(&site, &game(Target::Windows));
    let active = site.root().join("windows-x86_64").join("active.json");
    let good: serde_json::Value = serde_json::from_slice(&fs::read(&active).unwrap()).unwrap();
    assert_eq!(good.as_object().unwrap().len(), 8);
    assert_eq!(receipt.patch, None);

    let [path, other] = Target::Windows.addons();
    let patch = |path: &str| {
        serde_json::json!({
            "id": "a", "base_manifest_sha256": digest(b"base"),
            "profile_migration": "force-models-329-v1",
            "files": [{ "path": path, "sha256": digest(b"x"), "size_bytes": 1 }],
        })
    };
    let with = |schema: u32, patch: Option<serde_json::Value>, folder: Option<&str>| {
        let mut receipt = good.clone();
        receipt["schema"] = schema.into();
        if let Some(patch) = patch {
            receipt["patch"] = patch;
        }
        if let Some(folder) = folder {
            receipt["patch_folder"] = folder.into();
        }
        fs::write(&active, receipt.to_string()).unwrap();
        site.look()
    };
    for (schema, folder, fine) in [
        (2, None, true),
        (2, Some("patch-3"), true),
        (1, None, false),
    ] {
        assert_eq!(with(schema, Some(patch(path)), folder).is_some(), fine);
    }
    // One that took everything away again.
    assert!(with(2, None, Some("patch-1")).is_some());
    assert!(with(1, None, Some("patch-1")).is_none());
    for folder in [
        "patch-0",
        "patch-100",
        "patch-01",
        "../patch-1",
        "install-1",
        "",
    ] {
        assert_eq!(with(2, None, Some(folder)), None, "{folder}");
    }
    for elsewhere in [
        Target::Linux.addons()[0],
        "../a.pak",
        Target::Windows.paks()[0],
        "",
    ] {
        assert_eq!(with(2, Some(patch(elsewhere)), None), None, "{elsewhere}");
    }
    // The names and the folder say nothing about the game. The files do.
    let of = |changed: &dyn Fn(&mut serde_json::Value)| {
        let mut one = patch(path);
        changed(&mut one);
        with(2, Some(one), None).unwrap().patch.unwrap()
    };
    let one = of(&|_| {});
    assert!(one.is_same_game(&of(&|patch| patch["id"] = "b".into())));
    assert!(!one.is_same_game(&of(&|patch| patch["files"][0]["path"] = other.into())));
    assert!(!one.is_same_game(&of(&|patch| patch["files"][0]["size_bytes"] = 2.into())));
}

#[test]
fn a_folder_that_is_somebody_elses_is_left_alone() {
    let target = Target::Windows;
    let choose = |desk: &Desk| Site::choose(desk.dir.path(), target, CHANNEL, &[]);
    let desk = Desk::new(target);
    let root = desk.at("UT4-Season6");

    // Theirs, with something in it.
    fs::create_dir(&root).unwrap();
    fs::write(root.join("save.sav"), "theirs").unwrap();
    assert_eq!(choose(&desk), Err(SiteError::Taken));
    let site = Site::at(&desk.dir.path().canonicalize().unwrap(), target, CHANNEL);
    assert!(site.open().is_err());
    assert_eq!(tree(desk.dir.path()).len(), 1);
    // A mark that isn't quite the launcher's doesn't help.
    fs::write(root.join("launcher.json"), "{\"schema\":1}").unwrap();
    assert_eq!(choose(&desk), Err(SiteError::Taken));
    fs::remove_dir_all(&root).unwrap();

    // A file, and a link to a folder.
    fs::write(&root, "theirs").unwrap();
    assert_eq!(choose(&desk), Err(SiteError::Taken));
    fs::remove_file(&root).unwrap();
    fs::create_dir(desk.at("other")).unwrap();
    link_folder(&desk.at("other"), &root);
    assert_eq!(choose(&desk), Err(SiteError::Taken));
    fs::remove_dir(&root)
        .or_else(|_| fs::remove_file(&root))
        .unwrap();

    // Empty: nothing is lost there. Nor with a mark that never got its name.
    fs::create_dir(&root).unwrap();
    assert!(choose(&desk).is_ok());
    fs::write(root.join(".tmpAb12Zz"), "{\"sch").unwrap();
    let site = choose(&desk).expect("a launcher that ended too soon");
    drop(site.open().expect("goes on from there"));
    assert!(!root.join(".tmpAb12Zz").exists());
    // Whatever only looks like one stays.
    for name in [".tmp", ".tmpfiles", ".tmpA!12Zz", "tmpAb12Zz"] {
        fs::write(root.join(name), "theirs").unwrap();
    }
    drop(site.open().unwrap());
    assert_eq!(tree(&root).len(), 4 + 2);
}

#[test]
fn some_places_are_not_for_games() {
    let target = Target::Windows;
    let desk = Desk::new(target);
    let choose =
        |folder: &Path, keep_out: &[PathBuf]| Site::choose(folder, target, CHANNEL, keep_out);
    let own = |name: &str| {
        fs::create_dir_all(desk.at(name)).unwrap();
        desk.at(name)
    };

    assert_eq!(choose(&desk.at("nowhere"), &[]), Err(SiteError::Missing));
    fs::write(desk.at("file"), "").unwrap();
    assert!(choose(&desk.at("file"), &[]).is_err());

    // The launcher's own folders, in them, and around the one of that name.
    let data = own("data");
    let below = own("data/season");
    assert_eq!(
        choose(&data, std::slice::from_ref(&data)),
        Err(SiteError::Unsuitable)
    );
    assert_eq!(
        choose(&below, std::slice::from_ref(&data)),
        Err(SiteError::Unsuitable)
    );
    assert!(choose(desk.dir.path(), &[data]).is_ok());
    let settings = own("UT4-Season6");
    assert_eq!(
        choose(desk.dir.path(), std::slice::from_ref(&settings)),
        Err(SiteError::Unsuitable)
    );
    // The same by a detour.
    link_folder(desk.dir.path(), &desk.at("detour"));
    assert_eq!(
        choose(&desk.at("detour"), &[settings]),
        Err(SiteError::Unsuitable)
    );

    // Classic UT4, and in it.
    let classic = own("Classic");
    own("Classic/Engine/Binaries/Win64");
    own("Classic/Engine/Binaries/Linux");
    let paks = own("Classic/UnrealTournament/Content/Paks");
    for exe in ["Win64/UE4-Win64-Shipping.exe", "Linux/UE4-Linux-Shipping"] {
        fs::write(classic.join("Engine/Binaries").join(exe), "").unwrap();
    }
    assert!(crate::install::is_ut4_install_root(&classic));
    let before = tree(&classic);
    for folder in [&classic, &paks] {
        assert_eq!(choose(folder, &[]), Err(SiteError::Unsuitable));
    }
    assert_eq!(tree(&classic), before);
}

/// The way there may not change under the launcher.
#[test]
fn a_link_that_appears_later_is_noticed() {
    let target = Target::Windows;
    let desk = Desk::new(target);
    let (picked, other) = (desk.at("picked"), desk.at("other"));
    fs::create_dir(&picked).unwrap();
    fs::create_dir(&other).unwrap();
    let site = Site::choose(&picked, target, CHANNEL, &[]).unwrap();
    let (receipt, _) = installed(&site, &game(target));

    // The folder is moved, and a link put in its place.
    fs::rename(&picked, desk.at("moved")).unwrap();
    assert_eq!(site.recheck(&[]), Err(SiteError::Missing));
    link_folder(&desk.at("moved"), &picked);
    assert_eq!(site.recheck(&[]), Err(SiteError::Disk(VaultError::Linked)));
    assert_eq!(site.look(), None);
    assert!(site.open().is_err());
    // Chosen again, it is the real place that counts.
    let again = Site::choose(&picked, target, CHANNEL, &[]).unwrap();
    assert!(again.folder().ends_with("moved"));
    assert_eq!(again.look(), Some(receipt));

    // One of the launcher's own folders is a link.
    let base = again.root().join(target.id());
    fs::rename(&base, other.join("base")).unwrap();
    link_folder(&other.join("base"), &base);
    assert_eq!(again.look(), None);
    assert_eq!(
        again.open().err(),
        Some(SiteError::Disk(VaultError::Linked))
    );
}

#[test]
fn only_one_launcher_works_in_a_folder() {
    let desk = Desk::new(Target::Linux);
    let site = desk.site();
    let one = site.open().unwrap();
    assert_eq!(site.open().err(), Some(SiteError::Disk(VaultError::InUse)));
    drop(one);
    assert!(site.open().is_ok());
}

#[test]
fn a_new_installation_goes_where_nothing_is() {
    let desk = Desk::new(Target::Linux);
    let site = desk.site();
    let open = site.open().unwrap();
    let base = site.root().join("linux-x86_64");
    fs::create_dir(base.join("install-1")).unwrap();
    fs::write(base.join("install-1").join("mine"), "mine").unwrap();
    fs::write(base.join("install-2"), "mine").unwrap();
    let setup = begin(&open);
    assert_eq!(setup.game(), base.join("install-3").join("game"));
    assert_eq!(
        fs::read(base.join("install-1").join("mine")).unwrap(),
        b"mine"
    );
}

#[test]
fn a_path_that_windows_cannot_use_is_found_out_early() {
    let files = vec![("a".repeat(100), Vec::new())];
    let long = Path::new("C:\\").join("b".repeat(120));
    for (target, long_enough) in [(Target::Windows, false), (Target::Linux, true)] {
        let package = listed(target, &files, b"");
        assert_eq!(
            Site::at(&long, target, CHANNEL).fits(&package).is_ok(),
            long_enough
        );
        assert!(Site::at(Path::new("C:\\Games"), target, CHANNEL)
            .fits(&package)
            .is_ok());
    }
    // To the character: `C:\Games\UT4-Season6\windows-x86_64\install-99\game\…`.
    let before = r"C:\Games\UT4-Season6\windows-x86_64\install-99\game\".len();
    let site = Site::at(Path::new("C:\\Games"), Target::Windows, CHANNEL);
    for (len, fits) in [(259 - before, true), (260 - before, false)] {
        let package = listed(Target::Windows, &vec![("a".repeat(len), Vec::new())], b"");
        assert_eq!(site.fits(&package).is_ok(), fits, "{len}");
    }
}

/// Without permission to write, said when the folder is picked.
#[test]
fn a_folder_that_can_only_be_read_is_not_taken() {
    let desk = Desk::new(Target::Windows);
    let folder = desk.at("read only");
    fs::create_dir(&folder).unwrap();
    #[cfg(windows)]
    let set = |on: bool| {
        // Everybody, and only making files and folders.
        let words: &[&str] = if on {
            &["/deny", "*S-1-1-0:(WD,AD)"]
        } else {
            &["/remove:d", "*S-1-1-0"]
        };
        let done = std::process::Command::new("icacls")
            .arg(&folder)
            .args(words)
            .output()
            .expect("icacls runs");
        assert!(done.status.success(), "{done:?}");
    };
    #[cfg(unix)]
    let set = |on: bool| {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if on { 0o500 } else { 0o700 };
        fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
    };
    set(true);
    // An administrator of a Linux machine may write anyway.
    let refused = fs::write(folder.join("test"), "").is_err();
    let chosen = Site::choose(&folder, Target::Windows, CHANNEL, &[]);
    let opened = Site::at(&folder.canonicalize().unwrap(), Target::Windows, CHANNEL).open();
    set(false);
    if refused {
        assert_eq!(chosen, Err(SiteError::NoAccess));
        assert!(opened.is_err());
        assert!(tree(&folder).is_empty());
    }
    assert!(cfg!(unix) || refused);
}

// ---- Playing -------------------------------------------------------------------

/// A made-up installation of `target`, and a profile nobody has used.
fn ready(target: Target) -> (Desk, PathBuf, SeasonPackage, PathBuf) {
    let desk = Desk::new(target);
    let files = game(target);
    let archive = packed(target, &files);
    let package = listed(target, &files, &archive);
    let (done, game) = desk.unpack(Cursor::new(&archive), &package, &mut |_| Ok(()));
    assert_eq!(done, Ok(()));
    let profile = desk.at("my profile").join("329");
    (desk, game, package, profile)
}

/// Both small files of a patch are read before every start, and only there when
/// the release has them.
#[test]
fn a_patched_game_needs_its_files_as_they_were_signed() {
    for target in BOTH {
        let (desk, game, package, profile) = ready(target);
        let prepare = |package| play::prepare(&game, package, target, Renderer::Dx11, &profile);
        let mut patched = package.clone();
        for (n, path) in target.addons().into_iter().enumerate() {
            let bytes = format!("addon {n}").into_bytes();
            patched.files.push(PackageFile {
                path: path.into(),
                content_sha256: digest(&bytes),
                unpacked_bytes: bytes.len() as u64,
            });
        }
        assert_eq!(prepare(&patched), Err(NotReady::Damaged));
        let put = |changed: Option<usize>| {
            for (n, path) in target.addons().into_iter().enumerate() {
                let what = if changed == Some(n) { "ADDON" } else { "addon" };
                fs::write(game.join(path), format!("{what} {n}")).unwrap();
            }
        };
        put(None);
        assert!(prepare(&patched).is_ok());
        // The release before has none of them, so they don't belong there.
        let extra = target.addons().map(|path| game.join(path));
        let Err(NotReady::Extra(found)) = prepare(&package) else {
            panic!("started with PAKs that aren't listed");
        };
        let name = |path: &PathBuf| path.file_name().map(ToOwned::to_owned);
        assert!(found.iter().map(name).eq(extra.iter().map(name)));
        for n in 0..2 {
            // As long as the right one.
            put(Some(n));
            assert_eq!(prepare(&patched), Err(NotReady::Damaged));
            put(None);
            let at = game.join(target.addons()[n]);
            fs::remove_file(&at).unwrap();
            assert_eq!(prepare(&patched), Err(NotReady::Damaged));
            // With a second name, whoever writes there changes it.
            fs::write(desk.at("mine"), format!("addon {n}")).unwrap();
            fs::hard_link(desk.at("mine"), &at).unwrap();
            assert_eq!(prepare(&patched), Err(NotReady::Damaged));
            fs::remove_file(&at).unwrap();
            put(None);
        }
        // Another one, in both places the game looks.
        fs::create_dir_all(profile.join("Saved/Paks")).unwrap();
        for more in [
            game.join("UnrealTournament/Content/Paks/Other.pak"),
            profile.join("Saved/Paks/FrameCap427-WindowsNoEditor.pak"),
        ] {
            fs::write(&more, "addon 0").unwrap();
            assert!(matches!(prepare(&patched), Err(NotReady::Extra(found)) if found.len() == 1));
            fs::remove_file(&more).unwrap();
        }
        assert!(prepare(&patched).is_ok());
    }
}

/// Word for word what the packages' own scripts do for the main menu.
#[test]
fn the_game_is_started_like_its_own_script_does() {
    const REST: [&str; 8] = [
        "-playoffline",
        "-skiplastid",
        "-NoMCP",
        "-nosteam",
        "-NoMessaging",
        "-NoP4",
        "-SaveToUserDir",
        "-UTIsolatedProfile",
    ];
    const WINDOWS: &str = "UnrealTournament/Binaries/Win64/UnrealTournament-Win64-Shipping.exe";
    const LINUX: &str = "UnrealTournament/Binaries/Linux/UnrealTournament-Linux-Shipping";
    let linux = &["-vulkan", "-NoStartupMovies", "-nosplash", "-nohmd"][..];
    for (target, renderer, first, program) in [
        (
            Target::Windows,
            Renderer::default(),
            &["-d3d11", "-NoStartupMovies"][..],
            WINDOWS,
        ),
        (
            Target::Windows,
            Renderer::Dx12,
            &["-d3d12", "-NoStartupMovies"],
            WINDOWS,
        ),
        // Linux has the one, whatever was chosen.
        (Target::Linux, Renderer::Dx11, linux, LINUX),
        (Target::Linux, Renderer::Dx12, linux, LINUX),
    ] {
        let folder = match target {
            Target::Windows => "UnrealTournament/Binaries/Win64",
            Target::Linux => "",
        };
        let (_desk, game, package, profile) = ready(target);
        let plan = play::prepare(&game, &package, target, renderer, &profile).expect("ready");
        assert_eq!(plan.target(), target);
        assert_eq!(plan.program(), game.join(program));
        assert_eq!(
            plan.folder().components().count(),
            game.join(folder).components().count()
        );
        assert_eq!(
            plan.folder(),
            game.join(folder).components().collect::<PathBuf>()
        );
        let mut expected: Vec<String> =
            first.iter().chain(&REST).map(ToString::to_string).collect();
        expected.push(format!("-UserDir={}", profile.display()));
        expected.push(
            "-ini:Engine:[HTTP]:bEnableHttp=False,[OnlineSubsystem]:DefaultPlatformService=NULL"
                .into(),
        );
        let given: Vec<_> = plan
            .arguments()
            .iter()
            .map(|word| word.to_str().unwrap())
            .collect();
        assert_eq!(given, expected);
        // No practice match and no hub.
        assert!(!expected
            .iter()
            .any(|word| word.contains('?') || !word.starts_with('-')));
    }
}

#[test]
fn a_profile_gets_what_is_missing_and_keeps_the_rest() {
    let target = Target::Windows;
    let (desk, game, package, profile) = ready(target);
    play::prepare(&game, &package, target, Renderer::Dx11, &profile).unwrap();
    let settings = profile.join("Saved/Config/Mod.ini");
    let written = fs::read_to_string(&settings).unwrap();
    let lines: Vec<_> = written.lines().collect();
    assert_eq!(lines, ["[UTPUGS_STATS]", "SendStats=False"]);
    assert!(profile.join("Saved/Logs").is_dir());
    assert_eq!(tree(&desk.at("my profile")).len(), 1);

    // The player's own, even an empty one.
    for own in ["[UTPUGS_STATS]\nSendStats=True\n[Mine]\nA=1\n", ""] {
        fs::write(&settings, own).unwrap();
        fs::write(profile.join("Saved/Config/Input.ini"), "keys").unwrap();
        play::prepare(&game, &package, target, Renderer::Dx11, &profile).unwrap();
        assert_eq!(fs::read_to_string(&settings).unwrap(), own);
        assert_eq!(tree(&desk.at("my profile")).len(), 2);
    }

    // One that can't be made.
    fs::write(desk.at("in the way"), "").unwrap();
    let blocked = play::prepare(
        &game,
        &package,
        target,
        Renderer::Dx11,
        &desk.at("in the way/329"),
    );
    assert_eq!(blocked, Err(NotReady::Profile));
}

#[test]
fn a_game_with_other_paks_is_not_started() {
    for target in BOTH {
        let (desk, game, package, profile) = ready(target);
        let look = || {
            let checked = play::extra_paks(&game, &package, &profile).expect("readable");
            match play::prepare(&game, &package, target, Renderer::Dx11, &profile) {
                Ok(_) => assert_eq!(checked, Vec::<PathBuf>::new()),
                Err(NotReady::Extra(found)) => assert_eq!(found, checked),
                Err(other) => panic!("{other:?}"),
            }
            checked
        };
        // The browser's own are in the package and none of the game's.
        assert!(look().is_empty());
        let mut there = vec![
            game.join("UnrealTournament/Content/Paks/zz_custom.PAK"),
            profile.join("Saved/Paks/DownloadedPaks/a map.pak"),
            profile.join("Saved/mine.pak"),
        ];
        for path in &there {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "mine").unwrap();
        }
        // What the game would find through a link counts as well.
        fs::create_dir(desk.at("elsewhere")).unwrap();
        fs::write(desk.at("elsewhere/b.pak"), "mine").unwrap();
        link_folder(
            &desk.at("elsewhere"),
            &game.join("UnrealTournament/Content/Linked"),
        );
        link_folder(&desk.at("elsewhere"), &profile.join("Saved/Linked"));
        there.push(game.join("UnrealTournament/Content/Linked"));
        there.push(profile.join("Saved/Linked/b.pak"));
        // Other files of the player's are no reason.
        fs::write(game.join("UnrealTournament/Content/Paks/readme.txt"), "").unwrap();
        fs::write(profile.join("Saved/demo.replay"), "").unwrap();

        let plain = |paths: Vec<PathBuf>| -> std::collections::BTreeSet<PathBuf> {
            paths
                .into_iter()
                .map(|path| path.components().collect())
                .collect()
        };
        assert_eq!(plain(look()), plain(there.clone()));
        // Told, and nothing else.
        for path in there {
            assert!(path.exists(), "{path:?}");
        }
    }
}

#[test]
fn a_game_with_a_part_missing_is_not_started() {
    let target = Target::Linux;
    for change in [
        |path: &Path| fs::remove_file(path).unwrap(),
        |path: &Path| fs::write(path, "short").unwrap(),
    ] {
        for (path, _) in game(target).iter().filter(|(_, bytes)| !bytes.is_empty()) {
            let (_desk, game, package, profile) = ready(target);
            change(&game.join(path));
            let refused = play::prepare(&game, &package, target, Renderer::Dx11, &profile);
            assert_eq!(refused, Err(NotReady::Damaged), "{path}");
            // And nothing is made for it.
            assert!(!profile.exists());
        }
    }
}

/// A changed program of the same length isn't run. The game's own content is
/// too much to read before every start.
#[test]
fn a_changed_program_is_not_started() {
    for target in BOTH {
        let run = |path: &str| path == target.program() || target.programs().contains(&path);
        for (path, bytes) in game(target).iter().filter(|(_, bytes)| !bytes.is_empty()) {
            let (_desk, game, package, profile) = ready(target);
            let mut changed = bytes.clone();
            changed[3] ^= 1;
            fs::write(game.join(path), changed).unwrap();
            let refused = play::prepare(&game, &package, target, Renderer::Dx11, &profile);
            assert_eq!(refused == Err(NotReady::Damaged), run(path), "{path}");
        }
    }
}

/// Starts this test program in place of the game: once asked for something it
/// can do, once for something it can't.
#[test]
fn a_program_that_ends_at_once_is_noticed() {
    let own = std::env::current_exe().unwrap();
    let plan = |arguments: &[&str]| play::plan_for_tests(&own, arguments);
    assert!(play::start(&plan(&["--list"]), None).is_ok());
    assert_eq!(
        play::start(&plan(&["--no-such-word"]), None),
        Err(NotStarted::Ended)
    );
    let gone = play::plan_for_tests(&own.with_file_name("not there.exe"), &[]);
    assert_eq!(play::start(&gone, None), Err(NotStarted::Failed));
    let folder = play::plan_for_tests(own.parent().unwrap(), &[]);
    assert_eq!(play::start(&folder, None), Err(NotStarted::Forbidden));
}

/// What arrives in the game's process, by asking there. This test starts itself
/// as the launcher, by somebody who left it a name, a password and an add-on's
/// setting. That one starts itself again as the game, which looks around.
#[test]
fn the_games_process_gets_the_name_and_nothing_private() {
    const THIS: &str = "season::tests::the_games_process_gets_the_name_and_nothing_private";
    const LEFT: [(&str, &str); 4] = [
        ("UT_S6_PLAYER_NAME", "somebody_else"),
        ("NCP_AUTH_PASSWORD", "hunter2"),
        ("NCP_CONVERGENCE_MODE", "on"),
        ("VIVOX_RELAY_HOST", "elsewhere"),
    ];
    let own = std::env::current_exe().unwrap();
    let is = |role: &str| std::env::args().any(|word| word == role);
    // Something ordinary the game is to inherit: what it should find.
    let finds = std::env::var("SEASON_TEST_FINDS").ok();

    if is("as-the-game") {
        let finds = finds.expect("inherited");
        let name = std::env::var("UT_S6_PLAYER_NAME").ok();
        assert_eq!(name.unwrap_or_default(), finds);
        for (private, _) in &LEFT[1..] {
            assert!(std::env::var_os(private).is_none(), "{private}");
        }
        assert!(finds.is_empty() || !std::env::args().any(|word| word.contains(&finds)));
        return;
    }
    if is("as-the-launcher") {
        let name = std::env::var("SEASON_TEST_SAYS").expect("given");
        let plan = play::plan_for_tests(&own, &["--exact", THIS, "as-the-game"]);
        let started = play::start(&plan, PlayerName::parse(&name).as_ref());
        // The launcher's own environment is as it was.
        for (name, value) in LEFT {
            assert_eq!(std::env::var(name).as_deref(), Ok(value));
        }
        assert!(started.is_ok());
        return;
    }
    // Neither, and yet started by this test: that would never end.
    assert_eq!(finds, None);
    for (says, finds, right) in [
        ("quiet_fox.7", "quiet_fox.7", true),
        ("", "", true),
        ("not a name", "", true),
        // And it is noticed when something else arrives.
        ("quiet_fox.7", "", false),
        ("quiet_fox.7", "somebody_else", false),
        ("", "somebody_else", false),
    ] {
        let ended = std::process::Command::new(&own)
            .args(["--exact", THIS, "as-the-launcher"])
            .envs(LEFT)
            .env("SEASON_TEST_SAYS", says)
            .env("SEASON_TEST_FINDS", finds)
            .output()
            .unwrap();
        assert_eq!(ended.status.success(), right, "{says:?} {finds:?}");
    }
}
