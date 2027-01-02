//! Encoding of log entries (2.3.1 to 2.3.1.4): the writer's side of [`crate::log`], whose field
//! positions these are (`docs/sources.md`, R6).

use alloc::vec::Vec;

use crate::Error;
use crate::crc32c;
use crate::guid::Guid;
use crate::log::{
    DATA_DESCRIPTOR_SIGNATURE, DATA_SECTOR_SIGNATURE, DESCRIPTOR_SIZE, ENTRY_HEADER_SIZE,
    ENTRY_SIGNATURE, SECTOR_SIZE, ZERO_DESCRIPTOR_SIGNATURE,
};

const SECTOR: u64 = SECTOR_SIZE as u64;

/// The most sectors one entry holds, whatever the log's size (ours): 4 MB, well inside what this
/// crate's replay accepts by default.
pub(crate) const MAX_ENTRY_SECTORS: u64 = 1024;

/// One update to be made through the log.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Change<'a> {
    /// Replace the 4 KB at `offset`.
    Sector {
        offset: u64,
        bytes: &'a [u8; SECTOR_SIZE],
    },
    /// Zero `len` bytes at `offset`.
    // No metadata change of this version needs it; the block writer may.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests build one yet"))]
    Zero { offset: u64, len: u64 },
}

impl Change<'_> {
    pub(crate) const fn offset(&self) -> u64 {
        match *self {
            Self::Sector { offset, .. } | Self::Zero { offset, .. } => offset,
        }
    }

    pub(crate) const fn len(&self) -> u64 {
        match *self {
            Self::Sector { .. } => SECTOR,
            Self::Zero { len, .. } => len,
        }
    }
}

/// The sectors of an entry with `descriptors` descriptors of which `data` are data descriptors: the
/// header and up to 126 descriptors in the first sector, 128 in each later one (2.3.1).
pub(crate) const fn entry_sectors(descriptors: u64, data: u64) -> u64 {
    (ENTRY_HEADER_SIZE as u64 + descriptors * DESCRIPTOR_SIZE as u64).div_ceil(SECTOR) + data
}

/// The largest entry, in sectors, for a log of `log_length` bytes: half of it, so that an entry and
/// the one before it never overlap (`docs/writer-plan.md`).
pub(crate) fn max_entry_sectors(log_length: u64) -> u64 {
    (log_length / 2 / SECTOR).min(MAX_ENTRY_SECTORS)
}

/// The fields of an entry header that are not derived from the changes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EntryFields {
    pub(crate) log_guid: Guid,
    pub(crate) sequence: u64,
    /// Position of the tail entry in the log; ours is always the entry itself.
    pub(crate) tail: u32,
    pub(crate) flushed_file_offset: u64,
    pub(crate) last_file_offset: u64,
}

/// Build one entry. `changes` may be empty (2.3.1.1, "The value can be zero").
pub(crate) fn encode_entry(changes: &[Change<'_>], fields: &EntryFields) -> Result<Vec<u8>, Error> {
    let data = changes
        .iter()
        .filter(|c| matches!(c, Change::Sector { .. }))
        .count();
    let sectors = entry_sectors(changes.len() as u64, data as u64);
    if sectors > MAX_ENTRY_SECTORS {
        return Err(Error::Limit("log entry"));
    }
    // At most 1,024 sectors of 4 KB.
    let sectors = usize::try_from(sectors).map_err(|_| Error::Limit("log entry"))?;
    let mut out = alloc::vec![0u8; sectors * SECTOR_SIZE];
    let mut next_data = (sectors - data) * SECTOR_SIZE;
    for (i, change) in changes.iter().enumerate() {
        // The descriptors follow the header without a gap: a sector boundary falls between two
        // of them (64 + 126 * 32 = 4096).
        let at = ENTRY_HEADER_SIZE + i * DESCRIPTOR_SIZE;
        let d = &mut out[at..at + DESCRIPTOR_SIZE];
        d[16..24].copy_from_slice(&change.offset().to_le_bytes());
        d[24..32].copy_from_slice(&fields.sequence.to_le_bytes());
        match *change {
            Change::Zero { len, .. } => {
                d[..4].copy_from_slice(&ZERO_DESCRIPTOR_SIGNATURE);
                d[8..16].copy_from_slice(&len.to_le_bytes());
            }
            Change::Sector { bytes, .. } => {
                d[..4].copy_from_slice(&DATA_DESCRIPTOR_SIGNATURE);
                d[4..8].copy_from_slice(&bytes[SECTOR_SIZE - 4..]);
                d[8..16].copy_from_slice(&bytes[..8]);
                let s = &mut out[next_data..next_data + SECTOR_SIZE];
                s[..4].copy_from_slice(&DATA_SECTOR_SIGNATURE);
                // The sequence number, high half at the start and low half at the end.
                let seq = fields.sequence.to_le_bytes();
                s[4..8].copy_from_slice(&seq[4..]);
                s[8..SECTOR_SIZE - 4].copy_from_slice(&bytes[8..SECTOR_SIZE - 4]);
                s[SECTOR_SIZE - 4..].copy_from_slice(&seq[..4]);
                next_data += SECTOR_SIZE;
            }
        }
    }
    let length = u32::try_from(out.len()).map_err(|_| Error::Limit("log entry"))?;
    let count = u32::try_from(changes.len()).map_err(|_| Error::Limit("log entry"))?;
    out[..4].copy_from_slice(&ENTRY_SIGNATURE);
    out[8..12].copy_from_slice(&length.to_le_bytes());
    out[12..16].copy_from_slice(&fields.tail.to_le_bytes());
    out[16..24].copy_from_slice(&fields.sequence.to_le_bytes());
    out[24..28].copy_from_slice(&count.to_le_bytes());
    out[32..48].copy_from_slice(fields.log_guid.as_bytes());
    out[48..56].copy_from_slice(&fields.flushed_file_offset.to_le_bytes());
    out[56..64].copy_from_slice(&fields.last_file_offset.to_le_bytes());
    let crc = crc32c::checksum(&out);
    out[4..8].copy_from_slice(&crc.to_le_bytes());
    Ok(out)
}
