//! The log (sections 2.3 to 2.3.3).
//!
//! The log is a ring buffer of entries, each a sequence of 4 KB sectors. Layouts confirmed so far:
//! the 64-byte entry header (`Signature` 4 at 0, `Checksum` 4 at 4, `EntryLength` 4 at 8, `Tail` 4 at
//! 12, `SequenceNumber` 8 at 16, `DescriptorCount` 4 at 24, `Reserved` 4 at 28, `LogGuid` 16 at 32,
//! `FlushedFileOffset` 8 at 48, `LastFileOffset` 8 at 56), the 32-byte zero descriptor and data
//! descriptor, and the 4 KB data sector. Only the constants are coded; the replay (in memory only,
//! on request, never written) is open (`ROADMAP.md` rows `vhdx.log.*`, milestone M3).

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
