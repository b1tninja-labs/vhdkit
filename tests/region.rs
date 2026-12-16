//! Region table (MS-VHDX 2.2.3 to 2.2.3.2; rows vhdx.region.table and vhdx.region.required).
//!
//! Every table here is hand-built from the layouts in `docs/sources.md` (R6, R8); the specification
//! has no structure example (section 3 is "None"), so no vector is a capture from a real image. The
//! checksum is computed with the plain `checksum` over a buffer whose checksum field is zero, not
//! with the crate's zeroed-field helper, so the builder does not share the parser's logic.

// The table is a 64 KB array by the crate's API (`parse(&[u8; 65536])`); the tests build it on the stack.
#![allow(clippy::large_stack_arrays)]

mod common;

use vhdkit::crc32c::checksum;
use vhdkit::region::{
    ENTRY_SIZE, HEADER_SIZE, Region, RegionTable, Regions, TABLE_1_OFFSET, TABLE_2_OFFSET,
    TABLE_SIZE, TableSlot, read,
};
use vhdkit::{Error, Guid, MIB};

/// (guid, file offset, length, required)
type Entry = (Guid, u64, u32, u32);

const MB: u32 = 1024 * 1024;

fn unknown(n: u8) -> Guid {
    Guid::from_bytes([n; 16])
}

/// Offsets: header `Signature` 0, `Checksum` 4, `EntryCount` 8, `Reserved` 12; entry `Guid` 0,
/// `FileOffset` 16, `Length` 24, `Required` 28.
fn build_with(count: u32, entries: &[Entry]) -> [u8; TABLE_SIZE] {
    let mut b = [0u8; TABLE_SIZE];
    b[0..4].copy_from_slice(b"regi");
    b[8..12].copy_from_slice(&count.to_le_bytes());
    for (i, (g, off, len, req)) in entries.iter().enumerate() {
        let at = HEADER_SIZE + i * ENTRY_SIZE;
        b[at..at + 16].copy_from_slice(g.as_bytes());
        b[at + 16..at + 24].copy_from_slice(&off.to_le_bytes());
        b[at + 24..at + 28].copy_from_slice(&len.to_le_bytes());
        b[at + 28..at + 32].copy_from_slice(&req.to_le_bytes());
    }
    let crc = checksum(&b);
    b[4..8].copy_from_slice(&crc.to_le_bytes());
    b
}

fn build(entries: &[Entry]) -> [u8; TABLE_SIZE] {
    build_with(u32::try_from(entries.len()).unwrap(), entries)
}

fn good() -> Vec<Entry> {
    vec![
        (Guid::REGION_BAT, 2 * u64::from(MB), 2 * MB, 1),
        (Guid::REGION_METADATA, 4 * u64::from(MB), MB, 1),
    ]
}

fn image(t1: Option<&[u8; TABLE_SIZE]>, t2: Option<&[u8; TABLE_SIZE]>) -> Vec<u8> {
    let mut img = vec![0u8; usize::try_from(MIB).unwrap()];
    for (t, at) in [(t1, TABLE_1_OFFSET), (t2, TABLE_2_OFFSET)] {
        if let Some(t) = t {
            let at = usize::try_from(at).unwrap();
            img[at..at + TABLE_SIZE].copy_from_slice(t);
        }
    }
    img
}

#[test]
fn valid_table_round_trips() {
    let t = RegionTable::parse(&build(&good())).unwrap();
    assert_eq!(t.entries.len(), 2);
    assert_eq!(t.entries[0].guid, Guid::REGION_BAT);
    assert_eq!(t.entries[0].file_offset, 2 * MIB);
    assert_eq!(t.entries[0].length, 2 * MB);
    assert!(t.entries[0].is_required());
    assert_eq!(t.entries[1].guid, Guid::REGION_METADATA);
    assert_eq!(t.entries[1].file_offset, 4 * MIB);
    assert_eq!(t.entries[1].end(), 5 * MIB);
    let r = t.resolve(None).unwrap();
    assert_eq!(
        r,
        Regions {
            bat: Region {
                offset: 2 * MIB,
                length: 2 * MIB
            },
            metadata: Region {
                offset: 4 * MIB,
                length: MIB
            },
        }
    );
}

#[test]
fn bad_signature_or_checksum_is_invalid() {
    let mut b = build(&good());
    b[0] = b'R';
    assert_eq!(
        RegionTable::parse(&b),
        Err(Error::Invalid("region table signature"))
    );
    let mut b = build(&good());
    b[TABLE_SIZE - 1] ^= 1; // unused tail: covered by the checksum
    assert_eq!(
        RegionTable::parse(&b),
        Err(Error::Invalid("region table checksum"))
    );
}

#[test]
fn entry_count_over_2047_rejected() {
    // A valid checksum, so only the count can be what fails.
    let b = build_with(2048, &[]);
    assert_eq!(
        RegionTable::parse(&b),
        Err(Error::Limit("region table entries"))
    );
    let b = build_with(u32::MAX, &[]);
    assert!(RegionTable::parse(&b).is_err());
    // 2,047 is the largest legal count and fits the table.
    let many: Vec<Entry> = (0..2047u32)
        .map(|i| {
            let mut g = [0u8; 16];
            g[..4].copy_from_slice(&(i + 1).to_le_bytes());
            (
                Guid::from_bytes(g),
                (u64::from(i) + 1) * u64::from(MB),
                MB,
                0,
            )
        })
        .collect();
    assert_eq!(
        RegionTable::parse(&build(&many)).unwrap().entries.len(),
        2047
    );
}

#[test]
fn unaligned_or_low_offset_rejected() {
    let bad_offsets = [0u64, u64::from(MB) - 1, 2 * u64::from(MB) + 4096];
    for off in bad_offsets {
        let b = build(&[(Guid::REGION_BAT, off, MB, 1)]);
        assert_eq!(
            RegionTable::parse(&b),
            Err(Error::Invalid("region offset")),
            "offset {off}"
        );
    }
    // An unaligned length (zero is a multiple of 1 MB and is accepted by `parse`; see
    // `zero_length_optional_unknown_region_is_accepted`).
    let b = build(&[(Guid::REGION_BAT, 2 * u64::from(MB), MB + 1, 1)]);
    assert_eq!(RegionTable::parse(&b), Err(Error::Invalid("region length")));
    // offset + length overflowing 64 bits (offset is a multiple of 1 MB).
    let b = build(&[(Guid::REGION_BAT, u64::MAX - (u64::from(MB) - 1), MB, 1)]);
    assert_eq!(RegionTable::parse(&b), Err(Error::Invalid("region extent")));
}

#[test]
fn duplicate_guid_rejected() {
    let b = build(&[
        (Guid::REGION_BAT, 2 * u64::from(MB), MB, 1),
        (Guid::REGION_BAT, 4 * u64::from(MB), MB, 1),
    ]);
    assert_eq!(
        RegionTable::parse(&b),
        Err(Error::Invalid("duplicate region guid"))
    );
}

#[test]
fn unknown_required_region_refuses_open() {
    let mut e = good();
    e.push((unknown(9), 8 * u64::from(MB), MB, 1));
    let t = RegionTable::parse(&build(&e)).unwrap();
    assert_eq!(t.resolve(None), Err(Error::Unsupported("required region")));
}

#[test]
fn unknown_optional_region_is_skipped() {
    let mut e = good();
    e.push((unknown(9), 8 * u64::from(MB), MB, 0));
    let t = RegionTable::parse(&build(&e)).unwrap();
    assert_eq!(t.entries.len(), 3);
    assert!(t.resolve(None).is_ok());
}

#[test]
fn overlapping_regions_rejected() {
    // BAT 2..4 MB, metadata 3..4 MB.
    let e = vec![
        (Guid::REGION_BAT, 2 * u64::from(MB), 2 * MB, 1),
        (Guid::REGION_METADATA, 3 * u64::from(MB), MB, 1),
    ];
    let t = RegionTable::parse(&build(&e)).unwrap();
    assert_eq!(t.resolve(None), Err(Error::Invalid("regions overlap")));
    // An unknown optional region overlapping a known one counts too.
    let mut e = good();
    e.push((unknown(9), 2 * u64::from(MB), MB, 0));
    let t = RegionTable::parse(&build(&e)).unwrap();
    assert_eq!(t.resolve(None), Err(Error::Invalid("regions overlap")));
    // Adjacent regions do not overlap (good() has BAT ending where nothing starts; add one at 4 MB end).
    let e = vec![
        (Guid::REGION_BAT, 2 * u64::from(MB), 2 * MB, 1),
        (Guid::REGION_METADATA, 4 * u64::from(MB), MB, 1),
    ];
    assert!(
        RegionTable::parse(&build(&e))
            .unwrap()
            .resolve(None)
            .is_ok()
    );
}

#[test]
fn region_overlapping_the_log_rejected() {
    let t = RegionTable::parse(&build(&good())).unwrap();
    // Log 4..6 MB overlaps the metadata region at 4..5 MB.
    assert_eq!(
        t.resolve(Some((4 * MIB, 2 * MIB))),
        Err(Error::Invalid("region overlaps the log"))
    );
    // Log 6..8 MB is clear; an empty log overlaps nothing.
    assert!(t.resolve(Some((6 * MIB, 2 * MIB))).is_ok());
    assert!(t.resolve(Some((4 * MIB, 0))).is_ok());
}

#[test]
fn missing_known_region_is_corrupt() {
    let no_bat =
        RegionTable::parse(&build(&[(Guid::REGION_METADATA, 4 * u64::from(MB), MB, 1)])).unwrap();
    assert_eq!(no_bat.resolve(None), Err(Error::Corrupt("no BAT region")));
    let no_meta =
        RegionTable::parse(&build(&[(Guid::REGION_BAT, 2 * u64::from(MB), MB, 1)])).unwrap();
    assert_eq!(
        no_meta.resolve(None),
        Err(Error::Corrupt("no metadata region"))
    );
}

#[test]
fn first_valid_copy_is_used() {
    let a = build(&good());
    let img = image(Some(&a), Some(&a));
    let r = read(&img[..]).unwrap();
    assert_eq!(r.slot, TableSlot::First);
    assert!(r.other_valid && r.copies_agree);

    // Both valid but different: the first wins and the disagreement is reported.
    let other = build(&good()[..1]);
    let img = image(Some(&a), Some(&other));
    let r = read(&img[..]).unwrap();
    assert_eq!(r.slot, TableSlot::First);
    assert_eq!(r.table.entries.len(), 2);
    assert!(r.other_valid && !r.copies_agree);
}

#[test]
fn second_copy_used_when_first_is_bad() {
    let a = build(&good());
    let mut bad = a;
    bad[100] ^= 1;
    let img = image(Some(&bad), Some(&a));
    let r = read(&img[..]).unwrap();
    assert_eq!(r.slot, TableSlot::Second);
    assert!(!r.other_valid);
    assert_eq!(r.table.entries.len(), 2);
    // And the first used when only the second is bad.
    let img = image(Some(&a), Some(&bad));
    let r = read(&img[..]).unwrap();
    assert_eq!(r.slot, TableSlot::First);
    assert!(!r.other_valid && !r.copies_agree);
}

/// The tests above place the tables with the crate's own constants; this one places them at the
/// literal offsets of 2.2 (192 KB and 256 KB), so a constant that drifted would not follow the
/// test along.
#[test]
fn the_tables_are_at_192_kb_and_256_kb() {
    assert_eq!(TABLE_1_OFFSET, 192 * 1024);
    assert_eq!(TABLE_2_OFFSET, 256 * 1024);
    let a = build(&good());
    let mut only_second = vec![0u8; usize::try_from(MIB).unwrap()];
    only_second[262_144..262_144 + TABLE_SIZE].copy_from_slice(&a);
    let r = read(&only_second[..]).unwrap();
    assert_eq!(r.slot, TableSlot::Second);
    let mut only_first = vec![0u8; usize::try_from(MIB).unwrap()];
    only_first[196_608..196_608 + TABLE_SIZE].copy_from_slice(&a);
    let r = read(&only_first[..]).unwrap();
    assert_eq!(r.slot, TableSlot::First);
    assert!(!r.other_valid);
}

#[test]
fn entry_count_over_2047_in_both_copies_is_corrupt_not_a_limit() {
    // 2.2.3.1: EntryCount "MUST be less than or equal to 2,047", so a larger count is an invalid
    // table, and a file whose two copies are both invalid has no valid region table (exit 2 in the
    // CLI), not a resource limit. `parse` still names the check as `Limit`; `read` reports Corrupt.
    let over = build_with(2048, &[]);
    let img = image(Some(&over), Some(&over));
    assert_eq!(read(&img[..]), Err(Error::Corrupt("no valid region table")));
}

#[test]
fn both_bad_or_missing_is_corrupt() {
    let a = build(&good());
    let mut bad = a;
    bad[100] ^= 1;
    let img = image(Some(&bad), Some(&bad));
    assert_eq!(read(&img[..]), Err(Error::Corrupt("no valid region table")));
    let img = image(None, None);
    assert!(read(&img[..]).is_err());
    // A source too short to hold the second copy: the first still serves.
    let short = image(Some(&a), None);
    let r = read(&short[..usize::try_from(TABLE_1_OFFSET).unwrap() + TABLE_SIZE]).unwrap();
    assert_eq!(r.slot, TableSlot::First);
    assert!(!r.other_valid);
}

#[test]
fn zero_length_optional_unknown_region_is_accepted() {
    // 2.2.3.2: Length "MUST be a multiple of 1 MB" and nothing says non-zero; 0 satisfies it.
    // The entry is an unknown GUID with Required = 0, at a valid offset, in both table copies.
    let mut e = good();
    e.push((unknown(9), 8 * u64::from(MB), 0, 0));
    let t = RegionTable::parse(&build(&e)).unwrap();
    assert_eq!(t.entries.len(), 3);
    assert!(t.resolve(None).is_ok());
    // An empty region inside another region overlaps nothing.
    let mut e = good();
    e.push((unknown(9), 3 * u64::from(MB), 0, 0));
    assert!(
        RegionTable::parse(&build(&e))
            .unwrap()
            .resolve(None)
            .is_ok()
    );
    // And a whole image opens with it in both copies.
    let b = common::ImageBuilder::new(4 * common::MB, MB, 512);
    let mut img = b.build();
    for at in [TABLE_1_OFFSET, TABLE_2_OFFSET] {
        let at = usize::try_from(at).unwrap();
        let t = &mut img[at..at + TABLE_SIZE];
        t[8..12].copy_from_slice(&3u32.to_le_bytes());
        let e = HEADER_SIZE + 2 * ENTRY_SIZE;
        t[e..e + 16].copy_from_slice(unknown(9).as_bytes());
        t[e + 16..e + 24].copy_from_slice(&(100 * u64::from(MB)).to_le_bytes());
        t[e + 24..e + 32].fill(0); // Length 0, Required 0
        t[4..8].fill(0);
        let crc = checksum(t);
        t[4..8].copy_from_slice(&crc.to_le_bytes());
    }
    let image = vhdkit::disk::Image::open(&img[..], &vhdkit::disk::OpenOptions::new());
    assert!(image.is_ok(), "{:?}", image.err());
}

#[test]
fn zero_length_known_or_required_region_is_refused() {
    // A known region (BAT or metadata) cannot be empty.
    for (bat_len, meta_len) in [(0, MB), (2 * MB, 0)] {
        let e = vec![
            (Guid::REGION_BAT, 2 * u64::from(MB), bat_len, 1),
            (Guid::REGION_METADATA, 4 * u64::from(MB), meta_len, 1),
        ];
        let t = RegionTable::parse(&build(&e)).unwrap();
        assert_eq!(t.resolve(None), Err(Error::Invalid("region length")));
    }
    // An unknown region with Required = 1 stays unsupported, whatever its length.
    let mut e = good();
    e.push((unknown(9), 8 * u64::from(MB), 0, 1));
    let t = RegionTable::parse(&build(&e)).unwrap();
    assert_eq!(t.resolve(None), Err(Error::Unsupported("required region")));
}
