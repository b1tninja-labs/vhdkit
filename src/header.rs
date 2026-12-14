//! The header section: the file type identifier and the two headers (sections 2.2, 2.2.1, 2.2.2).
//!
//! The header section is the first 1 MB of the file and holds five 64 KB items (2.2): the file type
//! identifier at offset 0, header 1 at 64 KB, header 2 at 128 KB, region table 1 at 192 KB and region
//! table 2 at 256 KB (Figure 3 and 2.2.3). Only the first 4 KB of each header slot is the header; the
//! rest is reserved (2.2.2).
//!
//! Field offsets within the structures are the row positions of the layout figures of 2.2.1 and 2.2.2,
//! confirmed against the structure sizes the text states; see `docs/sources.md`.

use alloc::string::String;

use crate::crc32c::checksum_with_zeroed_field;
use crate::source::read_array;
use crate::{ByteSource, Error, Guid, KIB, MIB};

/// File offset of the file type identifier (2.2.1).
pub const FILE_TYPE_OFFSET: u64 = 0;

/// Size of the file type identifier structure: an 8-byte signature and a 512-byte creator (2.2.1).
pub const FILE_TYPE_SIZE: usize = 520;

/// The signature of the file type identifier: the UTF-8 text `vhdxfile` (2.2.1).
pub const FILE_TYPE_SIGNATURE: [u8; 8] = *b"vhdxfile";

/// File offset of header 1 (2.2.2).
pub const HEADER_1_OFFSET: u64 = 64 * KIB;

/// File offset of header 2 (2.2.2).
pub const HEADER_2_OFFSET: u64 = 128 * KIB;

/// Size of a header: 4 KB (2.2.2).
pub const HEADER_SIZE: usize = 4096;

/// The signature of a header: the UTF-8 text `head` (2.2.2).
pub const HEADER_SIGNATURE: [u8; 4] = *b"head";

/// The only `Version` value this specification defines (1.6, 2.2.2).
pub const SUPPORTED_VERSION: u16 = 1;

/// The only `LogVersion` value defined (2.2.2).
pub const SUPPORTED_LOG_VERSION: u16 = 0;

/// Byte offset of the `Checksum` field within a header (2.2.2).
const HEADER_CHECKSUM_OFFSET: usize = 4;

/// The file type identifier (2.2.1).
///
/// The creator string is for diagnostics only: nothing in this crate reads it to decide behaviour
/// (2.2.1 says an implementation must not).
#[derive(Clone, PartialEq, Eq)]
pub struct FileTypeIdentifier {
    creator: [u8; 512],
}

impl FileTypeIdentifier {
    /// Decode the 520 bytes at offset 0.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the signature is not `vhdxfile` (2.2.1: the implementation must
    /// validate it).
    pub fn parse(bytes: &[u8; FILE_TYPE_SIZE]) -> Result<Self, Error> {
        if bytes[..8] != FILE_TYPE_SIGNATURE {
            return Err(Error::Invalid("file type identifier signature"));
        }
        let mut creator = [0u8; 512];
        creator.copy_from_slice(&bytes[8..]);
        Ok(Self { creator })
    }

    /// Read and decode the identifier from a source.
    ///
    /// # Errors
    ///
    /// [`Error::Truncated`] when the source is shorter than 520 bytes, else as [`parse`](Self::parse).
    pub fn read<S: ByteSource + ?Sized>(source: &S) -> Result<Self, Error> {
        Self::parse(&read_array::<FILE_TYPE_SIZE, S>(source, FILE_TYPE_OFFSET)?)
    }

    /// The creator field decoded as UTF-16LE, up to the first NUL, with unpaired surrogates replaced.
    /// Diagnostic only.
    #[must_use]
    pub fn creator_lossy(&self) -> String {
        let units = self
            .creator
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0);
        char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    }
}

impl core::fmt::Debug for FileTypeIdentifier {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FileTypeIdentifier")
            .field("creator", &self.creator_lossy())
            .finish()
    }
}

/// A header whose signature and checksum validated (2.2.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The stored checksum (already verified).
    pub checksum: u32,
    /// The header's sequence number; the larger of two valid headers is current.
    pub sequence_number: u64,
    /// Identifies the file's contents.
    pub file_write_guid: Guid,
    /// Identifies the user-visible data; a differencing child records its parent's value.
    pub data_write_guid: Guid,
    /// The identifier log entries must carry; zero means there is no log to replay.
    pub log_guid: Guid,
    /// The log format version; must be 0 unless `log_guid` is zero.
    pub log_version: u16,
    /// The format version; must be 1.
    pub version: u16,
    /// Size of the log in bytes; a multiple of 1 MB.
    pub log_length: u32,
    /// File offset of the log; a multiple of 1 MB.
    pub log_offset: u64,
}

impl Header {
    /// Decode and validate one 4 KB header: signature `head` and the CRC-32C over the whole 4 KB with
    /// the checksum field taken as zero (2.2.2). Reserved bytes are ignored but covered by the CRC.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the signature or the checksum is wrong.
    pub fn parse(bytes: &[u8; HEADER_SIZE]) -> Result<Self, Error> {
        if bytes[..4] != HEADER_SIGNATURE {
            return Err(Error::Invalid("header signature"));
        }
        let stored = le_u32(bytes, HEADER_CHECKSUM_OFFSET);
        if stored != checksum_with_zeroed_field(bytes, HEADER_CHECKSUM_OFFSET) {
            return Err(Error::Invalid("header checksum"));
        }
        Ok(Self {
            checksum: stored,
            sequence_number: le_u64(bytes, 8),
            file_write_guid: guid_at(bytes, 16),
            data_write_guid: guid_at(bytes, 32),
            log_guid: guid_at(bytes, 48),
            log_version: le_u16(bytes, 64),
            version: le_u16(bytes, 66),
            log_length: le_u32(bytes, 68),
            log_offset: le_u64(bytes, 72),
        })
    }

    /// Check the fields that decide whether this crate may process the file at all.
    ///
    /// * `Version` must be 1; otherwise the file must not be processed with this specification (2.2.2).
    /// * `LogVersion` must be 0 unless `LogGuid` is zero, in which case there is no log (2.2.2).
    /// * `LogLength` and `LogOffset` must be multiples of 1 MB (2.2.2).
    /// * A non-empty log must start after the header section, which is the first 1 MB (2.1, 2.2) and
    ///   must not overlap it ("MUST NOT overlap any other structures", 2.2.2), and its end must not
    ///   overflow.
    /// * A non-zero `LogGuid` with a zero `LogLength` names a log that is not there: there is no
    ///   sequence to replay, so the file must not be opened (2.2.2, 2.3.3).
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a version this crate does not process, [`Error::Invalid`] for a
    /// misaligned or overlapping log, [`Error::Corrupt`] for a `LogGuid` without a log.
    pub fn check_supported(&self) -> Result<(), Error> {
        if self.version != SUPPORTED_VERSION {
            return Err(Error::Unsupported("VHDX version"));
        }
        if self.log_version != SUPPORTED_LOG_VERSION && !self.log_guid.is_zero() {
            return Err(Error::Unsupported("log version"));
        }
        if u64::from(self.log_length) % MIB != 0 || self.log_offset % MIB != 0 {
            return Err(Error::Invalid("log offset or length alignment"));
        }
        if self.log_length == 0 && !self.log_guid.is_zero() {
            return Err(Error::Corrupt("no valid log sequence"));
        }
        if self.log_length != 0 {
            if self.log_offset < MIB {
                return Err(Error::Invalid("log overlaps the header section"));
            }
            if self
                .log_offset
                .checked_add(u64::from(self.log_length))
                .is_none()
            {
                return Err(Error::Invalid("log extent"));
            }
        }
        Ok(())
    }
}

/// Which of the two header slots a header came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderSlot {
    /// Header 1, at 64 KB.
    First,
    /// Header 2, at 128 KB.
    Second,
}

/// The current header and where it was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurrentHeader {
    /// The slot the header was read from.
    pub slot: HeaderSlot,
    /// The header.
    pub header: Header,
}

/// Choose the current header from the two slots (2.2.2).
///
/// A header is valid if its signature and checksum validate; it is current if it is the only valid
/// header or its sequence number is greater than the other's. Only the current header may be used.
/// Two valid headers with equal sequence numbers leave neither greater, so there is no current
/// header; that reading of the text is this crate's and is reported as corruption.
///
/// # Errors
///
/// [`Error::Corrupt`] when there is no current header.
pub fn select_current(
    first: Result<Header, Error>,
    second: Result<Header, Error>,
) -> Result<CurrentHeader, Error> {
    match (first, second) {
        (Ok(h), Err(_)) => Ok(CurrentHeader {
            slot: HeaderSlot::First,
            header: h,
        }),
        (Err(_), Ok(h)) => Ok(CurrentHeader {
            slot: HeaderSlot::Second,
            header: h,
        }),
        (Ok(a), Ok(b)) if a.sequence_number > b.sequence_number => Ok(CurrentHeader {
            slot: HeaderSlot::First,
            header: a,
        }),
        (Ok(a), Ok(b)) if b.sequence_number > a.sequence_number => Ok(CurrentHeader {
            slot: HeaderSlot::Second,
            header: b,
        }),
        _ => Err(Error::Corrupt("no current header")),
    }
}

/// Read both header slots from a source and choose the current one. A slot past the end of a short
/// file counts as invalid, like a bad checksum. A slot the source holds but cannot deliver does
/// not: it may be the current one, and taking the other would read the file as it was before the
/// last header update (possibly without its log).
///
/// # Errors
///
/// [`Error::Corrupt`] when no current header exists; [`Error::Source`] or [`Error::Limit`] when the
/// source reports one for either slot.
pub fn read_current<S: ByteSource + ?Sized>(source: &S) -> Result<CurrentHeader, Error> {
    let load =
        |offset| read_array::<HEADER_SIZE, S>(source, offset).and_then(|b| Header::parse(&b));
    let (first, second) = (load(HEADER_1_OFFSET), load(HEADER_2_OFFSET));
    for slot in [first, second] {
        if let Err(e @ (Error::Source | Error::Limit(_))) = slot {
            return Err(e);
        }
    }
    select_current(first, second)
}

fn le_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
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
