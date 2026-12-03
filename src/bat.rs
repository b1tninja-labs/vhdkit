//! The block allocation table (sections 2.4, 2.5, 2.5.1).
//!
//! The BAT is a region holding one array of 64-bit entries, one per block. Payload block entries and
//! sector bitmap block entries are interleaved: the entry of the sector bitmap block of a chunk
//! follows the entries of the payload blocks of that chunk (2.5, Figure 6). This module holds the
//! geometry equations of 2.5 (read from the equation images of the PDF, see `docs/sources.md`), the
//! interleave positions and the bit layout of one entry. Payload and bitmap states, offsets and the
//! read planner are not built yet.

use crate::meta::{validate_block_size, validate_sector_size, validate_virtual_disk_size};
use crate::{Error, MIB};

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
