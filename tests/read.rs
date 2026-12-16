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

/// A source that counts the reads it serves and remembers the longest one.
struct Counting<'a> {
    bytes: &'a [u8],
    reads: std::cell::Cell<u64>,
    longest: std::cell::Cell<usize>,
}

impl<'a> Counting<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reads: std::cell::Cell::new(0),
            longest: std::cell::Cell::new(0),
        }
    }
}

impl vhdkit::ByteSource for Counting<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.reads.set(self.reads.get() + 1);
        self.longest.set(self.longest.get().max(buf.len()));
        self.bytes.read_at(offset, buf)
    }
}

/// A full-range plan over a 1 TiB sparse disk (2^20 blocks, an 8 MB BAT) is one zero extent and
/// reads the table in windows: O(blocks / window) source reads, not one per entry (2^20 before the
/// window), and no single BAT read longer than the window.
#[test]
fn full_range_plan_reads_the_bat_in_windows() {
    const SIZE: u64 = 1 << 40;
    let img = ImageBuilder::new(SIZE, BS as u32, 512).build();
    let src = Counting::new(&img);
    let image = Image::open(&src, &OpenOptions::new()).unwrap();
    let opened = src.reads.get();
    let blocks = SIZE / BS as u64;
    let plan: Vec<Extent> = image
        .plan_read(0, SIZE)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(plan, [Extent::Zero { len: SIZE }]);
    let reads = src.reads.get() - opened;
    let windows = blocks * 8 / (64 * 1024);
    assert!(
        reads <= windows + 2,
        "{reads} reads for {blocks} blocks (window count {windows})"
    );
}

/// `read_at` into a small buffer over a huge disk touches the buffer's bytes and one BAT window
/// only, and a refused read fills nothing.
#[test]
fn read_at_is_bounded_by_the_buffer() {
    const SIZE: u64 = 1 << 40;
    let mut b = ImageBuilder::new(SIZE, BS as u32, 512);
    b.present_block(5, |i| (i % 251) as u8);
    let img = b.build();
    let src = Counting::new(&img);
    let image = Image::open(&src, &OpenOptions::new()).unwrap();
    let opened = src.reads.get();
    src.longest.set(0);
    let mut buf = [0xEEu8; 16];
    image.read_at(5 * BS as u64 + 3, &mut buf).unwrap();
    let want: Vec<u8> = (3u8..19).map(|i| i % 251).collect();
    assert_eq!(&buf[..], &want[..]);
    assert!(src.reads.get() - opened <= 2);
    assert!(src.longest.get() as u64 <= 64 * 1024);
    let mut tail = [0xEEu8; 4];
    image.read_at(SIZE - 4, &mut tail).unwrap();
    assert_eq!(tail, [0; 4]);
    let mut over = [0xEEu8; 4];
    assert!(image.read_at(SIZE - 3, &mut over).is_err());
    assert_eq!(over, [0xEE; 4], "a refused read fills nothing");
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// The windowed planner agrees with the per-entry path on random images: the reference plans each
/// block with its own `plan_read` (a fresh window per block) and merges adjacent zero runs by
/// hand; the whole-range plan must equal it, a plan from a random start must tile its range, and
/// `read_at` over that range must return the same bytes as the matching slice of a full read.
#[test]
fn windowed_plans_match_the_per_entry_reference() {
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    for _ in 0..40 {
        let blocks = 3 + rng.next() % 10;
        let mut b = ImageBuilder::new(blocks * MB, BS as u32, 512);
        for blk in 0..blocks {
            match rng.next() % 5 {
                0 => {}
                1 => b.set_payload(blk, STATE_UNDEFINED, 0),
                2 => b.set_payload(blk, STATE_ZERO, 0),
                3 => b.set_payload(blk, STATE_UNMAPPED, 0),
                _ => {
                    b.present_block(blk, |i| (i as u64 + blk) as u8);
                }
            }
        }
        let img = b.build();
        let image = open(&img);
        let size = blocks * MB;
        let mut reference: Vec<Extent> = Vec::new();
        for blk in 0..blocks {
            for e in extents(&image, blk * MB, MB) {
                match (reference.last_mut(), e) {
                    (Some(Extent::Zero { len }), Extent::Zero { len: more }) => *len += more,
                    _ => reference.push(e),
                }
            }
        }
        assert_eq!(extents(&image, 0, size), reference);
        let from = rng.next() % size;
        let len = rng.next() % (size - from + 1);
        let part = extents(&image, from, len);
        assert_eq!(part.iter().map(Extent::len).sum::<u64>(), len);
        let mut flat = vec![0u8; len as usize];
        image.read_at(from, &mut flat).unwrap();
        let mut whole = vec![0u8; size as usize];
        image.read_at(0, &mut whole).unwrap();
        assert_eq!(flat, whole[from as usize..(from + len) as usize]);
    }
}

/// A source whose reads starting at `bad` fail with [`Error::Source`].
struct Failing<'a> {
    bytes: &'a [u8],
    bad: u64,
}

impl vhdkit::ByteSource for Failing<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        if offset == self.bad {
            return Err(Error::Source);
        }
        vhdkit::ByteSource::read_at(self.bytes, offset, buf)
    }
}

/// An unreadable header slot is not an invalid one: the slot that could not be read may be the
/// current header (2.2.2), so the other one must not silently take its place.
#[test]
fn unreadable_header_slot_is_not_replaced_by_the_other() {
    let img = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    for bad in [64 * 1024, 128 * 1024] {
        let source = Failing { bytes: &img, bad };
        assert_eq!(
            Image::open(source, &OpenOptions::new()).map(|_| ()),
            Err(Error::Source),
            "slot at {bad}"
        );
    }
}

/// A source whose reads starting at `bad` fail with `error`.
struct FailingWith<'a> {
    bytes: &'a [u8],
    bad: u64,
    error: Error,
}

impl vhdkit::ByteSource for FailingWith<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        if offset == self.bad {
            return Err(self.error);
        }
        vhdkit::ByteSource::read_at(self.bytes, offset, buf)
    }
}

/// A source that stops a read over a limit it enforces (a byte budget, say) is not saying the header
/// slot is invalid: the other slot must not take its place, whatever the slot's content.
#[test]
fn a_limit_error_from_a_header_slot_is_not_replaced_by_the_other() {
    let img = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    for bad in [64 * 1024, 128 * 1024] {
        let source = FailingWith {
            bytes: &img,
            bad,
            error: Error::Limit("test budget"),
        };
        assert_eq!(
            Image::open(source, &OpenOptions::new()).map(|_| ()),
            Err(Error::Limit("test budget")),
            "slot at {bad}"
        );
    }
}

/// A non-zero `LogGuid` says the log is not empty (2.2.2); with no log there is no sequence to
/// replay, and 2.3.3 says such a file must not be opened.
#[test]
fn log_guid_without_a_log_is_refused() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.log_guid = common::guid(0x1C);
    let img = b.build();
    for replay in [false, true] {
        let got = Image::open(&img[..], &OpenOptions::new().with_log_replay(replay));
        assert!(matches!(got, Err(Error::Corrupt(_))), "replay {replay}");
    }
}

/// Add an optional region of an unknown kind at `offset` MB to both region tables.
fn add_unknown_region(img: &mut [u8], offset_mb: u64) {
    for table in [192 * 1024, 256 * 1024] {
        let t = &mut img[table..table + 65536];
        t[8..12].copy_from_slice(&3u32.to_le_bytes());
        let at = 16 + 32 * 2;
        t[at..at + 16].copy_from_slice(common::guid(0x99).as_bytes());
        t[at + 16..at + 24].copy_from_slice(&(offset_mb * MB).to_le_bytes());
        t[at + 24..at + 28].copy_from_slice(&(MB as u32).to_le_bytes());
        t[4..8].fill(0);
        let crc = vhdkit::crc32c::checksum(t);
        t[4..8].copy_from_slice(&crc.to_le_bytes());
    }
}

/// 2.5.1 and 2.2.3.2: a block must not lie over another structure. A read must not hand out BAT,
/// metadata, log or region bytes as disk data, whether or not the caller ran `validate_bat`.
#[test]
fn read_refuses_a_block_over_another_structure() {
    for target in ["BAT", "metadata", "log", "unknown region"] {
        let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
        let other = b.alloc(&vec![0u8; BS]);
        let offset_mb = match target {
            "BAT" => b.bat_offset() / MB,
            "metadata" => b.metadata_offset() / MB,
            // A header that names a log with a zero LogGuid: nothing to replay.
            "log" => b.set_log(&vec![0u8; BS]) / MB,
            _ => other,
        };
        b.log_guid = vhdkit::Guid::ZERO;
        b.set_payload(1, common::STATE_FULLY_PRESENT, offset_mb);
        let mut img = b.build();
        add_unknown_region(&mut img, other);
        let image = open(&img);
        let mut buf = [0u8; 512];
        assert!(
            matches!(image.read_at(MB, &mut buf), Err(Error::Invalid(_))),
            "{target}"
        );
        // Blocks that are clear of everything still read.
        image.read_at(0, &mut buf).unwrap();
        assert!(
            matches!(image.validate_bat(1 << 20, 1 << 20), Err(Error::Invalid(_))),
            "{target}"
        );
    }
}

/// The same rule for the sector bitmap block a partially present read consults.
#[test]
fn read_refuses_a_sector_bitmap_over_the_metadata_region() {
    let g = common::guid(0xD2);
    let locator = common::locator(&[
        ("parent_linkage", &common::braced(g)),
        ("relative_path", ".\\p.vhdx"),
    ]);
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator);
    let block = b.present_block(0, |_| 1);
    b.set_payload(0, common::STATE_PARTIALLY_PRESENT, block);
    let at = b.metadata_offset() / MB;
    let index = b.bitmap_index(0);
    b.set_raw(index, common::STATE_FULLY_PRESENT, at);
    let img = b.build();
    let image = open(&img);
    let mut buf = [0u8; 512];
    assert!(matches!(image.read_at(0, &mut buf), Err(Error::Invalid(_))));
}

/// `Image::open` reads the file type identifier (2.2.1): a file that does not start with "vhdxfile"
/// is refused whatever else it holds.
#[test]
fn open_refuses_a_file_without_the_file_type_identifier() {
    let mut img = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    img[0..8].copy_from_slice(b"vhdxfilf");
    assert!(matches!(
        Image::open(&img[..], &OpenOptions::new()),
        Err(Error::Invalid(_))
    ));
}

/// The size cap is on the file's length: a file of exactly the cap opens, one byte more does not.
#[test]
fn open_enforces_the_file_size_cap_exactly() {
    let img = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    let len = img.len() as u64;
    assert!(Image::open(&img[..], &OpenOptions::new().with_max_file_len(len)).is_ok());
    assert_eq!(
        Image::open(&img[..], &OpenOptions::new().with_max_file_len(len - 1)).map(|_| ()),
        Err(Error::Limit("image size"))
    );
}

/// A zero-length optional region (allowed by 2.2.3.2) lying inside a block is nothing the block can
/// overlap, so the block still reads.
#[test]
fn a_zero_length_region_inside_a_block_does_not_refuse_the_read() {
    let mut b = ImageBuilder::new(8 * MB, 2 << 20, 512);
    let block = b.alloc(&vec![0x5Au8; 2 * BS]);
    b.set_payload(0, common::STATE_FULLY_PRESENT, block);
    let mut img = b.build();
    for table in [192 * 1024, 256 * 1024] {
        let t = &mut img[table..table + 65536];
        t[8..12].copy_from_slice(&3u32.to_le_bytes());
        let at = 16 + 32 * 2;
        t[at..at + 16].copy_from_slice(common::guid(0x99).as_bytes());
        t[at + 16..at + 24].copy_from_slice(&((block + 1) * MB).to_le_bytes());
        t[at + 24..at + 28].copy_from_slice(&0u32.to_le_bytes());
        t[4..8].fill(0);
        let crc = vhdkit::crc32c::checksum(t);
        t[4..8].copy_from_slice(&crc.to_le_bytes());
    }
    let image = open(&img);
    let mut buf = [0u8; 16];
    image.read_at(MB, &mut buf).unwrap();
    assert_eq!(buf, [0x5A; 16]);
}
