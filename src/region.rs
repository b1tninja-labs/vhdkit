//! The region table (sections 2.2.3, 2.2.3.1, 2.2.3.2).
//!
//! Two copies of the 64 KB table sit at 192 KB and 256 KB. Each has a 16-byte header followed by
//! 32-byte entries: header `Signature` (4 bytes at 0), `Checksum` (4 at 4), `EntryCount` (4 at 8),
//! `Reserved` (4 at 12); entry `Guid` (16 at 0), `FileOffset` (8 at 16), `Length` (4 at 24),
//! `Required` (4 at 28). Only the constants are coded so far; parsing and the checks of the rows
//! `vhdx.region.*` are open (`ROADMAP.md`).

use crate::KIB;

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
