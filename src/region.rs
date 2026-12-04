//! The region table (sections 2.2.3, 2.2.3.1, 2.2.3.2).
//!
//! Two copies of the 64 KB table sit at 192 KB and 256 KB. Each has a 16-byte header followed by
//! 32-byte entries: header `Signature` (4 bytes at 0), `Checksum` (4 at 4), `EntryCount` (4 at 8),
//! `Reserved` (4 at 12); entry `Guid` (16 at 0), `FileOffset` (8 at 16), `Length` (4 at 24),
//! `Required` (4 at 28).
//!
//! [`RegionTable::parse`] checks one copy on its own (signature, checksum, count, entry alignment,
//! unique GUIDs). [`read`] reads both copies and uses the first valid one: the specification does not
//! say which copy wins when only one is valid, so this is the crate's choice (`ROADMAP.md` D8).
//! [`RegionTable::resolve`] then applies the rules that need the rest of the file: unknown required
//! regions, the two known regions being present, and non-overlap.

use alloc::vec::Vec;

use crate::crc32c::checksum_with_zeroed_field;
use crate::source::read_array;
use crate::{ByteSource, Error, Guid, KIB, MIB};

/// File offset of region table 1 (2.2.3).
pub const TABLE_1_OFFSET: u64 = 192 * KIB;

/// File offset of region table 2 (2.2.3).
pub const TABLE_2_OFFSET: u64 = 256 * KIB;

/// Size of one region table copy: 64 KB, covered by the checksum (2.2.3.1).
pub const TABLE_SIZE: usize = 64 * 1024;

/// The signature of the table header: the UTF-8 text `regi` (2.2.3.1).
pub const SIGNATURE: [u8; 4] = *b"regi";

/// Size of the table header (2.2.3.1).
pub const HEADER_SIZE: usize = 16;

/// Size of one entry (2.2.3.2).
pub const ENTRY_SIZE: usize = 32;

/// At most 2,047 entries (2.2.3.1). With the 16-byte header the table fits in 64 KB.
pub const MAX_ENTRIES: u32 = 2047;

/// Byte offset of the `Checksum` field within the table header (2.2.3.1).
const CHECKSUM_OFFSET: usize = 4;

/// One region table entry (2.2.3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionEntry {
    /// The region's identifier; unique within the table.
    pub guid: Guid,
    /// File offset: a multiple of 1 MB and at least 1 MB.
    pub file_offset: u64,
    /// Length in bytes: a non-zero multiple of 1 MB (zero is refused by this crate: an empty region
    /// cannot hold a BAT or the metadata, and the specification gives no use for it).
    pub length: u32,
    /// The raw `Required` word. The specification defines the value 1; this crate treats any
    /// non-zero value as "required", the conservative reading.
    pub required: u32,
}

impl RegionEntry {
    /// Whether an implementation that does not recognise this region must refuse the file.
    #[must_use]
    pub const fn is_required(&self) -> bool {
        self.required != 0
    }

    /// The first byte past the region. It cannot overflow: [`RegionTable::parse`] checked it.
    #[must_use]
    pub const fn end(&self) -> u64 {
        self.file_offset + self.length as u64
    }
}

/// A located region: where the BAT or the metadata lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// File offset of the region.
    pub offset: u64,
    /// Length of the region in bytes.
    pub length: u64,
}

/// The two known regions, found by their GUIDs and checked against everything else (2.2.3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Regions {
    /// The block allocation table region.
    pub bat: Region,
    /// The metadata region.
    pub metadata: Region,
}

/// A region table that passed its own checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionTable {
    /// The valid entries, in table order (at most 2,047).
    pub entries: Vec<RegionEntry>,
}

impl RegionTable {
    /// Decode and validate one 64 KB copy.
    ///
    /// Checked: signature `regi`; the CRC-32C over the whole 64 KB with the checksum field zero;
    /// `EntryCount` at most 2,047 (before anything is sized from it); each entry's offset a multiple
    /// of 1 MB and at least 1 MB, length a multiple of 1 MB (zero is allowed here: 2.2.3.2 does not
    /// forbid it, and [`resolve`](Self::resolve) refuses it only for the two known regions), offset
    /// plus length without overflow; GUIDs unique. The reserved header word is ignored (2.2.3.1).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] naming the failed check; [`Error::Limit`] for an entry count over 2,047.
    pub fn parse(bytes: &[u8; TABLE_SIZE]) -> Result<Self, Error> {
        if bytes[..4] != SIGNATURE {
            return Err(Error::Invalid("region table signature"));
        }
        if le_u32(bytes, CHECKSUM_OFFSET) != checksum_with_zeroed_field(bytes, CHECKSUM_OFFSET) {
            return Err(Error::Invalid("region table checksum"));
        }
        let count = le_u32(bytes, 8);
        if count > MAX_ENTRIES {
            return Err(Error::Limit("region table entries"));
        }
        // `count` is at most 2,047, so the capacity is bounded by the specification.
        let mut entries: Vec<RegionEntry> = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let at = HEADER_SIZE + i * ENTRY_SIZE;
            let mut g = [0u8; 16];
            g.copy_from_slice(&bytes[at..at + 16]);
            let entry = RegionEntry {
                guid: Guid::from_bytes(g),
                file_offset: le_u64(bytes, at + 16),
                length: le_u32(bytes, at + 24),
                required: le_u32(bytes, at + 28),
            };
            if entry.file_offset % MIB != 0 || entry.file_offset < MIB {
                return Err(Error::Invalid("region offset"));
            }
            if u64::from(entry.length) % MIB != 0 {
                return Err(Error::Invalid("region length"));
            }
            if entry
                .file_offset
                .checked_add(u64::from(entry.length))
                .is_none()
            {
                return Err(Error::Invalid("region extent"));
            }
            if entries.iter().any(|e| e.guid == entry.guid) {
                return Err(Error::Invalid("duplicate region guid"));
            }
            entries.push(entry);
        }
        Ok(Self { entries })
    }

    /// Find the BAT and metadata regions and check the table against the rest of the file.
    ///
    /// `log` is the current header's `(LogOffset, LogLength)`; an empty log overlaps nothing.
    ///
    /// * A region with `Required` set that is neither the BAT nor the metadata region refuses the
    ///   open ([`Error::Unsupported`], 2.2.3.2); unknown optional regions are skipped.
    /// * A BAT or metadata region of length zero is refused ([`Error::Invalid`]); an empty unknown
    ///   region is skipped.
    /// * No two entries (known or not), and none with the log, may overlap (2.2.3.2); an empty region
    ///   overlaps nothing. The header
    ///   section is excluded by the 1 MB minimum offset.
    /// * Both known regions must be present ([`Error::Corrupt`]).
    ///
    /// # Errors
    ///
    /// As above; [`Error::Invalid`] for an overlap.
    pub fn resolve(&self, log: Option<(u64, u64)>) -> Result<Regions, Error> {
        let mut bat = None;
        let mut metadata = None;
        for e in &self.entries {
            let region = Region {
                offset: e.file_offset,
                length: u64::from(e.length),
            };
            if e.guid == Guid::REGION_BAT || e.guid == Guid::REGION_METADATA {
                // 2.2.3.2 allows a zero length in general; a BAT or metadata region cannot be empty.
                if e.length == 0 {
                    return Err(Error::Invalid("region length"));
                }
                if e.guid == Guid::REGION_BAT {
                    bat = Some(region);
                } else {
                    metadata = Some(region);
                }
            } else if e.is_required() {
                return Err(Error::Unsupported("required region"));
            }
        }
        for (i, a) in self.entries.iter().enumerate() {
            for b in &self.entries[i + 1..] {
                if overlaps(a.file_offset, a.end(), b.file_offset, b.end()) {
                    return Err(Error::Invalid("regions overlap"));
                }
            }
            if let Some((log_offset, log_length)) = log {
                let log_end = log_offset
                    .checked_add(log_length)
                    .ok_or(Error::Invalid("log extent"))?;
                if overlaps(a.file_offset, a.end(), log_offset, log_end) {
                    return Err(Error::Invalid("region overlaps the log"));
                }
            }
        }
        Ok(Regions {
            bat: bat.ok_or(Error::Corrupt("no BAT region"))?,
            metadata: metadata.ok_or(Error::Corrupt("no metadata region"))?,
        })
    }
}

/// Whether the half-open ranges `[a0, a1)` and `[b0, b1)` share a byte. An empty range overlaps
/// nothing.
const fn overlaps(a0: u64, a1: u64, b0: u64, b1: u64) -> bool {
    a0 < a1 && b0 < b1 && a0 < b1 && b0 < a1
}

/// Which copy of the table was used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableSlot {
    /// The copy at 192 KB.
    First,
    /// The copy at 256 KB.
    Second,
}

/// The table [`read`] chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRead {
    /// The table.
    pub table: RegionTable,
    /// The copy it came from.
    pub slot: TableSlot,
    /// Whether the other copy was valid too. `false` is a warning: the other copy is bad or absent.
    pub other_valid: bool,
    /// Whether the other copy is valid and equal to the one used.
    pub copies_agree: bool,
}

/// Read both copies and use the first valid one (this crate's choice; see the module note). A copy
/// the source cannot supply counts as invalid.
///
/// # Errors
///
/// [`Error::Corrupt`] when neither copy is valid. A copy whose `EntryCount` is over 2,047 is
/// invalid, not a resource limit: 2.2.3.1 says the count "MUST be less than or equal to 2,047", so
/// [`RegionTable::parse`]'s [`Error::Limit`] for it is folded into this error on purpose (the CLI
/// exits 2, "invalid file", and not 3, "limit"). Do not propagate the inner error here.
pub fn read<S: ByteSource + ?Sized>(source: &S) -> Result<TableRead, Error> {
    let load =
        |offset| read_array::<TABLE_SIZE, S>(source, offset).and_then(|b| RegionTable::parse(&b));
    match (load(TABLE_1_OFFSET), load(TABLE_2_OFFSET)) {
        (Ok(a), b) => Ok(TableRead {
            copies_agree: b.as_ref().is_ok_and(|b| *b == a),
            other_valid: b.is_ok(),
            table: a,
            slot: TableSlot::First,
        }),
        (Err(_), Ok(b)) => Ok(TableRead {
            table: b,
            slot: TableSlot::Second,
            other_valid: false,
            copies_agree: false,
        }),
        (Err(_), Err(_)) => Err(Error::Corrupt("no valid region table")),
    }
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le_u64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}
