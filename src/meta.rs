//! The metadata region: the metadata table and the known items (section 2.6).
//!
//! Built so far: the numeric limits of 2.6.1 and 2.6.2, and the File Parameters item (2.6.2.1) with
//! the bounds on block size, sector sizes and virtual disk size (2.6.2.1 to 2.6.2.5). The table
//! header, the table entries and the Parent Locator are layouts this crate has confirmed (see
//! `docs/sources.md`) but has not coded yet; their rows in `ROADMAP.md` are open.

use crate::{Error, KIB, MIB};

/// The metadata table is a fixed 64 KB (2.6).
pub const TABLE_SIZE: u64 = 64 * KIB;

/// The table header is 32 bytes (2.6.1).
pub const TABLE_HEADER_SIZE: usize = 32;

/// Each table entry is 32 bytes (2.6.1).
pub const TABLE_ENTRY_SIZE: usize = 32;

/// The signature of the table header: the ASCII text `metadata` (2.6.1.1).
pub const TABLE_SIGNATURE: [u8; 8] = *b"metadata";

/// At most 2,047 entries (2.6.1.1). With the 32-byte header that fills the 64 KB table exactly.
pub const MAX_TABLE_ENTRIES: u16 = 2047;

/// At most 1,024 entries may be user metadata (2.6.1.2).
pub const MAX_USER_ENTRIES: u16 = 1024;

/// An item must start at least 64 KB into the region, after the table (2.6.1.2).
pub const MIN_ITEM_OFFSET: u32 = 64 * 1024;

/// An item is at most 1 MB long (2.6.1.2).
pub const MAX_ITEM_LENGTH: u32 = 1024 * 1024;

/// The smallest payload block size, 1 MB (2.6.2.1).
pub const MIN_BLOCK_SIZE: u32 = 1024 * 1024;

/// The largest payload block size, 256 MB (2.6.2.1).
pub const MAX_BLOCK_SIZE: u32 = 256 * 1024 * 1024;

/// The largest virtual disk, "at most 64 TB" (2.6.2.2). The specification uses binary units for
/// every other size (64-KB tables, 1 MB alignment), so 64 TB is read as 64 * 2^40 bytes; this is an
/// interpretation recorded in `docs/sources.md`.
pub const MAX_VIRTUAL_DISK_SIZE: u64 = 64 * MIB * MIB;

/// The File Parameters item (2.6.2.1): 8 bytes.
pub const FILE_PARAMETERS_SIZE: usize = 8;

/// The File Parameters metadata item (2.6.2.1).
///
/// Bit 0 of the flags word is `LeaveBlockAllocated`, bit 1 is `HasParent`; the other 30 bits are
/// reserved and ignored when reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileParameters {
    /// Size of each payload block in bytes: a power of two from 1 MB to 256 MB.
    pub block_size: u32,
    /// Blocks are not to be unallocated; ignored when `has_parent` is set.
    pub leave_block_allocated: bool,
    /// The file is a differencing file and a parent locator must exist.
    pub has_parent: bool,
}

impl FileParameters {
    /// Decode and validate the item.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the block size is not a power of two between 1 MB and 256 MB.
    pub fn parse(bytes: &[u8; FILE_PARAMETERS_SIZE]) -> Result<Self, Error> {
        let block_size = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let flags = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        validate_block_size(block_size)?;
        Ok(Self {
            block_size,
            leave_block_allocated: flags & 1 != 0,
            has_parent: flags & 2 != 0,
        })
    }
}

/// Check a payload block size: at least 1 MB, at most 256 MB, a power of two (2.6.2.1).
///
/// # Errors
///
/// [`Error::Invalid`] when it is not.
pub fn validate_block_size(block_size: u32) -> Result<(), Error> {
    if (MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&block_size) && block_size.is_power_of_two() {
        Ok(())
    } else {
        Err(Error::Invalid("block size"))
    }
}

/// Check a logical or physical sector size: 512 or 4,096 (2.6.2.4, 2.6.2.5).
///
/// # Errors
///
/// [`Error::Invalid`] for any other value.
pub fn validate_sector_size(sector_size: u32) -> Result<(), Error> {
    if sector_size == 512 || sector_size == 4096 {
        Ok(())
    } else {
        Err(Error::Invalid("sector size"))
    }
}

/// Check the virtual disk size: at most 64 TB and a multiple of the logical sector size (2.6.2.2).
/// A size of zero is refused as a policy of this crate: the specification does not say, and a disk
/// with no payload block has no BAT entry to describe it (2.5).
///
/// # Errors
///
/// [`Error::Invalid`] when the size is zero, over the limit or not a multiple of the sector size.
pub fn validate_virtual_disk_size(size: u64, logical_sector_size: u32) -> Result<(), Error> {
    validate_sector_size(logical_sector_size)?;
    if size == 0 || size > MAX_VIRTUAL_DISK_SIZE || size % u64::from(logical_sector_size) != 0 {
        return Err(Error::Invalid("virtual disk size"));
    }
    Ok(())
}
