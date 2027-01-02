//! The log (sections 2.3 to 2.3.3).
//!
//! The log is a ring buffer of entries, each a sequence of 4 KB sectors, found through the header's
//! `LogOffset` and `LogLength` (2.2.2). This module detects whether replay is needed ([`needed`]),
//! parses and validates entries ([`EntryHeader`], [`Descriptor`]), finds the active sequence by the
//! procedure of 2.3.3 and replays it **in memory only** into an [`Overlay`]. Nothing is ever written:
//! [`Replayed`] presents the base source with the overlay laid over it, as a [`ByteSource`].
//!
//! Layouts: the 64-byte entry header (`Signature` 4 at 0, `Checksum` 4 at 4, `EntryLength` 4 at 8,
//! `Tail` 4 at 12, `SequenceNumber` 8 at 16, `DescriptorCount` 4 at 24, `Reserved` 4 at 28, `LogGuid`
//! 16 at 32, `FlushedFileOffset` 8 at 48, `LastFileOffset` 8 at 56), the 32-byte zero descriptor
//! (`ZeroSignature` 0, `Reserved` 4, `ZeroLength` 8, `FileOffset` 16, `SequenceNumber` 24), the 32-byte
//! data descriptor (`DataSignature` 0, `TrailingBytes` 4, `LeadingBytes` 8, `FileOffset` 16,
//! `SequenceNumber` 24) and the 4 KB data sector (`DataSignature` 0, `SequenceHigh` 4, `Data` 8 for
//! 4084 bytes, `SequenceLow` 4092), see `docs/sources.md` R6.
//!
//! Choices where the specification is silent (each tested, see `ROADMAP.md`):
//!
//! * An entry may continue past the end of the ring and wrap to its start, sector by sector: the log
//!   is "a circular buffer" and an entry is "a sequence of 4-KB sectors" (2.3, 2.3.1), and the
//!   position rule of 2.3.3 step 6 wraps. An entry longer than the log is invalid.
//! * The scan of 2.3.3 stops when the new current tail is *not greater* than the old one, where the
//!   text says "less than": equality means no progress (a sequence that fills the ring exactly) and
//!   would loop for ever.
//! * The scan has a work budget ([`SCAN_BUDGET_FACTOR`] times the log length in bytes read); crafted
//!   logs that make the procedure quadratic end in [`Error::Limit`].
//! * Bytes of the extended file that no descriptor wrote read as zeros.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::crc32c::Crc32c;
use crate::header::Header;
use crate::source::read_array;
use crate::{ByteSource, Error, Guid, MIB};

/// The size of a log sector and the alignment of an entry: 4 KB (2.3.1).
pub const SECTOR_SIZE: usize = 4096;

/// The size of the entry header (2.3.1, 2.3.1.1).
pub const ENTRY_HEADER_SIZE: usize = 64;

/// The size of a zero or data descriptor (2.3.1, 2.3.1.2, 2.3.1.3).
pub const DESCRIPTOR_SIZE: usize = 32;

/// The signature of an entry header: the UTF-8 text `loge` (2.3.1.1).
pub const ENTRY_SIGNATURE: [u8; 4] = *b"loge";

/// The signature of a zero descriptor: the ASCII text `zero` (2.3.1.2).
pub const ZERO_DESCRIPTOR_SIGNATURE: [u8; 4] = *b"zero";

/// The signature of a data descriptor: the ASCII text `desc` (2.3.1.3).
pub const DATA_DESCRIPTOR_SIGNATURE: [u8; 4] = *b"desc";

/// The signature of a data sector: the ASCII text `data` (2.3.1.4).
pub const DATA_SECTOR_SIGNATURE: [u8; 4] = *b"data";

/// Descriptors in the first descriptor sector, which also holds the 64-byte header (2.3.1).
pub const FIRST_SECTOR_DESCRIPTORS: u64 = 126;

/// Descriptors in each later descriptor sector (2.3.1).
pub const LATER_SECTOR_DESCRIPTORS: u64 = 128;

/// The default cap on the memory an [`Overlay`] may hold: 64 MiB. The specification gives no bound.
pub const DEFAULT_OVERLAY_CAP: u64 = 64 * MIB;

/// The default cap on the length the replayed file may be extended to: 2^50 bytes (1 PiB). The
/// specification gives no bound.
pub const DEFAULT_MAX_FILE_LEN: u64 = 1 << 50;

/// The scan of the log reads at most this many times the log length in bytes before it gives up with
/// [`Error::Limit`].
pub const SCAN_BUDGET_FACTOR: u64 = 16;

/// What an [`Overlay`] is charged for the bookkeeping of every write, whatever its kind: its slot in
/// the write list plus the visible-segment index entries (a write adds at most two net segments, each
/// a 32-byte key and value plus tree node overhead). An estimate, rounded up.
pub const WRITE_OVERHEAD: u64 = 128;

/// What an [`Overlay`] is charged for a zero descriptor, before the overhead (it is held as a range,
/// not as bytes).
const ZERO_OP_COST: u64 = DESCRIPTOR_SIZE as u64;

/// What an [`Overlay`] is charged for a data descriptor, before the overhead: its 4 KB sector.
const DATA_OP_COST: u64 = SECTOR_SIZE as u64;

const SECTOR: u64 = SECTOR_SIZE as u64;

/// Whether the log must be replayed before the image is read: a non-zero `LogGuid` with a non-empty
/// log. A zero `LogGuid` means there is no log and it MUST NOT be replayed (2.2.2, 2.3.3). The caller
/// decides whether to call [`replay`] or refuse the image; nothing here writes.
#[must_use]
pub fn needed(header: &Header) -> bool {
    !header.log_guid.is_zero() && header.log_length != 0
}

/// The limits of a replay. The defaults are generous; lower them with the `with_*` methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayLimits {
    overlay_cap: u64,
    max_file_len: u64,
}

impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            overlay_cap: DEFAULT_OVERLAY_CAP,
            max_file_len: DEFAULT_MAX_FILE_LEN,
        }
    }
}

impl ReplayLimits {
    /// The default limits.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cap the overlay's memory: 4,096 bytes per data descriptor and 32 per zero descriptor, plus
    /// [`WRITE_OVERHEAD`] bytes per descriptor of either kind for the write list and the
    /// visible-segment index, so the cap bounds the memory actually held and not just the payload.
    #[must_use]
    pub const fn with_overlay_cap(mut self, bytes: u64) -> Self {
        self.overlay_cap = bytes;
        self
    }

    /// The overlay cap in bytes.
    #[must_use]
    pub const fn overlay_cap(&self) -> u64 {
        self.overlay_cap
    }

    /// Cap the length the replayed file may be extended to.
    #[must_use]
    pub const fn with_max_file_len(mut self, bytes: u64) -> Self {
        self.max_file_len = bytes;
        self
    }
}

/// A validated log entry header (2.3.1.1). The checksum, `LogGuid` match and sizes against the ring
/// are checked when an entry is read as a whole, not by [`parse`](Self::parse).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryHeader {
    /// The stored checksum over the whole entry.
    pub checksum: u32,
    /// The entry length in bytes: a multiple of 4 KB, at least one sector.
    pub entry_length: u32,
    /// The offset from the start of the log to the first entry of the sequence ending here.
    pub tail: u32,
    /// The sequence number: above zero.
    pub sequence_number: u64,
    /// The number of descriptors in the entry.
    pub descriptor_count: u32,
    /// The `LogGuid` of the file header when the entry was written.
    pub log_guid: Guid,
    /// A file size the file is at least as large as; a multiple of 1 MB.
    pub flushed_file_offset: u64,
    /// A file size all structures fit in; a multiple of 1 MB.
    pub last_file_offset: u64,
}

impl EntryHeader {
    /// Decode the 64 bytes and check every field that can be checked alone (2.3.1.1): signature
    /// `loge`, `EntryLength` and `Tail` multiples of 4 KB (and a length of at least one sector),
    /// `SequenceNumber` above zero, `Reserved` zero, the two file offsets multiples of 1 MB.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when a field is not permitted.
    pub fn parse(b: &[u8; ENTRY_HEADER_SIZE]) -> Result<Self, Error> {
        if b[..4] != ENTRY_SIGNATURE {
            return Err(Error::Invalid("log entry signature"));
        }
        let entry_length = le_u32(b, 8);
        let tail = le_u32(b, 12);
        let sequence_number = le_u64(b, 16);
        if entry_length == 0 || u64::from(entry_length) % SECTOR != 0 {
            return Err(Error::Invalid("log entry length"));
        }
        if u64::from(tail) % SECTOR != 0 {
            return Err(Error::Invalid("log entry tail"));
        }
        if sequence_number == 0 {
            return Err(Error::Invalid("log entry sequence number"));
        }
        if le_u32(b, 28) != 0 {
            return Err(Error::Invalid("log entry reserved field"));
        }
        let flushed_file_offset = le_u64(b, 48);
        let last_file_offset = le_u64(b, 56);
        if flushed_file_offset % MIB != 0 || last_file_offset % MIB != 0 {
            return Err(Error::Invalid("log entry file offset alignment"));
        }
        Ok(Self {
            checksum: le_u32(b, 4),
            entry_length,
            tail,
            sequence_number,
            descriptor_count: le_u32(b, 24),
            log_guid: guid_at(b, 32),
            flushed_file_offset,
            last_file_offset,
        })
    }
}

/// One descriptor of an entry (2.3.1.2, 2.3.1.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Descriptor {
    /// Zero `length` bytes at `file_offset`; both multiples of 4 KB.
    Zero {
        /// The length of the section to zero.
        length: u64,
        /// The file offset to zero.
        file_offset: u64,
    },
    /// Write one 4 KB sector at `file_offset`; the data sector holds bytes 8 to 4091, the descriptor
    /// the first eight and last four.
    Data {
        /// The first eight bytes of the sector.
        leading: [u8; 8],
        /// The last four bytes of the sector.
        trailing: [u8; 4],
        /// The file offset of the sector; a multiple of 4 KB.
        file_offset: u64,
    },
}

impl Descriptor {
    /// Decode and validate a 32-byte descriptor of the entry whose sequence number is
    /// `entry_sequence` (2.3.1.2, 2.3.1.3): signature `zero` or `desc`, a zero descriptor's
    /// `Reserved` zero, offsets and the zero length multiples of 4 KB, and a sequence number equal to
    /// the entry's.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when a field is not permitted.
    pub fn parse(b: &[u8; DESCRIPTOR_SIZE], entry_sequence: u64) -> Result<Self, Error> {
        if le_u64(b, 24) != entry_sequence {
            return Err(Error::Invalid("log descriptor sequence number"));
        }
        let file_offset = le_u64(b, 16);
        if file_offset % SECTOR != 0 {
            return Err(Error::Invalid("log descriptor file offset"));
        }
        if b[..4] == ZERO_DESCRIPTOR_SIGNATURE {
            let length = le_u64(b, 8);
            if le_u32(b, 4) != 0 || length % SECTOR != 0 {
                return Err(Error::Invalid("zero descriptor"));
            }
            Ok(Self::Zero {
                length,
                file_offset,
            })
        } else if b[..4] == DATA_DESCRIPTOR_SIGNATURE {
            let mut trailing = [0u8; 4];
            trailing.copy_from_slice(&b[4..8]);
            let mut leading = [0u8; 8];
            leading.copy_from_slice(&b[8..16]);
            Ok(Self::Data {
                leading,
                trailing,
                file_offset,
            })
        } else {
            Err(Error::Invalid("log descriptor signature"))
        }
    }
}

/// Check a data sector against its entry's sequence number and rebuild the 4 KB update: the
/// descriptor's eight leading bytes, the sector's bytes 8 to 4091, the descriptor's four trailing
/// bytes (2.3.1.3, 2.3.1.4).
///
/// # Errors
///
/// [`Error::Invalid`] when the signature is not `data` or the sequence number split between the start
/// (high four bytes) and end (low four bytes) of the sector does not match.
pub fn assemble_sector(
    leading: &[u8; 8],
    trailing: &[u8; 4],
    sector: &[u8; SECTOR_SIZE],
    entry_sequence: u64,
) -> Result<[u8; SECTOR_SIZE], Error> {
    check_data_sector(sector, entry_sequence)?;
    let mut out = [0u8; SECTOR_SIZE];
    out[..8].copy_from_slice(leading);
    out[8..SECTOR_SIZE - 4].copy_from_slice(&sector[8..SECTOR_SIZE - 4]);
    out[SECTOR_SIZE - 4..].copy_from_slice(trailing);
    Ok(out)
}

fn check_data_sector(sector: &[u8; SECTOR_SIZE], entry_sequence: u64) -> Result<(), Error> {
    let high = u64::from(le_u32(sector, 4));
    let low = u64::from(le_u32(sector, SECTOR_SIZE - 4));
    if sector[..4] != DATA_SECTOR_SIGNATURE || ((high << 32) | low) != entry_sequence {
        return Err(Error::Invalid("log data sector"));
    }
    Ok(())
}

/// One replayed write, held without expanding zero ranges.
#[derive(Clone, Debug)]
enum Op {
    Zero {
        offset: u64,
        len: u64,
    },
    Data {
        offset: u64,
        bytes: Box<[u8; SECTOR_SIZE]>,
    },
}

impl Op {
    fn offset(&self) -> u64 {
        match self {
            Self::Zero { offset, .. } | Self::Data { offset, .. } => *offset,
        }
    }

    fn len(&self) -> u64 {
        match self {
            Self::Zero { len, .. } => *len,
            Self::Data { .. } => SECTOR,
        }
    }
}

/// A stretch of one replayed write that no later write covers.
#[derive(Clone, Copy, Debug)]
struct Segment {
    len: u64,
    /// Index into `Overlay::ops`.
    op: usize,
    /// How far into the write the stretch starts.
    skip: u64,
}

/// The result of replaying the active sequence: writes held in memory, in replay order, and the
/// length the file is extended to. The image itself is never changed.
#[derive(Clone, Debug)]
pub struct Overlay {
    ops: Vec<Op>,
    /// The visible part of the writes: disjoint segments by start offset, later writes having cut
    /// earlier ones, so a read looks at the segments it touches and not at every write.
    segments: BTreeMap<u64, Segment>,
    virtual_len: u64,
    entries: u64,
    head_sequence_number: u64,
    charged: u64,
}

impl Overlay {
    /// The length of the replayed file: at least the base length, at least `LastFileOffset` of the
    /// head entry, and past every descriptor's end (2.3.3).
    #[must_use]
    pub const fn virtual_len(&self) -> u64 {
        self.virtual_len
    }

    /// The number of entries of the active sequence that were replayed.
    #[must_use]
    pub const fn entry_count(&self) -> u64 {
        self.entries
    }

    /// The number of writes (descriptors) held.
    #[must_use]
    pub fn write_count(&self) -> usize {
        self.ops.len()
    }

    /// The memory charged against the overlay cap so far (payload plus [`WRITE_OVERHEAD`] per write).
    #[must_use]
    pub const fn charged(&self) -> u64 {
        self.charged
    }

    /// The sequence number of the head entry of the active sequence.
    #[must_use]
    pub const fn head_sequence_number(&self) -> u64 {
        self.head_sequence_number
    }

    /// The visible part of the replayed writes, in file order and disjoint: offset, length and
    /// the bytes, or `None` for zeros.
    #[cfg(feature = "write")]
    pub(crate) fn writes(&self) -> impl Iterator<Item = (u64, u64, Option<&[u8]>)> {
        self.segments.iter().map(|(&at, seg)| {
            let bytes = match &self.ops[seg.op] {
                Op::Zero { .. } => None,
                // A segment of a data write lies inside its 4 KB.
                Op::Data { bytes, .. } => {
                    let first = usize::try_from(seg.skip).unwrap_or(SECTOR_SIZE);
                    let len = usize::try_from(seg.len).unwrap_or(0);
                    bytes.get(first..first + len)
                }
            };
            (at, seg.len, bytes)
        })
    }

    /// Lay the overlay over `base`.
    #[must_use]
    pub const fn over<'a, S: ByteSource + ?Sized>(&'a self, base: &'a S) -> Replayed<'a, S> {
        Replayed {
            base,
            overlay: self,
        }
    }
}

/// A base source with an [`Overlay`] laid over it: reads see the replayed file. Bytes past the base
/// that no descriptor wrote read as zeros.
#[derive(Debug)]
pub struct Replayed<'a, S: ?Sized> {
    base: &'a S,
    overlay: &'a Overlay,
}

impl<S: ByteSource + ?Sized> ByteSource for Replayed<'_, S> {
    fn len(&self) -> u64 {
        self.base.len().max(self.overlay.virtual_len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(Error::Truncated)?;
        if end > self.len() {
            return Err(Error::Truncated);
        }
        let base_len = self.base.len();
        let from_base = if offset < base_len {
            end.min(base_len) - offset
        } else {
            0
        };
        let from_base = to_usize(from_base)?;
        if from_base > 0 {
            self.base.read_at(offset, &mut buf[..from_base])?;
        }
        buf[from_base..].fill(0);
        // The segment that starts at or before `offset` may reach into the range.
        let from = self
            .overlay
            .segments
            .range(..=offset)
            .next_back()
            .map_or(offset, |(&k, _)| k);
        for (&at, seg) in self.overlay.segments.range(from..end) {
            // `at + len` was checked at replay.
            let start = at.max(offset);
            let stop = (at + seg.len).min(end);
            if start >= stop {
                continue;
            }
            let dst = &mut buf[to_usize(start - offset)?..to_usize(stop - offset)?];
            match &self.overlay.ops[seg.op] {
                Op::Zero { .. } => dst.fill(0),
                Op::Data { bytes, .. } => {
                    let first = to_usize(seg.skip + (start - at))?;
                    dst.copy_from_slice(&bytes[first..first + dst.len()]);
                }
            }
        }
        Ok(())
    }
}

/// Find the active sequence of the log and replay it into an in-memory [`Overlay`] (2.3.3).
///
/// Returns `Ok(None)` when [`needed`] is false: a zero `LogGuid` means no log and it MUST NOT be
/// replayed. The header must already have passed [`Header::check_supported`]; this function checks
/// it again. The source is only read.
///
/// # Errors
///
/// * [`Error::Truncated`] when the log lies past the end of the source, or the source is shorter than
///   the head entry's `FlushedFileOffset` ("the file has been truncated", 2.3.3).
/// * [`Error::Corrupt`] when no valid, complete log sequence exists (2.3.3).
/// * [`Error::Limit`] when the scan budget, the overlay cap or the file length cap is exceeded.
/// * [`Error::Unsupported`], [`Error::Invalid`] from the header check.
///
/// ```
#[doc = include_str!("../docs/tiny_image.txt")]
/// use vhdkit::header;
/// use vhdkit::log::{ReplayLimits, needed, replay};
///
/// let src = &image[..];
/// let header = header::read_current(&src).unwrap().header;
/// // The tiny image has a zero LogGuid: no log, nothing to replay.
/// assert!(!needed(&header));
/// let limits = ReplayLimits::new().with_overlay_cap(1 << 20);
/// assert!(replay(&src, &header, limits).unwrap().is_none());
/// ```
pub fn replay<S: ByteSource + ?Sized>(
    source: &S,
    header: &Header,
    limits: ReplayLimits,
) -> Result<Option<Overlay>, Error> {
    if !needed(header) {
        return Ok(None);
    }
    header.check_supported()?;
    let size = u64::from(header.log_length);
    if size % SECTOR != 0 {
        return Err(Error::Invalid("log length"));
    }
    let end = header
        .log_offset
        .checked_add(size)
        .ok_or(Error::Invalid("log extent"))?;
    if end > source.len() {
        return Err(Error::Truncated);
    }
    let ring = Ring {
        source,
        base: header.log_offset,
        size,
    };
    let active = find_active(&ring, header.log_guid)?;
    if source.len() < active.head.flushed_file_offset {
        return Err(Error::Truncated);
    }
    let mut overlay = Overlay {
        ops: Vec::new(),
        segments: BTreeMap::new(),
        virtual_len: source.len().max(active.head.last_file_offset),
        entries: 0,
        head_sequence_number: active.head.sequence_number,
        charged: 0,
    };
    // Replay from the head entry's tail entry to the head, in order (2.3.3).
    let mut unlimited = u64::MAX;
    for &pos in &active.starts[active.tail_index..] {
        let info = validate_entry(&ring, pos, header.log_guid, &mut unlimited)?;
        emit_entry(&ring, pos, &info, &mut |op| overlay.push(op, limits))?;
        overlay.entries += 1;
    }
    if overlay.virtual_len > limits.max_file_len {
        return Err(Error::Limit("replayed file length"));
    }
    Ok(Some(overlay))
}

impl Overlay {
    fn push(&mut self, op: Op, limits: ReplayLimits) -> Result<(), Error> {
        let cost = match op {
            Op::Zero { .. } => ZERO_OP_COST,
            Op::Data { .. } => DATA_OP_COST,
        } + WRITE_OVERHEAD;
        self.charged = self
            .charged
            .checked_add(cost)
            .filter(|&c| c <= limits.overlay_cap)
            .ok_or(Error::Limit("log overlay"))?;
        let end = op
            .offset()
            .checked_add(op.len())
            .ok_or(Error::Invalid("log descriptor extent"))?;
        if end > limits.max_file_len {
            return Err(Error::Limit("replayed file length"));
        }
        self.virtual_len = self.virtual_len.max(end);
        let start = op.offset();
        self.ops.push(op);
        self.cover(start, end, self.ops.len() - 1);
        Ok(())
    }

    /// Make write `op`, which covers `start..end`, the visible one there: cut every segment it
    /// overlaps. Each write adds at most two segments, so the work is amortised.
    fn cover(&mut self, start: u64, end: u64, op: usize) {
        if start == end {
            return;
        }
        let from = self
            .segments
            .range(..=start)
            .next_back()
            .map_or(start, |(&k, _)| k);
        let hit: Vec<(u64, Segment)> = self
            .segments
            .range(from..end)
            .filter(|&(&k, s)| k + s.len > start)
            .map(|(&k, &s)| (k, s))
            .collect();
        for (k, s) in hit {
            self.segments.remove(&k);
            if k < start {
                self.segments.insert(
                    k,
                    Segment {
                        len: start - k,
                        ..s
                    },
                );
            }
            if k + s.len > end {
                self.segments.insert(
                    end,
                    Segment {
                        len: k + s.len - end,
                        op: s.op,
                        skip: s.skip + (end - k),
                    },
                );
            }
        }
        self.segments.insert(
            start,
            Segment {
                len: end - start,
                op,
                skip: 0,
            },
        );
    }
}

/// The log as a ring of 4 KB sectors inside a source.
struct Ring<'a, S: ?Sized> {
    source: &'a S,
    base: u64,
    size: u64,
}

impl<S: ByteSource + ?Sized> Ring<'_, S> {
    /// Read sector `index` of the entry that starts at ring position `pos`, wrapping at the end of
    /// the ring. `pos` is below the ring size and `index` at most the ring's sector count, so the
    /// sum cannot overflow.
    fn read_sector(&self, pos: u64, index: u64, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), Error> {
        let at = (pos + index * SECTOR) % self.size;
        self.source.read_at(self.base + at, buf)
    }
}

/// What a fully validated entry is made of.
struct EntryInfo {
    header: EntryHeader,
    descriptor_sectors: u64,
    sectors: u64,
}

fn charge(budget: &mut u64) -> Result<(), Error> {
    *budget = budget.checked_sub(SECTOR).ok_or(Error::Limit("log scan"))?;
    Ok(())
}

/// Where descriptor `first_index..` of descriptor sector `s` sit: the byte offset of the first slot
/// and how many slots that sector holds.
const fn slots(s: u64) -> (usize, u64) {
    if s == 0 {
        (ENTRY_HEADER_SIZE, FIRST_SECTOR_DESCRIPTORS)
    } else {
        (0, LATER_SECTOR_DESCRIPTORS)
    }
}

/// Validate the entry at ring position `pos` completely: header fields, `LogGuid`, that the
/// descriptor count fits the entry length (checked before anything is read on its account), every
/// descriptor, one data sector per data descriptor, every data sector's signature and sequence
/// number, and the checksum over the whole entry (2.3.1 to 2.3.1.4).
fn validate_entry<S: ByteSource + ?Sized>(
    ring: &Ring<'_, S>,
    pos: u64,
    log_guid: Guid,
    budget: &mut u64,
) -> Result<EntryInfo, Error> {
    let mut sector = [0u8; SECTOR_SIZE];
    charge(budget)?;
    ring.read_sector(pos, 0, &mut sector)?;
    let mut head_bytes = [0u8; ENTRY_HEADER_SIZE];
    head_bytes.copy_from_slice(&sector[..ENTRY_HEADER_SIZE]);
    let header = EntryHeader::parse(&head_bytes)?;
    if header.log_guid != log_guid {
        return Err(Error::Invalid("log entry LogGuid"));
    }
    let length = u64::from(header.entry_length);
    if length > ring.size || u64::from(header.tail) >= ring.size {
        return Err(Error::Invalid("log entry length"));
    }
    let sectors = length / SECTOR;
    let count = u64::from(header.descriptor_count);
    // At most 2^32 * 32 + 64, no overflow.
    let descriptor_sectors =
        (ENTRY_HEADER_SIZE as u64 + count * DESCRIPTOR_SIZE as u64).div_ceil(SECTOR);
    if descriptor_sectors > sectors {
        return Err(Error::Invalid("log descriptor count"));
    }

    let mut crc = Crc32c::new();
    let mut data_descriptors = 0u64;
    let mut index = 0u64;
    for s in 0..descriptor_sectors {
        if s > 0 {
            charge(budget)?;
            ring.read_sector(pos, s, &mut sector)?;
        }
        update_crc(&mut crc, s, &sector);
        let (first, per) = slots(s);
        for slot in 0..per.min(count - index) {
            let at = first + usize::try_from(slot).map_err(|_| Error::Truncated)? * DESCRIPTOR_SIZE;
            let mut d = [0u8; DESCRIPTOR_SIZE];
            d.copy_from_slice(&sector[at..at + DESCRIPTOR_SIZE]);
            if matches!(
                Descriptor::parse(&d, header.sequence_number)?,
                Descriptor::Data { .. }
            ) {
                data_descriptors += 1;
            }
        }
        index += per.min(count - index);
    }
    if data_descriptors != sectors - descriptor_sectors {
        return Err(Error::Invalid("log data sector count"));
    }
    for s in descriptor_sectors..sectors {
        charge(budget)?;
        ring.read_sector(pos, s, &mut sector)?;
        check_data_sector(&sector, header.sequence_number)?;
        update_crc(&mut crc, s, &sector);
    }
    if crc.finish() != header.checksum {
        return Err(Error::Invalid("log entry checksum"));
    }
    Ok(EntryInfo {
        header,
        descriptor_sectors,
        sectors,
    })
}

/// Feed sector `s` of an entry to the checksum, with the checksum field (bytes 4 to 7 of the first
/// sector) taken as zero (2.3.1.1).
fn update_crc(crc: &mut Crc32c, s: u64, sector: &[u8; SECTOR_SIZE]) {
    if s == 0 {
        crc.update(&sector[..4]);
        crc.update(&[0; 4]);
        crc.update(&sector[8..]);
    } else {
        crc.update(sector);
    }
}

/// Hand every descriptor of a validated entry to `sink`, in order, data descriptors with their
/// reassembled sectors.
fn emit_entry<S: ByteSource + ?Sized>(
    ring: &Ring<'_, S>,
    pos: u64,
    info: &EntryInfo,
    sink: &mut dyn FnMut(Op) -> Result<(), Error>,
) -> Result<(), Error> {
    let seq = info.header.sequence_number;
    let count = u64::from(info.header.descriptor_count);
    let mut sector = [0u8; SECTOR_SIZE];
    let mut data = [0u8; SECTOR_SIZE];
    let mut index = 0u64;
    let mut next_data = info.descriptor_sectors;
    for s in 0..info.descriptor_sectors {
        ring.read_sector(pos, s, &mut sector)?;
        let (first, per) = slots(s);
        let n = per.min(count - index);
        for slot in 0..n {
            let at = first + usize::try_from(slot).map_err(|_| Error::Truncated)? * DESCRIPTOR_SIZE;
            let mut d = [0u8; DESCRIPTOR_SIZE];
            d.copy_from_slice(&sector[at..at + DESCRIPTOR_SIZE]);
            match Descriptor::parse(&d, seq)? {
                Descriptor::Zero {
                    length,
                    file_offset,
                } => sink(Op::Zero {
                    offset: file_offset,
                    len: length,
                })?,
                Descriptor::Data {
                    leading,
                    trailing,
                    file_offset,
                } => {
                    debug_assert!(next_data < info.sectors);
                    ring.read_sector(pos, next_data, &mut data)?;
                    next_data += 1;
                    let bytes = assemble_sector(&leading, &trailing, &data, seq)?;
                    sink(Op::Data {
                        offset: file_offset,
                        bytes: Box::new(bytes),
                    })?;
                }
            }
        }
        index += n;
    }
    Ok(())
}

/// The active sequence: the start positions of the entries from the head entry's tail to the head.
struct Active {
    /// Ring positions of all entries of the sequence, in order.
    starts: Vec<u64>,
    /// Index into `starts` of the head entry's tail entry.
    tail_index: usize,
    head: EntryHeader,
}

/// Find the newest valid and complete log sequence by the steps of 2.3.3.
fn find_active<S: ByteSource + ?Sized>(
    ring: &Ring<'_, S>,
    log_guid: Guid,
) -> Result<Active, Error> {
    let size = ring.size;
    let mut budget = size.saturating_mul(SCAN_BUDGET_FACTOR);
    // Each ring position is validated once: a sequence that wraps is re-walked from every sector
    // before its tail, and without this memo that re-validation (CRC included) is quadratic and
    // can exhaust the budget on a valid log. `None` is an entry that failed validation.
    let mut seen: BTreeMap<u64, Option<EntryHeader>> = BTreeMap::new();
    let mut candidate: Option<Active> = None;
    let mut current_tail = 0u64;
    let mut old_tail = 0u64;
    loop {
        // Steps 2 and 3: extend the current sequence from the current tail.
        let mut starts: Vec<u64> = Vec::new();
        let mut head_pos = current_tail;
        let mut total = 0u64;
        let mut last: Option<EntryHeader> = None;
        loop {
            let outcome = if let Some(known) = seen.get(&head_pos) {
                *known
            } else {
                let fresh = match validate_entry(ring, head_pos, log_guid, &mut budget) {
                    Ok(info) => Some(info.header),
                    Err(e @ (Error::Source | Error::Limit(_) | Error::Truncated)) => return Err(e),
                    Err(_) => None,
                };
                seen.insert(head_pos, fresh);
                fresh
            };
            let Some(entry) = outcome else { break };
            if let Some(prev) = &last {
                if prev.sequence_number.checked_add(1) != Some(entry.sequence_number) {
                    break;
                }
            }
            let len = u64::from(entry.entry_length);
            // A sequence cannot be longer than the ring: it would overlap itself.
            if total + len > size {
                break;
            }
            total += len;
            starts.push(head_pos);
            last = Some(entry);
            head_pos = (head_pos + len) % size;
        }
        // Step 4: the head entry's tail must be the start of an entry of the sequence.
        let tail_index = last
            .as_ref()
            .and_then(|h| starts.iter().position(|&p| p == u64::from(h.tail)));
        // Step 6. An empty sequence: one sector on. Otherwise past the sequence, valid or not.
        // When the head's tail is outside it, it is also outside every suffix of it, and the
        // sectors inside its entries start with `data` or a descriptor signature, so none of the
        // 4 KB steps the text takes from here can find anything before the sequence's end. Taking
        // them would walk each suffix again, quadratic in the entries and reading nothing, so the
        // budget would not stop it.
        let next_tail = if starts.is_empty() {
            (current_tail + SECTOR) % size
        } else {
            head_pos
        };
        // Step 5.
        if let (Some(head), Some(tail_index)) = (last, tail_index) {
            let newer = candidate
                .as_ref()
                .is_none_or(|c| head.sequence_number > c.head.sequence_number);
            if newer {
                candidate = Some(Active {
                    starts,
                    tail_index,
                    head,
                });
            }
        }
        current_tail = next_tail;
        // Step 7. The text says "less than"; equality is no progress and would not terminate.
        if current_tail <= old_tail {
            break;
        }
        old_tail = current_tail;
    }
    candidate.ok_or(Error::Corrupt("no valid log sequence"))
}

fn to_usize(v: u64) -> Result<usize, Error> {
    usize::try_from(v).map_err(|_| Error::Truncated)
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le_u64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

fn guid_at(b: &[u8], at: usize) -> Guid {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[at..at + 16]);
    Guid::from_bytes(a)
}

/// Read the 64-byte entry header at a file offset, for callers that inspect the log themselves.
///
/// # Errors
///
/// As [`ByteSource::read_at`] and [`EntryHeader::parse`].
pub fn read_entry_header<S: ByteSource + ?Sized>(
    source: &S,
    offset: u64,
) -> Result<EntryHeader, Error> {
    EntryHeader::parse(&read_array::<ENTRY_HEADER_SIZE, S>(source, offset)?)
}
