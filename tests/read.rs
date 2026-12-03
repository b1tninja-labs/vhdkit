//! The virtual-disk reader (MS-VHDX 2.4, 2.5.1.1; vhdx.read.*). Every image is hand-built by
//! `tests/common/mod.rs` from the layouts R1 to R6, R8 and R12 of `docs/sources.md`: the
//! specification has no structure example (section 3 is "None"), so none is a capture of an image
//! written by Windows. Test images are 4 MB disks of 1 MB blocks with 512-byte sectors, except where
//! the test says otherwise.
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

use common::{ImageBuilder, MB, STATE_NOT_PRESENT, STATE_UNDEFINED, STATE_UNMAPPED, STATE_ZERO};
use vhdkit::Error;
use vhdkit::disk::{Extent, Image, OpenOptions};

const BS: usize = 1 << 20;

fn open(img: &[u8]) -> Image<&[u8]> {
    Image::open(img, &OpenOptions::new()).unwrap()
}

fn extents(image: &Image<&[u8]>, offset: u64, len: u64) -> Vec<Extent> {
    image
        .plan_read(offset, len)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

/// A block of `0xAA` bytes the reader must not return when the state says zeros.
fn decoy(b: &mut ImageBuilder) -> u64 {
    b.alloc(&vec![0xAA; BS])
}

#[test]
fn zero_state_returns_zeros() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    let mb = decoy(&mut b);
    // The offset of a zero block is reserved (2.5.1.1): it points at 0xAA bytes here, to show it is
    // not followed.
    b.set_payload(1, STATE_ZERO, mb);
    let img = b.build();
    let image = open(&img);
    assert_eq!(
        extents(&image, 0, 4 * MB),
        [Extent::Zero { len: 4 * MB }],
        "blocks 0 and 2 are not present (zeros), block 1 is zero: one run"
    );
    let mut buf = vec![0xFF; 4 * BS];
    image.read_at(0, &mut buf).unwrap();
    assert!(buf.iter().all(|&x| x == 0));
}

#[test]
fn undefined_and_unmapped_return_zeros_by_policy() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    let mb = decoy(&mut b);
    b.set_payload(0, STATE_UNDEFINED, mb);
    b.set_payload(1, STATE_UNMAPPED, mb);
    b.set_payload(2, STATE_NOT_PRESENT, mb);
    let img = b.build();
    let image = open(&img);
    assert_eq!(extents(&image, 0, 4 * MB), [Extent::Zero { len: 4 * MB }]);
    let mut buf = vec![0xFF; 4 * BS];
    image.read_at(0, &mut buf).unwrap();
    assert!(buf.iter().all(|&x| x == 0), "stale data must not leak");
}

#[test]
fn extents_tile_the_range() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    let m0 = b.present_block(0, |i| (i % 251) as u8);
    let m3 = b.present_block(3, |i| (i % 241) as u8);
    b.set_payload(2, STATE_ZERO, 0);
    let img = b.build();
    let image = open(&img);
    // Start 3 bytes past the middle of block 0, end 3 bytes past the middle of block 3.
    let start = MB / 2 + 3;
    let len = 3 * MB;
    assert_eq!(
        extents(&image, start, len),
        [
            Extent::File {
                offset: m0 * MB + start,
                len: MB - start
            },
            // block 1 (not present) and block 2 (zero) merge.
            Extent::Zero { len: 2 * MB },
            Extent::File {
                offset: m3 * MB,
                len: start
            },
        ]
    );
    // The lengths tile the range exactly, for several ranges.
    for (off, n) in [
        (0, 4 * MB),
        (1, 1),
        (MB - 1, 2),
        (MB, MB),
        (3 * MB + 5, MB - 5),
    ] {
        let total: u64 = extents(&image, off, n).iter().map(Extent::len).sum();
        assert_eq!(total, n, "range {off}+{n}");
    }
    assert_eq!(extents(&image, 7, 0), []);
}

#[test]
fn range_past_end_is_an_error() {
    let img = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    let image = open(&img);
    assert!(matches!(
        image.plan_read(0, 4 * MB + 1),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(image.plan_read(4 * MB, 1), Err(Error::Invalid(_))));
    assert!(matches!(
        image.plan_read(u64::MAX, 2),
        Err(Error::Invalid(_))
    ));
    assert!(
        image.plan_read(4 * MB, 0).is_ok(),
        "an empty range at the end"
    );
    let mut buf = [0u8; 2];
    assert!(image.read_at(4 * MB - 1, &mut buf).is_err());
    assert!(image.read_at(4 * MB - 2, &mut buf).is_ok());
}

#[test]
fn huge_zero_range_is_one_extent() {
    // 1 TiB, 256 MB blocks: 4096 blocks, all not present. No byte of the range is allocated.
    let tib = 1u64 << 40;
    let img = ImageBuilder::new(tib, 256 << 20, 512).build();
    assert!((img.len() as u64) < 8 * MB, "the image itself is small");
    let image = open(&img);
    assert_eq!(extents(&image, 0, tib), [Extent::Zero { len: tib }]);
    assert_eq!(
        extents(&image, 5, tib - 10),
        [Extent::Zero { len: tib - 10 }]
    );
}

fn pattern(global: usize) -> u8 {
    (global.wrapping_mul(7) ^ (global >> 9)) as u8
}

#[test]
fn fixed_image_round_trips_a_pattern() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.leave_allocated = true;
    for block in 0..4u64 {
        b.present_block(block, |i| pattern(block as usize * BS + i));
    }
    let img = b.build();
    let image = open(&img);
    let mut all = vec![0u8; 4 * BS];
    image.read_at(0, &mut all).unwrap();
    for (i, &x) in all.iter().enumerate() {
        assert_eq!(x, pattern(i), "byte {i}");
    }
    // A read that straddles a block boundary.
    let mut part = vec![0u8; 100];
    image.read_at(2 * MB - 50, &mut part).unwrap();
    assert_eq!(part[..], all[2 * BS - 50..2 * BS + 50]);
}

#[test]
fn dynamic_image_mixed_states() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.present_block(0, pattern);
    // block 1 not present; block 2 zero; block 3 present.
    b.set_payload(2, STATE_ZERO, 0);
    b.present_block(3, |i| pattern(3 * BS + i));
    let img = b.build();
    let image = open(&img);
    let mut all = vec![0xEEu8; 4 * BS];
    image.read_at(0, &mut all).unwrap();
    for (i, &x) in all.iter().enumerate() {
        let expect = match i / BS {
            0 | 3 => pattern(i),
            _ => 0,
        };
        assert_eq!(x, expect, "byte {i}");
    }
}

#[test]
fn sector_bitmap_never_inspected_for_dynamic() {
    // 17 blocks of 256 MB with 512-byte sectors: chunk ratio 16, so the BAT holds 17 payload entries
    // and the entry of sector bitmap block 0 sits at index 16 (2.5, Figure 6). Nothing is allocated
    // (the disk is 4.25 GB of not-present blocks), so the image is small.
    let mut b = ImageBuilder::new(17 * (256 * MB), 256 << 20, 512);
    // 2.5.1.2: in a dynamic image every sector bitmap entry MUST be not present. State 5 is
    // reserved: a reader that looked at the entry would fail; this one never reads it.
    let at = b.bitmap_index(0);
    assert_eq!(at, 16);
    b.set_raw(at, 5, 0x7FFF);
    let img = b.build();
    let image = open(&img);
    assert_eq!(
        extents(&image, 0, 17 * 256 * MB),
        [Extent::Zero { len: 17 * 256 * MB }]
    );
    assert!(
        image.validate_bat(1 << 20, 1 << 10).is_err(),
        "the whole-table scan does see the bad entry"
    );
}

#[test]
fn log_is_refused_unless_replay_is_asked_and_never_written() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    let m0 = b.present_block(0, pattern);
    let mut sector = [0xEEu8; 4096];
    sector[0] = 1;
    sector[4095] = 2;
    // The log needs the log GUID the header will carry (guid(0x1C), set by `set_log`).
    let entry = common::log_entry_overwrite(common::guid(0x1C), 1, m0 * MB, &sector);
    b.set_log(&entry);
    let img = b.build();
    assert!(matches!(
        Image::open(img.as_slice(), &OpenOptions::new()),
        Err(Error::Unsupported(_))
    ));
    let before = img.clone();
    let image = Image::open(img.as_slice(), &OpenOptions::new().with_log_replay(true)).unwrap();
    assert!(image.log_replayed());
    let mut buf = vec![0u8; 4096];
    image.read_at(0, &mut buf).unwrap();
    assert_eq!(
        buf[..],
        sector[..],
        "the replayed sector is what a read sees"
    );
    let mut rest = vec![0u8; 8];
    image.read_at(4096, &mut rest).unwrap();
    assert_eq!(rest[..], (4096..4104).map(pattern).collect::<Vec<_>>()[..]);
    assert_eq!(img, before, "the image bytes are untouched");
}

#[test]
fn image_and_plan_debug_without_source_debug() {
    struct Opaque<'a>(&'a [u8]);
    impl vhdkit::ByteSource for Opaque<'_> {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
            self.0.read_at(offset, buf)
        }
    }
    let img = ImageBuilder::new(4 * MB, BS as u32, 512).build();
    let image = Image::open(Opaque(&img), &OpenOptions::new()).unwrap();
    let text = format!("{image:?}");
    assert!(
        text.contains("has_parent: false") && text.contains("geometry"),
        "{text}"
    );
    let plan = format!("{:?}", image.plan_read(0, 10).unwrap());
    assert!(plan.starts_with("Plan"), "{plan}");
}
