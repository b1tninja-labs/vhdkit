//! CRC-32C (MS-VHDX section 2; vhdx.crc). The vectors are the examples of RFC 7143 Appendix A.4
//! (the same examples are in RFC 3720 Appendix B.4, which RFC 7143 obsoletes). The RFC lists the
//! CRC as the bytes of the digest word, which is the little-endian encoding of the value the
//! reflected algorithm returns.

use vhdkit::crc32c::{Crc32c, checksum, checksum_with_zeroed_field};

fn digest(bytes: [u8; 4]) -> u32 {
    u32::from_le_bytes(bytes)
}

#[test]
fn rfc7143_a4_vectors() {
    // 32 bytes of zeroes: aa 36 91 8a.
    assert_eq!(checksum(&[0u8; 32]), digest([0xaa, 0x36, 0x91, 0x8a]));
    // 32 bytes of ones: 43 ab a8 62.
    assert_eq!(checksum(&[0xffu8; 32]), digest([0x43, 0xab, 0xa8, 0x62]));
    // 32 bytes incrementing 00..1f: 4e 79 dd 46.
    let up: Vec<u8> = (0u8..32).collect();
    assert_eq!(checksum(&up), digest([0x4e, 0x79, 0xdd, 0x46]));
    // 32 bytes decrementing 1f..00: 5c db 3f 11.
    let down: Vec<u8> = (0u8..32).rev().collect();
    assert_eq!(checksum(&down), digest([0x5c, 0xdb, 0x3f, 0x11]));
    // The iSCSI SCSI Read (10) command PDU, 48 bytes: 56 3a 96 d9.
    let pdu = [
        0x01, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x14, 0x00, 0x00,
        0x00, 0x18, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00,
    ];
    assert_eq!(checksum(&pdu), digest([0x56, 0x3a, 0x96, 0xd9]));
}

#[test]
fn incremental_equals_one_shot() {
    let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    let mut crc = Crc32c::new();
    for chunk in data.chunks(7) {
        crc.update(chunk);
    }
    assert_eq!(crc.finish(), checksum(&data));
}

#[test]
fn checksum_field_is_zeroed_during_computation() {
    // A 16-byte structure whose Checksum field (offset 4) holds garbage.
    let mut dirty = [0u8; 16];
    for (i, b) in dirty.iter_mut().enumerate() {
        *b = u8::try_from(i).unwrap() + 1;
    }
    let mut clean = dirty;
    clean[4..8].fill(0);
    assert_eq!(checksum_with_zeroed_field(&dirty, 4), checksum(&clean));
    assert_ne!(checksum_with_zeroed_field(&dirty, 4), checksum(&dirty));
    // The input is not modified.
    assert_eq!(&dirty[4..8], &[5, 6, 7, 8]);
}

#[test]
fn crc32c_state_compares() {
    let mut a = Crc32c::new();
    let mut b = Crc32c::new();
    assert_eq!(a, b);
    a.update(b"x");
    assert_ne!(a, b);
    b.update(b"x");
    assert_eq!(a, b);
}
