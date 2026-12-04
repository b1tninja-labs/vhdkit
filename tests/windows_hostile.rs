//! Hostile-input sweeps over images shaped like the ones Windows writes (`ImageBuilder::windows_layout`):
//! the truncation and bit-flip sweeps of `tests/hostile.rs` with this layout's boundaries (reserved
//! log at 1 MiB, metadata at 2 MiB, BAT at 3 MiB, items packed from 0x10000, the locator at 0x10028,
//! unaligned), and the cases only this layout has: a foreign log whose entries claim huge counts, a
//! stale table entry past `EntryCount`, and a Windows-style locator with a huge or path-traversing
//! string. Every image is hand-built by `tests/common/mod.rs`; none is a capture.
//!
//! The library has no counting allocator (`unsafe` is forbidden), so "does not allocate from a
//! field" is shown the way `tests/hostile.rs` shows it: the source wrapper records every read, and a
//! read sized or placed by a hostile field would show as a read over the legal maximum or inside
//! the region that must not be scanned.
#![allow(
    clippy::cast_possible_truncation,
    clippy::unreadable_literal,
    clippy::doc_markdown,
    clippy::large_stack_arrays,
    clippy::too_many_lines,
    clippy::items_after_statements
)]

mod common;

use std::cell::{Cell, RefCell};

use common::{ImageBuilder, MB, PathOpener, braced, guid, locator, windows_locator};
use vhdkit::crc32c::checksum;
use vhdkit::disk::{Extent, Image, OpenOptions};
use vhdkit::inspect::{Limits, inspect};
use vhdkit::parent::PathKind;
use vhdkit::{ByteSource, Error};

const MBU: usize = 1 << 20;
const LOG: usize = MBU;
const META: usize = 2 * MBU;
const BAT: usize = 3 * MBU;
/// The first metadata item of the Windows layout.
const ITEMS: usize = META + 0x10000;
/// The locator item: after FileParameters (8), size (8), sector sizes (4 + 4) and the ID (16).
const LOCATOR: usize = ITEMS + 0x28;
const ABSOLUTE: &str = r"D:\vms\parent.vhdx";
const VOLUME: &str = r"\\?\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}\vms\parent.vhdx";

/// Records every read: the largest, the total and the ranges.
struct Watch<'a> {
    bytes: &'a [u8],
    largest: Cell<usize>,
    total: Cell<u64>,
    reads: RefCell<Vec<(u64, usize)>>,
}

impl<'a> Watch<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            largest: Cell::new(0),
            total: Cell::new(0),
            reads: RefCell::new(Vec::new()),
        }
    }

    /// Whether any read overlapped `[start, end)`.
    fn touched(&self, start: u64, end: u64) -> bool {
        self.reads
            .borrow()
            .iter()
            .any(|&(at, len)| len != 0 && at < end && at + len as u64 > start)
    }
}

impl ByteSource for Watch<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.largest.set(self.largest.get().max(buf.len()));
        self.total.set(self.total.get() + buf.len() as u64);
        self.reads.borrow_mut().push((offset, buf.len()));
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

fn base() -> ImageBuilder {
    ImageBuilder::new(4 * MB, 1 << 20, 512).windows_layout()
}

/// The parent of the children below: its `DataWriteGuid` is what the locator's linkage names.
fn parent_image() -> Vec<u8> {
    let mut b = base();
    b.data_write = guid(7);
    b.present_block(0, |i| i as u8);
    b.build()
}

fn dynamic() -> Vec<u8> {
    let mut b = base();
    b.present_block(0, |i| i as u8);
    b.present_block(2, |i| (i >> 3) as u8);
    b.build()
}

fn child_with(locator_bytes: Vec<u8>) -> Vec<u8> {
    let mut b = base().differencing(locator_bytes);
    b.file_write = guid(0xC3);
    b.present_block(1, |i| i as u8);
    b.set_bitmap(0, &[0xF0, 0x0F]);
    b.present_block(3, |i| i as u8);
    b.build()
}

fn win_locator() -> Vec<u8> {
    windows_locator(guid(7), ABSOLUTE, "p.vhdx", VOLUME)
}

fn differencing() -> Vec<u8> {
    child_with(win_locator())
}

/// A reader error is a typed one; the byte source of these tests never fails.
fn typed(r: Result<(), Error>) {
    if let Err(e) = r {
        assert!(!matches!(e, Error::Source), "a slice read reported Source");
    }
}

/// Open, plan and read the whole disk, and scan the BAT.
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

/// The same through a chain, so the locator's strings and the linkage are reached.
fn exercise_chain(img: &[u8], parent: &[u8]) -> Result<(), Error> {
    let mut opener = PathOpener::new(vec![("p.vhdx", parent)]);
    let image = Image::open_chain(img, &OpenOptions::new(), &mut opener)?;
    let mut buf = vec![0u8; 4096];
    image.read_at(0, &mut buf)?;
    for extent in image.plan_read(0, image.virtual_size())? {
        extent?;
    }
    Ok(())
}

/// Every entry point over `img`; only that nothing panics and every error is typed.
fn poke(img: &[u8], parent: Option<&[u8]>) {
    typed(exercise(img));
    typed(Image::open(img, &OpenOptions::new().with_log_replay(true)).map(drop));
    typed(inspect(img, Limits::default()).map(drop));
    if let Some(p) = parent {
        typed(exercise_chain(img, p));
    }
}

fn sweep_boundaries(len: usize, entries: usize) -> Vec<usize> {
    let mut v = vec![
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
        // The reserved log: its two entries, their data sector, the end of the region.
        LOG,
        LOG + 64,
        LOG + 4096,
        LOG + 4096 + 64 + 32 * 16,
        LOG + 8192,
        LOG + 12288,
        META,
        META + 32,
        META + 32 + 32 * 5,
        // The stale copy past the table's count.
        META + 32 + 32 * 6,
        META + 32 + 32 * 7,
        META + 65536,
        ITEMS + 8,
        ITEMS + 16,
        ITEMS + 0x18,
        ITEMS + 0x28 - 1,
        // The locator, unaligned, then inside its entries and strings.
        LOCATOR,
        LOCATOR + 20,
        LOCATOR + 20 + 12 * 5,
        LOCATOR + 120,
        LOCATOR + 300,
        BAT,
        BAT + 8,
        BAT + 8 * entries,
        BAT + 8 * entries + 8,
        BAT + MBU,
        // Payload: 1 MiB blocks after the 1 MiB BAT.
        4 * MBU,
        5 * MBU,
        6 * MBU,
        len - 1,
    ];
    v.sort_unstable();
    v.dedup();
    v
}

#[test]
fn windows_layout_truncation_sweep_never_panics() {
    let parent = parent_image();
    for (base, entries, diff) in [(dynamic(), 4, false), (differencing(), 4097, true)] {
        let p = diff.then_some(parent.as_slice());
        for b in sweep_boundaries(base.len(), entries) {
            for cut in [b.saturating_sub(1), b, b + 1] {
                if cut < base.len() {
                    poke(&base[..cut], p);
                    // Any cut loses payload or structure the full read needs: an error, not a
                    // short read or a panic.
                    assert!(
                        exercise(&base[..cut]).is_err(),
                        "diff {diff}: cut at {cut} read cleanly"
                    );
                }
            }
        }
        poke(&base, p);
        assert!(exercise(&base).is_ok());
    }
}

/// Flip `positions` one at a time (in place, restored afterwards), poking the damaged image with
/// and without the checksums repaired.
fn flip_sweep(base: &mut [u8], positions: &[usize], parent: Option<&[u8]>) {
    // Headers and region tables all lie below 320 KiB: a copy of that prefix is the whole undo of a
    // reseal, so no 7 MiB image is cloned per flip.
    const PREFIX: usize = 327_680;
    let prefix = base[..PREFIX].to_vec();
    for &at in positions {
        let saved = base[at];
        base[at] ^= 0xFF;
        poke(base, parent);
        reseal_headers(base);
        reseal_tables(base);
        poke(base, parent);
        base[..PREFIX].copy_from_slice(&prefix);
        base[at] = saved;
    }
}

#[test]
fn windows_layout_bitflip_sweep_never_panics_dynamic() {
    bitflip_sweep(false);
}

#[test]
fn windows_layout_bitflip_sweep_never_panics_differencing() {
    bitflip_sweep(true);
}

fn bitflip_sweep(diff: bool) {
    let parent = parent_image();
    let loc_len = win_locator().len();
    {
        let mut base = if diff { differencing() } else { dynamic() };
        let p = diff.then_some(parent.as_slice());
        // Headers and region tables are the same code for both types: flipped over the dynamic
        // image only, to keep the sweep's debug-build time down.
        let mut windows: Vec<(usize, usize)> = vec![
            // The metadata table, including the stale entry past the count.
            (META, 32 + 32 * 7),
            // The items, packed: the five fixed ones.
            (ITEMS, 0x28),
            // The first BAT entries.
            (BAT, 8 * 5),
        ];
        if diff {
            // The last entry of a differencing BAT is the sector bitmap's.
            windows.push((BAT + 8 * 4096, 8));
        } else {
            windows.extend([
                (0, 24),
                (65536, 96),
                (131072, 96),
                (196608, 16 + 32 * 2 + 8),
                (262144, 16 + 32 * 2 + 8),
            ]);
        }
        let mut positions: Vec<usize> = windows.iter().flat_map(|&(at, n)| at..at + n).collect();
        if diff {
            // The locator's header and entry table whole, then every third byte of its strings.
            positions.extend(LOCATOR..LOCATOR + 20 + 12 * 5);
            positions.extend((LOCATOR + 20 + 12 * 5..LOCATOR + loc_len).step_by(3));
        }
        flip_sweep(&mut base, &positions, p);
    }
}

#[test]
fn windows_layout_bitflip_sweep_over_a_log_the_header_names_never_panics() {
    // The foreign log of the Windows layout, activated: the header carries its LogGuid, so a
    // replay is asked for and every byte of the two entries is on the path.
    for diff in [false, true] {
        let mut b = if diff {
            let mut b = base().differencing(win_locator());
            b.present_block(1, |i| i as u8);
            b
        } else {
            let mut b = base();
            b.present_block(0, |i| i as u8);
            b
        };
        b.log_guid = guid(0x7E);
        let mut img = b.build();
        // Control: it needs replay, so the flips below are on the replay path.
        assert!(matches!(
            Image::open(&img[..], &OpenOptions::new()),
            Err(Error::Unsupported(_))
        ));
        let mut positions: Vec<usize> = (LOG..LOG + 64 + 64).collect();
        positions.extend(LOG + 4096..LOG + 4096 + 64 + 32 * 3);
        positions.extend(LOG + 4096 + 64 + 32 * 15..LOG + 4096 + 64 + 32 * 16);
        positions.extend(LOG + 8192..LOG + 8192 + 16);
        positions.extend(LOG + 8192 + 4084..LOG + 8192 + 4096);
        flip_sweep(&mut img, &positions, None);
    }
}

/// A foreign log region of three entries, each claiming `count` descriptors and a length of
/// `length`, with a correct checksum so only the claim is wrong.
fn hostile_log(guid: vhdkit::Guid, count: u32, length: u32, tail: u32) -> Vec<u8> {
    let mut region = vec![0u8; MBU];
    for k in 0..3usize {
        let at = k * 4096;
        let e = &mut region[at..at + 4096];
        e[0..4].copy_from_slice(b"loge");
        put32(e, 8, length);
        put32(e, 12, tail);
        put64(e, 16, 0x5A3C_91E7_0000_1F42 + k as u64);
        put32(e, 24, count);
        e[32..48].copy_from_slice(guid.as_bytes());
        put64(e, 48, 4 * MB);
        put64(e, 56, 4 * MB);
        reseal(e, 0, 4096);
    }
    region
}

#[test]
fn a_foreign_log_with_a_zero_guid_and_huge_descriptor_counts_is_never_scanned() {
    for (count, length, tail) in [
        (0xFFFF_FFFFu32, 0xFFFF_FFFFu32, 0u32),
        (0xFFFF_FFFF, 4096, 0),
        (0x0FFF_FFFF, 0x7FFF_F000, 4096),
        (16, 0xFFFF_F000, 0xFFFF_F000),
    ] {
        let mut b = base().with_windows_log(hostile_log(guid(0x7E), count, length, tail));
        let m0 = b.present_block(0, |_| 0x55);
        let img = b.build();
        // The log region really holds entries that claim these counts.
        assert_eq!(&img[LOG..LOG + 4], b"loge");
        assert_eq!(
            u32::from_le_bytes(img[LOG + 24..LOG + 28].try_into().unwrap()),
            count
        );
        for replay in [false, true] {
            let watch = Watch::new(&img);
            let image = Image::open(&watch, &OpenOptions::new().with_log_replay(replay)).unwrap();
            assert!(!image.log_replayed());
            image.validate_bat(1 << 20, 1 << 20).unwrap();
            let plan: Vec<Extent> = image
                .plan_read(0, MB)
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(
                plan,
                [Extent::File {
                    offset: m0 * MB,
                    len: MB
                }]
            );
            // Zero LogGuid: nothing was read from the log, nothing was sized from the entries.
            assert!(
                !watch.touched(LOG as u64, 2 * MB),
                "count {count:#x}: the foreign log was read"
            );
            assert!(
                watch.largest.get() <= MBU,
                "largest read {}",
                watch.largest.get()
            );
            assert!(watch.total.get() <= 8 << 20);
        }
        let watch = Watch::new(&img);
        let r = inspect(&watch, Limits::default()).unwrap();
        assert!(!r.log_pending);
        assert!(!watch.touched(LOG as u64, 2 * MB));
        assert!(watch.largest.get() <= MBU);

        // The same entries under a LogGuid the header names: now they are read, and must end in
        // a typed outcome with reads bounded by the region, never sized by the count.
        let mut b = base().with_windows_log(hostile_log(guid(0x7E), count, length, tail));
        b.present_block(0, |_| 0x55);
        b.log_guid = guid(0x7E);
        let img = b.build();
        let watch = Watch::new(&img);
        let opened = Image::open(&watch, &OpenOptions::new().with_log_replay(true));
        assert!(
            opened.is_err() || !opened.as_ref().unwrap().log_replayed(),
            "count {count:#x}: a replay applied a hostile entry"
        );
        assert!(
            watch.largest.get() <= MBU,
            "largest read {}",
            watch.largest.get()
        );
        assert!(
            watch.total.get() <= 8 << 20,
            "total read {}",
            watch.total.get()
        );
    }
}

/// The metadata table with the entry past `EntryCount` overwritten.
fn with_stale_entry(
    mut img: Vec<u8>,
    count: usize,
    id: [u8; 16],
    (off, len, flags): (u32, u32, u32),
) -> Vec<u8> {
    assert_eq!(
        u16::from_le_bytes([img[META + 10], img[META + 11]]) as usize,
        count
    );
    let at = META + 32 + 32 * count;
    img[at..at + 16].copy_from_slice(&id);
    put32(&mut img, at + 16, off);
    put32(&mut img, at + 20, len);
    put32(&mut img, at + 24, flags);
    put32(&mut img, at + 28, 0);
    img
}

#[test]
fn a_stale_trailing_metadata_entry_pointing_outside_the_region_is_ignored() {
    let parent = parent_image();
    let cases: [(&str, (u32, u32, u32)); 5] = [
        ("offset and length wrap", (0xFFFF_FFF0, 0xFFFF_FFFF, 4)),
        ("offset past the region", (0xFFFF_0000, 0x10, 6)),
        ("length over the 1 MiB cap", (0x10000, 0x20_0000, 6)),
        ("item ends one byte past the region", (0xF_FFF1, 0x10, 6)),
        (
            "reserved flag bits, overlapping the first item",
            (0x10000, 8, 0xFFFF_FFFF),
        ),
    ];
    for (diff, img) in [(false, dynamic()), (true, differencing())] {
        let count = if diff { 6 } else { 5 };
        // The stale copy is there before we touch it.
        let last = META + 32 + 32 * (count - 1);
        assert_eq!(
            img[last..last + 32],
            img[last + 32..last + 64],
            "builder: no stale copy"
        );
        let want_plan: Vec<Extent> = {
            let image = Image::open(&img[..], &OpenOptions::new()).unwrap();
            image
                .plan_read(0, 4 * MB)
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        for (name, entry) in cases {
            let damaged = with_stale_entry(img.clone(), count, [0x99u8; 16], entry);
            let image = Image::open(&damaged[..], &OpenOptions::new()).unwrap_or_else(|e| {
                panic!("diff {diff} {name}: the stale entry was followed: {e:?}")
            });
            assert_eq!(image.virtual_size(), 4 * MB);
            let got: Vec<Extent> = image
                .plan_read(0, 4 * MB)
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(got, want_plan, "diff {diff} {name}");
            image.validate_bat(1 << 20, 1 << 20).unwrap();
            inspect(&damaged[..], Limits::default()).unwrap();
            if diff {
                // The chain over it still resolves the parent through the locator.
                let mut opener = PathOpener::new(vec![("p.vhdx", &parent[..])]);
                Image::open_chain(&damaged[..], &OpenOptions::new(), &mut opener)
                    .unwrap_or_else(|e| panic!("{name}: chain: {e:?}"));
            }
        }
        // Control: the same bytes inside the count are read as an entry, and refused. Without this
        // the cases above would pass for an image whose table were never parsed.
        let mut counted = with_stale_entry(
            img.clone(),
            count,
            [0x99; 16],
            (0xFFFF_FFF0, 0xFFFF_FFFF, 4),
        );
        counted[META + 10..META + 12].copy_from_slice(&(count as u16 + 1).to_le_bytes());
        assert!(Image::open(&counted[..], &OpenOptions::new()).is_err());
    }
}

/// A child whose locator carries the given `absolute_win32_path` and `relative_path`, and the
/// parent its linkage names.
fn child_over(absolute: &str, relative: &str) -> (Vec<u8>, Vec<u8>) {
    let child = child_with(windows_locator(guid(7), absolute, relative, VOLUME));
    (parent_image(), child)
}

#[test]
fn a_64k_absolute_win32_path_is_handed_over_whole_and_bounded() {
    // The length field is 16 bits, so the longest string is 65,534 bytes: 32,767 UTF-16 units.
    let long: String = format!(r"D:\{}", "a".repeat(32_767 - 3));
    assert_eq!(long.encode_utf16().count(), 32_767);
    let (parent, child) = child_over(&long, "p.vhdx");
    // The item is about 64 KiB, far over a page, and still a legal item (the cap is 1 MiB).
    let mut opener = PathOpener::new(vec![("p.vhdx", &parent[..])]);
    let image = Image::open_chain(&child[..], &OpenOptions::new(), &mut opener).unwrap();
    // Relative is tried first and found, so the long path was offered but never needed.
    let asked = &opener.asked[0];
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[2].0, PathKind::AbsoluteWin32);
    assert_eq!(asked[2].1, long);
    let vp = image.parent_locator().unwrap().vhdx().unwrap();
    assert_eq!(vp.absolute_win32_path.as_deref(), Some(long.as_str()));
    assert_eq!(vp.relative_path.as_deref(), Some("p.vhdx"));
    // The bounded inspection, which reads the locator, reads it within its budget.
    let watch = Watch::new(&child);
    inspect(&watch, Limits::default()).unwrap();
    assert!(watch.largest.get() <= MBU);
    assert!(watch.total.get() <= 8 << 20);
    // The parent found only by the long path: offered unchanged, nothing truncates it.
    let (parent, child) = child_over(&long, "gone.vhdx");
    let leaked: &'static str = Box::leak(long.clone().into_boxed_str());
    let mut opener = PathOpener::new(vec![(leaked, &parent[..])]);
    Image::open_chain(&child[..], &OpenOptions::new(), &mut opener).unwrap();
    // No candidate opens: a typed error, not a panic.
    let mut none = PathOpener::new(vec![]);
    assert!(Image::open_chain(&child[..], &OpenOptions::new(), &mut none).is_err());
    // A length field that is odd (0xFFFF bytes) is not whole UTF-16: refused, typed.
    let mut odd = child.clone();
    let entry = LOCATOR + 20 + 12; // absolute_win32_path is the second entry
    odd[entry + 10..entry + 12].copy_from_slice(&0xFFFFu16.to_le_bytes());
    let mut opener = PathOpener::new(vec![]);
    let r = Image::open_chain(&odd[..], &OpenOptions::new(), &mut opener);
    assert!(matches!(
        r,
        Err(Error::Invalid(_) | Error::Limit(_) | Error::Truncated)
    ));
    // Every entry's value length at the maximum: the strings overlap and sum past the item.
    let mut greedy = child.clone();
    for k in 0..5 {
        let e = LOCATOR + 20 + 12 * k;
        greedy[e + 10..e + 12].copy_from_slice(&0xFFFEu16.to_le_bytes());
    }
    let mut opener = PathOpener::new(vec![]);
    let r = Image::open_chain(&greedy[..], &OpenOptions::new(), &mut opener);
    assert!(matches!(
        r,
        Err(Error::Invalid(_) | Error::Limit(_) | Error::Truncated)
    ));
}

#[test]
fn a_relative_path_with_parent_hops_is_a_candidate_unchanged_and_never_interpreted() {
    for relative in [
        r"..\..\windows\system32\config\parent.vhdx",
        r"..\..\",
        r".\..\..\p.vhdx",
        "../../etc/passwd",
        r"..\..\..\..\..\..\..\..\p.vhdx",
    ] {
        let (parent, child) = child_over(ABSOLUTE, relative);
        // No file by that name: the opener is asked with the text exactly as stored, in order.
        let mut opener = PathOpener::new(vec![]);
        let r = Image::open_chain(&child[..], &OpenOptions::new(), &mut opener);
        assert!(r.is_err(), "{relative}: a parent was found from nowhere");
        assert_eq!(
            opener.asked[0],
            [
                (PathKind::Relative, relative.to_string()),
                (PathKind::Volume, VOLUME.to_string()),
                (PathKind::AbsoluteWin32, ABSOLUTE.to_string()),
            ],
            "{relative}"
        );
        // The caller that resolves it by exactly that text gets the parent: the library did not
        // normalise, resolve or reject the hops.
        let name: &'static str = Box::leak(relative.to_string().into_boxed_str());
        let mut opener = PathOpener::new(vec![(name, &parent[..])]);
        let image = Image::open_chain(&child[..], &OpenOptions::new(), &mut opener).unwrap();
        assert!(image.parent().is_some());
        let vp = image.parent_locator().unwrap().vhdx().unwrap();
        assert_eq!(vp.relative_path.as_deref(), Some(relative));
        // A normalised spelling of the same text is not what was stored, so it is not found.
        let mut opener = PathOpener::new(vec![("p.vhdx", &parent[..])]);
        if relative != "p.vhdx" {
            assert!(Image::open_chain(&child[..], &OpenOptions::new(), &mut opener).is_err());
        }
    }
    // A locator with the relative path alone (the default-layout builder's form) hands it over too.
    let mut b = base().differencing(locator(&[
        ("parent_linkage", &braced(guid(7))),
        ("relative_path", r"..\..\x.vhdx"),
    ]));
    b.present_block(1, |i| i as u8);
    let img = b.build();
    let mut opener = PathOpener::new(vec![]);
    assert!(Image::open_chain(&img[..], &OpenOptions::new(), &mut opener).is_err());
    assert_eq!(opener.asked[0].len(), 1);
    assert_eq!(opener.asked[0][0].1, r"..\..\x.vhdx");
}
