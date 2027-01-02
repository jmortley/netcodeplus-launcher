//! The game's binary player profile: reading it, and writing it back with a few
//! values changed.
//!
//! Both games write the same kind of file (`FObjectAndNameAsStringProxyArchive`):
//! a magic number, the engine's file version, and then the properties of one
//! object, each with its name, its type and its length. UT4 4.15 writes version
//! 511 and the season's game 522. Between the two, everything this launcher
//! touches is laid out the same; texts are not, so a text is never taken apart,
//! let alone moved from one file to the other. It is skipped by its length.
//!
//! [`Profile`] keeps the bytes of everything it has no name for, so a profile
//! that is read and written is the same file again. [`Profile::read`] makes sure
//! of that before it returns one.
//!
//! What a missing property means is from the games' sources: a property of the
//! object itself, or of a structure in it, is left out when it has its default.
//! Entries of lists and maps always have all of theirs, so one that lacks
//! something was not written by the game.

use std::collections::HashSet;

/// The file version UT4 4.15 writes.
pub(super) const CLASSIC: i32 = 511;
/// The file version the season's game writes.
pub(super) const SEASON: i32 = 522;
/// The largest profile that is read. Real ones have about 60 KB.
pub(super) const MAX_BYTES: usize = 4 * 1024 * 1024;

const MAGIC: u32 = 0xBEEF_0001;
/// How deep structures may be in each other. The game's go to 4.
const MAX_DEPTH: u32 = 8;
/// The most entries of a list or a map.
const MAX_ENTRIES: usize = 4096;
/// The longest name or text, in bytes.
const MAX_TEXT: usize = 64 * 1024;
/// `None`, which ends a structure.
const END: &[u8] = b"\x05\0\0\0None\0";
/// After the object's properties: no GUID follows.
const TAIL: &[u8] = &[0; 4];

/// The structures that are written property by property. Of any other one only
/// the length is known, and it stays as it is.
const TAGGED: [&str; 8] = [
    "WeaponCustomizationInfo",
    "KeyConfigurationInfo",
    "Key",
    "InputActionKeyMapping",
    "InputAxisKeyMapping",
    "CustomKeyBinding",
    "UTChallengeResult",
    "UTDailyChallengeUnlock",
];
/// The one map whose values are looked into. The file doesn't say what
/// structure they are.
pub(super) const WEAPONS: &str = "WeaponCustomizations";

/// The order in which the game writes the properties this launcher may have to
/// add, and what it writes between them.
pub(super) const OBJECT_ORDER: [&str; 20] = [
    "bSuppressToastsInGame",
    "bCustomWeaponCrosshairs",
    "bSingleCustomWeaponCrosshair",
    "bAutoWeaponSwitch",
    "WeaponHand",
    "SingleCustomWeaponCrosshair",
    "WeaponWheelMapping",
    "WeaponCustomizations",
    "WeaponSkins",
    "GameActions",
    "bEnableMouseSmoothing",
    "bInvertMouse",
    "MouseAcceleration",
    "MouseAccelerationPower",
    "MouseAccelerationMax",
    "DoubleClickTime",
    "MouseSensitivity",
    "MaxDodgeClickTimeValue",
    "bEnableDoubleTapDodge",
    "TutorialMask",
];
pub(super) const WEAPON_ORDER: [&str; 7] = [
    "WeaponCustomizationTag",
    "WeaponGroup",
    "WeaponAutoSwitchPriority",
    "DefaultCrosshairTag",
    "CrosshairTag",
    "CrosshairScaleOverride",
    "CrosshairColorOverride",
];

/// Why a profile can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProfileError {
    /// Of another version, or with something in it this launcher doesn't know
    /// how to treat.
    Unsupported,
    /// The lengths and counts in it don't fit together.
    Damaged,
}

type Read<T> = Result<T, ProfileError>;

/// A name as the game compares them.
pub(super) fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// A property's tag as it is in the file. Only the length of what follows it is
/// ever written anew.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Head {
    bytes: Vec<u8>,
    len_at: usize,
}

impl Head {
    fn new(name: &str, kind: &str, rest: &[u8]) -> Self {
        let mut bytes = Vec::new();
        put_text(&mut bytes, name);
        put_text(&mut bytes, kind);
        let len_at = bytes.len();
        // The length, the place in a fixed array, and no GUID at the end.
        bytes.extend([0; 8]);
        bytes.extend(rest);
        bytes.push(0);
        Self { bytes, len_at }
    }

    fn write(&self, len: usize, out: &mut Vec<u8>) {
        let len = i32::try_from(len).unwrap_or(i32::MAX).to_le_bytes();
        out.extend(&self.bytes[..self.len_at]);
        out.extend(len);
        out.extend(&self.bytes[self.len_at + len.len()..]);
    }
}

/// What a tag says.
struct Tag {
    head: Head,
    name: String,
    kind: String,
    /// The structure's name, or the type of a list's entries or a map's keys.
    of: String,
    /// The type of a map's values.
    to: String,
    index: i32,
    len: usize,
}

/// What a property has.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Body {
    /// Bytes this launcher has no reason to look into.
    Raw(Vec<u8>),
    Fields(Vec<Property>),
    /// A list of structures, with the one tag all of them share.
    List(Head, Vec<Vec<Property>>),
    /// A map from names to structures. The name as it is in the file, too.
    Map(Vec<(String, Vec<u8>, Vec<Property>)>),
}

/// One property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Property {
    name: String,
    kind: String,
    of: String,
    index: i32,
    head: Head,
    body: Body,
}

/// A whole profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Profile {
    version: i32,
    pub(super) fields: Vec<Property>,
}

impl Profile {
    /// The profile in `bytes`, if it is one of `version` and this launcher would
    /// write exactly the same file.
    pub(super) fn read(bytes: &[u8], version: i32) -> Read<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(ProfileError::Unsupported);
        }
        let mut input = Input { bytes };
        // One without the number is from before the files had a version.
        if input.array()? != MAGIC.to_le_bytes() || input.int()? != version {
            return Err(ProfileError::Unsupported);
        }
        let fields = input.fields(0)?;
        if input.bytes.len() == TAIL.len() && input.bytes != TAIL {
            return Err(ProfileError::Unsupported);
        }
        let profile = Self { version, fields };
        if input.bytes != TAIL || profile.bytes() != bytes {
            return Err(ProfileError::Damaged);
        }
        Ok(profile)
    }

    /// The profile as a file.
    pub(super) fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(MAGIC.to_le_bytes());
        out.extend(self.version.to_le_bytes());
        write_fields(&self.fields, &mut out);
        out.extend(TAIL);
        out
    }
}

fn write_fields(fields: &[Property], out: &mut Vec<u8>) {
    for property in fields {
        property.write(out);
    }
    out.extend(END);
}

fn put_text(out: &mut Vec<u8>, text: &str) {
    debug_assert!(text.is_ascii() && !text.contains('\0'));
    let len = i32::try_from(text.len() + 1).unwrap_or(i32::MAX);
    out.extend(len.to_le_bytes());
    out.extend(text.as_bytes());
    out.push(0);
}

/// What is left to read.
struct Input<'a> {
    bytes: &'a [u8],
}

impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> Read<&'a [u8]> {
        let (taken, rest) = self
            .bytes
            .split_at_checked(len)
            .ok_or(ProfileError::Damaged)?;
        self.bytes = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Read<[u8; N]> {
        let taken = self.take(N)?;
        taken.try_into().map_err(|_| ProfileError::Damaged)
    }

    fn int(&mut self) -> Read<i32> {
        self.array().map(i32::from_le_bytes)
    }

    /// A count of entries, each of which takes at least `each` bytes.
    fn count(&mut self, each: usize) -> Read<usize> {
        let count = usize::try_from(self.int()?).map_err(|_| ProfileError::Damaged)?;
        if count > self.bytes.len() / each {
            return Err(ProfileError::Damaged);
        }
        if count > MAX_ENTRIES {
            return Err(ProfileError::Unsupported);
        }
        Ok(count)
    }

    /// A text: its length with the zero at its end, and then one byte for each
    /// character, or two with a negative length.
    fn text(&mut self) -> Read<String> {
        let len = self.int()?;
        let size = usize::try_from(len.unsigned_abs()).map_err(|_| ProfileError::Damaged)?;
        if size > MAX_TEXT {
            return Err(ProfileError::Damaged);
        }
        if len >= 0 {
            return match self.take(size)?.split_last() {
                None => Ok(String::new()),
                Some((0, text)) if !text.contains(&0) => {
                    Ok(text.iter().map(|byte| char::from(*byte)).collect())
                }
                Some(_) => Err(ProfileError::Damaged),
            };
        }
        let units: Vec<u16> = self
            .take(size * 2)?
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        match units.split_last() {
            Some((0, text)) if !text.contains(&0) => Ok(String::from_utf16_lossy(text)),
            _ => Err(ProfileError::Damaged),
        }
    }

    /// A name that something is found by.
    fn name(&mut self) -> Read<String> {
        let name = self.text()?;
        if name.is_empty() {
            return Err(ProfileError::Damaged);
        }
        Ok(name)
    }

    /// The next tag, or `None` at the end of a structure.
    fn tag(&mut self) -> Read<Option<Tag>> {
        let all = self.bytes;
        let read = |rest: &Self| all.len() - rest.bytes.len();
        let name = self.name()?;
        if fold(&name) == "none" {
            return Ok(None);
        }
        let kind = self.name()?;
        let len_at = read(self);
        let len = usize::try_from(self.int()?).map_err(|_| ProfileError::Damaged)?;
        let index = self.int()?;
        if index < 0 {
            return Err(ProfileError::Damaged);
        }
        let (mut of, mut to) = (String::new(), String::new());
        match kind.as_str() {
            "StructProperty" => {
                of = self.name()?;
                self.take(16)?;
            }
            "BoolProperty" => {
                if self.array::<1>()?[0] > 1 {
                    return Err(ProfileError::Damaged);
                }
            }
            "ByteProperty" | "EnumProperty" | "ArrayProperty" | "SetProperty" => {
                of = self.name()?;
            }
            "MapProperty" => {
                of = self.name()?;
                to = self.name()?;
            }
            _ => {}
        }
        match self.array()? {
            [0] => {}
            [1] => {
                self.take(16)?;
            }
            [_] => return Err(ProfileError::Damaged),
        }
        let head = Head {
            bytes: all[..read(self)].to_vec(),
            len_at,
        };
        Ok(Some(Tag {
            head,
            name,
            kind,
            of,
            to,
            index,
            len,
        }))
    }

    /// The properties of one structure, to its end.
    fn fields(&mut self, depth: u32) -> Read<Vec<Property>> {
        if depth > MAX_DEPTH {
            return Err(ProfileError::Unsupported);
        }
        let mut fields = Vec::new();
        let mut seen = HashSet::new();
        while let Some(tag) = self.tag()? {
            // Two of one name: nobody could say which one counts.
            if !seen.insert((fold(&tag.name), tag.index)) {
                return Err(ProfileError::Damaged);
            }
            let mut inside = Input {
                bytes: self.take(tag.len)?,
            };
            let body = inside.body(&tag, depth)?;
            if !inside.bytes.is_empty() {
                return Err(ProfileError::Damaged);
            }
            fields.push(Property {
                name: tag.name,
                kind: tag.kind,
                of: tag.of,
                index: tag.index,
                head: tag.head,
                body,
            });
        }
        Ok(fields)
    }

    /// Everything that is left, which is what `tag` announced.
    fn body(&mut self, tag: &Tag, depth: u32) -> Read<Body> {
        let all = self.bytes;
        match tag.kind.as_str() {
            "BoolProperty" => {}
            "Int8Property" => drop(self.take(1)?),
            "Int16Property" | "UInt16Property" => drop(self.take(2)?),
            "IntProperty" | "UInt32Property" | "FloatProperty" => drop(self.take(4)?),
            "Int64Property" | "UInt64Property" | "DoubleProperty" => drop(self.take(8)?),
            "NameProperty" | "StrProperty" => drop(self.text()?),
            "ByteProperty" if fold(&tag.of) == "none" => drop(self.take(1)?),
            "ByteProperty" | "EnumProperty" => drop(self.name()?),
            "StructProperty" => match tag.of.as_str() {
                "LinearColor" => drop(self.take(16)?),
                "DateTime" => drop(self.take(8)?),
                name if TAGGED.contains(&name) => return Ok(Body::Fields(self.fields(depth + 1)?)),
                _ => self.bytes = &[],
            },
            "ArrayProperty" if tag.of == "StructProperty" => return self.list(tag, depth),
            "MapProperty" if tag.name.eq_ignore_ascii_case(WEAPONS) => return self.map(tag, depth),
            _ => self.bytes = &[],
        }
        Ok(Body::Raw(all[..all.len() - self.bytes.len()].to_vec()))
    }

    fn list(&mut self, tag: &Tag, depth: u32) -> Read<Body> {
        let all = self.bytes;
        let count = self.count(END.len())?;
        let inner = self.tag()?.ok_or(ProfileError::Damaged)?;
        if fold(&inner.name) != fold(&tag.name)
            || inner.kind != "StructProperty"
            || inner.index != 0
            || inner.len != self.bytes.len()
        {
            return Err(ProfileError::Damaged);
        }
        if !TAGGED.contains(&inner.of.as_str()) {
            self.bytes = &[];
            return Ok(Body::Raw(all.to_vec()));
        }
        let items = (0..count)
            .map(|_| self.fields(depth + 1))
            .collect::<Read<_>>()?;
        Ok(Body::List(inner.head, items))
    }

    fn map(&mut self, tag: &Tag, depth: u32) -> Read<Body> {
        if tag.of != "NameProperty" || tag.to != "StructProperty" {
            return Err(ProfileError::Unsupported);
        }
        // Keys to take out of the defaults. The defaults have none.
        if self.int()? != 0 {
            return Err(ProfileError::Unsupported);
        }
        let count = self.count(END.len())?;
        let mut entries = Vec::new();
        for _ in 0..count {
            let all = self.bytes;
            let key = self.name()?;
            let raw = all[..all.len() - self.bytes.len()].to_vec();
            entries.push((key, raw, self.fields(depth + 1)?));
        }
        Ok(Body::Map(entries))
    }
}

impl Property {
    fn write(&self, out: &mut Vec<u8>) {
        let mut body = Vec::new();
        match &self.body {
            Body::Raw(bytes) => body.extend(bytes),
            Body::Fields(fields) => write_fields(fields, &mut body),
            Body::List(head, items) => {
                let mut all = Vec::new();
                for item in items {
                    write_fields(item, &mut all);
                }
                body.extend(i32::try_from(items.len()).unwrap_or(i32::MAX).to_le_bytes());
                head.write(all.len(), &mut body);
                body.extend(all);
            }
            Body::Map(entries) => {
                body.extend([0; 4]);
                body.extend(
                    i32::try_from(entries.len())
                        .unwrap_or(i32::MAX)
                        .to_le_bytes(),
                );
                for (_, key, fields) in entries {
                    body.extend(key);
                    write_fields(fields, &mut body);
                }
            }
        }
        self.head.write(body.len(), out);
        out.extend(body);
    }

    fn new(name: &str, kind: &str, of: &str, body: Body) -> Self {
        let mut rest = Vec::new();
        match kind {
            "StructProperty" => {
                put_text(&mut rest, of);
                rest.extend([0; 16]);
            }
            "BoolProperty" => rest.push(0),
            _ => {}
        }
        Self {
            name: name.to_string(),
            kind: kind.to_string(),
            of: of.to_string(),
            index: 0,
            head: Head::new(name, kind, &rest),
            body,
        }
    }

    /// Where the value of a `BoolProperty` is: in its tag.
    fn flag_at(&self) -> usize {
        self.head.len_at + 8
    }
}

/// A value this launcher may take from one profile to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Value {
    Flag(bool),
    /// The bits of a `float`, so that it stays exactly what it was.
    Float(u32),
    Name(String),
    /// The four floats of an `FLinearColor`, as they are in the file.
    Color([u8; 16]),
}

impl Value {
    fn kind(&self) -> (&'static str, &'static str) {
        match self {
            Self::Flag(_) => ("BoolProperty", ""),
            Self::Float(_) => ("FloatProperty", ""),
            Self::Name(_) => ("NameProperty", ""),
            Self::Color(_) => ("StructProperty", "LinearColor"),
        }
    }

    fn set(&self, property: &mut Property) {
        match self {
            Self::Flag(on) => {
                let at = property.flag_at();
                property.head.bytes[at] = u8::from(*on);
            }
            Self::Float(bits) => property.body = Body::Raw(bits.to_le_bytes().to_vec()),
            Self::Color(bytes) => property.body = Body::Raw(bytes.to_vec()),
            Self::Name(name) => {
                let mut text = Vec::new();
                put_text(&mut text, name);
                property.body = Body::Raw(text);
            }
        }
    }
}

/// The place of the property `name`. Two of them in a fixed array is not what
/// any of these is.
fn find(fields: &[Property], name: &str) -> Read<Option<usize>> {
    let mut found = None;
    for (at, property) in fields.iter().enumerate() {
        if fold(&property.name) == fold(name) {
            if property.index != 0 {
                return Err(ProfileError::Unsupported);
            }
            found = Some(at);
        }
    }
    Ok(found)
}

fn of_kind(property: &Property, (kind, of): (&str, &str)) -> Read<()> {
    let right = property.kind == kind && (kind != "StructProperty" || property.of == of);
    right.then_some(()).ok_or(ProfileError::Unsupported)
}

/// The value of `name`, or `None` when it isn't there. `like` says of what kind
/// it has to be.
pub(super) fn get(fields: &[Property], name: &str, like: &Value) -> Read<Option<Value>> {
    let Some(at) = find(fields, name)? else {
        return Ok(None);
    };
    let property = &fields[at];
    of_kind(property, like.kind())?;
    let Body::Raw(bytes) = &property.body else {
        return Err(ProfileError::Unsupported);
    };
    let mut input = Input { bytes };
    Ok(Some(match like {
        Value::Flag(_) => Value::Flag(property.head.bytes[property.flag_at()] == 1),
        Value::Float(_) => Value::Float(u32::from_le_bytes(input.array()?)),
        Value::Color(_) => Value::Color(input.array()?),
        Value::Name(_) => {
            let name = input.text()?;
            // An empty name is no name.
            Value::Name(if name.is_empty() { "None".into() } else { name })
        }
    }))
}

/// Give `name` a value. A property that isn't there yet is put where the game
/// would write it, by `order`.
pub(super) fn set(
    fields: &mut Vec<Property>,
    order: &[&str],
    name: &str,
    value: &Value,
) -> Read<()> {
    let (kind, of) = value.kind();
    let at = match find(fields, name)? {
        Some(at) => at,
        None => insert(fields, order, name, kind, of, Body::Raw(Vec::new())),
    };
    of_kind(&fields[at], (kind, of))?;
    value.set(&mut fields[at]);
    Ok(())
}

fn insert(
    fields: &mut Vec<Property>,
    order: &[&str],
    name: &str,
    kind: &str,
    of: &str,
    body: Body,
) -> usize {
    let place = |name: &str| order.iter().position(|one| one.eq_ignore_ascii_case(name));
    let own = place(name);
    let at = fields
        .iter()
        .position(|other| place(&other.name) > own)
        .unwrap_or(fields.len());
    fields.insert(at, Property::new(name, kind, of, body));
    at
}

/// The properties of the structure `name`, or `None` when it isn't there.
pub(super) fn structure<'a>(
    fields: &'a [Property],
    name: &str,
    of: &str,
) -> Read<Option<&'a [Property]>> {
    let Some(at) = find(fields, name)? else {
        return Ok(None);
    };
    of_kind(&fields[at], ("StructProperty", of))?;
    match &fields[at].body {
        Body::Fields(inside) => Ok(Some(inside)),
        _ => Err(ProfileError::Unsupported),
    }
}

/// [`structure`] to change. `order` says where it goes if it isn't there yet.
pub(super) fn structure_mut<'a>(
    fields: &'a mut Vec<Property>,
    order: &[&str],
    name: &str,
    of: &str,
) -> Read<&'a mut Vec<Property>> {
    let at = match find(fields, name)? {
        Some(at) => at,
        None => insert(
            fields,
            order,
            name,
            "StructProperty",
            of,
            Body::Fields(Vec::new()),
        ),
    };
    of_kind(&fields[at], ("StructProperty", of))?;
    match &mut fields[at].body {
        Body::Fields(inside) => Ok(inside),
        _ => Err(ProfileError::Unsupported),
    }
}

/// The entries of the list `name`, none when it isn't there.
pub(super) fn list<'a>(fields: &'a [Property], name: &str, of: &str) -> Read<&'a [Vec<Property>]> {
    let Some(at) = find(fields, name)? else {
        return Ok(&[]);
    };
    match &fields[at].body {
        Body::List(head, items) if head.is_of(of) => Ok(items),
        _ => Err(ProfileError::Unsupported),
    }
}

/// [`list`] to change.
pub(super) fn list_mut<'a>(
    fields: &'a mut [Property],
    name: &str,
) -> Read<&'a mut [Vec<Property>]> {
    match find(fields, name)?.map(|at| &mut fields[at].body) {
        None => Ok(&mut []),
        Some(Body::List(_, items)) => Ok(items),
        Some(_) => Err(ProfileError::Unsupported),
    }
}

/// The entries of the map [`WEAPONS`] with their names, none when it isn't
/// there.
pub(super) fn weapons(fields: &[Property]) -> Read<Vec<(&str, &[Property])>> {
    match find(fields, WEAPONS)?.map(|at| &fields[at].body) {
        None => Ok(Vec::new()),
        Some(Body::Map(entries)) => Ok(entries
            .iter()
            .map(|(key, _, inside)| (key.as_str(), inside.as_slice()))
            .collect()),
        Some(_) => Err(ProfileError::Unsupported),
    }
}

/// [`weapons`] to change, in the same order.
pub(super) fn weapons_mut(fields: &mut [Property]) -> Read<Vec<&mut Vec<Property>>> {
    match find(fields, WEAPONS)?.map(|at| &mut fields[at].body) {
        None => Ok(Vec::new()),
        Some(Body::Map(entries)) => Ok(entries.iter_mut().map(|(_, _, inside)| inside).collect()),
        Some(_) => Err(ProfileError::Unsupported),
    }
}

/// Give `after` the value that `name` has in `before`, or take it out if there
/// is none. What else is in its tag stays.
pub(super) fn restore(before: &[Property], after: &mut Vec<Property>, name: &str) -> Read<()> {
    match (find(before, name)?, find(after, name)?) {
        (None, None) => {}
        (None, Some(at)) => drop(after.remove(at)),
        (Some(_), None) => return Err(ProfileError::Damaged),
        (Some(from), Some(at)) => {
            let (from, to) = (&before[from], &mut after[at]);
            of_kind(to, (&from.kind, &from.of))?;
            to.body = from.body.clone();
            if from.kind == "BoolProperty" {
                let at = to.flag_at();
                to.head.bytes[at] = from.head.bytes[from.flag_at()];
            }
        }
    }
    Ok(())
}

impl Head {
    /// Whether this is the tag of a structure called `name`.
    fn is_of(&self, name: &str) -> bool {
        let mut input = Input { bytes: &self.bytes };
        matches!(input.tag(), Ok(Some(tag)) if tag.of == name)
    }
}

/// The profile's `SettingsRevisionNum`: with which of the game's own fix-ups
/// it was written.
pub(super) fn revision(profile: &Profile) -> Read<u32> {
    let Some(at) = find(&profile.fields, "SettingsRevisionNum")? else {
        return Ok(0);
    };
    of_kind(&profile.fields[at], ("UInt32Property", ""))?;
    match &profile.fields[at].body {
        Body::Raw(bytes) => Input { bytes }.array().map(u32::from_le_bytes),
        _ => Err(ProfileError::Unsupported),
    }
}

/// Files like the games write them, for the tests of everything above this.
#[cfg(test)]
pub(super) mod build {
    use super::*;

    /// A property with a tag of its own making, whatever is in it.
    pub(crate) fn raw(name: &str, kind: &str, rest: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        Head::new(name, kind, rest).write(body.len(), &mut out);
        out.extend(body);
        out
    }

    pub(crate) fn text(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        if text.is_empty() {
            out.extend([0; 4]);
        } else if text.is_ascii() {
            put_text(&mut out, text);
        } else {
            let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
            out.extend((-i32::try_from(units.len()).unwrap()).to_le_bytes());
            out.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
        }
        out
    }

    pub(crate) fn flag(name: &str, on: bool) -> Vec<u8> {
        raw(name, "BoolProperty", &[u8::from(on)], &[])
    }

    pub(crate) fn float(name: &str, value: f32) -> Vec<u8> {
        raw(name, "FloatProperty", &[], &value.to_le_bytes())
    }

    pub(crate) fn int(name: &str, value: i32) -> Vec<u8> {
        raw(name, "IntProperty", &[], &value.to_le_bytes())
    }

    pub(crate) fn name(name: &str, value: &str) -> Vec<u8> {
        raw(name, "NameProperty", &[], &text(value))
    }

    pub(crate) fn string(name: &str, value: &str) -> Vec<u8> {
        raw(name, "StrProperty", &[], &text(value))
    }

    pub(crate) fn of(structure: &str) -> Vec<u8> {
        [text(structure), vec![0; 16]].concat()
    }

    pub(crate) fn color(name: &str, color: [f32; 4]) -> Vec<u8> {
        let bytes: Vec<u8> = color.iter().flat_map(|one| one.to_le_bytes()).collect();
        raw(name, "StructProperty", &of("LinearColor"), &bytes)
    }

    /// Properties and the end of their structure.
    pub(crate) fn ended(fields: &[Vec<u8>]) -> Vec<u8> {
        [fields.concat(), END.to_vec()].concat()
    }

    pub(crate) fn fields(name: &str, structure: &str, fields: &[Vec<u8>]) -> Vec<u8> {
        raw(name, "StructProperty", &of(structure), &ended(fields))
    }

    pub(crate) fn list(name: &str, structure: &str, items: &[Vec<u8>]) -> Vec<u8> {
        let mut body = i32::try_from(items.len()).unwrap().to_le_bytes().to_vec();
        body.extend(raw(name, "StructProperty", &of(structure), &items.concat()));
        raw(name, "ArrayProperty", &text("StructProperty"), &body)
    }

    pub(crate) fn map(name: &str, entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut body = vec![0; 4];
        body.extend(i32::try_from(entries.len()).unwrap().to_le_bytes());
        for (key, value) in entries {
            body.extend(text(key));
            body.extend(value);
        }
        let types = [text("NameProperty"), text("StructProperty")].concat();
        raw(name, "MapProperty", &types, &body)
    }

    pub(crate) fn file(version: i32, fields: &[Vec<u8>]) -> Vec<u8> {
        let mut out = MAGIC.to_le_bytes().to_vec();
        out.extend(version.to_le_bytes());
        out.extend(ended(fields));
        out.extend(TAIL);
        out
    }
}
