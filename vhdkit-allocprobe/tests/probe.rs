//! The allocation probe for ROADMAP row `vhdx.hostile.alloc`: a table of crafted hostile images run
//! through `inspect`, `Image::open` (log replay off and on) and `plan_read` / `read_at` under a
//! counting global allocator, asserting a bound on the largest single allocation and on the peak
//! live bytes of each run.
//!
//! Every image is **derived**: built by the library's test builder (`tests/common`, from
//! `docs/sources.md` R1 to R6, R8, R12) and then damaged, none is a capture.
//!
//! One `#[test]` only. The allocator is process-wide, so a second test running in parallel would
//! pollute the counters; the cases run one after another and each run resets them. The source is a
//! `&[u8]`, so reading allocates nothing on the caller's side, and the image, the read buffer and
//! the case table are all built before the reset.
//!
//! Bounds, and why they are these numbers (the table is printed with `--nocapture`):
//!
//! - `inspect` and `open` without replay hold no structure bigger than a metadata item (at most the
//!   1 MB metadata region, 2.6.1.2) or a BAT chunk; a single allocation over [`SINGLE_PLAIN`] means a
//!   field sized it. The peak is bounded by [`PEAK_PLAIN`].
//! - `open` with replay may hold an overlay of at most the replay cap (`DEFAULT_OVERLAY_CAP`, 64 MiB)
//!   plus the structures above; the bounds are [`SINGLE_REPLAY`] and [`PEAK_REPLAY`]. They are
//!   file-derived in that the cap is the caller's budget, not a field: a hostile image must stay
//!   under it.

#![allow(
    clippy::cast_possible_truncation,
    clippy::unreadable_literal,
    clippy::too_many_lines,
    clippy::type_complexity,
    dead_code
)]

#[path = "../../tests/common/mod.rs"]
mod common;

use std::hint::black_box;

use common::{ImageBuilder, MB, STATE_FULLY_PRESENT, STATE_PARTIALLY_PRESENT, braced, locator};
use vhdkit::crc32c::checksum;
use vhdkit::disk::{Image, OpenOptions};
use vhdkit::inspect::{Limits, inspect};
use vhdkit_allocprobe::counting_alloc::{Counting, Stats};

#[global_allocator]
static ALLOC: Counting = Counting::new();

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;

/// Largest single allocation without replay. The biggest item is a parent locator of at most the
/// 1 MiB the builder's metadata region holds; its entry `Vec` is sized from the count only after the
/// count is checked against the item (`count * 12 <= item length`), and an `Entry` is 48 bytes, so
/// it is at most 4 x the item (the probe measured 3,145,680 bytes for 65,535 entries), plus the item
/// buffer itself and slack. A single allocation over this was sized by an unchecked field.
const SINGLE_PLAIN: u64 = 5 * MIB;
/// Peak live bytes without replay: the item, the entry `Vec`, the decoded strings (their sum is
/// capped at the item length) and per-string overhead, the BAT scan sets, slack.
const PEAK_PLAIN: u64 = 16 * MIB;
/// With replay on: the 64 MiB overlay cap and the structures above.
const SINGLE_REPLAY: u64 = 64 * MIB + SINGLE_PLAIN;
/// With replay on, the cap twice over (the write list and the segment index) and the structures.
const PEAK_REPLAY: u64 = 2 * 64 * MIB + PEAK_PLAIN;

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

/// The metadata region of the 4 MB test disks.
const META: usize = 2 * (1 << 20);

/// Item `i` sits at 64 KB + 4 KB * i in the metadata region.
const fn item(i: usize) -> usize {
    META + 65536 + 4096 * i
}

fn dynamic() -> Vec<u8> {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.present_block(0, |i| i as u8);
    b.present_block(2, |i| (i >> 3) as u8);
    b.build()
}

fn base() -> ImageBuilder {
    ImageBuilder::new(4 * MB, 1 << 20, 512)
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

/// A differencing image whose locator item is `item`, placed 128 KB into the metadata region.
fn with_locator(item: &[u8]) -> Vec<u8> {
    let b = base().differencing(locator(&[
        ("relative_path", r".\p.vhdx"),
        ("parent_linkage", &braced(common::guid(1))),
    ]));
    let mut img = b.build();
    let m = usize::try_from(b.metadata_offset()).unwrap();
    assert!(131_072 + item.len() <= 1 << 20);
    img[m + 131_072..m + 131_072 + item.len()].copy_from_slice(item);
    let at = m + 32 + 32 * 5;
    put32(&mut img, at + 16, 131_072);
    put32(&mut img, at + 20, u32::try_from(item.len()).unwrap());
    img
}

fn locator_header(count: u16) -> Vec<u8> {
    let mut v = vec![0u8; 20];
    v[..16].copy_from_slice(vhdkit::Guid::LOCATOR_TYPE_VHDX.as_bytes());
    v[18..20].copy_from_slice(&count.to_le_bytes());
    v
}

fn loc_entry(v: &mut [u8], i: usize, ko: u32, vo: u32, kl: u16, vl: u16) {
    let at = 20 + 12 * i;
    put32(v, at, ko);
    put32(v, at + 4, vo);
    v[at + 8..at + 10].copy_from_slice(&kl.to_le_bytes());
    v[at + 10..at + 12].copy_from_slice(&vl.to_le_bytes());
}

/// A locator of `count` entries all with the given offsets and lengths, padded to the largest item
/// the 128 KB slot holds.
fn locator_with(count: u16, ko: u32, vo: u32, kl: u16, vl: u16) -> Vec<u8> {
    let mut v = locator_header(count);
    v.resize(786_460 + 64, 0x41);
    for i in 0..usize::from(count) {
        loc_entry(&mut v, i, ko, vo, kl, vl);
    }
    v
}

/// Many distinct one-character keys, each value the same 64 KB string shared by every entry.
fn amplifying_locator(count: u16) -> Vec<u8> {
    let table = 20 + 12 * usize::from(count);
    let keys = table;
    let filler = keys + 2 * usize::from(count);
    let mut v = locator_header(count);
    v.resize(table, 0);
    for i in 0..usize::from(count) {
        v.extend_from_slice(&(u16::try_from(i).unwrap() + 1).to_le_bytes());
    }
    for _ in 0..32_767 {
        v.extend_from_slice(&0x61u16.to_le_bytes());
    }
    for i in 0..usize::from(count) {
        loc_entry(
            &mut v,
            i,
            u32::try_from(keys + 2 * i).unwrap(),
            u32::try_from(filler).unwrap(),
            2,
            65_534,
        );
    }
    v
}

fn patch_headers(img: &mut [u8], f: impl Fn(&mut [u8])) {
    for at in [65_536usize, 131_072] {
        f(&mut img[at..at + 4096]);
        reseal(img, at, 4096);
    }
}

/// A valid image with a non-zero `LogGuid` and a 3 MiB log of `fill` bytes behind a `loge` signature
/// whose length fields are `u32::MAX`.
fn garbage_log(fill: u8) -> Vec<u8> {
    let mut b = base();
    let mut log = vec![fill; 3 << 20];
    log[..4].copy_from_slice(b"loge");
    put32(&mut log, 8, u32::MAX);
    put32(&mut log, 24, u32::MAX);
    b.set_log(&log);
    b.build()
}

type Make = Box<dyn Fn() -> Vec<u8>>;

fn damaged(diff: bool, f: fn(&mut Vec<u8>)) -> Make {
    Box::new(move || {
        let mut img = if diff { differencing() } else { dynamic() };
        f(&mut img);
        img
    })
}

fn cases() -> Vec<(String, Make)> {
    let mut v: Vec<(String, Make)> = Vec::new();
    let mut add = |name: &str, make: Make| v.push((name.to_owned(), make));

    add("control: valid dynamic", Box::new(dynamic));
    add("control: valid differencing", Box::new(differencing));

    // Region table.
    add(
        "region entry count 0xFFFFFFFF",
        damaged(false, |i| {
            put32(i, 196608 + 8, 0xFFFF_FFFF);
            put32(i, 262144 + 8, 0xFFFF_FFFF);
            reseal_tables(i);
        }),
    );
    for n in [2047u32, 2048] {
        add(
            &format!("region entry count {n}"),
            Box::new(move || {
                let mut i = dynamic();
                put32(&mut i, 196608 + 8, n);
                put32(&mut i, 262144 + 8, n);
                reseal_tables(&mut i);
                i
            }),
        );
    }
    add(
        "BAT region length 0xFFF00000",
        damaged(false, |i| {
            put32(i, 196608 + 16 + 24, 0xFFF0_0000);
            put32(i, 262144 + 16 + 24, 0xFFF0_0000);
            reseal_tables(i);
        }),
    );
    add(
        "BAT region offset wraps",
        damaged(false, |i| {
            put64(i, 196608 + 16 + 16, 0xFFFF_FFFF_FFF0_0000);
            put64(i, 262144 + 16 + 16, 0xFFFF_FFFF_FFF0_0000);
            reseal_tables(i);
        }),
    );
    add(
        "regions overlap",
        damaged(false, |i| {
            put64(i, 196608 + 48 + 16, 1 << 20);
            put64(i, 262144 + 48 + 16, 1 << 20);
            reseal_tables(i);
        }),
    );

    // Metadata table and items.
    for n in [0xFFFFu16, 2047, 2048] {
        add(
            &format!("metadata entry count {n}"),
            Box::new(move || {
                let mut i = dynamic();
                i[META + 10..META + 12].copy_from_slice(&n.to_le_bytes());
                i
            }),
        );
    }
    add(
        "metadata item length 0xFFFFFFFF",
        damaged(false, |i| put32(i, META + 32 + 20, 0xFFFF_FFFF)),
    );
    add(
        "metadata item length 0x7FFFFFFF",
        damaged(false, |i| put32(i, META + 32 + 20, 0x7FFF_FFFF)),
    );
    add(
        "metadata item offset 0xFFFFFFF0",
        damaged(false, |i| put32(i, META + 32 + 16, 0xFFFF_FFF0)),
    );
    // The Parent Locator is the one item with no fixed size, so its length is the one that would
    // size a buffer directly.
    for len in [0xFFFF_FFFFu32, 0x7FFF_FFFF, 0x0010_0001] {
        add(
            &format!("locator item length {len:#x}"),
            Box::new(move || {
                let mut i = differencing();
                put32(&mut i, META + 32 + 32 * 5 + 20, len);
                i
            }),
        );
    }
    add(
        "virtual disk size u64::MAX",
        damaged(false, |i| put64(i, item(1), u64::MAX)),
    );
    add(
        "block size 0xFFFFFFFF",
        damaged(false, |i| put32(i, item(0), 0xFFFF_FFFF)),
    );
    add(
        "BAT entry offset 2^44-1 MB",
        damaged(false, |i| {
            put64(
                i,
                MB as usize,
                STATE_FULLY_PRESENT | (((1u64 << 44) - 1) << 20),
            );
        }),
    );
    add(
        "bitmap entry offset past the end",
        damaged(true, |i| {
            put64(
                i,
                MB as usize + 8 * 4096,
                STATE_FULLY_PRESENT | (1u64 << 40),
            );
        }),
    );
    add(
        "truncated to the header section",
        damaged(false, |i| i.truncate(1 << 20)),
    );
    add(
        "truncated inside the BAT",
        damaged(false, |i| i.truncate((1 << 20) + 16)),
    );

    // Geometry: huge virtual sizes with tiny blocks, from a small file.
    for (n, (size, block, lss)) in [
        (1u64 << 46, 1u32 << 20, 512u32),
        (1 << 46, 1 << 20, 4096),
        (1 << 46, 1 << 19, 512),
        (u64::MAX, 1 << 20, 512),
        ((1 << 46) + 512, 1 << 20, 512),
        (1 << 46, 1 << 20, 0),
        (1 << 46, 1 << 20, u32::MAX),
        (1 << 46, u32::MAX, 512),
    ]
    .into_iter()
    .enumerate()
    {
        add(
            &format!("geometry {n}: size 2^{} block {block:#x} lss {lss}", {
                u64::BITS - 1 - size.max(1).leading_zeros()
            }),
            Box::new(move || {
                let mut i = dynamic();
                put32(&mut i, item(0), block);
                put64(&mut i, item(1), size);
                put32(&mut i, item(3), lss);
                i
            }),
        );
    }
    add(
        "BAT region claims the 64 TB geometry's BAT past the file",
        damaged(false, |i| {
            put64(i, item(1), 1 << 46);
            for at in [196_608usize, 262_144] {
                put64(i, at + 16 + 16, 1 << 20);
                put32(i, at + 16 + 24, 0xFFF0_0000);
                reseal(i, at, 65_536);
            }
        }),
    );
    add(
        "valid 64 TB disk, 256 MB blocks (2 MB BAT)",
        Box::new(|| ImageBuilder::new(1 << 46, 1 << 28, 512).build()),
    );

    // Header log fields with a non-zero LogGuid, then garbage logs.
    for (n, (len, off)) in [
        (u32::MAX, u64::MAX),
        (0xFFF0_0000, 1u64 << 62),
        (0xFFF0_0000, 1 << 20),
        (1 << 20, 0xFFFF_FFFF_FFF0_0000),
        (1 << 20, 1 << 20),
        (0, 1 << 40),
    ]
    .into_iter()
    .enumerate()
    {
        add(
            &format!("log extent {n}: length {len:#x} offset {off:#x}"),
            Box::new(move || {
                let mut img = base().build();
                patch_headers(&mut img, |h| {
                    h[48..64].copy_from_slice(&[0x5A; 16]);
                    put32(h, 68, len);
                    put64(h, 72, off);
                });
                img
            }),
        );
    }
    for fill in [0xFFu8, 0xA5, 0x00] {
        add(
            &format!("garbage 3 MiB log, fill {fill:#04x}, loge lengths u32::MAX"),
            Box::new(move || garbage_log(fill)),
        );
    }
    add(
        "log offset and length wrap (both headers)",
        damaged(false, |i| {
            i[65536 + 48..65536 + 64].fill(1);
            i[131072 + 48..131072 + 64].fill(1);
            for at in [65536usize, 131072] {
                put32(i, at + 68, 0xFFF0_0000);
                put64(i, at + 72, 0xFFFF_FFFF_FFF0_0000);
            }
            reseal_headers(i);
        }),
    );

    // Parent locator: counts, offsets, lengths, strings sharing bytes.
    add(
        "locator count 0xFFFF (item in the metadata)",
        damaged(true, |i| {
            i[item(5) + 18..item(5) + 20].copy_from_slice(&0xFFFFu16.to_le_bytes());
        }),
    );
    add(
        "locator key length 0xFFFE",
        damaged(true, |i| {
            i[item(5) + 20 + 8..item(5) + 20 + 10].copy_from_slice(&0xFFFEu16.to_le_bytes());
        }),
    );
    for (n, (count, ko, vo, kl, vl)) in [
        (65_535u16, 0u32, 0u32, 0u16, 0u16),
        (65_535, u32::MAX, u32::MAX, u16::MAX, u16::MAX),
        (65_535, 786_460, 786_460, 2, 2),
        (65_535, 20, 20, 2, 2),
        (1, u32::MAX, 20, 4, 4),
        (1, 20, u32::MAX, 4, 4),
        (1, 4_294_967_294, 4_294_967_294, 65_534, 65_534),
        (1000, 100, 100, u16::MAX - 1, u16::MAX - 1),
        (2047, 100, 100, 100, 100),
        (2048, 100, 100, 100, 100),
    ]
    .into_iter()
    .enumerate()
    {
        add(
            &format!("locator {n}: count {count} offsets {ko:#x}/{vo:#x} lengths {kl}/{vl}"),
            Box::new(move || with_locator(&locator_with(count, ko, vo, kl, vl))),
        );
    }
    add(
        "locator count 65535, table larger than the item",
        Box::new(|| {
            let mut v = locator_header(65_535);
            v.resize(4096, 0);
            with_locator(&v)
        }),
    );
    for count in [3_000u16, 50_000] {
        add(
            &format!("locator strings share bytes, {count} entries x 64 KB"),
            Box::new(move || with_locator(&amplifying_locator(count))),
        );
    }
    v
}

/// What a run did, for the printed table.
fn outcome<T, E: std::fmt::Debug>(r: &Result<T, E>) -> &'static str {
    if r.is_ok() { "ok" } else { "err" }
}

/// Reset, run `f`, and return its stats and a one-word outcome. The closure's result is dropped
/// inside the measured region so frees are counted too.
fn measure(f: impl FnOnce() -> &'static str) -> (Stats, &'static str) {
    ALLOC.reset();
    let what = f();
    (ALLOC.stats(), what)
}

/// Plan and walk the whole disk, read a few ranges and scan the BAT: every way into the structures
/// after an open. The first read buffer is made by the caller, outside the measurement.
fn exercise<S: vhdkit::ByteSource>(image: &Image<S>, buf: &mut [u8]) -> &'static str {
    let size = image.virtual_size();
    let mut ok = true;
    match image.plan_read(0, size) {
        // Walk at most 4096 extents: a 64 TB disk of 1 MB blocks has 64 M.
        Ok(plan) => {
            for e in plan.take(4096) {
                ok &= e.is_ok();
            }
        }
        Err(_) => ok = false,
    }
    ok &= image.validate_bat(1 << 16, 1 << 10).is_ok();
    let len = buf.len() as u64;
    if size >= len {
        for at in [0, size / 2, size - len] {
            // A differencing image without its parent cannot serve every range: not a failure here.
            let _ = image.read_at(at, buf);
        }
    }
    if ok { "ok" } else { "err" }
}

struct Row {
    case: String,
    path: &'static str,
    stats: Stats,
    what: &'static str,
}

#[test]
fn hostile_images_never_allocate_from_an_unchecked_field() {
    // A control for the probe itself: it sees a 3 MiB allocation and does not see a 1 KiB one.
    let (s, _) = measure(|| {
        let v = black_box(vec![7u8; 3 << 20]);
        black_box(&v);
        "probe"
    });
    assert!(s.max_single >= 3 * MIB && s.max_single < 4 * MIB, "{s:?}");
    assert!(s.peak_live >= 3 * MIB, "{s:?}");

    let mut rows: Vec<Row> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut buf = vec![0u8; 8192];

    for (name, make) in cases() {
        let img = make();
        let src: &[u8] = img.as_slice();
        let mut check = |path: &'static str, single_cap: u64, peak_cap: u64, run: Stats, what| {
            if run.max_single > single_cap || run.peak_live > peak_cap {
                failures.push(format!(
                    "{name} [{path}]: max single {} (cap {single_cap}), peak {} (cap {peak_cap})",
                    run.max_single, run.peak_live
                ));
            }
            rows.push(Row {
                case: name.clone(),
                path,
                stats: run,
                what,
            });
        };

        // inspect
        let (s, w) = measure(|| outcome(&black_box(inspect(black_box(src), Limits::default()))));
        check("inspect", SINGLE_PLAIN, PEAK_PLAIN, s, w);

        // open, replay off
        let (s, w) =
            measure(|| outcome(&black_box(Image::open(black_box(src), &OpenOptions::new()))));
        check("open", SINGLE_PLAIN, PEAK_PLAIN, s, w);

        // open, replay on
        let replay = OpenOptions::new().with_log_replay(true);
        let (s, w) = measure(|| outcome(&black_box(Image::open(black_box(src), &replay))));
        check("open+replay", SINGLE_REPLAY, PEAK_REPLAY, s, w);

        // plan_read, read_at and validate_bat on an image opened outside the measurement.
        if let Ok(image) = Image::open(src, &OpenOptions::new()) {
            let (s, w) = measure(|| exercise(&image, &mut buf));
            check("plan+read", SINGLE_PLAIN, PEAK_PLAIN, s, w);
        }
        if let Ok(image) = Image::open(src, &replay) {
            let (s, w) = measure(|| exercise(&image, &mut buf));
            check("plan+read (replayed)", SINGLE_REPLAY, PEAK_REPLAY, s, w);
        }
    }

    println!(
        "{:<62} {:<22} {:>12} {:>12} {:>6} result",
        "case", "path", "max single", "peak live", "calls"
    );
    for r in &rows {
        println!(
            "{:<62} {:<22} {:>12} {:>12} {:>6} {}",
            r.case, r.path, r.stats.max_single, r.stats.peak_live, r.stats.calls, r.what
        );
    }
    let worst = |path: &str| {
        rows.iter()
            .filter(|r| r.path == path)
            .map(|r| (r.stats.max_single, r.stats.peak_live))
            .fold((0, 0), |(a, b), (c, d)| (a.max(c), b.max(d)))
    };
    for p in [
        "inspect",
        "open",
        "open+replay",
        "plan+read",
        "plan+read (replayed)",
    ] {
        let (a, b) = worst(p);
        println!(
            "worst {p}: max single {a} ({} KiB), peak {b} ({} KiB)",
            a / KIB,
            b / KIB
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    // The controls must still open and read: the harness does not fail a valid image.
    assert!(
        rows.iter()
            .filter(|r| r.case.starts_with("control") && r.path != "open+replay")
            .all(|r| r.what == "ok"),
        "a control failed"
    );
}
