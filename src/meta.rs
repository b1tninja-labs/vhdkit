//! The metadata region: the metadata table and the known items (section 2.6).
//!
//! Built so far: the numeric limits of 2.6.1 and 2.6.2, and the File Parameters item (2.6.2.1) with
//! the bounds on block size, sector sizes and virtual disk size (2.6.2.1 to 2.6.2.5), the metadata
//! table (2.6.1) and the six known items read through it. The Parent Locator is returned as raw
//! bytes; its parser belongs to the parent module.

use alloc::vec::Vec;

use crate::source::read_array;
use crate::{ByteSource, Error, Guid, KIB, MIB};

/// The metadata table is a fixed 64 KB (2.6).
pub const TABLE_SIZE: u64 = 64 * KIB;

/// The metadata table size as a buffer length: 64 KB (2.6).
pub const TABLE_LEN: usize = 64 * 1024;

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

/// Entry flag bit `IsUser` (A, bit 0 of the flags word, 2.6.1.2).
pub const FLAG_IS_USER: u32 = 1;

/// Entry flag bit `IsVirtualDisk` (B, bit 1, 2.6.1.2).
pub const FLAG_IS_VIRTUAL_DISK: u32 = 1 << 1;

/// Entry flag bit `IsRequired` (C, bit 2, 2.6.1.2).
pub const FLAG_IS_REQUIRED: u32 = 1 << 2;

/// One decoded metadata table entry (2.6.1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataEntry {
    /// The item's identifier.
    pub item_id: Guid,
    /// Byte offset of the item from the start of the metadata region; zero for an empty item.
    pub offset: u32,
    /// Length of the item in bytes.
    pub length: u32,
    /// System or user metadata.
    pub is_user: bool,
    /// File or virtual-disk metadata.
    pub is_virtual_disk: bool,
    /// The implementation must understand the item to load the file.
    pub is_required: bool,
}

/// The decoded and structurally validated metadata table (2.6.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataTable {
    entries: Vec<MetadataEntry>,
}

impl MetadataTable {
    /// Decode the 64 KB table. `EntryCount` is checked against 2,047 before the entry vector is
    /// sized. Checks: signature, reserved fields zero, per-entry offset and length bounds, a zero
    /// length implies a zero offset, `(ItemId, IsUser)` unique, at most 1,024 user entries, items
    /// not overlapping. Use [`check_within_region`](Self::check_within_region) for the region bound.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad signature or reserved field, an out-of-range, overlapping or
    /// duplicate entry; [`Error::Limit`] for too many entries or user entries.
    pub fn parse(bytes: &[u8; TABLE_LEN]) -> Result<Self, Error> {
        if bytes[..8] != TABLE_SIGNATURE {
            return Err(Error::Invalid("metadata table signature"));
        }
        if bytes[8] != 0 || bytes[9] != 0 || bytes[12..32].iter().any(|&b| b != 0) {
            return Err(Error::Invalid("metadata table reserved field"));
        }
        let count = u16::from_le_bytes([bytes[10], bytes[11]]);
        if count > MAX_TABLE_ENTRIES {
            return Err(Error::Limit("metadata table entries"));
        }
        let mut entries = Vec::with_capacity(usize::from(count));
        let mut users = 0u16;
        for i in 0..usize::from(count) {
            let at = TABLE_HEADER_SIZE + i * TABLE_ENTRY_SIZE;
            let e = &bytes[at..at + TABLE_ENTRY_SIZE];
            let mut id = [0u8; 16];
            id.copy_from_slice(&e[..16]);
            let offset = u32::from_le_bytes([e[16], e[17], e[18], e[19]]);
            let length = u32::from_le_bytes([e[20], e[21], e[22], e[23]]);
            let flags = u32::from_le_bytes([e[24], e[25], e[26], e[27]]);
            let reserved2 = u32::from_le_bytes([e[28], e[29], e[30], e[31]]);
            if flags >> 3 != 0 || reserved2 != 0 {
                return Err(Error::Invalid("metadata entry reserved field"));
            }
            if length > MAX_ITEM_LENGTH {
                return Err(Error::Invalid("metadata item length"));
            }
            if length == 0 {
                if offset != 0 {
                    return Err(Error::Invalid("empty metadata item offset"));
                }
            } else if offset < MIN_ITEM_OFFSET {
                return Err(Error::Invalid("metadata item offset"));
            }
            let entry = MetadataEntry {
                item_id: Guid::from_bytes(id),
                offset,
                length,
                is_user: flags & FLAG_IS_USER != 0,
                is_virtual_disk: flags & FLAG_IS_VIRTUAL_DISK != 0,
                is_required: flags & FLAG_IS_REQUIRED != 0,
            };
            if entry.is_user {
                users += 1;
                if users > MAX_USER_ENTRIES {
                    return Err(Error::Limit("metadata user entries"));
                }
            }
            if entries
                .iter()
                .any(|p: &MetadataEntry| p.item_id == entry.item_id && p.is_user == entry.is_user)
            {
                return Err(Error::Invalid("duplicate metadata item"));
            }
            entries.push(entry);
        }
        // Overlap: sort the non-empty extents by offset and compare neighbours.
        let mut extents: Vec<(u32, u32)> = entries
            .iter()
            .filter(|e| e.length != 0)
            .map(|e| (e.offset, e.length))
            .collect();
        extents.sort_unstable();
        for w in extents.windows(2) {
            if u64::from(w[0].0) + u64::from(w[0].1) > u64::from(w[1].0) {
                return Err(Error::Invalid("overlapping metadata items"));
            }
        }
        Ok(Self { entries })
    }

    /// The entries in table order.
    #[must_use]
    pub fn entries(&self) -> &[MetadataEntry] {
        &self.entries
    }

    /// Check that every item lies entirely inside a metadata region of `region_length` bytes
    /// (2.6.1.2).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an item that ends past the region.
    pub fn check_within_region(&self, region_length: u64) -> Result<(), Error> {
        for e in &self.entries {
            if u64::from(e.offset) + u64::from(e.length) > region_length {
                return Err(Error::Invalid("metadata item outside the region"));
            }
        }
        Ok(())
    }

    /// The entry for a system item (`IsUser` clear) with this identifier.
    #[must_use]
    pub fn system_item(&self, id: &Guid) -> Option<&MetadataEntry> {
        self.entries.iter().find(|e| !e.is_user && e.item_id == *id)
    }
}

/// The six known metadata items (2.6.2) of an image, validated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// File Parameters (2.6.2.1).
    pub file_parameters: FileParameters,
    /// Virtual disk size in bytes (2.6.2.2), validated against the logical sector size.
    pub virtual_disk_size: u64,
    /// Virtual Disk ID (2.6.2.3).
    pub virtual_disk_id: Guid,
    /// Logical sector size, 512 or 4096 (2.6.2.4).
    pub logical_sector_size: u32,
    /// Physical sector size, 512 or 4096 (2.6.2.5).
    pub physical_sector_size: u32,
    /// The raw Parent Locator item (2.6.2.6) when present. Whether it must exist (`HasParent`) is
    /// the parent module's check: the table of 2.6.2 marks the item required, yet a non-differencing
    /// image has none.
    pub parent_locator: Option<Vec<u8>>,
}

impl Metadata {
    /// Read the metadata table at `region_offset` and the known items it lists.
    ///
    /// Unknown optional items are skipped; an unknown item with `IsRequired` set refuses the open.
    /// Every item length is bounded by the table (1 MB, inside the region) before a buffer is sized.
    ///
    /// # Errors
    ///
    /// [`Error::Truncated`] when the source or `region_length` cannot hold the table or an item;
    /// [`Error::Unsupported`] for an unknown required item; [`Error::Invalid`] for a missing or
    /// mis-sized known item or a value outside 2.6.2.1 to 2.6.2.5; otherwise as
    /// [`MetadataTable::parse`].
    pub fn read<S: ByteSource + ?Sized>(
        source: &S,
        region_offset: u64,
        region_length: u64,
    ) -> Result<Self, Error> {
        if region_length < TABLE_SIZE {
            return Err(Error::Truncated);
        }
        // Both count caps are specification rules (2.6.1.1 "must be less than or equal to 2,047",
        // 2.6.1.2 more than 1,024 user entries makes the table "invalid"), so a file over them is
        // invalid, not over a resource limit; `MetadataTable::parse` keeps the finer error.
        let table = MetadataTable::parse(&read_array::<{ TABLE_LEN }, S>(source, region_offset)?)
            .map_err(|e| match e {
            Error::Limit(what) => Error::Invalid(what),
            other => other,
        })?;
        table.check_within_region(region_length)?;
        for e in table.entries() {
            if e.is_required && (e.is_user || !KNOWN_ITEMS.contains(&e.item_id)) {
                return Err(Error::Unsupported("required metadata item"));
            }
        }
        let item = |id: &Guid, size: Option<usize>| -> Result<Option<Vec<u8>>, Error> {
            let Some(e) = table.system_item(id) else {
                return Ok(None);
            };
            let len = e.length as usize;
            if size.is_some_and(|s| s != len) {
                return Err(Error::Invalid("metadata item length"));
            }
            let at = region_offset
                .checked_add(u64::from(e.offset))
                .ok_or(Error::Truncated)?;
            let mut buf = alloc::vec![0u8; len];
            source.read_at(at, &mut buf)?;
            Ok(Some(buf))
        };
        let need = |v: Option<Vec<u8>>| v.ok_or(Error::Invalid("missing known metadata item"));
        let fp = need(item(
            &Guid::ITEM_FILE_PARAMETERS,
            Some(FILE_PARAMETERS_SIZE),
        )?)?;
        let size = need(item(&Guid::ITEM_VIRTUAL_DISK_SIZE, Some(8))?)?;
        let id = need(item(&Guid::ITEM_VIRTUAL_DISK_ID, Some(16))?)?;
        let lss = need(item(&Guid::ITEM_LOGICAL_SECTOR_SIZE, Some(4))?)?;
        let pss = need(item(&Guid::ITEM_PHYSICAL_SECTOR_SIZE, Some(4))?)?;
        let parent_locator = item(&Guid::ITEM_PARENT_LOCATOR, None)?;

        let mut fp8 = [0u8; FILE_PARAMETERS_SIZE];
        fp8.copy_from_slice(&fp);
        let file_parameters = FileParameters::parse(&fp8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(&size);
        let virtual_disk_size = u64::from_le_bytes(a);
        let mut g = [0u8; 16];
        g.copy_from_slice(&id);
        let logical_sector_size = u32::from_le_bytes([lss[0], lss[1], lss[2], lss[3]]);
        let physical_sector_size = u32::from_le_bytes([pss[0], pss[1], pss[2], pss[3]]);
        validate_sector_size(physical_sector_size)?;
        validate_virtual_disk_size(virtual_disk_size, logical_sector_size)?;
        Ok(Self {
            file_parameters,
            virtual_disk_size,
            virtual_disk_id: Guid::from_bytes(g),
            logical_sector_size,
            physical_sector_size,
            parent_locator,
        })
    }
}

const KNOWN_ITEMS: [Guid; 6] = [
    Guid::ITEM_FILE_PARAMETERS,
    Guid::ITEM_VIRTUAL_DISK_SIZE,
    Guid::ITEM_VIRTUAL_DISK_ID,
    Guid::ITEM_LOGICAL_SECTOR_SIZE,
    Guid::ITEM_PHYSICAL_SECTOR_SIZE,
    Guid::ITEM_PARENT_LOCATOR,
];
