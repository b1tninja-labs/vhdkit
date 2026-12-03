//! File type identifier (MS-VHDX 2.2.1; vhdx.id).

use vhdkit::header::{FILE_TYPE_SIGNATURE, FILE_TYPE_SIZE, FileTypeIdentifier};
use vhdkit::{ByteSource, Error};

fn identifier(creator: &str) -> [u8; FILE_TYPE_SIZE] {
    let mut b = [0u8; FILE_TYPE_SIZE];
    b[..8].copy_from_slice(&FILE_TYPE_SIGNATURE);
    for (i, unit) in creator.encode_utf16().enumerate() {
        b[8 + 2 * i..10 + 2 * i].copy_from_slice(&unit.to_le_bytes());
    }
    b
}

#[test]
fn signature_is_the_ascii_text_vhdxfile() {
    // 2.2.1 gives 0x7668647866696C65, "vhdxfile"; the text is stored in order.
    assert_eq!(
        FILE_TYPE_SIGNATURE,
        [0x76, 0x68, 0x64, 0x78, 0x66, 0x69, 0x6C, 0x65]
    );
}

#[test]
fn wrong_signature_is_rejected() {
    let mut b = identifier("tool");
    b[0] = b'V';
    assert_eq!(
        FileTypeIdentifier::parse(&b),
        Err(Error::Invalid("file type identifier signature"))
    );
    // Through a source: too short to hold the structure.
    let short = [0u8; 100];
    assert_eq!(FileTypeIdentifier::read(&short[..]), Err(Error::Truncated));
    assert_eq!(ByteSource::len(&short[..]), 100);
}

#[test]
fn creator_does_not_change_behaviour() {
    // The creator is diagnostic only: any content parses, including binary garbage and a missing NUL.
    let plain = FileTypeIdentifier::parse(&identifier("Microsoft Windows 10.0.19041.1")).unwrap();
    assert_eq!(plain.creator_lossy(), "Microsoft Windows 10.0.19041.1");
    let mut garbage = identifier("");
    garbage[8..].fill(0xFF);
    let g = FileTypeIdentifier::parse(&garbage).unwrap();
    assert_ne!(g.creator_lossy(), "");
    let empty = FileTypeIdentifier::parse(&identifier("")).unwrap();
    assert_eq!(empty.creator_lossy(), "");
}
