//! The parent locator metadata item and the parent chain guard (sections 2.6.2.6 to 2.6.2.6.3).
//!
//! The item is a 20-byte header (`LocatorType` 16 at 0, `Reserved` 2 at 16, `KeyValueCount` 2 at 18)
//! followed by 12-byte entries (`KeyOffset` 4 at 0, `ValueOffset` 4 at 4, `KeyLength` 2 at 8,
//! `ValueLength` 2 at 10); offsets are from the start of the item (2.6.2.6.1, 2.6.2.6.2).
//!
//! This module never opens a path. It parses the item, hands the candidate paths to the caller in the
//! order 2.6.2.6.3 gives, checks the parent's `DataWriteGuid` against the recorded linkage, and
//! bounds the walk up a chain with [`ChainGuard`]. The caller's opener (a trait supplied by the
//! image module in a later change) receives [`Candidate`]s and returns a parent or "not found".
//!
//! Choices where the specification is silent, each tested: a key or value whose length is odd, or
//! which holds an unpaired surrogate or a NUL, is [`Error::Invalid`] (2.6.2.6.2: "no internal NUL
//! characters"); a locator item present while `HasParent` is clear is ignored by
//! [`ParentLocator::require`]; the content of the path values is not validated (the opener decides
//! what a path means).

use alloc::string::String;
use alloc::vec::Vec;

use crate::{Error, Guid};

/// Size of the locator header (2.6.2.6).
pub const HEADER_SIZE: usize = 20;

/// Size of one locator entry (2.6.2.6).
pub const ENTRY_SIZE: usize = 12;

/// Key of the required linkage entry (2.6.2.6.3).
pub const KEY_PARENT_LINKAGE: &str = "parent_linkage";

/// Key of the second, optional linkage entry (2.6.2.6.3).
pub const KEY_PARENT_LINKAGE2: &str = "parent_linkage2";

/// Key of the relative path entry (2.6.2.6.3).
pub const KEY_RELATIVE_PATH: &str = "relative_path";

/// Key of the volume path entry (2.6.2.6.3).
pub const KEY_VOLUME_PATH: &str = "volume_path";

/// Key of the absolute Win32 path entry (2.6.2.6.3).
pub const KEY_ABSOLUTE_WIN32_PATH: &str = "absolute_win32_path";

/// The default cap on the depth of a parent chain. The specification gives no cap; the owner picks
/// the real default (`ROADMAP.md`, D6).
pub const DEFAULT_MAX_DEPTH: usize = 64;

/// One key-value pair of a locator (2.6.2.6.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The key; case sensitive.
    pub key: String,
    /// The value.
    pub value: String,
}

/// A parsed parent locator item whose type this crate understands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentLocator {
    entries: Vec<Entry>,
}

impl ParentLocator {
    /// Parse the raw bytes of the Parent Locator item.
    ///
    /// The entry count is checked against the item length before any storage is sized.
    ///
    /// # Errors
    ///
    /// [`Error::Truncated`] when the item is shorter than its header; [`Error::Unsupported`] for a
    /// locator type other than VHDX (2.6.2.6.1: "MUST validate that it understands that type");
    /// [`Error::Invalid`] for a non-zero reserved field, an entry table that does not fit, an offset
    /// or length that is zero or leaves the item, a string that is not valid UTF-16LE or holds a NUL,
    /// or a repeated key.
    pub fn parse(item: &[u8]) -> Result<Self, Error> {
        if item.len() < HEADER_SIZE {
            return Err(Error::Truncated);
        }
        let mut ty = [0u8; 16];
        ty.copy_from_slice(&item[..16]);
        if Guid::from_bytes(ty) != Guid::LOCATOR_TYPE_VHDX {
            return Err(Error::Unsupported("parent locator type"));
        }
        if item[16] != 0 || item[17] != 0 {
            return Err(Error::Invalid("parent locator reserved"));
        }
        let count = usize::from(u16::from_le_bytes([item[18], item[19]]));
        // At most 65,535 * 12 bytes, but the item is checked first so nothing is sized from the count.
        let table_end = count * ENTRY_SIZE + HEADER_SIZE;
        if table_end > item.len() {
            return Err(Error::Invalid("parent locator entry table"));
        }
        let mut entries: Vec<Entry> = Vec::with_capacity(count);
        // Entries may point at the same bytes, so a small item could decode into gigabytes of
        // strings. Strings that do not overlap total at most the item, so the sum of the lengths is
        // capped at the item length: an honest locator never reaches it, a hostile one gets a limit.
        let mut string_bytes = 0usize;
        for i in 0..count {
            let at = HEADER_SIZE + i * ENTRY_SIZE;
            let e = &item[at..at + ENTRY_SIZE];
            let key_offset = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
            let value_offset = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
            let key_length = u16::from_le_bytes([e[8], e[9]]);
            let value_length = u16::from_le_bytes([e[10], e[11]]);
            string_bytes += usize::from(key_length) + usize::from(value_length);
            if string_bytes > item.len() {
                return Err(Error::Limit("parent locator string bytes"));
            }
            let key = string_at(item, key_offset, key_length)?;
            let value = string_at(item, value_offset, value_length)?;
            entries.push(Entry { key, value });
        }
        // Sort and compare neighbours: a pairwise check over a 16-bit count is quadratic.
        let mut keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        keys.sort_unstable();
        if keys.windows(2).any(|w| w[0] == w[1]) {
            return Err(Error::Invalid("duplicate parent locator key"));
        }
        Ok(Self { entries })
    }

    /// Apply "when `HasParent` is set there MUST be a parent locator" (2.6.2.6) and parse the item.
    /// Returns `None` when `has_parent` is clear (a locator present anyway is ignored: the
    /// specification does not say otherwise).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when `has_parent` is set and `item` is `None`, else as
    /// [`parse`](Self::parse).
    pub fn require(has_parent: bool, item: Option<&[u8]>) -> Result<Option<Self>, Error> {
        match (has_parent, item) {
            (false, _) => Ok(None),
            (true, None) => Err(Error::Invalid("HasParent set without a parent locator")),
            (true, Some(bytes)) => Self::parse(bytes).map(Some),
        }
    }

    /// The entries in file order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The value of the entry with exactly this key (case sensitive).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| e.value.as_str())
    }

    /// Interpret the entries as a VHDX parent locator (2.6.2.6.3).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when `parent_linkage` is missing or either linkage is not a braced GUID, or
    /// when none of `relative_path`, `volume_path` and `absolute_win32_path` is present.
    pub fn vhdx(&self) -> Result<VhdxParent, Error> {
        let linkage = self
            .get(KEY_PARENT_LINKAGE)
            .ok_or(Error::Invalid("parent_linkage missing"))
            .and_then(parse_braced_guid)?;
        let linkage2 = self
            .get(KEY_PARENT_LINKAGE2)
            .map(parse_braced_guid)
            .transpose()?;
        let own = |k| self.get(k).map(String::from);
        let parent = VhdxParent {
            linkage,
            linkage2,
            relative_path: own(KEY_RELATIVE_PATH),
            volume_path: own(KEY_VOLUME_PATH),
            absolute_win32_path: own(KEY_ABSOLUTE_WIN32_PATH),
        };
        if parent.candidates().next().is_none() {
            return Err(Error::Invalid("parent locator has no path entry"));
        }
        Ok(parent)
    }
}

/// Which path entry a [`Candidate`] came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    /// `relative_path`: relative to the child file, `\` separated.
    Relative,
    /// `volume_path`: absolute, naming the volume by GUID.
    Volume,
    /// `absolute_win32_path`: absolute extended-length path.
    AbsoluteWin32,
}

/// A path the caller's opener should try, as the locator wrote it (never opened by this crate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate<'a> {
    /// The entry the path came from.
    pub kind: PathKind,
    /// The path text.
    pub path: &'a str,
}

/// The VHDX parent locator (2.6.2.6.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VhdxParent {
    /// `parent_linkage`: a possible `DataWriteGuid` of the parent.
    pub linkage: Guid,
    /// `parent_linkage2`: a second possible value, if present.
    pub linkage2: Option<Guid>,
    /// `relative_path`.
    pub relative_path: Option<String>,
    /// `volume_path`.
    pub volume_path: Option<String>,
    /// `absolute_win32_path`.
    pub absolute_win32_path: Option<String>,
}

impl VhdxParent {
    /// The paths present, in the order the specification says to evaluate them: `relative_path`,
    /// `volume_path`, then `absolute_win32_path` (2.6.2.6.3).
    pub fn candidates(&self) -> impl Iterator<Item = Candidate<'_>> {
        [
            (PathKind::Relative, &self.relative_path),
            (PathKind::Volume, &self.volume_path),
            (PathKind::AbsoluteWin32, &self.absolute_win32_path),
        ]
        .into_iter()
        .filter_map(|(kind, p)| p.as_deref().map(|path| Candidate { kind, path }))
    }

    /// Verify that the opened parent's header `DataWriteGuid` matches `parent_linkage` or
    /// `parent_linkage2` (2.6.2.6.3, "MUST verify").
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when it matches neither.
    pub fn check_linkage(&self, parent_data_write_guid: Guid) -> Result<(), Error> {
        if parent_data_write_guid == self.linkage || Some(parent_data_write_guid) == self.linkage2 {
            Ok(())
        } else {
            Err(Error::Invalid(
                "parent DataWriteGuid does not match the linkage",
            ))
        }
    }
}

/// Guards a walk up the parent chain: a repeated identity or a chain deeper than the cap is an error,
/// so a loop or a hostile chain cannot hang the caller. The caller chooses the identity it feeds
/// in (the identity of each file it opens, for instance its `DataWriteGuid`).
#[derive(Clone, Debug)]
pub struct ChainGuard {
    max_depth: usize,
    seen: Vec<Guid>,
}

impl ChainGuard {
    /// A guard allowing at most `max_depth` files in the chain, the child included.
    #[must_use]
    pub const fn new(max_depth: usize) -> Self {
        Self {
            max_depth,
            seen: Vec::new(),
        }
    }

    /// Record that the walk reached the file `id`.
    ///
    /// # Errors
    ///
    /// [`Error::Limit`] when this would be file number `max_depth + 1`; [`Error::Corrupt`] when `id`
    /// was already seen (a loop, including a file naming itself).
    pub fn enter(&mut self, id: Guid) -> Result<(), Error> {
        if self.seen.len() >= self.max_depth {
            return Err(Error::Limit("parent chain depth"));
        }
        if self.seen.contains(&id) {
            return Err(Error::Corrupt("parent chain loop"));
        }
        self.seen.push(id);
        Ok(())
    }

    /// How many files have been entered.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.seen.len()
    }
}

impl Default for ChainGuard {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_DEPTH)
    }
}

/// Read `len` bytes at `offset` of the item as a UTF-16LE string (2.6.2.6.2): offset and length must
/// be non-zero and inside the item, the length even, no unpaired surrogate and no NUL.
fn string_at(item: &[u8], offset: u32, len: u16) -> Result<String, Error> {
    if offset == 0 || len == 0 {
        return Err(Error::Invalid("parent locator offset or length is zero"));
    }
    let start = usize::try_from(offset).map_err(|_| Error::Invalid("parent locator offset"))?;
    let end = start
        .checked_add(usize::from(len))
        .ok_or(Error::Invalid("parent locator offset"))?;
    if end > item.len() {
        return Err(Error::Invalid("parent locator entry outside the item"));
    }
    if len % 2 != 0 {
        return Err(Error::Invalid("parent locator string length"));
    }
    let units = item[start..end]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]));
    let mut out = String::with_capacity(usize::from(len) / 2);
    for r in char::decode_utf16(units) {
        let c = r.map_err(|_| Error::Invalid("parent locator string encoding"))?;
        if c == '\0' {
            return Err(Error::Invalid("NUL in parent locator string"));
        }
        out.push(c);
    }
    Ok(out)
}

/// Parse `{8-4-4-4-12}` hexadecimal GUID text with braces (2.6.2.6.3). Either hex case is accepted:
/// the text says lowercase, and its own example is upper case.
fn parse_braced_guid(text: &str) -> Result<Guid, Error> {
    const BAD: Error = Error::Invalid("parent linkage GUID text");
    let b = text.as_bytes();
    if b.len() != 38 || b[0] != b'{' || b[37] != b'}' {
        return Err(BAD);
    }
    let mut nibbles = [0u8; 32];
    let mut n = 0;
    for (i, &c) in b[1..37].iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return Err(BAD);
            }
            continue;
        }
        nibbles[n] = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => return Err(BAD),
        };
        n += 1;
    }
    let byte = |k: usize| (nibbles[2 * k] << 4) | nibbles[2 * k + 1];
    let data1 = u32::from_be_bytes([byte(0), byte(1), byte(2), byte(3)]);
    let data2 = u16::from_be_bytes([byte(4), byte(5)]);
    let data3 = u16::from_be_bytes([byte(6), byte(7)]);
    let data4 = [
        byte(8),
        byte(9),
        byte(10),
        byte(11),
        byte(12),
        byte(13),
        byte(14),
        byte(15),
    ];
    Ok(Guid::from_fields(data1, data2, data3, data4))
}
