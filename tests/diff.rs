//! Differencing images: sector bitmap and reads (MS-VHDX 2.4, 2.5.1.1, 2.5.1.2; vhdx.diff.*). Images
//! are hand-built by `tests/common/mod.rs` from the layouts R1 to R6, R8 and R12 of
//! `docs/sources.md`; the specification has no structure example (section 3 is "None"), so none is a
//! capture of an image written by Windows. A child here is a 4 MB disk of 1 MB blocks with
//! 512-byte sectors: chunk ratio 4096, one sector bitmap block, its entry at BAT index 4096.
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

use common::{ImageBuilder, MB, PathOpener, STATE_PARTIALLY_PRESENT, braced, locator};
use vhdkit::Error;
use vhdkit::disk::{Extent, Image, OpenOptions};

const SECTOR: u64 = 512;

fn child(parent_linkage: vhdkit::Guid) -> ImageBuilder {
    ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("parent_linkage", &braced(parent_linkage)),
        ("relative_path", "parent.vhdx"),
    ]))
}

fn open(img: &[u8]) -> Image<&[u8]> {
    Image::open(img, &OpenOptions::new()).unwrap()
}

fn plan(image: &Image<&[u8]>, offset: u64, len: u64) -> Vec<Extent> {
    image
        .plan_read(offset, len)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn bitmap_bit_order() {
    let mut b = child(common::guid(1));
    let m0 = b.present_block(0, |_| 0x55);
    b.set_payload(0, STATE_PARTIALLY_PRESENT, m0);
    // Bits 0 and 2 of byte 0 are set: sectors 0 and 2 come from this file (2.4: bit 0 of byte 0 is
    // the first sector; 1 means this file), every other sector from the parent.
    b.set_bitmap(0, &[0b0000_0101]);
    let img = b.build();
    let image = open(&img);
    assert_eq!(
        plan(&image, 0, MB),
        [
            Extent::File {
                offset: m0 * MB,
                len: SECTOR
            },
            Extent::Parent { len: SECTOR },
            Extent::File {
                offset: m0 * MB + 2 * SECTOR,
                len: SECTOR
            },
            Extent::Parent {
                len: MB - 3 * SECTOR
            },
        ]
    );
    // Bit 7 of byte 0 is the eighth sector, bit 0 of byte 1 the ninth.
    let mut b = child(common::guid(1));
    let m0 = b.present_block(0, |_| 0x55);
    b.set_payload(0, STATE_PARTIALLY_PRESENT, m0);
    b.set_bitmap(0, &[0b1000_0000, 0b0000_0001]);
    let img = b.build();
    let image = open(&img);
    assert_eq!(
        plan(&image, 7 * SECTOR, 3 * SECTOR),
        [
            Extent::File {
                offset: m0 * MB + 7 * SECTOR,
                len: 2 * SECTOR
            },
            Extent::Parent { len: SECTOR },
        ]
    );
}

#[test]
fn partially_present_without_bitmap_is_corrupt() {
    let mut b = child(common::guid(1));
    let m0 = b.present_block(0, |_| 0x55);
    b.set_payload(0, STATE_PARTIALLY_PRESENT, m0);
    // No sector bitmap block is allocated (2.5.1.1 requires one).
    let img = b.build();
    let image = open(&img);
    let first = image.plan_read(0, MB).unwrap().next().unwrap();
    assert!(matches!(first, Err(Error::Invalid(_) | Error::Corrupt(_))));
    let mut buf = [0u8; 4];
    assert!(image.read_at(0, &mut buf).is_err());
}

#[test]
fn fully_present_ignores_bitmap() {
    // The bitmap is all zeros, which would mean "from the parent" for every sector if it were read.
    for bitmap_present in [true, false] {
        let mut b = child(common::guid(1));
        let m1 = b.present_block(1, |_| 0x66);
        if bitmap_present {
            b.set_bitmap(0, &[0u8; 64]);
        }
        let img = b.build();
        let image = open(&img);
        assert_eq!(
            plan(&image, MB, MB),
            [Extent::File {
                offset: m1 * MB,
                len: MB
            }],
            "bitmap present: {bitmap_present}"
        );
    }
}

#[test]
fn mixed_block_splits_into_file_and_parent_extents() {
    let mut b = child(common::guid(1));
    let m0 = b.present_block(0, |_| 0x55);
    b.set_payload(0, STATE_PARTIALLY_PRESENT, m0);
    // Sectors 0 to 7 (one byte of 0xFF) come from this file.
    b.set_bitmap(0, &[0xFF]);
    let img = b.build();
    let image = open(&img);
    // Block 1 is not present: Parent, merged with the parent run that ends block 0.
    assert_eq!(
        plan(&image, 0, 2 * MB),
        [
            Extent::File {
                offset: m0 * MB,
                len: 8 * SECTOR
            },
            Extent::Parent {
                len: 2 * MB - 8 * SECTOR
            },
        ]
    );
    // A range that starts inside a sector keeps its byte alignment.
    assert_eq!(
        plan(&image, 100, 4096),
        [
            Extent::File {
                offset: m0 * MB + 100,
                len: 4096 - 100
            },
            Extent::Parent { len: 100 },
        ]
    );
}

#[test]
fn a_child_that_shares_its_parents_disk_and_data_write_ids_is_not_a_loop() {
    // Found on files written by Windows (`New-VHD -Differencing`): the child carries the same
    // Virtual Disk ID and header DataWriteGuid as its parent, and only the FileWriteGuid differs.
    // The loop guard must not read that as a cycle.
    let mut parent = ImageBuilder::new(4 * MB, 1 << 20, 512);
    parent.disk_id = common::guid(0x51);
    parent.data_write = common::guid(0x52);
    parent.file_write = common::guid(0x53);
    let parent_img = parent.build();
    let mut c = child(common::guid(0x52));
    c.disk_id = common::guid(0x51);
    c.data_write = common::guid(0x52);
    c.file_write = common::guid(0x54);
    let child_img = c.build();
    let mut opener = PathOpener::new(vec![("parent.vhdx", parent_img.as_slice())]);
    let image = Image::open_chain(child_img.as_slice(), &OpenOptions::new(), &mut opener).unwrap();
    assert!(image.parent().is_some());
}

#[test]
fn sector_size_mismatch_rejected() {
    // The parent has 4096-byte sectors, the child 512 (2.6.2.4: a differencing disk and its parent
    // must agree on the logical sector size).
    let mut parent = ImageBuilder::new(4 * MB, 1 << 20, 4096);
    parent.data_write = common::guid(0x20);
    parent.disk_id = common::guid(0x21);
    parent.file_write = parent.disk_id;
    let parent_img = parent.build();
    let child_img = child(common::guid(0x20)).build();
    let mut opener = PathOpener::new(vec![("parent.vhdx", parent_img.as_slice())]);
    let err = Image::open_chain(child_img.as_slice(), &OpenOptions::new(), &mut opener)
        .err()
        .unwrap();
    assert_eq!(err, Error::Invalid("parent logical sector size differs"));

    // The same parent with 512-byte sectors opens.
    let mut parent = ImageBuilder::new(4 * MB, 1 << 20, 512);
    parent.data_write = common::guid(0x20);
    parent.disk_id = common::guid(0x21);
    parent.file_write = parent.disk_id;
    let parent_img = parent.build();
    let mut opener = PathOpener::new(vec![("parent.vhdx", parent_img.as_slice())]);
    assert!(Image::open_chain(child_img.as_slice(), &OpenOptions::new(), &mut opener).is_ok());
}

#[test]
fn chain_reads_serve_parent_extents_from_the_parent() {
    // Parent: a pattern in blocks 0 and 1, zeros elsewhere.
    let mut parent = ImageBuilder::new(4 * MB, 1 << 20, 512);
    parent.data_write = common::guid(0x20);
    parent.disk_id = common::guid(0x21);
    parent.file_write = parent.disk_id;
    parent.present_block(0, |i| (i % 13) as u8 + 1);
    parent.present_block(1, |i| (i % 17) as u8 + 1);
    let parent_img = parent.build();
    // Child: block 0 partially present (sectors 0 to 7 from the child, 0xC0), block 1 not present,
    // block 2 fully present (0xC2), block 3 zero.
    let mut b = child(common::guid(0x20));
    let m0 = b.present_block(0, |_| 0xC0);
    b.set_payload(0, STATE_PARTIALLY_PRESENT, m0);
    b.set_bitmap(0, &[0xFF]);
    b.present_block(2, |_| 0xC2);
    b.set_payload(3, common::STATE_ZERO, 0);
    let child_img = b.build();
    let mut opener = PathOpener::new(vec![("parent.vhdx", parent_img.as_slice())]);
    let image = Image::open_chain(child_img.as_slice(), &OpenOptions::new(), &mut opener).unwrap();
    assert!(image.parent().is_some());
    let mut buf = vec![0u8; 4 << 20];
    image.read_at(0, &mut buf).unwrap();
    for (i, &x) in buf.iter().enumerate() {
        let expect = match (i >> 20, i % (1 << 20)) {
            (0, o) if o < 4096 => 0xC0,
            (0, o) => (o % 13) as u8 + 1,
            (1, o) => (o % 17) as u8 + 1,
            (2, _) => 0xC2,
            _ => 0,
        };
        assert_eq!(x, expect, "byte {i}");
    }
    // Without the chain the parent extents cannot be served.
    let lone = open(&child_img);
    let mut small = [0u8; 8];
    assert!(matches!(
        lone.read_at(8 * SECTOR + 4096, &mut small),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn whole_table_scan_accepts_the_padded_last_chunk() {
    // A differencing BAT has one full chunk of entries (4096 payload + 1 bitmap) although the disk
    // has 4 blocks (2.5); the entries past the last block are padding and are not payload entries.
    let mut b = child(common::guid(1));
    let m0 = b.present_block(0, |_| 0x55);
    b.set_payload(0, STATE_PARTIALLY_PRESENT, m0);
    b.set_bitmap(0, &[0xFF]);
    let img = b.build();
    open(&img).validate_bat(1 << 20, 1 << 10).unwrap();
}

/// A 4 MB image whose log overwrites the first sector of block 0 and that must be replayed to open.
fn logged(mut b: ImageBuilder) -> Vec<u8> {
    let m0 = b.present_block(0, |_| 1);
    let entry = common::log_entry_overwrite(common::guid(0x1C), 1, m0 * MB, &[7u8; 4096]);
    b.set_log(&entry);
    b.build()
}

#[test]
fn chain_overlay_budget_is_summed_over_the_chain() {
    let mut parent = ImageBuilder::new(4 * MB, 1 << 20, 512);
    parent.data_write = common::guid(0x20);
    parent.disk_id = common::guid(0x21);
    parent.file_write = parent.disk_id;
    let parent_img = logged(parent);
    let child_img = logged(child(common::guid(0x20)));
    let one = 4096 + vhdkit::log::WRITE_OVERHEAD;
    let replay = OpenOptions::new().with_log_replay(true);
    let open = |o: &OpenOptions| {
        let mut opener = PathOpener::new(vec![("parent.vhdx", parent_img.as_slice())]);
        Image::open_chain(child_img.as_slice(), o, &mut opener).err()
    };
    // No chain budget: each file is held to the per-file cap only (the default, unchanged).
    assert_eq!(open(&replay), None);
    // A budget of both files' charges is enough; one byte less fails on the parent.
    assert_eq!(open(&replay.with_chain_overlay_budget(2 * one)), None);
    assert_eq!(
        open(&replay.with_chain_overlay_budget(2 * one - 1)),
        Some(Error::Limit("log overlay"))
    );
}

/// A 2 MB parent holding a pattern in both blocks and a 4 MB child with no blocks of its own.
fn short_parent_chain() -> (Vec<u8>, Vec<u8>) {
    let mut parent = ImageBuilder::new(2 * MB, 1 << 20, 512);
    parent.data_write = common::guid(0x30);
    parent.disk_id = common::guid(0x31);
    parent.file_write = parent.disk_id;
    parent.present_block(0, |i| (i % 13) as u8 + 1);
    parent.present_block(1, |i| (i % 17) as u8 + 1);
    (parent.build(), child(common::guid(0x30)).build())
}

#[test]
fn child_larger_than_parent_reads_zeros_past_the_parent() {
    let (parent_img, child_img) = short_parent_chain();
    let mut opener = PathOpener::new(vec![("parent.vhdx", parent_img.as_slice())]);
    let image = Image::open_chain(child_img.as_slice(), &OpenOptions::new(), &mut opener).unwrap();
    // Entirely past the parent's end.
    let mut buf = [0xFFu8; 16];
    image.read_at(3 * MB, &mut buf).unwrap();
    assert_eq!(buf, [0u8; 16]);
    // Straddling 2 MB: the parent's last bytes, then zeros.
    let mut buf = [0xFFu8; 16];
    image.read_at(2 * MB - 8, &mut buf).unwrap();
    for (i, &x) in buf[..8].iter().enumerate() {
        let o = (1 << 20) - 8 + i;
        assert_eq!(x, (o % 17) as u8 + 1, "byte {i}");
    }
    assert_eq!(&buf[8..], &[0u8; 8]);
    // The whole disk reads.
    let mut all = vec![0xFFu8; 4 << 20];
    image.read_at(0, &mut all).unwrap();
    assert!(all[2 << 20..].iter().all(|&b| b == 0));
}

#[test]
fn plan_splits_a_parent_extent_at_the_parents_end() {
    let (parent_img, child_img) = short_parent_chain();
    let mut opener = PathOpener::new(vec![("parent.vhdx", parent_img.as_slice())]);
    let image = Image::open_chain(child_img.as_slice(), &OpenOptions::new(), &mut opener).unwrap();
    assert_eq!(
        plan(&image, 2 * MB - 8, 16),
        [Extent::Parent { len: 8 }, Extent::Zero { len: 8 }]
    );
    assert_eq!(plan(&image, 3 * MB, 100), [Extent::Zero { len: 100 }]);
    assert_eq!(
        plan(&image, 0, 4 * MB),
        [Extent::Parent { len: 2 * MB }, Extent::Zero { len: 2 * MB }]
    );
}
