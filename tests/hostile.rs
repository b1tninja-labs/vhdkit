//! Hostile-input sweeps (PLAN.md, hostile-input stance; vhdx.hostile.*). The no-I/O and no-unsafe
//! row (`vhdx.hostile.noio`) is `tests/lint.rs`.
//!
//! Every image is hand-built by `tests/common/mod.rs` from the layouts R1 to R6, R8 and R12 of
//! `docs/sources.md`, then damaged by the test; none is a capture.
//!
//! **What `crafted_counts_and_lengths_error_without_allocating` does and does not show.** `unsafe` is
//! forbidden in this crate, so there is no counting global allocator. The evidence is weaker and
//! indirect: each crafted image (counts at 0xFFFFFFFF, lengths past the file, offsets that wrap) must
//! end in an `Err`, not a panic or an abort, and the source wrapper below records the largest single
//! read and the total read; a buffer sized from a field would show as a read far over the 1 MB the
//! largest legal item takes (2.6.1.2) or as an out-of-memory abort. It does not show that no
//! allocation was made from a field.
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

use std::cell::Cell;

use common::{ImageBuilder, MB, STATE_FULLY_PRESENT, STATE_PARTIALLY_PRESENT, braced, locator};
use vhdkit::crc32c::checksum;
use vhdkit::disk::{Image, OpenOptions};
use vhdkit::inspect::{Limits, inspect};
use vhdkit::{ByteSource, Error};

/// Records the largest single read and the total bytes read.
struct Watch<'a> {
    bytes: &'a [u8],
    largest: Cell<usize>,
    total: Cell<u64>,
}

impl<'a> Watch<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            largest: Cell::new(0),
            total: Cell::new(0),
        }
    }
}

impl ByteSource for Watch<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.largest.set(self.largest.get().max(buf.len()));
        self.total.set(self.total.get() + buf.len() as u64);
        self.bytes.read_at(offset, buf)
    }
}

fn put32(img: &mut [u8], at: usize, v: u32) {
    img[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(img: &mut [u8], at: usize, v: u64) {
    img[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn reseal(img: &mut [u8], at: usize, len: usize) {
    img[at + 4..at + 8].fill(0);
    let crc = checksum(&img[at..at + len]);
    put32(img, at + 4, crc);
}

fn reseal_headers(img: &mut [u8]) {
    reseal(img, 65536, 4096);
    reseal(img, 131072, 4096);
}

fn reseal_tables(img: &mut [u8]) {
    reseal(img, 196608, 65536);
    reseal(img, 262144, 65536);
}

/// The metadata region starts at 1 MB + the BAT region (1 MB for these small disks).
const META: usize = 2 * (1 << 20);
/// Item `i` sits at 64 KB + 4 KB * i in the region (`tests/common/mod.rs`).
const fn item(i: usize) -> usize {
    META + 65536 + 4096 * i
}

fn dynamic() -> Vec<u8> {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.present_block(0, |i| i as u8);
    b.present_block(2, |i| (i >> 3) as u8);
    b.build()
}

fn differencing() -> Vec<u8> {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("parent_linkage", &braced(common::guid(7))),
        ("relative_path", "p.vhdx"),
    ]));
    let m = b.present_block(1, |i| i as u8);
    b.set_payload(1, STATE_PARTIALLY_PRESENT, m);
    b.set_bitmap(0, &[0xF0, 0x0F]);
    b.present_block(3, |i| i as u8);
    b.build()
}

/// Open, plan and read the whole disk, and scan the BAT: every way into the structures.
fn exercise(img: &[u8]) -> Result<(), Error> {
    let image = Image::open(img, &OpenOptions::new())?;
    for extent in image.plan_read(0, image.virtual_size())? {
        extent?;
    }
    image.validate_bat(1 << 16, 1 << 10)?;
    let mut buf = vec![0u8; 8192];
    for at in [0, MB - 4096, 2 * MB + 5, 4 * MB - 8192] {
        let _ = image.read_at(at.min(image.virtual_size() - 8192), &mut buf);
    }
    Ok(())
}

struct Case {
    name: &'static str,
    diff: bool,
    damage: fn(&mut Vec<u8>),
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "region entry count 0xFFFFFFFF",
            diff: false,
            damage: |i| {
                put32(i, 196608 + 8, 0xFFFF_FFFF);
                put32(i, 262144 + 8, 0xFFFF_FFFF);
                reseal_tables(i);
            },
        },
        Case {
            name: "region entry count 2048",
            diff: false,
            damage: |i| {
                put32(i, 196608 + 8, 2048);
                put32(i, 262144 + 8, 2048);
                reseal_tables(i);
            },
        },
        Case {
            name: "BAT region length 0xFFF00000",
            diff: false,
            damage: |i| {
                put32(i, 196608 + 16 + 24, 0xFFF0_0000);
                put32(i, 262144 + 16 + 24, 0xFFF0_0000);
                reseal_tables(i);
            },
        },
        Case {
            name: "BAT region offset wraps",
            diff: false,
            damage: |i| {
                put64(i, 196608 + 16 + 16, 0xFFFF_FFFF_FFF0_0000);
                put64(i, 262144 + 16 + 16, 0xFFFF_FFFF_FFF0_0000);
                reseal_tables(i);
            },
        },
        Case {
            name: "regions overlap",
            diff: false,
            damage: |i| {
                put64(i, 196608 + 48 + 16, 1 << 20);
                put64(i, 262144 + 48 + 16, 1 << 20);
                reseal_tables(i);
            },
        },
        Case {
            name: "metadata entry count 0xFFFF",
            diff: false,
            damage: |i| i[META + 10..META + 12].copy_from_slice(&0xFFFFu16.to_le_bytes()),
        },
        Case {
            name: "metadata item length 0xFFFFFFFF",
            diff: false,
            damage: |i| put32(i, META + 32 + 20, 0xFFFF_FFFF),
        },
        Case {
            name: "metadata item offset 0xFFFFFFF0",
            diff: false,
            damage: |i| put32(i, META + 32 + 16, 0xFFFF_FFF0),
        },
        Case {
            name: "virtual disk size u64::MAX",
            diff: false,
            damage: |i| put64(i, item(1), u64::MAX),
        },
        Case {
            name: "block size 0xFFFFFFFF",
            diff: false,
            damage: |i| put32(i, item(0), 0xFFFF_FFFF),
        },
        Case {
            name: "BAT entry offset 2^44-1 MB",
            diff: false,
            damage: |i| {
                put64(
                    i,
                    MB as usize,
                    STATE_FULLY_PRESENT | (((1u64 << 44) - 1) << 20),
                );
            },
        },
        Case {
            name: "log offset and length wrap",
            diff: false,
            damage: |i| {
                i[65536 + 48..65536 + 64].fill(1);
                i[131072 + 48..131072 + 64].fill(1);
                put32(i, 65536 + 68, 0xFFF0_0000);
                put64(i, 65536 + 72, 0xFFFF_FFFF_FFF0_0000);
                put32(i, 131072 + 68, 0xFFF0_0000);
                put64(i, 131072 + 72, 0xFFFF_FFFF_FFF0_0000);
                reseal_headers(i);
            },
        },
        Case {
            name: "header version 2",
            diff: false,
            damage: |i| {
                i[65536 + 66] = 2;
                i[131072 + 66] = 2;
                reseal_headers(i);
            },
        },
        Case {
            name: "truncated to the header section",
            diff: false,
            damage: |i| i.truncate(1 << 20),
        },
        Case {
            name: "truncated inside the BAT",
            diff: false,
            damage: |i| i.truncate((1 << 20) + 16),
        },
        Case {
            name: "parent locator count 0xFFFF",
            diff: true,
            damage: |i| i[item(5) + 18..item(5) + 20].copy_from_slice(&0xFFFFu16.to_le_bytes()),
        },
        Case {
            name: "parent locator key length 0xFFFE",
            diff: true,
            damage: |i| {
                i[item(5) + 20 + 8..item(5) + 20 + 10].copy_from_slice(&0xFFFEu16.to_le_bytes());
            },
        },
        Case {
            name: "bitmap entry offset past the end, block partially present",
            diff: true,
            damage: |i| {
                // payload entry 1 is partially present (kept); point bitmap entry 4096 past the end.
                put64(
                    i,
                    MB as usize + 8 * 4096,
                    STATE_FULLY_PRESENT | (1u64 << 40),
                );
            },
        },
    ]
}

#[test]
fn crafted_counts_and_lengths_error_without_allocating() {
    for case in cases() {
        let mut img = if case.diff { differencing() } else { dynamic() };
        (case.damage)(&mut img);
        let watch = Watch::new(&img);
        let opened = Image::open(&watch, &OpenOptions::new());
        // The largest legal item is 1 MB (2.6.1.2): a read bigger than that was sized by a field.
        assert!(
            watch.largest.get() <= 1 << 20,
            "{}: a single read of {} bytes",
            case.name,
            watch.largest.get()
        );
        drop(opened);
        assert!(exercise(&img).is_err(), "{}: exercise gave Ok", case.name);
        let watch = Watch::new(&img);
        // `inspect` reads no BAT entry of a differencing image (it never reads payload), so the
        // damaged bitmap entry is outside what it looks at.
        let inspect_sees = !case.name.starts_with("bitmap entry");
        assert_eq!(
            inspect(&watch, Limits::default()).is_err(),
            inspect_sees,
            "{}: inspect",
            case.name
        );
        assert!(
            watch.largest.get() <= 1 << 20,
            "{}: inspect read",
            case.name
        );
        assert!(watch.total.get() <= 8 << 20, "{}: inspect total", case.name);
    }
}

#[test]
fn undamaged_images_pass_the_same_exercise() {
    // The control for the table above: the harness itself does not fail a valid image.
    assert!(exercise(&dynamic()).is_ok());
    assert!(exercise(&differencing()).is_ok());
    assert!(inspect(dynamic().as_slice(), Limits::default()).is_ok());
}

/// Run every entry point over `img`; the result is irrelevant, only that nothing panics.
fn poke(img: &[u8]) {
    let _ = exercise(img);
    let _ = Image::open(img, &OpenOptions::new().with_log_replay(true));
    let _ = inspect(img, Limits::default());
}

#[test]
fn truncation_and_bitflip_sweep_never_panics() {
    for base in [dynamic(), differencing()] {
        // Truncation at every structure boundary (and one byte either side of each).
        let boundaries = [
            0usize,
            8,
            520,
            4096,
            65536,
            65536 + 4096,
            131072,
            131072 + 4096,
            196608,
            196608 + 16,
            196608 + 80,
            196608 + 65536,
            262144,
            262144 + 65536,
            1 << 20,
            (1 << 20) + 8,
            (1 << 20) + 8 * 4097,
            // BAT: the last payload entry and the end of the entries (4 payload entries and
            // one sector bitmap entry for the 4 MB disk).
            (1 << 20) + 8 * 4,
            (1 << 20) + 8 * 5,
            META,
            META + 32,
            META + 32 + 32 * 6,
            META + 65536,
            item(1),
            item(5),
            item(5) + 20,
            // The first payload block starts where the metadata region ends and is 1 MB long.
            META + (1 << 20),
            META + (2 << 20),
            base.len() - 1,
        ];
        let mut boundaries = boundaries.to_vec();
        boundaries.sort_unstable();
        boundaries.dedup();
        for b in boundaries {
            for cut in [b.saturating_sub(1), b, b + 1] {
                if cut <= base.len() {
                    poke(&base[..cut]);
                }
            }
        }
        // Flip every byte of each small structure: the first bytes of both headers, both region
        // tables, the metadata table, the six items, the locator, and the first BAT entries.
        let windows: [(usize, usize); 8] = [
            (0, 24),
            (65536, 96),
            (131072, 96),
            (196608, 16 + 32 * 2 + 8),
            (262144, 16 + 32 * 2 + 8),
            (MB as usize, 8 * 6),
            (MB as usize + 8 * 4096, 8),
            (META, 32 + 32 * 6),
        ];
        let mut positions: Vec<usize> = windows.iter().flat_map(|&(at, n)| at..at + n).collect();
        for i in 0..6 {
            positions.extend(item(i)..item(i) + 64);
        }
        for at in positions {
            let mut img = base.clone();
            img[at] ^= 0xFF;
            poke(&img);
            // Again with the checksums repaired, so the damaged field itself is reached.
            reseal_headers(&mut img);
            reseal_tables(&mut img);
            poke(&img);
        }
    }
}
