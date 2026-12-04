//! Headers (MS-VHDX 2.2.2; vhdx.hdr.*). Every image here is hand-built from the layout of 2.2.2; the
//! specification has no structure example (section 3 is "None"), so no vector is a capture. The
//! CRC is computed with the plain checksum over a buffer whose checksum field is zero, not with the
//! crate's zeroed-field helper, so the builder does not share the parser's logic.

use vhdkit::crc32c::checksum;
use vhdkit::header::{
    CurrentHeader, HEADER_1_OFFSET, HEADER_2_OFFSET, HEADER_SIZE, Header, HeaderSlot, read_current,
    select_current,
};
use vhdkit::{Error, Guid, MIB};

struct Fields {
    sequence: u64,
    log_guid: Guid,
    log_version: u16,
    version: u16,
    log_length: u32,
    log_offset: u64,
}

impl Default for Fields {
    fn default() -> Self {
        Self {
            sequence: 1,
            log_guid: Guid::ZERO,
            log_version: 0,
            version: 1,
            log_length: 0,
            log_offset: 0,
        }
    }
}

/// Offsets: `Signature` 0, `Checksum` 4, `SequenceNumber` 8, `FileWriteGuid` 16, `DataWriteGuid` 32,
/// `LogGuid` 48, `LogVersion` 64, `Version` 66, `LogLength` 68, `LogOffset` 72, `Reserved` 80..4096.
fn build(f: &Fields) -> [u8; HEADER_SIZE] {
    let mut b = [0u8; HEADER_SIZE];
    b[0..4].copy_from_slice(b"head");
    b[8..16].copy_from_slice(&f.sequence.to_le_bytes());
    b[16..32].copy_from_slice(&[0x11; 16]);
    b[32..48].copy_from_slice(&[0x22; 16]);
    b[48..64].copy_from_slice(f.log_guid.as_bytes());
    b[64..66].copy_from_slice(&f.log_version.to_le_bytes());
    b[66..68].copy_from_slice(&f.version.to_le_bytes());
    b[68..72].copy_from_slice(&f.log_length.to_le_bytes());
    b[72..80].copy_from_slice(&f.log_offset.to_le_bytes());
    let crc = checksum(&b);
    b[4..8].copy_from_slice(&crc.to_le_bytes());
    b
}

fn image(h1: Option<&[u8; HEADER_SIZE]>, h2: Option<&[u8; HEADER_SIZE]>) -> Vec<u8> {
    let mut img = vec![0u8; usize::try_from(MIB).unwrap()];
    if let Some(h) = h1 {
        let at = usize::try_from(HEADER_1_OFFSET).unwrap();
        img[at..at + HEADER_SIZE].copy_from_slice(h);
    }
    if let Some(h) = h2 {
        let at = usize::try_from(HEADER_2_OFFSET).unwrap();
        img[at..at + HEADER_SIZE].copy_from_slice(h);
    }
    img
}

#[test]
fn fields_are_read_from_the_figure_offsets() {
    let f = Fields {
        sequence: 0x0102_0304_0506_0708,
        log_guid: Guid::REGION_BAT,
        log_version: 0,
        version: 1,
        log_length: 4 * 1024 * 1024,
        log_offset: 2 * MIB,
    };
    let h = Header::parse(&build(&f)).unwrap();
    assert_eq!(h.sequence_number, 0x0102_0304_0506_0708);
    assert_eq!(h.file_write_guid, Guid::from_bytes([0x11; 16]));
    assert_eq!(h.data_write_guid, Guid::from_bytes([0x22; 16]));
    assert_eq!(h.log_guid, Guid::REGION_BAT);
    assert_eq!((h.log_version, h.version), (0, 1));
    assert_eq!((u64::from(h.log_length), h.log_offset), (4 * MIB, 2 * MIB));
    assert!(h.check_supported().is_ok());
}

#[test]
fn bad_signature_or_checksum_makes_a_header_invalid() {
    let mut b = build(&Fields::default());
    b[0] = b'H';
    assert_eq!(Header::parse(&b), Err(Error::Invalid("header signature")));
    let mut b = build(&Fields::default());
    b[HEADER_SIZE - 1] ^= 1; // a reserved byte: covered by the checksum
    assert_eq!(Header::parse(&b), Err(Error::Invalid("header checksum")));
}

#[test]
fn higher_sequence_number_wins() {
    let a = build(&Fields {
        sequence: 7,
        ..Fields::default()
    });
    let b = build(&Fields {
        sequence: 8,
        ..Fields::default()
    });
    let img = image(Some(&a), Some(&b));
    let cur = read_current(&img[..]).unwrap();
    assert_eq!(cur.slot, HeaderSlot::Second);
    assert_eq!(cur.header.sequence_number, 8);
    let img = image(Some(&b), Some(&a));
    let cur = read_current(&img[..]).unwrap();
    assert_eq!(cur.slot, HeaderSlot::First);
    assert_eq!(cur.header.sequence_number, 8);
}

#[test]
fn single_valid_header_is_current() {
    let a = build(&Fields {
        sequence: 3,
        ..Fields::default()
    });
    // The other slot is zeros, then a corrupted copy of a header with a larger sequence number.
    let img = image(Some(&a), None);
    assert_eq!(read_current(&img[..]).unwrap().slot, HeaderSlot::First);
    let mut bad = build(&Fields {
        sequence: 99,
        ..Fields::default()
    });
    bad[100] ^= 0xFF;
    let img = image(Some(&bad), Some(&a));
    let cur: CurrentHeader = read_current(&img[..]).unwrap();
    assert_eq!(cur.slot, HeaderSlot::Second);
    assert_eq!(cur.header.sequence_number, 3);
}

#[test]
fn both_invalid_is_corrupt() {
    let img = image(None, None);
    assert_eq!(
        read_current(&img[..]),
        Err(Error::Corrupt("no current header"))
    );
    // A file too short to hold either slot is the same corruption, not a panic.
    assert_eq!(
        read_current(&[0u8; 10][..]),
        Err(Error::Corrupt("no current header"))
    );
    // Equal sequence numbers: neither is greater, so no header is current (this crate's reading).
    let a = build(&Fields {
        sequence: 5,
        ..Fields::default()
    });
    assert_eq!(
        select_current(Header::parse(&a), Header::parse(&a)),
        Err(Error::Corrupt("no current header"))
    );
}

#[test]
fn equal_sequence_numbers_have_no_current_header() {
    // Two valid headers with different contents but the same SequenceNumber: neither is greater,
    // so there is no current header and the image is corrupt (this crate's reading of 2.2.2).
    let a = build(&Fields {
        sequence: 5,
        ..Fields::default()
    });
    let mut b = build(&Fields {
        sequence: 5,
        ..Fields::default()
    });
    b[16..32].copy_from_slice(&[0x33; 16]);
    b[4..8].fill(0);
    let crc = checksum(&b);
    b[4..8].copy_from_slice(&crc.to_le_bytes());
    assert!(Header::parse(&a).is_ok() && Header::parse(&b).is_ok());
    for img in [image(Some(&a), Some(&b)), image(Some(&b), Some(&a))] {
        assert_eq!(
            read_current(&img[..]),
            Err(Error::Corrupt("no current header"))
        );
    }
}

#[test]
fn version_other_than_one_is_refused() {
    for v in [0u16, 2, 0xFFFF] {
        let h = Header::parse(&build(&Fields {
            version: v,
            ..Fields::default()
        }))
        .unwrap();
        assert_eq!(h.check_supported(), Err(Error::Unsupported("VHDX version")));
    }
}

#[test]
fn log_version_nonzero_refused_unless_no_log() {
    // No log (LogGuid zero): a non-zero LogVersion is tolerated.
    let h = Header::parse(&build(&Fields {
        log_version: 9,
        ..Fields::default()
    }))
    .unwrap();
    assert!(h.check_supported().is_ok());
    // A log (LogGuid non-zero): refused.
    let f = Fields {
        log_version: 9,
        log_guid: Guid::REGION_BAT,
        log_length: 1 << 20,
        log_offset: 2 * MIB,
        ..Fields::default()
    };
    let h = Header::parse(&build(&f)).unwrap();
    assert_eq!(h.check_supported(), Err(Error::Unsupported("log version")));
}

#[test]
fn log_extent_must_be_aligned_and_after_the_header_section() {
    let ok = |length, offset| {
        let f = Fields {
            log_length: length,
            log_offset: offset,
            ..Fields::default()
        };
        Header::parse(&build(&f)).unwrap().check_supported()
    };
    assert!(ok(1 << 20, 1 << 20).is_ok());
    assert!(ok(0, 0).is_ok());
    assert!(ok((1 << 20) + 4096, 2 << 20).is_err());
    assert!(ok(1 << 20, (2 << 20) + 4096).is_err());
    assert!(ok(1 << 20, 0).is_err());
    assert!(ok(1 << 20, u64::MAX - (1 << 20) + 1).is_err());
}
