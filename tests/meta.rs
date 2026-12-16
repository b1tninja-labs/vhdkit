//! Metadata table and required items (MS-VHDX 2.6.1 to 2.6.2; rows vhdx.meta.table and
//! vhdx.meta.required). Every region here is hand-built from the layouts in `docs/sources.md` (R6
//! offsets, R8 GUIDs, R11 flag bits); the specification has no structure example (section 3 is
//! "None"), so no vector is a capture from a real image. File Parameters and the size bounds are
//! tested in `tests/params.rs`.

#![allow(clippy::large_stack_arrays)] // the table API takes a 64 KB array by reference

use vhdkit::meta::{
    FLAG_IS_REQUIRED, FLAG_IS_USER, FLAG_IS_VIRTUAL_DISK, MAX_TABLE_ENTRIES, Metadata,
    MetadataTable, TABLE_LEN, TABLE_SIZE,
};
use vhdkit::{Error, Guid, MIB};

const TABLE: usize = TABLE_LEN;

struct Item {
    id: Guid,
    offset: u32,
    data: Vec<u8>,
    flags: u32,
}

/// A table header with `entries` entries, built directly from the layout.
fn table(entries: &[(Guid, u32, u32, u32)]) -> [u8; TABLE] {
    let mut t = [0u8; TABLE];
    t[..8].copy_from_slice(b"metadata");
    t[10..12].copy_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
    for (i, (id, off, len, flags)) in entries.iter().enumerate() {
        let at = 32 + i * 32;
        t[at..at + 16].copy_from_slice(id.as_bytes());
        t[at + 16..at + 20].copy_from_slice(&off.to_le_bytes());
        t[at + 20..at + 24].copy_from_slice(&len.to_le_bytes());
        t[at + 24..at + 28].copy_from_slice(&flags.to_le_bytes());
    }
    t
}

const SYS_REQ: u32 = FLAG_IS_REQUIRED;
const DISK_REQ: u32 = FLAG_IS_REQUIRED | FLAG_IS_VIRTUAL_DISK;

fn known_items() -> Vec<Item> {
    let mut fp = Vec::new();
    fp.extend_from_slice(&(32u32 << 20).to_le_bytes());
    fp.extend_from_slice(&0u32.to_le_bytes());
    vec![
        Item {
            id: Guid::ITEM_FILE_PARAMETERS,
            offset: 0x1_0000,
            data: fp,
            flags: SYS_REQ,
        },
        Item {
            id: Guid::ITEM_VIRTUAL_DISK_SIZE,
            offset: 0x2_0000,
            data: (64u64 << 20).to_le_bytes().to_vec(),
            flags: DISK_REQ,
        },
        Item {
            id: Guid::ITEM_VIRTUAL_DISK_ID,
            offset: 0x3_0000,
            data: vec![0xAB; 16],
            flags: DISK_REQ,
        },
        Item {
            id: Guid::ITEM_LOGICAL_SECTOR_SIZE,
            offset: 0x4_0000,
            data: 512u32.to_le_bytes().to_vec(),
            flags: DISK_REQ,
        },
        Item {
            id: Guid::ITEM_PHYSICAL_SECTOR_SIZE,
            offset: 0x5_0000,
            data: 4096u32.to_le_bytes().to_vec(),
            flags: DISK_REQ,
        },
    ]
}

/// A region of `len` bytes (1 MB by default) holding the items and their table.
fn region(items: &[Item], len: usize) -> Vec<u8> {
    let entries: Vec<_> = items
        .iter()
        .map(|i| {
            (
                i.id,
                i.offset,
                u32::try_from(i.data.len()).unwrap(),
                i.flags,
            )
        })
        .collect();
    let mut r = vec![0u8; len];
    r[..TABLE].copy_from_slice(&table(&entries));
    for i in items {
        let at = i.offset as usize;
        r[at..at + i.data.len()].copy_from_slice(&i.data);
    }
    r
}

fn mib() -> usize {
    usize::try_from(MIB).unwrap()
}

fn open(r: &[u8]) -> Result<Metadata, Error> {
    Metadata::read(r, 0, r.len() as u64)
}

#[test]
fn valid_region_round_trips() {
    let r = region(&known_items(), mib());
    let m = open(&r).unwrap();
    assert_eq!(m.file_parameters.block_size, 32 << 20);
    assert!(!m.file_parameters.has_parent);
    assert_eq!(m.virtual_disk_size, 64 << 20);
    assert_eq!(m.virtual_disk_id, Guid::from_bytes([0xAB; 16]));
    assert_eq!(m.logical_sector_size, 512);
    assert_eq!(m.physical_sector_size, 4096);
    assert_eq!(m.parent_locator, None);
}

#[test]
fn region_at_a_nonzero_offset() {
    let r = region(&known_items(), mib());
    let mut file = vec![0u8; 3 * mib()];
    file[mib()..2 * mib()].copy_from_slice(&r);
    let m = Metadata::read(&file[..], MIB, MIB).unwrap();
    assert_eq!(m.virtual_disk_size, 64 << 20);
}

#[test]
fn parent_locator_is_returned_raw_when_present() {
    let mut items = known_items();
    items.push(Item {
        id: Guid::ITEM_PARENT_LOCATOR,
        offset: 0x6_0000,
        data: vec![1, 2, 3, 4, 5],
        flags: SYS_REQ,
    });
    let m = open(&region(&items, mib())).unwrap();
    assert_eq!(m.parent_locator, Some(vec![1, 2, 3, 4, 5]));
}

#[test]
fn bad_signature_rejected() {
    let mut r = region(&known_items(), mib());
    r[0] = b'M';
    assert_eq!(open(&r), Err(Error::Invalid("metadata table signature")));
}

#[test]
fn reserved_fields_must_be_zero() {
    let mut r = region(&known_items(), mib());
    r[8] = 1;
    assert!(open(&r).is_err());
    let mut r = region(&known_items(), mib());
    r[9] = 1; // the second byte of Reserved, before EntryCount
    assert!(open(&r).is_err());
    let mut r = region(&known_items(), mib());
    r[12] = 1; // Reserved2 of the header
    assert!(open(&r).is_err());
    let mut r = region(&known_items(), mib());
    r[31] = 1; // the last byte of Reserved2
    assert!(open(&r).is_err());
    let mut r = region(&known_items(), mib());
    r[32 + 24] |= 0x08; // a reserved flag bit of entry 0
    assert!(open(&r).is_err());
    let mut r = region(&known_items(), mib());
    r[32 + 28] = 1; // Reserved2 of entry 0
    assert!(open(&r).is_err());
}

#[test]
fn entry_count_over_2047_rejected() {
    let mut t = table(&[]);
    t[10..12].copy_from_slice(&(MAX_TABLE_ENTRIES + 1).to_le_bytes());
    assert_eq!(
        MetadataTable::parse(&t),
        Err(Error::Limit("metadata table entries"))
    );
    t[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(MetadataTable::parse(&t).is_err());
}

/// The cap is the specification's literal 2,047, not whatever the crate's constant says.
#[test]
fn entry_count_of_2048_is_rejected() {
    assert_eq!(MAX_TABLE_ENTRIES, 2047);
    let mut t = table(&[]);
    t[10..12].copy_from_slice(&2048u16.to_le_bytes());
    assert_eq!(
        MetadataTable::parse(&t),
        Err(Error::Limit("metadata table entries"))
    );
    assert!(open(&t).is_err());
}

#[test]
fn entry_count_of_exactly_2047_is_accepted() {
    // 2,047 zero-length system items with distinct ids fill the table exactly.
    let entries: Vec<_> = (0..2047u32)
        .map(|i| {
            let mut b = [0u8; 16];
            b[..4].copy_from_slice(&(i + 1).to_le_bytes());
            (Guid::from_bytes(b), 0, 0, 0)
        })
        .collect();
    assert_eq!(
        MetadataTable::parse(&table(&entries))
            .unwrap()
            .entries()
            .len(),
        2047
    );
}

#[test]
fn item_outside_region_rejected() {
    let mut items = known_items();
    items[2].offset = 0xF_FFF8; // 16 bytes starting 8 before the end of a 1 MB region
    let r = region(&items, mib() + 0x10);
    // The region the caller declares is 1 MB, so the item ends past it.
    assert_eq!(
        Metadata::read(&r[..], 0, MIB),
        Err(Error::Invalid("metadata item outside the region"))
    );
    // With the full region it is inside.
    assert!(Metadata::read(&r[..], 0, r.len() as u64).is_ok());
}

/// An item may end exactly where the region ends (2.6.1.2: wholly inside the region).
#[test]
fn item_ending_exactly_at_the_region_end_is_accepted() {
    let items = known_items();
    let end = items
        .iter()
        .map(|i| i.offset as usize + i.data.len())
        .max()
        .unwrap();
    let r = region(&items, mib());
    assert!(Metadata::read(&r[..end], 0, end as u64).is_ok());
    // One byte shorter and the last item sticks out.
    assert_eq!(
        Metadata::read(&r[..end], 0, end as u64 - 1),
        Err(Error::Invalid("metadata item outside the region"))
    );
}

#[test]
fn item_offset_below_64kb_rejected() {
    let mut items = known_items();
    items[0].offset = 0xFFF8;
    assert_eq!(
        open(&region(&items, mib())),
        Err(Error::Invalid("metadata item offset"))
    );
}

#[test]
fn item_longer_than_1mb_rejected() {
    let t = table(&[(Guid::ITEM_PARENT_LOCATOR, 0x1_0000, (1 << 20) + 1, 0)]);
    assert_eq!(
        MetadataTable::parse(&t),
        Err(Error::Invalid("metadata item length"))
    );
    let t = table(&[(Guid::ITEM_PARENT_LOCATOR, 0x1_0000, 1 << 20, 0)]);
    assert!(MetadataTable::parse(&t).is_ok());
}

#[test]
fn overlapping_items_rejected() {
    let mut items = known_items();
    items[1].offset = 0x1_0004; // inside File Parameters (8 bytes at 0x10000)
    assert_eq!(
        open(&region(&items, mib())),
        Err(Error::Invalid("overlapping metadata items"))
    );
    // Adjacent, not overlapping, is fine.
    let mut items = known_items();
    items[1].offset = 0x1_0008;
    assert!(open(&region(&items, mib())).is_ok());
}

#[test]
fn duplicate_item_rejected_but_same_id_with_other_isuser_is_distinct() {
    let mut items = known_items();
    items.push(Item {
        id: Guid::ITEM_VIRTUAL_DISK_ID,
        offset: 0x7_0000,
        data: vec![1; 16],
        flags: DISK_REQ,
    });
    assert_eq!(
        open(&region(&items, mib())),
        Err(Error::Invalid("duplicate metadata item"))
    );
    // The pair (ItemId, IsUser) is what must be unique: a user item with the same id is allowed
    // and is not mistaken for the system item.
    // The user item comes first in the table, so a lookup that ignored IsUser would find it.
    let mut items = vec![Item {
        id: Guid::ITEM_VIRTUAL_DISK_ID,
        offset: 0x7_0000,
        data: vec![1; 16],
        flags: FLAG_IS_USER,
    }];
    items.extend(known_items());
    let m = open(&region(&items, mib())).unwrap();
    assert_eq!(m.virtual_disk_id, Guid::from_bytes([0xAB; 16]));
}

#[test]
fn zero_length_item_is_empty() {
    // Length 0 with Offset 0 is present but empty.
    let t = table(&[(Guid::ITEM_PARENT_LOCATOR, 0, 0, 0)]);
    let parsed = MetadataTable::parse(&t).unwrap();
    assert_eq!(parsed.entries()[0].length, 0);
    // Length 0 with a non-zero Offset is invalid.
    let t = table(&[(Guid::ITEM_PARENT_LOCATOR, 0x1_0000, 0, 0)]);
    assert_eq!(
        MetadataTable::parse(&t),
        Err(Error::Invalid("empty metadata item offset"))
    );
    // An empty Parent Locator reads as present and empty; empty items do not collide in the
    // overlap check.
    let mut items = known_items();
    items.push(Item {
        id: Guid::ITEM_PARENT_LOCATOR,
        offset: 0,
        data: Vec::new(),
        flags: SYS_REQ,
    });
    items.push(Item {
        id: Guid::from_bytes([9; 16]),
        offset: 0,
        data: Vec::new(),
        flags: 0,
    });
    let m = open(&region(&items, mib())).unwrap();
    assert_eq!(m.parent_locator, Some(Vec::new()));
}

#[test]
fn too_many_user_entries_rejected() {
    let user = |n: u32| {
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&n.to_le_bytes());
        (Guid::from_bytes(b), 0, 0, FLAG_IS_USER)
    };
    let ok: Vec<_> = (1..=1024).map(user).collect();
    assert!(MetadataTable::parse(&table(&ok)).is_ok());
    let over: Vec<_> = (1..=1025).map(user).collect();
    assert_eq!(
        MetadataTable::parse(&table(&over)),
        Err(Error::Limit("metadata user entries"))
    );
}

#[test]
fn unknown_required_item_refuses_open() {
    let mut items = known_items();
    items.push(Item {
        id: Guid::from_bytes([7; 16]),
        offset: 0x7_0000,
        data: vec![0; 4],
        flags: SYS_REQ,
    });
    assert_eq!(
        open(&region(&items, mib())),
        Err(Error::Unsupported("required metadata item"))
    );
}

/// The flag bits are the literal ones of 2.6.1.2 (`IsUser` 1, `IsVirtualDisk` 2, `IsRequired` 4), not
/// whatever the crate's constants say, and an unknown item is refused by `IsRequired` alone.
#[test]
fn the_flag_bits_are_the_specifications() {
    assert_eq!(
        (FLAG_IS_USER, FLAG_IS_VIRTUAL_DISK, FLAG_IS_REQUIRED),
        (1, 2, 4)
    );
    let with_flags = |flags: u32| {
        let mut items = known_items();
        items.push(Item {
            id: Guid::from_bytes([7; 16]),
            offset: 0x7_0000,
            data: vec![0; 4],
            flags,
        });
        open(&region(&items, mib()))
    };
    assert_eq!(
        with_flags(4),
        Err(Error::Unsupported("required metadata item"))
    );
    assert_eq!(
        with_flags(4 | 2),
        Err(Error::Unsupported("required metadata item"))
    );
    assert!(
        with_flags(2).is_ok(),
        "IsVirtualDisk alone is not IsRequired"
    );
    assert!(with_flags(0).is_ok());
}

/// `IsRequired` on a user item refuses the open even when the item's id is one of the known system
/// items' ids: a user item is never one of the items this crate understands.
#[test]
fn a_required_user_item_with_a_known_id_refuses_the_open() {
    let mut items = known_items();
    items.push(Item {
        id: Guid::ITEM_FILE_PARAMETERS,
        offset: 0x7_0000,
        data: vec![0; 4],
        flags: FLAG_IS_USER | FLAG_IS_REQUIRED,
    });
    assert_eq!(
        open(&region(&items, mib())),
        Err(Error::Unsupported("required metadata item"))
    );
    // Without IsRequired the same user item is skipped.
    items[5].flags = FLAG_IS_USER;
    assert!(open(&region(&items, mib())).is_ok());
}

#[test]
fn unknown_optional_item_is_skipped() {
    let mut items = known_items();
    items.push(Item {
        id: Guid::from_bytes([7; 16]),
        offset: 0x7_0000,
        data: vec![0; 4],
        flags: 0,
    });
    items.push(Item {
        id: Guid::from_bytes([8; 16]),
        offset: 0x8_0000,
        data: vec![0; 4],
        flags: FLAG_IS_USER,
    });
    assert!(open(&region(&items, mib())).is_ok());
}

#[test]
fn missing_known_item_is_an_error() {
    for missing in 0..5 {
        let mut items = known_items();
        items.remove(missing);
        assert_eq!(
            open(&region(&items, mib())),
            Err(Error::Invalid("missing known metadata item")),
            "item {missing}"
        );
    }
}

#[test]
fn known_item_with_the_wrong_length_is_an_error() {
    let mut items = known_items();
    items[3].data = vec![0; 8]; // logical sector size is 4 bytes
    assert_eq!(
        open(&region(&items, mib())),
        Err(Error::Invalid("metadata item length"))
    );
}

#[test]
fn item_values_are_validated() {
    let mut items = known_items();
    items[3].data = 1024u32.to_le_bytes().to_vec();
    assert!(open(&region(&items, mib())).is_err());
    let mut items = known_items();
    items[4].data = 1000u32.to_le_bytes().to_vec();
    assert!(open(&region(&items, mib())).is_err());
    let mut items = known_items();
    items[1].data = 0u64.to_le_bytes().to_vec();
    assert!(open(&region(&items, mib())).is_err());
}

#[test]
fn truncated_region_or_source_is_an_error() {
    let r = region(&known_items(), mib());
    // Region shorter than the 64 KB table.
    assert_eq!(
        Metadata::read(&r[..], 0, TABLE_SIZE - 1),
        Err(Error::Truncated)
    );
    // Source shorter than the table.
    assert_eq!(Metadata::read(&r[..1000], 0, MIB), Err(Error::Truncated));
    // Source ends inside an item the table points at.
    assert_eq!(
        Metadata::read(&r[..0x1_0004], 0, MIB),
        Err(Error::Truncated)
    );
}

/// 2.6.1.1: `EntryCount` "must be less than or equal to 2,047"; 2.6.1.2: with more than 1,024 user
/// entries "the metadata table is invalid". A file that breaks either is invalid (exit 2 in the CLI),
/// not over a resource limit (exit 3), exactly as the region table's count is (`region::read`).
#[test]
fn a_spec_violating_count_is_invalid_not_a_limit() {
    let mut r = region(&known_items(), mib());
    r[10..12].copy_from_slice(&(MAX_TABLE_ENTRIES + 1).to_le_bytes());
    assert!(matches!(open(&r), Err(Error::Invalid(_))), "{:?}", open(&r));

    let user = |n: u32| {
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&n.to_le_bytes());
        (Guid::from_bytes(b), 0, 0, FLAG_IS_USER)
    };
    let over: Vec<_> = (1..=1025).map(user).collect();
    let mut r = vec![0u8; mib()];
    r[..TABLE].copy_from_slice(&table(&over));
    assert!(matches!(open(&r), Err(Error::Invalid(_))), "{:?}", open(&r));
}
