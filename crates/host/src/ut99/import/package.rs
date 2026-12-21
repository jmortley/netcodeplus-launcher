//! Checking a crosshair or hit sound pack before the import copies it from
//! the other folder.
//!
//! A crosshair or hit sound pack is the player's own file, as it was in
//! their other install, and the launcher does not stand in its way. It is
//! copied when it is a package the game can read at all: at most
//! [`MAX_PACK_BYTES`], starting with the package tag, with name, import and
//! export tables that read completely (a port of `read_exports` of
//! FragMath's `scripts/ut/assemble-launcher-preset.py`). Its kind follows
//! from where it goes: a `.utx` from `Textures`, a `.uax` from `Sounds`.
//! What it holds is not judged. Where it may go (never over a file, never
//! under a reserved name) is decided by [`super::plan`].

use thiserror::Error;

/// The largest pack the import copies.
pub const MAX_PACK_BYTES: u64 = 16 * 1024 * 1024;

/// Tag at the start of every Unreal package.
const PACKAGE_TAG: u32 = 0x9E2A_83C1;

/// The most entries a table may have; real packs have a few hundred.
const MAX_TABLE: usize = 100_000;

/// Why a pack is not copied.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PackRefused {
    /// Larger than [`MAX_PACK_BYTES`].
    #[error("it is larger than 16 MB")]
    TooLarge,
    /// Not an Unreal package, or its tables don't read.
    #[error("it isn't a package the game can read")]
    Unreadable,
}

/// One object a package defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    /// Its outer groups, then its name, without the package's name.
    pub path: Vec<String>,
    /// The package of its class, when the class is imported.
    pub class_package: Option<String>,
    /// Its class's name (`Class` for a class the pack defines).
    pub class: String,
    /// Its class is defined in the pack itself (or it is a class).
    pub local_class: bool,
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn i32(&mut self) -> Option<i32> {
        let bytes = self.data.get(self.pos..self.pos.checked_add(4)?)?;
        self.pos += 4;
        Some(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        let end = self.pos.checked_add(n)?;
        (end <= self.data.len()).then(|| self.pos = end)
    }

    /// The engine's variable-length signed integer.
    fn compact(&mut self) -> Option<i64> {
        let first = self.byte()?;
        let negative = first & 0x80 != 0;
        let mut value = i64::from(first & 0x3F);
        if first & 0x40 != 0 {
            let mut shift = 6;
            loop {
                let b = self.byte()?;
                value |= i64::from(b & 0x7F) << shift;
                shift += 7;
                if b & 0x80 == 0 {
                    break;
                }
                if shift > 34 {
                    return None;
                }
            }
        }
        Some(if negative { -value } else { value })
    }
}

fn table(data: &[u8], at: usize) -> Option<(usize, usize)> {
    let mut c = Cursor { data, pos: at };
    let count = usize::try_from(c.i32()?).ok()?;
    let offset = usize::try_from(c.i32()?).ok()?;
    (count <= MAX_TABLE && offset <= data.len()).then_some((count, offset))
}

fn name_at(names: &[String], index: i64) -> Option<&str> {
    names.get(usize::try_from(index).ok()?).map(String::as_str)
}

/// The objects the package in `data` defines, from its name, import and
/// export tables. `None` when it is not a package or its tables don't read.
#[must_use]
pub fn read_exports(data: &[u8]) -> Option<Vec<Export>> {
    let mut head = Cursor { data, pos: 0 };
    if u32::from_le_bytes(data.get(..4)?.try_into().ok()?) != PACKAGE_TAG {
        return None;
    }
    head.skip(4)?;
    let version = u16::from_le_bytes(data.get(4..6)?.try_into().ok()?);
    let (name_count, name_offset) = table(data, 12)?;
    let (export_count, export_offset) = table(data, 20)?;
    let (import_count, import_offset) = table(data, 28)?;

    let mut c = Cursor {
        data,
        pos: name_offset,
    };
    let mut names = Vec::with_capacity(name_count);
    for _ in 0..name_count {
        let raw = if version >= 64 {
            let len = usize::try_from(c.compact()?).ok()?;
            let raw = data.get(c.pos..c.pos.checked_add(len)?)?;
            c.skip(len)?;
            raw
        } else {
            let end = c.pos + data.get(c.pos..)?.iter().position(|&b| b == 0)?;
            let raw = &data[c.pos..=end];
            c.pos = end + 1;
            raw
        };
        let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
        names.push(raw.iter().map(|&b| char::from(b)).collect::<String>());
        c.skip(4)?;
    }

    // (class name, object name, outer)
    let mut imports = Vec::with_capacity(import_count);
    let mut c = Cursor {
        data,
        pos: import_offset,
    };
    for _ in 0..import_count {
        c.compact()?;
        let class = name_at(&names, c.compact()?)?.to_string();
        let outer = c.i32()?;
        let object = name_at(&names, c.compact()?)?.to_string();
        imports.push((class, object, outer));
    }

    // (class index, outer, object name)
    let mut raw = Vec::with_capacity(export_count);
    let mut c = Cursor {
        data,
        pos: export_offset,
    };
    for _ in 0..export_count {
        let class = c.compact()?;
        c.compact()?;
        let outer = c.i32()?;
        let name = name_at(&names, c.compact()?)?.to_string();
        c.skip(4)?;
        if c.compact()? > 0 {
            c.compact()?;
        }
        raw.push((class, outer, name));
    }

    let import = |index: i64| -> Option<&(String, String, i32)> {
        imports.get(usize::try_from(-index - 1).ok()?)
    };
    raw.iter()
        .map(|(class, outer, name)| {
            let mut path = vec![name.clone()];
            let mut at = *outer;
            let mut steps = 0;
            while at > 0 && steps < raw.len() {
                let (_, next, n) = raw.get(usize::try_from(at - 1).ok()?)?;
                path.push(n.clone());
                at = *next;
                steps += 1;
            }
            path.reverse();
            let (class_name, class_package, local) = match *class {
                0 => ("Class".to_string(), None, true),
                i if i < 0 => {
                    let (_, object, outer) = import(i)?;
                    let package = (*outer < 0)
                        .then(|| import(i64::from(*outer)).map(|(_, p, _)| p.clone()))
                        .flatten();
                    (object.clone(), package, false)
                }
                i => {
                    let (_, _, n) = raw.get(usize::try_from(i - 1).ok()?)?;
                    (n.clone(), None, true)
                }
            };
            Some(Export {
                path,
                class_package,
                class: class_name,
                local_class: local,
            })
        })
        .collect()
}

/// Check that `data` is a pack the import may copy (see the module docs).
///
/// # Errors
///
/// [`PackRefused`], for the first rule the pack breaks.
pub fn check(data: &[u8]) -> Result<(), PackRefused> {
    if data.len() as u64 > MAX_PACK_BYTES {
        return Err(PackRefused::TooLarge);
    }
    read_exports(data).ok_or(PackRefused::Unreadable)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn compact(out: &mut Vec<u8>, value: i64) {
        let negative = value < 0;
        let mut v = value.unsigned_abs();
        let mut first = (v & 0x3F) as u8;
        if negative {
            first |= 0x80;
        }
        v >>= 6;
        if v > 0 {
            first |= 0x40;
        }
        out.push(first);
        while v > 0 {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v > 0 {
                b |= 0x80;
            }
            out.push(b);
        }
    }

    /// A small version-69 package: `imports` as (class package, class,
    /// outer import (1-based, negative) or 0, object), `exports` as (class
    /// index, outer export (1-based) or 0, name).
    pub(crate) fn package(
        imports: &[(&str, &str, i32, &str)],
        exports: &[(i64, i32, &str)],
    ) -> Vec<u8> {
        let mut names: Vec<String> = Vec::new();
        let mut name = |n: &str| -> i64 {
            if let Some(i) = names.iter().position(|x| x == n) {
                return i as i64;
            }
            names.push(n.to_string());
            (names.len() - 1) as i64
        };
        let imports: Vec<(i64, i64, i32, i64)> = imports
            .iter()
            .map(|(cp, c, o, n)| (name(cp), name(c), *o, name(n)))
            .collect();
        let exports: Vec<(i64, i32, i64)> =
            exports.iter().map(|(c, o, n)| (*c, *o, name(n))).collect();
        let mut body = Vec::new();
        let name_offset = 64;
        for n in &names {
            compact(&mut body, n.len() as i64 + 1);
            body.extend_from_slice(n.as_bytes());
            body.push(0);
            body.extend_from_slice(&0u32.to_le_bytes());
        }
        let import_offset = name_offset + body.len();
        for (cp, c, o, n) in &imports {
            compact(&mut body, *cp);
            compact(&mut body, *c);
            body.extend_from_slice(&o.to_le_bytes());
            compact(&mut body, *n);
        }
        let export_offset = name_offset + body.len();
        for (c, o, n) in &exports {
            compact(&mut body, *c);
            compact(&mut body, 0);
            body.extend_from_slice(&o.to_le_bytes());
            compact(&mut body, *n);
            body.extend_from_slice(&0u32.to_le_bytes());
            compact(&mut body, 0);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&PACKAGE_TAG.to_le_bytes());
        out.extend_from_slice(&69u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for (count, offset) in [
            (names.len(), name_offset),
            (exports.len(), export_offset),
            (imports.len(), import_offset),
        ] {
            out.extend_from_slice(&(count as i32).to_le_bytes());
            out.extend_from_slice(&(offset as i32).to_le_bytes());
        }
        out.resize(name_offset, 0);
        out.extend_from_slice(&body);
        out
    }

    /// A texture pack with `Pack.Group.Cross` (a texture) and its palette.
    pub(crate) fn texture_pack() -> Vec<u8> {
        package(
            &[
                ("Core", "Package", 0, "Core"),
                ("Core", "Package", 0, "Engine"),
                ("Core", "Class", -2, "Texture"),
                ("Core", "Class", -2, "Palette"),
                ("Core", "Class", -1, "Package"),
            ],
            &[(-5, 0, "Group"), (-3, 1, "Cross"), (-4, 1, "CrossPal")],
        )
    }

    /// A sound pack with `Pack.(All).Ding`.
    pub(crate) fn sound_pack() -> Vec<u8> {
        package(
            &[
                ("Core", "Package", 0, "Core"),
                ("Core", "Package", 0, "Engine"),
                ("Core", "Class", -2, "Sound"),
                ("Core", "Class", -1, "Package"),
            ],
            &[(-4, 0, "(All)"), (-3, 1, "Ding")],
        )
    }

    #[test]
    fn texture_and_sound_packs_pass() {
        assert_eq!(check(&texture_pack()), Ok(()));
        assert_eq!(check(&sound_pack()), Ok(()));
        let exports = read_exports(&texture_pack()).unwrap();
        assert_eq!(exports[1].path, ["Group", "Cross"]);
        assert_eq!(exports[1].class, "Texture");
    }

    #[test]
    fn a_truncated_pack_or_a_wrong_tag_is_refused() {
        let pack = texture_pack();
        assert_eq!(check(&pack[..pack.len() - 3]), Err(PackRefused::Unreadable));
        let mut wrong = pack.clone();
        wrong[0] ^= 1;
        assert_eq!(check(&wrong), Err(PackRefused::Unreadable));
        assert_eq!(check(&[]), Err(PackRefused::Unreadable));
    }

    /// What a custom pack holds is not judged: one made in the editor with
    /// a class and its script text, as PG's own crosshair pack has, passes.
    #[test]
    fn a_pack_with_a_class_or_script_text_passes() {
        let made_in_editor = package(
            &[
                ("Core", "Package", 0, "Core"),
                ("Core", "Package", 0, "Engine"),
                ("Core", "Class", -2, "Texture"),
                ("Core", "Class", -1, "TextBuffer"),
            ],
            &[(-3, 0, "Cross"), (0, 0, "Mine"), (-4, 2, "ScriptText")],
        );
        assert_eq!(check(&made_in_editor), Ok(()));
    }

    #[test]
    fn a_pack_over_the_limit_is_refused() {
        let mut pack = texture_pack();
        pack.resize(MAX_PACK_BYTES as usize + 1, 0);
        assert_eq!(check(&pack), Err(PackRefused::TooLarge));
        pack.truncate(MAX_PACK_BYTES as usize);
        assert_eq!(check(&pack), Ok(()));
    }

    /// Every pack PG's preset ships reads, with the classes FragMath's
    /// Python reader lists for them. Needs a FragMath checkout:
    /// `FRAGMATH_PRESET_DIR` set to its `launcher/ut99/preset`.
    #[test]
    #[ignore = "reads the preset packs of a FragMath checkout"]
    fn the_shipped_preset_packs_read_as_the_python_reader_reads_them() {
        let dir = std::path::PathBuf::from(std::env::var("FRAGMATH_PRESET_DIR").unwrap())
            .join("packages");
        let read = |p: &str| std::fs::read(dir.join(p)).unwrap();
        let classes = |p: &str| {
            let mut c: Vec<String> = read_exports(&read(p))
                .unwrap()
                .into_iter()
                .map(|e| e.class)
                .collect();
            c.sort();
            c.dedup();
            c
        };
        assert_eq!(
            classes("Sounds/finalzjehitsounds.uax"),
            ["Package", "Sound"]
        );
        assert_eq!(classes("Textures/CrossDot.utx"), ["Palette", "Texture"]);
        assert_eq!(
            classes("Textures/ZaxXHair.utx"),
            ["Class", "Palette", "TextBuffer", "Texture"]
        );
        for pack in [
            "Textures/CrossDot.utx",
            "Textures/CustomXHair.utx",
            "Textures/1337patsui.utx",
            "Textures/ZaxXHair.utx",
            "Sounds/finalzjehitsounds.uax",
            "Sounds/xgamesoundz.uax",
        ] {
            assert_eq!(check(&read(pack)), Ok(()), "{pack}");
        }
    }
}
