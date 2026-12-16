//! The bounded inspection (`vhdkit::inspect`), for callers that vet a file before using it. Images
//! are hand-built by `tests/common/mod.rs` from the layouts R1 to R6, R8 and R12 of
//! `docs/sources.md`; none is a capture of an image written by Windows.
#![allow(
    clippy::cast_possible_truncation,
    clippy::unreadable_literal,
    clippy::doc_markdown,
    clippy::large_stack_arrays,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::unused_self
)]

mod common;

use common::{ImageBuilder, MB, braced, locator};
use vhdkit::inspect::{DiskType, Limits, inspect};
use vhdkit::{Error, Guid};

fn fixed(leave: bool) -> Vec<u8> {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.leave_allocated = leave;
    for block in 0..4 {
        b.present_block(block, |i| i as u8);
    }
    b.build()
}

#[test]
fn reports_the_geometry_and_identity() {
    let mut b = ImageBuilder::new(8 * MB, 2 << 20, 4096);
    b.pss = 4096;
    b.disk_id = common::guid(0xA1);
    b.file_write = b.disk_id;
    b.data_write = common::guid(0xA2);
    b.file_write = common::guid(0xA3);
    let img = b.build();
    let r = inspect(img.as_slice(), Limits::default()).unwrap();
    assert_eq!(r.virtual_size, 8 * MB);
    assert_eq!(r.block_size, 2 << 20);
    assert_eq!(r.logical_sector_size, 4096);
    assert_eq!(r.physical_sector_size, 4096);
    assert_eq!(r.virtual_disk_id, common::guid(0xA1));
    assert_eq!(r.data_write_guid, common::guid(0xA2));
    assert_eq!(r.file_write_guid, common::guid(0xA3));
    assert!(r.parent.is_none());
    assert!(!r.log_pending);
    assert!(r.bytes_read < 400 * 1024, "{} bytes read", r.bytes_read);
}

/// A differencing image's payload entries are not scanned (its type is known from `HasParent`).
#[test]
fn a_differencing_image_scans_no_entries() {
    let img = ImageBuilder::new(4 * MB, 1 << 20, 512)
        .differencing(locator(&[
            ("parent_linkage", &braced(common::guid(1))),
            ("relative_path", "p.vhdx"),
        ]))
        .build();
    let r = inspect(img.as_slice(), Limits::default()).unwrap();
    assert_eq!(r.disk_type, DiskType::Differencing);
    assert_eq!(r.entries_scanned, 0);
    // A dynamic image of the same size scans its four payload entries.
    let dynamic = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    let r = inspect(dynamic.as_slice(), Limits::default()).unwrap();
    assert_eq!(r.entries_scanned, 4);
}

#[test]
fn disk_type_from_the_flags_and_the_block_states() {
    let run = |img: &[u8], limits| inspect(img, limits).unwrap().disk_type;
    let d = Limits::default();
    assert_eq!(run(&fixed(true), d), DiskType::Fixed);
    // Fully provisioned but LeaveBlockAllocated clear: dynamic.
    assert_eq!(run(&fixed(false), d), DiskType::Dynamic);
    // LeaveBlockAllocated set but one block not present: dynamic.
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.leave_allocated = true;
    b.present_block(0, |_| 1);
    assert_eq!(run(&b.build(), d), DiskType::Dynamic);
    // The scan cap stops before the blocks are all seen: undetermined, not a guess.
    let capped = Limits {
        max_entries_scanned: 2,
        ..d
    };
    assert_eq!(run(&fixed(true), capped), DiskType::Undetermined);
    assert_eq!(
        inspect(fixed(true).as_slice(), capped)
            .unwrap()
            .entries_scanned,
        2
    );
}

#[test]
fn differencing_lists_every_locator_entry() {
    let linkage = common::guid(0x77);
    let b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("relative_path", r".\parent.vhdx"),
        ("parent_linkage", &braced(linkage)),
        ("volume_path", r"\?\Volume{1}\parent.vhdx"),
        ("absolute_win32_path", r"C:\vm\parent.vhdx"),
        ("parent_linkage2", &braced(common::guid(0x78))),
    ]));
    let img = b.build();
    let r = inspect(img.as_slice(), Limits::default()).unwrap();
    assert_eq!(r.disk_type, DiskType::Differencing);
    let p = r.parent.unwrap();
    assert_eq!(p.locator_type, Guid::LOCATOR_TYPE_VHDX);
    let keys: Vec<_> = p.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "relative_path",
            "parent_linkage",
            "volume_path",
            "absolute_win32_path",
            "parent_linkage2"
        ]
    );
    assert_eq!(p.entries[3].value, r"C:\vm\parent.vhdx");
    assert_eq!(p.vhdx.linkage, linkage);
    assert_eq!(p.vhdx.linkage2, Some(common::guid(0x78)));
    assert_eq!(p.vhdx.relative_path.as_deref(), Some(r".\parent.vhdx"));
}

#[test]
fn a_locator_that_points_back_at_the_child_is_just_reported() {
    // Inspection never follows a parent, so a child that names itself neither loops nor fails.
    let b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("parent_linkage", &braced(common::guid(0xD2))),
        ("relative_path", "self.vhdx"),
    ]));
    let img = b.build();
    let r = inspect(img.as_slice(), Limits::default()).unwrap();
    assert_eq!(
        r.parent.unwrap().vhdx.relative_path.as_deref(),
        Some("self.vhdx")
    );
}

#[test]
fn the_byte_budget_is_a_hard_cap() {
    let img = fixed(true);
    let full = inspect(img.as_slice(), Limits::default())
        .unwrap()
        .bytes_read;
    for cap in [0, 100, 519, 520, 8000, 100_000, full - 1] {
        let limits = Limits {
            max_bytes_read: cap,
            ..Limits::default()
        };
        assert_eq!(
            inspect(img.as_slice(), limits),
            Err(Error::Limit("bytes read")),
            "cap {cap}"
        );
    }
    let limits = Limits {
        max_bytes_read: full,
        ..Limits::default()
    };
    assert_eq!(inspect(img.as_slice(), limits).unwrap().bytes_read, full);
}

#[test]
fn a_pending_log_is_reported_not_replayed() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    let m0 = b.present_block(0, |_| 9);
    let entry = common::log_entry_overwrite(common::guid(0x1C), 1, m0 * MB, &[0xEE; 4096]);
    b.set_log(&entry);
    let img = b.build();
    let r = inspect(img.as_slice(), Limits::default()).unwrap();
    assert!(r.log_pending);
}

#[test]
fn invalid_images_are_errors() {
    let img = fixed(true);
    // A bad signature, a bad header checksum in both copies, a truncated file.
    let mut bad = img.clone();
    bad[0] = b'X';
    assert!(inspect(bad.as_slice(), Limits::default()).is_err());
    let mut bad = img.clone();
    bad[65536 + 20] ^= 1;
    bad[131072 + 20] ^= 1;
    assert!(inspect(bad.as_slice(), Limits::default()).is_err());
    assert!(inspect(&img[..1 << 20], Limits::default()).is_err());
    assert!(inspect(&[][..], Limits::default()).is_err());
}
