//! The block allocation table (sections 2.4, 2.5, 2.5.1).
//!
//! The BAT is a region holding one array of 64-bit entries, one per block. Payload block entries and
//! sector bitmap block entries are interleaved: the entry of the sector bitmap block of a chunk
//! follows the entries of the payload blocks of that chunk (2.5, Figure 6). This module holds the
//! geometry equations of 2.5 (read from the equation images of the PDF, see `docs/sources.md`), the
//! interleave positions, the bit layout of one entry, the payload and sector bitmap states and a lazy
//! `Bat` accessor that checks one entry at a time against the file (2.5.1.1, 2.5.1.2). The
//! read planner is not built yet.

use crate::meta::{validate_block_size, validate_sector_size, validate_virtual_disk_size};
use crate::source::read_array;
use crate::{ByteSource, Error, MIB};
use alloc::vec::Vec;

/// Size of one BAT entry in bytes: 64 bits (2.5.1).
pub const ENTRY_SIZE: u64 = 8;

/// A sector bitmap block is always 1 MB (2.4).
pub const SECTOR_BITMAP_BLOCK_SIZE: u64 = MIB;

/// The number of logical sectors one sector bitmap block describes, 2^23 (2.4: one bit per sector in
/// a 1 MB block, and the equation of 2.5 for the chunk ratio uses 2^23).
pub const SECTORS_PER_BITMAP_BLOCK: u64 = 1 << 23;

/// The derived sizes of a virtual disk's BAT (2.4, 2.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    block_size: u32,
    logical_sector_size: u32,
    virtual_disk_size: u64,
    chunk_ratio: u64,
    payload_blocks: u64,
    sector_bitmap_blocks: u64,
}

impl Geometry {
    /// Compute the geometry, refusing parameters the specification does not allow before any
    /// arithmetic is done on them.
    ///
    /// * Chunk ratio = 2^23 * `LogicalSectorSize` / `BlockSize` (2.5).
    /// * Payload blocks = Ceil(`VirtualDiskSize` / `BlockSize`) (2.5).
    /// * Sector bitmap blocks = Ceil(payload blocks / chunk ratio) (2.5).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a block size, sector size or virtual disk size outside 2.6.2.1 to
    /// 2.6.2.5.
    pub fn new(
        virtual_disk_size: u64,
        block_size: u32,
        logical_sector_size: u32,
    ) -> Result<Self, Error> {
        validate_block_size(block_size)?;
        validate_sector_size(logical_sector_size)?;
        validate_virtual_disk_size(virtual_disk_size, logical_sector_size)?;
        let block = u64::from(block_size);
        // Both are powers of two with block size at most 2^28 and 2^23 * sector size at least 2^32,
        // so the ratio is an integer of at least 16.
        let chunk_ratio = (SECTORS_PER_BITMAP_BLOCK * u64::from(logical_sector_size)) / block;
        let payload_blocks = virtual_disk_size.div_ceil(block);
        let sector_bitmap_blocks = payload_blocks.div_ceil(chunk_ratio);
        Ok(Self {
            block_size,
            logical_sector_size,
            virtual_disk_size,
            chunk_ratio,
            payload_blocks,
            sector_bitmap_blocks,
        })
    }

    /// The payload block size in bytes.
    #[must_use]
    pub const fn block_size(&self) -> u32 {
        self.block_size
    }

    /// The logical sector size in bytes.
    #[must_use]
    pub const fn logical_sector_size(&self) -> u32 {
        self.logical_sector_size
    }

    /// The virtual disk size in bytes.
    #[must_use]
    pub const fn virtual_disk_size(&self) -> u64 {
        self.virtual_disk_size
    }

    /// The number of payload blocks per sector bitmap block.
    #[must_use]
    pub const fn chunk_ratio(&self) -> u64 {
        self.chunk_ratio
    }

    /// The number of payload blocks.
    #[must_use]
    pub const fn payload_blocks(&self) -> u64 {
        self.payload_blocks
    }

    /// The number of sector bitmap blocks.
    #[must_use]
    pub const fn sector_bitmap_blocks(&self) -> u64 {
        self.sector_bitmap_blocks
    }

    /// The bytes one chunk covers: 2^23 times the logical sector size (2.4).
    #[must_use]
    pub const fn chunk_size(&self) -> u64 {
        SECTORS_PER_BITMAP_BLOCK * self.logical_sector_size as u64
    }

    /// The total number of BAT entries (2.5).
    ///
    /// For a fixed or dynamic image the last entry locates the last payload block:
    /// payload blocks + Fl((payload blocks - 1) / chunk ratio). For a differencing image the last
    /// entry locates the last sector bitmap block: sector bitmap blocks * (chunk ratio + 1).
    #[must_use]
    pub const fn total_entries(&self, differencing: bool) -> u64 {
        if differencing {
            self.sector_bitmap_blocks * (self.chunk_ratio + 1)
        } else {
            // `new` guarantees at least one payload block.
            self.payload_blocks + (self.payload_blocks - 1) / self.chunk_ratio
        }
    }

    /// The BAT index of payload block `block` (2.5, Figure 6), or `None` past the last block.
    #[must_use]
    pub const fn payload_entry_index(&self, block: u64) -> Option<u64> {
        if block < self.payload_blocks {
            Some(block + block / self.chunk_ratio)
        } else {
            None
        }
    }

    /// The BAT index of the entry for sector bitmap block `chunk` (2.5, Figure 6): it follows the
    /// entries of the payload blocks of its chunk. `None` past the last chunk.
    #[must_use]
    pub const fn bitmap_entry_index(&self, chunk: u64) -> Option<u64> {
        if chunk < self.sector_bitmap_blocks {
            Some(chunk * (self.chunk_ratio + 1) + self.chunk_ratio)
        } else {
            None
        }
    }

    /// Check that a BAT region of `region_length` bytes can hold every entry the geometry needs
    /// ("the BAT region MUST be at least large enough", 2.5).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the region is too small.
    pub fn check_region_length(&self, region_length: u64, differencing: bool) -> Result<(), Error> {
        let needed = self
            .total_entries(differencing)
            .checked_mul(ENTRY_SIZE)
            .ok_or(Error::Invalid("BAT size"))?;
        if region_length < needed {
            return Err(Error::Invalid("BAT region too small"));
        }
        Ok(())
    }
}

/// One BAT entry (2.5.1): a 3-bit state in the low bits, 17 reserved bits that must be zero, and a
/// 44-bit file offset in units of 1 MB in the high bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatEntry {
    /// The raw 3-bit state; its meaning differs for payload and sector bitmap entries (2.5.1.1,
    /// 2.5.1.2) and is not interpreted here yet.
    pub state: u8,
    /// The file offset in units of 1 MB; zero when unused.
    pub file_offset_mb: u64,
}

impl BatEntry {
    /// Decode one little-endian 64-bit entry. The reserved bits must be zero (2.5.1).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when a reserved bit is set.
    pub const fn decode(raw: u64) -> Result<Self, Error> {
        if (raw >> 3) & 0x1_FFFF != 0 {
            return Err(Error::Invalid("BAT entry reserved bits"));
        }
        Ok(Self {
            state: (raw & 7) as u8,
            file_offset_mb: raw >> 20,
        })
    }

    /// The byte offset of the block: `file_offset_mb` times 1 MB. It cannot overflow, since 44 bits
    /// shifted by 20 fill exactly 64.
    #[must_use]
    pub const fn file_offset(&self) -> u64 {
        self.file_offset_mb << 20
    }
}

/// The state of a payload block (2.5.1.1). Values 4 and 5 are reserved and refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadState {
    /// 0, `PAYLOAD_BLOCK_NOT_PRESENT`.
    NotPresent,
    /// 1, `PAYLOAD_BLOCK_UNDEFINED`.
    Undefined,
    /// 2, `PAYLOAD_BLOCK_ZERO`.
    Zero,
    /// 3, `PAYLOAD_BLOCK_UNMAPPED`.
    Unmapped,
    /// 6, `PAYLOAD_BLOCK_FULLY_PRESENT`.
    FullyPresent,
    /// 7, `PAYLOAD_BLOCK_PARTIALLY_PRESENT`: valid in a differencing image only.
    PartiallyPresent,
}

impl PayloadState {
    /// Interpret a raw 3-bit state.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for the reserved values 4 and 5 (and anything above 7).
    pub const fn from_raw(raw: u8) -> Result<Self, Error> {
        match raw {
            0 => Ok(Self::NotPresent),
            1 => Ok(Self::Undefined),
            2 => Ok(Self::Zero),
            3 => Ok(Self::Unmapped),
            6 => Ok(Self::FullyPresent),
            7 => Ok(Self::PartiallyPresent),
            _ => Err(Error::Invalid("reserved payload block state")),
        }
    }

    /// Whether the entry locates block contents in this file.
    #[must_use]
    pub const fn has_offset(self) -> bool {
        matches!(self, Self::FullyPresent | Self::PartiallyPresent)
    }
}

/// The state of a sector bitmap block (2.5.1.2). Values 1 to 5 and 7 are reserved and refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectorBitmapState {
    /// 0, `SB_BLOCK_NOT_PRESENT`: the block is not allocated; the offset is reserved.
    NotPresent,
    /// 6, `SB_BLOCK_PRESENT`: the block is at the file offset. Valid in a differencing image only.
    Present,
}

impl SectorBitmapState {
    /// Interpret a raw 3-bit state.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for the reserved values.
    pub const fn from_raw(raw: u8) -> Result<Self, Error> {
        match raw {
            0 => Ok(Self::NotPresent),
            6 => Ok(Self::Present),
            _ => Err(Error::Invalid("reserved sector bitmap block state")),
        }
    }
}

/// A validated payload BAT entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PayloadEntry {
    /// The state.
    pub state: PayloadState,
    /// The file offset of the block, `Some` only in the states that locate contents in this file
    /// (fully and partially present). The offset field is reserved for not present and zero, and for
    /// undefined and unmapped it may be stale, so it is neither exposed nor checked there.
    pub file_offset: Option<u64>,
}

/// A validated sector bitmap BAT entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitmapEntry {
    /// The state.
    pub state: SectorBitmapState,
    /// The file offset of the 1 MB block, `Some` only when present.
    pub file_offset: Option<u64>,
}

/// A bounded read-ahead over the BAT region: the bytes of at most [`EntryWindow::LEN`] consecutive
/// entries, refilled from the source when an entry falls outside them. It is allocated on first use
/// at that fixed size and never grows, whatever the table or the read range.
///
/// A window holds bytes of one BAT: use it with one source and one [`Bat`] only. It is keyed on
/// file offsets, so given another file it would answer with the first one's entries.
#[derive(Clone, Debug, Default)]
pub struct EntryWindow {
    start: u64,
    bytes: Vec<u8>,
    /// The most bytes one refill reads: [`EntryWindow::LEN`] unless the caller knows it needs fewer.
    cap: u64,
}

impl EntryWindow {
    /// The most bytes one refill reads (8192 entries).
    pub const LEN: u64 = 64 * 1024;

    /// An empty window; it reads nothing until the first entry is asked for.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            start: 0,
            bytes: Vec::new(),
            cap: Self::LEN,
        }
    }

    /// An empty window whose refills read at most enough for `entries` consecutive entries (and
    /// never more than [`LEN`](Self::LEN)). A short read of a few hundred bytes then costs a few
    /// dozen bytes of BAT, not a whole window; an entry outside what was read simply refills.
    #[must_use]
    pub fn for_entries(entries: u64) -> Self {
        let cap = entries
            .saturating_mul(ENTRY_SIZE)
            .clamp(ENTRY_SIZE, Self::LEN);
        Self {
            start: 0,
            bytes: Vec::new(),
            cap,
        }
    }

    /// The raw entry at file offset `at`; `region_end` is the end of the BAT region, which bounds
    /// the refill so it never reads past the table.
    fn entry<S: ByteSource + ?Sized>(
        &mut self,
        source: &S,
        at: u64,
        region_end: u64,
    ) -> Result<u64, Error> {
        let held = self.bytes.len() as u64;
        if self.bytes.is_empty() || at < self.start || at - self.start + ENTRY_SIZE > held {
            // The caller checked `at + 8 <= region_end`, so the length is at least 8.
            let len = self.cap.min(region_end - at);
            let len = usize::try_from(len).map_err(|_| Error::Limit("BAT window"))?;
            self.bytes.clear();
            self.bytes.resize(len, 0);
            if let Err(e) = source.read_at(at, &mut self.bytes) {
                self.bytes.clear();
                return Err(e);
            }
            self.start = at;
        }
        let i = usize::try_from(at - self.start).map_err(|_| Error::Truncated)?;
        let raw: [u8; 8] = self.bytes[i..i + 8]
            .try_into()
            .map_err(|_| Error::Truncated)?;
        Ok(u64::from_le_bytes(raw))
    }
}

/// A lazy view of the BAT region of one file: entries are read one at a time from the source, never
/// the whole table (the table can be hundreds of megabytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bat {
    geometry: Geometry,
    differencing: bool,
    region_offset: u64,
    region_length: u64,
    file_len: u64,
}

impl Bat {
    /// Describe the BAT region at `region_offset` of `region_length` bytes in a file of `file_len`
    /// bytes.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the region is too small for the geometry (2.5), starts inside the
    /// header section, or extends past the end of the file.
    pub fn new(
        geometry: Geometry,
        differencing: bool,
        region_offset: u64,
        region_length: u64,
        file_len: u64,
    ) -> Result<Self, Error> {
        geometry.check_region_length(region_length, differencing)?;
        let end = region_offset
            .checked_add(region_length)
            .ok_or(Error::Invalid("BAT region"))?;
        if region_offset < MIB || end > file_len {
            return Err(Error::Invalid("BAT region outside the file"));
        }
        Ok(Self {
            geometry,
            differencing,
            region_offset,
            region_length,
            file_len,
        })
    }

    /// The file changed length: blocks are checked against the new one.
    #[cfg(feature = "write")]
    pub(crate) fn set_file_len(&mut self, len: u64) {
        self.file_len = len;
    }

    /// The geometry the table was described with.
    #[must_use]
    pub const fn geometry(&self) -> &Geometry {
        &self.geometry
    }

    /// The file offset of entry `index`, which is less than [`total_entries`](Self::total_entries).
    #[cfg(feature = "write")]
    pub(crate) const fn entry_at(&self, index: u64) -> u64 {
        self.region_offset + index * ENTRY_SIZE
    }

    /// The number of entries the geometry needs.
    #[must_use]
    pub const fn total_entries(&self) -> u64 {
        self.geometry.total_entries(self.differencing)
    }

    fn raw_entry<S: ByteSource + ?Sized>(
        &self,
        source: &S,
        index: u64,
        window: Option<&mut EntryWindow>,
    ) -> Result<BatEntry, Error> {
        if index >= self.total_entries() {
            return Err(Error::Invalid("BAT index"));
        }
        // `index * 8` is within the region, which `new` checked fits in the file.
        let at = self.region_offset + index * ENTRY_SIZE;
        let raw = match window {
            None => u64::from_le_bytes(read_array::<8, S>(source, at)?),
            Some(w) => w.entry(source, at, self.region_offset + self.region_length)?,
        };
        BatEntry::decode(raw)
    }

    /// A block of `len` bytes at the entry's offset must lie after the header section and inside the
    /// file (2.5.1).
    fn locate(&self, entry: BatEntry, len: u64) -> Result<u64, Error> {
        let offset = entry.file_offset();
        if offset < MIB {
            return Err(Error::Invalid("BAT offset inside the header section"));
        }
        match offset.checked_add(len) {
            Some(end) if end <= self.file_len => Ok(offset),
            _ => Err(Error::Invalid("BAT offset past the end of the file")),
        }
    }

    /// Read and validate the entry of payload block `block`.
    ///
    /// * Reserved states 4 and 5 are refused; state 7 is refused unless the image is differencing
    ///   (2.5.1.1).
    /// * A fully or partially present block needs a non-zero offset after the header section, with
    ///   the whole block inside the file (2.5.1).
    /// * A partially present block needs its sector bitmap block allocated: the bitmap entry of its
    ///   chunk must be present (2.5.1.1).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for any violation or a block past the last, else as
    /// [`ByteSource::read_at`].
    pub fn payload_entry<S: ByteSource + ?Sized>(
        &self,
        source: &S,
        block: u64,
    ) -> Result<PayloadEntry, Error> {
        self.payload_entry_with(source, block, None)
    }

    /// As [`payload_entry`](Self::payload_entry), reading the entry through `window`: one source
    /// read of up to [`EntryWindow::LEN`] bytes serves every entry in it, so a scan over many
    /// blocks costs one read per window, not one per entry. The result is the same.
    ///
    /// # Errors
    ///
    /// As [`payload_entry`](Self::payload_entry).
    pub fn payload_entry_windowed<S: ByteSource + ?Sized>(
        &self,
        source: &S,
        block: u64,
        window: &mut EntryWindow,
    ) -> Result<PayloadEntry, Error> {
        self.payload_entry_with(source, block, Some(window))
    }

    fn payload_entry_with<S: ByteSource + ?Sized>(
        &self,
        source: &S,
        block: u64,
        window: Option<&mut EntryWindow>,
    ) -> Result<PayloadEntry, Error> {
        let index = self
            .geometry
            .payload_entry_index(block)
            .ok_or(Error::Invalid("payload block index"))?;
        let entry = self.raw_entry(source, index, window)?;
        let state = PayloadState::from_raw(entry.state)?;
        if state == PayloadState::PartiallyPresent {
            if !self.differencing {
                return Err(Error::Invalid(
                    "partially present block in a fixed or dynamic image",
                ));
            }
            let chunk = block / self.geometry.chunk_ratio();
            if self.bitmap_entry(source, chunk)?.state != SectorBitmapState::Present {
                return Err(Error::Invalid(
                    "partially present block without a sector bitmap block",
                ));
            }
        }
        let file_offset = if state.has_offset() {
            if entry.file_offset_mb == 0 {
                return Err(Error::Invalid("present block without a file offset"));
            }
            Some(self.locate(entry, u64::from(self.geometry.block_size()))?)
        } else {
            None
        };
        Ok(PayloadEntry { state, file_offset })
    }

    /// Read and validate the entry of the sector bitmap block of chunk `chunk`. Present is refused
    /// unless the image is differencing (2.5.1.2); a present block needs a non-zero offset after the
    /// header section with the whole 1 MB inside the file.
    ///
    /// This is meaningful for differencing images. In a fixed or dynamic image every bitmap entry
    /// must be not present (2.5.1.2) and the required table ends at the last payload entry (2.5), so
    /// the entry of a last, partial chunk may lie past [`Bat::total_entries`]; it is then refused
    /// rather than read from outside the table the geometry requires.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for any violation, a chunk past the last, or (fixed or dynamic image) an
    /// entry past the last payload entry, else as [`ByteSource::read_at`].
    pub fn bitmap_entry<S: ByteSource + ?Sized>(
        &self,
        source: &S,
        chunk: u64,
    ) -> Result<BitmapEntry, Error> {
        let index = self
            .geometry
            .bitmap_entry_index(chunk)
            .ok_or(Error::Invalid("sector bitmap block index"))?;
        if !self.differencing && index >= self.total_entries() {
            return Err(Error::Invalid(
                "sector bitmap entry past the last payload entry of a fixed or dynamic image",
            ));
        }
        let entry = self.raw_entry(source, index, None)?;
        let state = SectorBitmapState::from_raw(entry.state)?;
        let file_offset = if state == SectorBitmapState::Present {
            if !self.differencing {
                return Err(Error::Invalid(
                    "present sector bitmap block in a fixed or dynamic image",
                ));
            }
            if entry.file_offset_mb == 0 {
                return Err(Error::Invalid("present block without a file offset"));
            }
            Some(self.locate(entry, SECTOR_BITMAP_BLOCK_SIZE)?)
        } else {
            None
        };
        Ok(BitmapEntry { state, file_offset })
    }

    /// Scan every entry and check the rules that span entries: each non-zero offset is unique and no
    /// block overlaps another block, the BAT region itself or any of `other_extents` (the caller's
    /// `(offset, length)` pairs for the metadata region, the log and so on) (2.5.1).
    ///
    /// Work and memory are bounded before they start: more than `max_entries` entries is
    /// [`Error::Limit`], and so is more than `max_tracked` located blocks (the table of extents is
    /// that long at most, and is grown by pushes, never sized from the file).
    ///
    /// # Errors
    ///
    /// [`Error::Limit`] over either cap, [`Error::Invalid`] for an entry violation or an overlap,
    /// else as [`ByteSource::read_at`].
    pub fn validate_all<S: ByteSource + ?Sized>(
        &self,
        source: &S,
        other_extents: &[(u64, u64)],
        max_entries: u64,
        max_tracked: usize,
    ) -> Result<(), Error> {
        let total = self.total_entries();
        if total > max_entries {
            return Err(Error::Limit("BAT entries scanned"));
        }
        let ratio = self.geometry.chunk_ratio();
        let block = u64::from(self.geometry.block_size());
        let mut blocks: Vec<(u64, u64)> = Vec::new();
        for index in 0..total {
            let located = if index % (ratio + 1) == ratio {
                let e = self.bitmap_entry(source, index / (ratio + 1))?;
                e.file_offset.map(|o| (o, SECTOR_BITMAP_BLOCK_SIZE))
            } else {
                let payload = index - index / (ratio + 1);
                if payload >= self.geometry.payload_blocks() {
                    // The last chunk of a differencing image is padded with entries past the last
                    // payload block (2.5: the table must reach the last sector bitmap block).
                    continue;
                }
                let e = self.payload_entry(source, payload)?;
                e.file_offset.map(|o| (o, block))
            };
            if let Some(extent) = located {
                if blocks.len() >= max_tracked {
                    return Err(Error::Limit("BAT blocks tracked"));
                }
                blocks.push(extent);
            }
        }
        blocks.sort_unstable();
        // Every block ends inside the file (`locate`), so the sums cannot overflow. After sorting,
        // any overlap or shared offset shows between neighbours.
        if blocks.windows(2).any(|w| w[0].0 + w[0].1 > w[1].0) {
            return Err(Error::Invalid("BAT blocks overlap or share an offset"));
        }
        let region = (self.region_offset, self.region_length);
        for &(start, len) in other_extents.iter().chain(core::iter::once(&region)) {
            let end = start
                .checked_add(len)
                .ok_or(Error::Invalid("extent overflows"))?;
            // The blocks are sorted and disjoint, so only the first one ending past `start` can
            // overlap; a search, not a scan, since there may be thousands of regions.
            let i = blocks.partition_point(|&(o, l)| o + l <= start);
            if len != 0 && blocks.get(i).is_some_and(|&(o, _)| o < end) {
                return Err(Error::Invalid("BAT block overlaps another structure"));
            }
        }
        Ok(())
    }
}
