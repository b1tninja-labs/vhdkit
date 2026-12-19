//! The command-line contract (`vhdkit-cli inspect`), run as a child process over files in the temp
//! directory. Every image is **derived**: built by the library's test builder (`tests/common`, from
//! `docs/sources.md` R1 to R6, R8, R12), none is from a real image. The JSON is checked by
//! substring and by a small strict line checker, since the crate has no JSON dependency.

#![allow(clippy::unreadable_literal, clippy::too_many_lines)]

#[path = "../../tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use common::{ImageBuilder, MB, braced, locator};
use vhdkit::Guid;

#[derive(Clone)]
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
    /// Wall-clock time of the child alone, without the wait for a permit.
    elapsed: Duration,
}

/// A path in the per-process temp directory, unique per call (process id in the directory, a
/// counter in the name), so tests and the threads inside a test never share a file.
fn temp(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("vhdkit-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(format!("{}-{name}", NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// How many child processes may run at once across every test in this binary.
fn pool_size() -> usize {
    std::thread::available_parallelism()
        .map_or(4, usize::from)
        .min(8)
}

/// A counting permit, so concurrent tests and threads inside a test cannot start more than
/// `pool_size()` children together.
fn permit<T>(f: impl FnOnce() -> T) -> T {
    static SLOTS: OnceLock<(Mutex<usize>, Condvar)> = OnceLock::new();
    let (used, wake) = SLOTS.get_or_init(|| (Mutex::new(0), Condvar::new()));
    let mut n = used.lock().unwrap();
    while *n >= pool_size() {
        n = wake.wait(n).unwrap();
    }
    *n += 1;
    drop(n);
    let out = f();
    *used.lock().unwrap() -= 1;
    wake.notify_one();
    out
}

/// Run `f` over every item on up to `pool_size()` threads. A panic in `f` (a failed assertion)
/// fails the test when the scope ends.
fn par_each<T: Send>(items: Vec<T>, f: impl Fn(T) + Sync) {
    let queue = Mutex::new(items.into_iter());
    std::thread::scope(|s| {
        for _ in 0..pool_size() {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().next();
                    match next {
                        Some(item) => f(item),
                        None => break,
                    }
                }
            });
        }
    });
}

fn cli(args: &[&str]) -> Run {
    permit(|| {
        let started = Instant::now();
        let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
            .args(args)
            .output()
            .unwrap();
        Run {
            code: out.status.code().unwrap(),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            elapsed: started.elapsed(),
        }
    })
}

fn inspect_bytes(name: &str, img: &[u8], extra: &[&str]) -> Run {
    let path = temp(name);
    std::fs::write(&path, img).unwrap();
    let r = inspect_path(&path, extra);
    let _ = std::fs::remove_file(&path);
    r
}

fn inspect_path(path: &std::path::Path, extra: &[&str]) -> Run {
    let mut args = vec!["inspect"];
    args.extend_from_slice(extra);
    args.push(path.to_str().unwrap());
    cli(&args)
}

/// Exactly one line, a JSON object, with the shape of the exit code.
fn check_contract(r: &Run) {
    assert!(r.stdout.ends_with('\n'), "{:?}", r.stdout);
    assert_eq!(r.stdout.matches('\n').count(), 1, "{:?}", r.stdout);
    assert!(r.stdout.starts_with('{') && r.stdout.trim_end().ends_with('}'));
    match r.code {
        0 => assert!(r.stdout.starts_with("{\"ok\":true,")),
        2 => {
            assert!(r.stdout.contains("\"ok\":false") && r.stdout.contains("\"kind\":\"invalid\""));
        }
        3 => assert!(r.stdout.contains("\"ok\":false") && r.stdout.contains("\"kind\":\"limit\"")),
        4 => assert!(
            r.stdout.contains("\"ok\":false")
                && (r.stdout.contains("\"kind\":\"io\"")
                    || r.stdout.contains("\"kind\":\"usage\""))
        ),
        c => panic!("exit code {c}"),
    }
    assert!(
        !r.stderr.contains("internal error"),
        "a panic: {}",
        r.stderr
    );
}

fn guid_text(n: u8) -> String {
    braced(common::guid(n))
        .trim_matches(|c| c == '{' || c == '}')
        .to_ascii_lowercase()
}

#[test]
fn dynamic_image_reports_every_field() {
    let mut b = ImageBuilder::new(8 * MB, 2 << 20, 4096);
    b.pss = 4096;
    b.disk_id = common::guid(0xA1);
    b.data_write = common::guid(0xA2);
    b.file_write = common::guid(0xA3);
    let r = inspect_bytes("dyn.vhdx", &b.build(), &[]);
    check_contract(&r);
    assert_eq!(r.code, 0, "{}", r.stdout);
    let s = &r.stdout;
    assert!(s.contains("\"disk_type\":\"dynamic\""));
    assert!(s.contains("\"virtual_size\":8388608,\"block_size\":2097152,"));
    assert!(s.contains("\"logical_sector_size\":4096,\"physical_sector_size\":4096,"));
    assert!(s.contains(&format!("\"virtual_disk_id\":\"{}\"", guid_text(0xA1))));
    assert!(s.contains(&format!("\"data_write_guid\":\"{}\"", guid_text(0xA2))));
    assert!(s.contains(&format!("\"file_write_guid\":\"{}\"", guid_text(0xA3))));
    assert!(s.contains("\"log_pending\":false,\"parent_paths\":[],\"parent_entries\":[],"));
    assert!(s.contains("\"parent_linkage\":null,\"parent_linkage2\":null,\"bytes_read\":"));
}

#[test]
fn differencing_image_lists_every_path_and_entry_in_spec_order() {
    let b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("absolute_win32_path", r"C:\vm\parent.vhdx"),
        ("parent_linkage", &braced(common::guid(0x77))),
        ("relative_path", r#".\parent "quoted".vhdx"#),
        ("volume_path", r"\\?\Volume{1}\parent.vhdx"),
        ("parent_linkage2", &braced(common::guid(0x78))),
    ]));
    let r = inspect_bytes("diff.vhdx", &b.build(), &[]);
    check_contract(&r);
    assert_eq!(r.code, 0, "{}", r.stdout);
    let s = &r.stdout;
    assert!(s.contains("\"disk_type\":\"differencing\""));
    // relative_path, volume_path, absolute_win32_path (2.6.2.6.3), whatever the file order.
    let rel = s.find(r#".\\parent \"quoted\".vhdx"#).unwrap();
    let vol = s.find(r"\\\\?\\Volume{1}").unwrap();
    let abs = s.find(r"C:\\vm\\parent.vhdx").unwrap();
    assert!(rel < vol && vol < abs, "{s}");
    assert!(s.contains("\"parent_paths\":[\".\\\\parent"));
    assert!(s.contains("{\"key\":\"absolute_win32_path\",\"value\":"));
    assert!(s.contains(&format!("\"parent_linkage\":\"{}\"", guid_text(0x77))));
    assert!(s.contains(&format!("\"parent_linkage2\":\"{}\"", guid_text(0x78))));
}

#[test]
fn bytes_read_stays_within_max_bytes_and_a_small_budget_is_a_limit() {
    let img = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    let ok = inspect_bytes("budget.vhdx", &img, &["--max-bytes", "1000000"]);
    check_contract(&ok);
    assert_eq!(ok.code, 0);
    let n: u64 = ok
        .stdout
        .rsplit("\"bytes_read\":")
        .next()
        .unwrap()
        .trim_end_matches(['}', '\n'])
        .parse()
        .unwrap();
    assert!(n > 0 && n <= 1_000_000);
    let tight = inspect_bytes("tight.vhdx", &img, &["--max-bytes", "1000"]);
    check_contract(&tight);
    assert_eq!(tight.code, 3, "{}", tight.stdout);
}

#[test]
fn pending_log_is_reported_not_replayed() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.log_guid = common::guid(0x42);
    b.set_log(&[0u8; 4096]);
    let r = inspect_bytes("log.vhdx", &b.build(), &[]);
    check_contract(&r);
    if r.code == 0 {
        assert!(r.stdout.contains("\"log_pending\":true"));
    }
}

#[test]
fn invalid_files_exit_2() {
    for (name, img) in [
        ("empty.vhdx", Vec::new()),
        ("zeros.vhdx", vec![0u8; 2 << 20]),
        ("text.vhdx", b"vhdxfile".to_vec()),
    ] {
        let r = inspect_bytes(name, &img, &[]);
        check_contract(&r);
        assert_eq!(r.code, 2, "{name}: {}", r.stdout);
    }
}

#[test]
fn usage_and_io_errors_exit_4() {
    for args in [
        vec![],
        vec!["inspect"],
        vec!["bogus", "x"],
        vec!["inspect", "--max-bytes"],
        vec!["inspect", "--max-bytes", "abc", "x"],
        vec!["inspect", "--max-bytes", "1", "--max-bytes", "2", "x"],
        vec!["inspect", "--unknown", "x"],
        vec!["inspect", "a", "b"],
    ] {
        let r = cli(&args);
        check_contract(&r);
        assert_eq!(r.code, 4, "{args:?}: {}", r.stdout);
        assert!(r.stdout.contains("\"kind\":\"usage\""), "{args:?}");
    }
    let r = cli(&["inspect", temp("does-not-exist.vhdx").to_str().unwrap()]);
    check_contract(&r);
    assert_eq!(r.code, 4);
    assert!(r.stdout.contains("\"kind\":\"io\""));
    // A directory is not a file, and the message never carries the path.
    let dir = std::env::temp_dir();
    let r = cli(&["inspect", dir.to_str().unwrap()]);
    check_contract(&r);
    assert_eq!(r.code, 4);
    assert!(
        !r.stdout
            .contains(dir.to_str().unwrap().replace('\\', "\\\\").as_str())
    );
}

#[test]
fn the_file_is_not_modified() {
    let img = ImageBuilder::new(4 * MB, 1 << 20, 512).build();
    let path = temp("readonly.vhdx");
    std::fs::write(&path, &img).unwrap();
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    let r = cli(&["inspect", path.to_str().unwrap()]);
    assert_eq!(r.code, 0);
    assert_eq!(std::fs::read(&path).unwrap(), img);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        before
    );
    let _ = std::fs::remove_file(&path);
}

/// Hostile sweep through the process boundary: truncations at structure boundaries and byte flips
/// in the small structures of a differencing image. Whatever happens, the contract line is clean
/// and no panic is reported. Weaker than the library sweep, which does the exhaustive work in
/// process; this one proves the exit-code mapping and the one-line rule on the same shapes.
#[test]
fn truncation_and_bitflip_sweep_keeps_the_contract() {
    let base = ImageBuilder::new(4 * MB, 1 << 20, 512)
        .differencing(locator(&[
            ("relative_path", r".\p.vhdx"),
            ("parent_linkage", &braced(common::guid(1))),
        ]))
        .build();
    // Each case is one child over its own file; the cases run concurrently.
    let run = |img: &[u8]| check_contract(&inspect_bytes("sweep.vhdx", img, &[]));
    let mut cuts = Vec::new();
    for cut in [
        0,
        1,
        8,
        520,
        4095,
        4096,
        65536,
        65537,
        131072,
        196608,
        196640,
        262144,
        327680,
        1 << 20,
        (1 << 20) + 4,
        2 << 20,
        base.len() - 1,
    ] {
        if cut <= base.len() {
            cuts.push(cut);
        }
    }
    par_each(cuts, |cut| run(&base[..cut]));
    let mut flips = Vec::new();
    for (start, len) in [
        (0usize, 24usize),
        (65536, 96),
        (131072, 96),
        (196608, 90),
        (262144, 90),
    ] {
        flips.extend(start..start + len);
    }
    par_each(flips, |at| {
        let mut img = base.clone();
        img[at] ^= 0xFF;
        run(&img);
    });
}

// ---------------------------------------------------------------------------------------------
// Adversarial cases: hostile images built by raw patching of a valid derived image, each run at
// three read budgets. Contract per run: exit code in {0, 2, 3, 4}, exactly one JSON line, no panic
// report, `bytes_read` within the budget, and a bounded wall-clock time. Peak memory cannot be
// measured here (no `unsafe`, no OS API): set `VHDKIT_CLI_KEEP_DIR` to keep every hostile image
// and measure the child's peak working set with an external script.
// ---------------------------------------------------------------------------------------------

const REGION_TABLES: [usize; 2] = [196_608, 262_144];
const HEADERS: [usize; 2] = [65_536, 131_072];

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// Recompute the CRC-32C of `img[start..start + len]` into the word at `start + 4`.
fn reseal(img: &mut [u8], start: usize, len: usize) {
    put32(img, start + 4, 0);
    let crc = vhdkit::crc32c::checksum(&img[start..start + len]);
    put32(img, start + 4, crc);
}

/// Patch both region table copies with `f` (given the table bytes) and reseal each.
fn patch_tables(img: &mut [u8], f: impl Fn(&mut [u8])) {
    for at in REGION_TABLES {
        f(&mut img[at..at + 65_536]);
        reseal(img, at, 65_536);
    }
}

/// Patch both headers with `f` and reseal each.
fn patch_headers(img: &mut [u8], f: impl Fn(&mut [u8])) {
    for at in HEADERS {
        f(&mut img[at..at + 4096]);
        reseal(img, at, 4096);
    }
}

fn region_entry(t: &mut [u8], i: usize, guid: [u8; 16], offset: u64, length: u32, required: u32) {
    let at = 16 + 32 * i;
    t[at..at + 16].copy_from_slice(&guid);
    put64(t, at + 16, offset);
    put32(t, at + 24, length);
    put32(t, at + 28, required);
}

fn bytes_read(r: &Run) -> Option<u64> {
    r.stdout
        .rsplit_once("\"bytes_read\":")
        .and_then(|(_, n)| n.trim_end_matches(['}', '\n']).parse().ok())
}

/// The size of the file type identifier, the first structure read (`src/header.rs`,
/// `FILE_TYPE_SIZE`): an image shorter than this fails that read with `Truncated`.
const FILE_TYPE_SIZE: usize = 520;

type Key = (usize, u64, u64);

/// Results already obtained for an identical image (length and two independent 64-bit hashes of
/// the bytes). The child is deterministic over the bytes of the file, so a repeat cannot differ.
fn seen() -> &'static Mutex<HashMap<Key, Run>> {
    static SEEN: OnceLock<Mutex<HashMap<Key, Run>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn image_key(img: &[u8]) -> Key {
    let mut a = DefaultHasher::new();
    img.hash(&mut a);
    let mut b = DefaultHasher::new();
    0x5EED_u64.hash(&mut b);
    img.hash(&mut b);
    (img.len(), a.finish(), b.finish())
}

/// The contract for one run of `name` at `budget` (`None` is the default budget).
fn check_hostile_run(name: &str, budget: Option<&str>, r: &Run) {
    assert!(r.elapsed < Duration::from_secs(30), "{name}: slow");
    check_contract(r);
    let cap: u64 = budget.map_or(8 << 20, |b| b.parse().unwrap());
    if let Some(n) = bytes_read(r) {
        assert!(n <= cap, "{name}: read {n} over {cap}");
    }
    if budget == Some("1000") {
        // Nothing sane fits in 1000 bytes: a limit, or an earlier invalid structure.
        assert!(r.code == 2 || r.code == 3, "{name}: {}", r.stdout);
    }
}

/// Run `img` at three budgets (concurrently, on one file), check the contract on each, and return
/// the default-budget run.
///
/// Two runs are not repeated where they cannot differ. An image byte-identical to one already run
/// returns that result. An image shorter than the file type identifier fails the very first read
/// (520 bytes, charged before it is attempted, so within every budget of 1000 and up) with
/// `Truncated`, exit 2, whatever the budget: its default run stands for all three, and the
/// assertions of the other two budgets are checked on that same result. Every image that reaches
/// the header, region table, metadata, BAT or locator runs at all three.
fn hostile(name: &str, img: &[u8]) -> Run {
    if let Some(dir) = std::env::var_os("VHDKIT_CLI_KEEP_DIR") {
        std::fs::write(PathBuf::from(dir).join(name), img).unwrap();
    }
    let key = image_key(img);
    let cached = seen().lock().unwrap().get(&key).cloned();
    if let Some(r) = cached {
        return r;
    }
    let path = temp(name);
    std::fs::write(&path, img).unwrap();
    let short = img.len() < FILE_TYPE_SIZE;
    let budgets: &[Option<&str>] = if short {
        &[None]
    } else {
        &[Some("1000"), Some("100000"), None]
    };
    let runs: Vec<Run> = std::thread::scope(|s| {
        let handles: Vec<_> = budgets
            .iter()
            .map(|budget| {
                let path = &path;
                s.spawn(move || {
                    let extra: Vec<&str> = budget.map_or(vec![], |b| vec!["--max-bytes", b]);
                    inspect_path(path, &extra)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let _ = std::fs::remove_file(&path);
    for (budget, r) in budgets.iter().zip(&runs) {
        check_hostile_run(name, *budget, r);
    }
    if short {
        // The one result stands for the 1000 and 100000 budgets too.
        check_hostile_run(name, Some("1000"), &runs[0]);
        check_hostile_run(name, Some("100000"), &runs[0]);
    }
    let last = runs.into_iter().last().unwrap();
    seen().lock().unwrap().insert(key, last.clone());
    last
}

fn base() -> ImageBuilder {
    ImageBuilder::new(4 * MB, 1 << 20, 512)
}

fn kind_of(r: &Run) -> &str {
    r.stdout
        .split_once("\"kind\":\"")
        .map_or("", |(_, s)| s.split('"').next().unwrap())
}

#[test]
fn hostile_region_table_counts_and_extents() {
    let b = base();
    let good = b.build();
    let (bat_off, meta_off) = (b.bat_offset(), b.metadata_offset());
    let guid_n = |n: u32| {
        let mut g = [0xEE; 16];
        g[..4].copy_from_slice(&n.to_le_bytes());
        g
    };
    let known = |t: &mut [u8]| {
        region_entry(t, 0, *Guid::REGION_BAT.as_bytes(), bat_off, 1 << 20, 1);
        region_entry(
            t,
            1,
            *Guid::REGION_METADATA.as_bytes(),
            meta_off,
            1 << 20,
            1,
        );
    };
    // 2047 entries (the cap), the rest optional unknown regions far beyond the end of the file.
    let mut img = good.clone();
    patch_tables(&mut img, |t| {
        known(t);
        put32(t, 8, 2047);
        for i in 2..2047u32 {
            region_entry(
                t,
                i as usize,
                guid_n(i),
                (u64::from(i) + 8) << 20,
                1 << 20,
                0,
            );
        }
    });
    let r = hostile("region-2047-optional.vhdx", &img);
    assert!(matches!(r.code, 0 | 2), "{}", r.stdout);

    // The same, every extra region required: unsupported, exit 2.
    patch_tables(&mut img, |t| {
        for i in 2..2047u32 {
            region_entry(
                t,
                i as usize,
                guid_n(i),
                (u64::from(i) + 8) << 20,
                1 << 20,
                1,
            );
        }
    });
    assert_eq!(hostile("region-2047-required.vhdx", &img).code, 2);

    // Over 2,047: invalid by 2.2.3.1 ("MUST be less than or equal to 2,047"), so exit 2 and not the
    // limit exit 3, whatever the count, and nothing is sized from it.
    for (n, count) in [2048u32, 65_535, 0x8000_0000, u32::MAX]
        .into_iter()
        .enumerate()
    {
        let mut img = good.clone();
        patch_tables(&mut img, |t| put32(t, 8, count));
        let r = hostile(&format!("region-count-{n}.vhdx"), &img);
        assert_eq!(r.code, 2, "{count}: {}", r.stdout);
    }

    // Count of 2047 over zeroed entries: offsets below 1 MB are invalid.
    let mut img = good.clone();
    patch_tables(&mut img, |t| put32(t, 8, 2047));
    assert_eq!(hostile("region-2047-zero.vhdx", &img).code, 2);

    // Overlap: both regions at the same place; BAT inside the metadata region.
    for (n, (bo, mo)) in [
        (bat_off, bat_off),
        (meta_off, meta_off),
        (bat_off, bat_off + (1 << 20)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut img = good.clone();
        patch_tables(&mut img, |t| {
            region_entry(t, 0, *Guid::REGION_BAT.as_bytes(), bo, 1 << 20, 1);
            region_entry(t, 1, *Guid::REGION_METADATA.as_bytes(), mo, 1 << 20, 1);
        });
        let r = hostile(&format!("region-overlap-{n}.vhdx"), &img);
        assert!(matches!(r.code, 0 | 2), "{n}: {}", r.stdout);
    }
    // An unknown optional region over the metadata region.
    let mut img = good.clone();
    patch_tables(&mut img, |t| {
        known(t);
        put32(t, 8, 3);
        region_entry(t, 2, guid_n(1), meta_off, 1 << 20, 0);
    });
    assert_eq!(hostile("region-overlap-unknown.vhdx", &img).code, 2);

    // Beyond the end of the file, at the top of the address space, with wrapping extents.
    for (n, (bo, bl, mo, ml)) in [
        (1u64 << 40, 1u32 << 20, meta_off, 1u32 << 20),
        (bat_off, 0xFFF0_0000, meta_off, 1 << 20),
        (bat_off, 1 << 20, 1 << 40, 1 << 20),
        (bat_off, 1 << 20, meta_off, 0xFFF0_0000),
        (0xFFFF_FFFF_FFF0_0000, 0xFFF0_0000, meta_off, 1 << 20),
        (bat_off, 1 << 20, 0xFFFF_FFFF_FFF0_0000, 1 << 20),
        (bat_off, 0, meta_off, 1 << 20),
        (bat_off + 1, 1 << 20, meta_off, 1 << 20),
    ]
    .into_iter()
    .enumerate()
    {
        let mut img = good.clone();
        patch_tables(&mut img, |t| {
            region_entry(t, 0, *Guid::REGION_BAT.as_bytes(), bo, bl, 1);
            region_entry(t, 1, *Guid::REGION_METADATA.as_bytes(), mo, ml, 1);
        });
        let r = hostile(&format!("region-extent-{n}.vhdx"), &img);
        // A metadata region claimed past the end of the file is not itself refused (nothing is sized
        // from it, every item read is checked against the file); a BAT region is.
        let allowed: &[i32] = if n == 3 { &[0, 2] } else { &[2] };
        assert!(allowed.contains(&r.code), "{n}: {}", r.stdout);
    }
}

#[test]
fn hostile_metadata_table() {
    let b = base();
    let good = b.build();
    let m = usize::try_from(b.metadata_offset()).unwrap();
    let entry = |img: &mut [u8], i: usize, id: [u8; 16], off: u32, len: u32, flags: u32| {
        let at = m + 32 + 32 * i;
        img[at..at + 16].copy_from_slice(&id);
        put32(img, at + 16, off);
        put32(img, at + 20, len);
        put32(img, at + 24, flags);
        put32(img, at + 28, 0);
    };
    let uniq = |n: u32| {
        let mut g = [0xAB; 16];
        g[..4].copy_from_slice(&n.to_le_bytes());
        g
    };
    // Counts at the cap and over it. Over the cap is invalid by 2.6.1.1 ("must be less than or
    // equal to 2,047"), exit 2 as for the region table; at the cap with empty system items is well
    // formed, and must not cost more than the table.
    for (n, count) in [2047u16, 2048, 4096, 65_535].into_iter().enumerate() {
        let mut img = good.clone();
        img[m + 10..m + 12].copy_from_slice(&count.to_le_bytes());
        for i in 6..usize::from(count.min(2047)) {
            entry(&mut img, i, uniq(u32::try_from(i).unwrap()), 0, 0, 0);
        }
        let r = hostile(&format!("meta-count-{n}.vhdx"), &img);
        if count > 2047 {
            assert_eq!(r.code, 2, "{count}: {}", r.stdout);
        } else {
            assert!(matches!(r.code, 0 | 2), "{count}: {}", r.stdout);
        }
    }
    // 2047 unique user entries: more than 1024 users makes the table invalid (2.6.1.2).
    let mut img = good.clone();
    img[m + 10..m + 12].copy_from_slice(&2047u16.to_le_bytes());
    for i in 6..2047usize {
        entry(&mut img, i, uniq(u32::try_from(i).unwrap()), 0, 0, 1);
    }
    assert_eq!(hostile("meta-users.vhdx", &img).code, 2);
    // 2047 entries, each a 1 MB item at the same place: overlap or out of region, never a read.
    let mut img = good.clone();
    img[m + 10..m + 12].copy_from_slice(&2047u16.to_le_bytes());
    for i in 6..2047usize {
        entry(
            &mut img,
            i,
            uniq(u32::try_from(i).unwrap()),
            65_536,
            1 << 20,
            0,
        );
    }
    assert_eq!(hostile("meta-overlap-1mb.vhdx", &img).code, 2);
    // Absurd item lengths and offsets on the known items.
    for (n, (off, len)) in [
        (65_536u32, u32::MAX),
        (u32::MAX, 8),
        (u32::MAX, u32::MAX),
        (65_536, (1 << 20) + 1),
        (1 << 20, 8),
        (65_535, 8),
    ]
    .into_iter()
    .enumerate()
    {
        for item in 0..5usize {
            let mut img = good.clone();
            let at = m + 32 + 32 * item;
            put32(&mut img, at + 16, off);
            put32(&mut img, at + 20, len);
            let r = hostile(&format!("meta-item-{item}-{n}.vhdx"), &img);
            assert!(matches!(r.code, 2 | 3), "{item} {n}: {}", r.stdout);
        }
    }
}

#[test]
fn hostile_log_fields_are_never_followed() {
    let good = base().build();
    // A non-zero LogGuid with every kind of absurd log extent: the inspection reports, never reads.
    for (n, (len, off)) in [
        (u32::MAX, u64::MAX),
        (0xFFF0_0000, 1u64 << 62),
        (0xFFF0_0000, 1 << 20),
        (1 << 20, 0xFFFF_FFFF_FFF0_0000),
        (1 << 20, 1 << 20),
        (1 << 20, 0),
        (0, 1 << 40),
        (3, 5),
    ]
    .into_iter()
    .enumerate()
    {
        let mut img = good.clone();
        patch_headers(&mut img, |h| {
            h[48..64].copy_from_slice(&[0x5A; 16]);
            put32(h, 68, len);
            put64(h, 72, off);
        });
        let r = hostile(&format!("log-extent-{n}.vhdx"), &img);
        assert!(matches!(r.code, 0 | 2), "{n}: {}", r.stdout);
    }
    // A garbage log (every byte set, then a plausible `loge` signature with absurd lengths).
    for (n, fill) in [0xFFu8, 0xA5, 0x00].into_iter().enumerate() {
        let mut b = base();
        let mut log = vec![fill; 3 << 20];
        log[..4].copy_from_slice(b"loge");
        put32(&mut log, 8, u32::MAX);
        put32(&mut log, 24, u32::MAX);
        b.set_log(&log);
        let r = hostile(&format!("log-garbage-{n}.vhdx"), &b.build());
        assert!(matches!(r.code, 0 | 2), "{n}: {}", r.stdout);
        if r.code == 0 {
            assert!(r.stdout.contains("\"log_pending\":true"));
        }
    }
}

/// Put a hand-built locator item into the metadata region of a differencing image, at 128 KB into
/// the region (the builder's slots are 4 KB wide) and point the table entry at it.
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

#[test]
fn hostile_parent_locator_counts_and_offsets() {
    // The largest item that fits the slot, with the maximum entry count and a table that fills it.
    for (n, (count, ko, vo, kl, vl)) in [
        (65_535u16, 0u32, 0u32, 0u16, 0u16),
        (65_535, u32::MAX, u32::MAX, u16::MAX, u16::MAX),
        (65_535, 786_460, 786_460, 2, 2),
        (65_535, 20, 20, 2, 2),
        (1, u32::MAX, 20, 4, 4),
        (1, 20, u32::MAX, 4, 4),
        (1, 4_294_967_294, 4_294_967_294, 65_534, 65_534),
        (1000, 100, 100, u16::MAX - 1, u16::MAX - 1),
    ]
    .into_iter()
    .enumerate()
    {
        let mut v = locator_header(count);
        v.resize(786_460 + 64, 0x41);
        for i in 0..usize::from(count) {
            loc_entry(&mut v, i, ko, vo, kl, vl);
        }
        let r = hostile(&format!("locator-count-{n}.vhdx"), &with_locator(&v));
        assert!(matches!(r.code, 2 | 3), "{n}: {}", r.stdout);
    }
    // A count whose table is larger than the item.
    let mut v = locator_header(65_535);
    v.resize(4096, 0);
    let r = hostile("locator-short.vhdx", &with_locator(&v));
    assert_eq!(r.code, 2, "{}", r.stdout);
}

/// Many distinct one-character keys, each value the same long string, shared by every entry: the
/// decoded strings are far larger than the item. Returns the item.
fn amplifying_locator(count: u16) -> Vec<u8> {
    let table = 20 + 12 * usize::from(count);
    let keys = table;
    let filler = keys + 2 * usize::from(count);
    let mut v = locator_header(count);
    v.resize(table, 0);
    for i in 0..usize::from(count) {
        // Distinct non-NUL, non-surrogate units.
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

#[test]
fn locator_strings_that_share_bytes_cannot_amplify_memory() {
    // 3,000 entries x 64 KB of value is ~200 MB of strings from a ~110 KB item; 50,000 entries
    // would be gigabytes. Both must be refused as a limit, quickly.
    for (name, count) in [("amp-3000.vhdx", 3_000u16), ("amp-50000.vhdx", 50_000)] {
        let r = hostile(name, &with_locator(&amplifying_locator(count)));
        assert_eq!(r.code, 3, "{name}: {}", r.stdout);
        assert_eq!(kind_of(&r), "limit");
    }
}

#[test]
fn hostile_geometry_does_not_size_the_bat() {
    let b = base();
    let good = b.build();
    let m = usize::try_from(b.metadata_offset()).unwrap();
    let item = |i: usize| m + 65_536 + 4096 * i;
    // Virtual size 64 TB, 64 TB + 1 sector, u64::MAX, zero, with block sizes from 1 MB to 256 MB and
    // both sector sizes: the BAT those would need is far larger than the region and the file.
    for (n, (size, block, lss)) in [
        (1u64 << 46, 1u32 << 20, 512u32),
        (1 << 46, 1 << 20, 4096),
        (1 << 46, 1 << 28, 512),
        ((1 << 46) + 512, 1 << 20, 512),
        (u64::MAX, 1 << 20, 512),
        (0, 1 << 20, 512),
        (1 << 46, 1 << 19, 512),
        (1 << 46, 1 << 29, 512),
        (1 << 46, 3 << 20, 512),
        (1 << 46, 0, 512),
        (1 << 46, u32::MAX, 512),
        (1 << 46, 1 << 20, 0),
        (1 << 46, 1 << 20, u32::MAX),
    ]
    .into_iter()
    .enumerate()
    {
        let mut img = good.clone();
        put32(&mut img, item(0), block);
        put64(&mut img, item(1), size);
        put32(&mut img, item(3), lss);
        let r = hostile(&format!("geometry-{n}.vhdx"), &img);
        assert_eq!(r.code, 2, "{n}: {}", r.stdout);
    }
    // The BAT region patched to claim everything the geometry needs, beyond the end of the file.
    let mut img = good.clone();
    put64(&mut img, item(1), 1 << 46);
    patch_tables(&mut img, |t| {
        region_entry(t, 0, *Guid::REGION_BAT.as_bytes(), 1 << 20, 0xFFF0_0000, 1);
    });
    assert_eq!(hostile("geometry-bat-claim.vhdx", &img).code, 2);

    // A legitimate 64 TB disk of 256 MB blocks (a ~2 MB BAT) with every scan cap raised to the
    // top: the scan is bounded by the entries that exist and by the byte budget.
    let big = ImageBuilder::new(1 << 46, 1 << 28, 512);
    let img = big.build();
    if let Some(dir) = std::env::var_os("VHDKIT_CLI_KEEP_DIR") {
        std::fs::write(PathBuf::from(dir).join("geometry-64tb-valid.vhdx"), &img).unwrap();
    }
    for extra in [
        vec!["--max-entries", "18446744073709551615"],
        vec![
            "--max-bytes",
            "18446744073709551615",
            "--max-entries",
            "18446744073709551615",
        ],
        vec!["--max-bytes", "0"],
        vec![
            "--max-bytes",
            "100000",
            "--max-entries",
            "18446744073709551615",
        ],
    ] {
        let r = inspect_bytes("geometry-64tb.vhdx", &img, &extra);
        check_contract(&r);
        assert!(matches!(r.code, 0 | 3), "{extra:?}: {}", r.stdout);
        if let (Some(n), Some(i)) = (
            bytes_read(&r),
            extra.iter().position(|a| *a == "--max-bytes"),
        ) {
            assert!(n <= extra[i + 1].parse::<u64>().unwrap());
        }
    }
}

#[test]
fn truncation_at_every_structure_boundary() {
    let diff = base()
        .differencing(locator(&[
            ("relative_path", r".\p.vhdx"),
            ("parent_linkage", &braced(common::guid(1))),
        ]))
        .build();
    let plain = base().build();
    let b = base();
    let m = usize::try_from(b.metadata_offset()).unwrap();
    let mut starts = vec![
        0usize,
        8,
        520,
        65_536,
        65_536 + 4096,
        131_072,
        131_072 + 4096,
        196_608,
        196_608 + 16,
        196_608 + 48,
        262_144,
        262_144 + 48,
        262_144 + 65_536,
        1 << 20,
        (1 << 20) + 8,
        (1 << 20) + (1 << 19),
        m,
        m + 32,
        m + 32 + 192,
        m + 65_536,
        m + 65_536 + 8,
    ];
    for i in 0..6 {
        starts.push(m + 65_536 + 4096 * i);
        starts.push(m + 65_536 + 4096 * i + 4);
    }
    starts.extend([m + (1 << 20), m + (1 << 20) - 1, plain.len() - 1]);
    for (tag, image) in [("plain", &plain), ("diff", &diff)] {
        for s in &starts {
            for cut in [s.saturating_sub(1), *s, s + 1] {
                if cut < image.len() {
                    let r = hostile(&format!("trunc-{tag}-{cut}.vhdx"), &image[..cut]);
                    // Past the last item inspect reads (the last known item of the plain image ends
                    // 81,924 into the region; the short locator of the other 86,200) the cut still
                    // holds everything it needs.
                    let end = if tag == "plain" { 81_924 } else { 86_200 };
                    let whole = cut >= m + end;
                    assert!(
                        r.code == 2 || (whole && r.code == 0),
                        "{tag} {cut}: {}",
                        r.stdout
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Mutation-evidence tests: each pins one behaviour of `src/main.rs` that a single-line mutation
// had left green (ROADMAP.md, `vhdx.cli`, "mutation evidence").
// ---------------------------------------------------------------------------------------------

fn full_fixed_image(leave: bool) -> Vec<u8> {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.leave_allocated = leave;
    for block in 0..4 {
        b.present_block(block, |_| 7);
    }
    b.build()
}

#[test]
fn disk_type_text_covers_fixed_dynamic_and_undetermined() {
    let text = |img: &[u8], extra: &[&str]| {
        let r = inspect_bytes("disktype.vhdx", img, extra);
        check_contract(&r);
        assert_eq!(r.code, 0, "{}", r.stdout);
        r.stdout
    };
    assert!(text(&full_fixed_image(true), &[]).contains("\"disk_type\":\"fixed\""));
    assert!(text(&full_fixed_image(false), &[]).contains("\"disk_type\":\"dynamic\""));
    // The scan cap reaches the CLI: two of four blocks scanned cannot decide.
    let capped = ["--max-entries", "2"];
    assert!(text(&full_fixed_image(true), &capped).contains("\"disk_type\":\"undetermined\""));
    assert!(
        text(&full_fixed_image(true), &["--max-entries", "4"]).contains("\"disk_type\":\"fixed\"")
    );
    // LeaveBlockAllocated set but a block missing: dynamic.
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.leave_allocated = true;
    b.present_block(0, |_| 1);
    assert!(text(&b.build(), &[]).contains("\"disk_type\":\"dynamic\""));
}

#[test]
fn a_valid_pending_log_is_reported_true_with_exit_0() {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    let m0 = b.present_block(0, |_| 9);
    let entry = common::log_entry_overwrite(common::guid(0x1C), 1, m0 * MB, &[0xEE; 4096]);
    b.set_log(&entry);
    let r = inspect_bytes("log-valid.vhdx", &b.build(), &[]);
    check_contract(&r);
    assert_eq!(r.code, 0, "{}", r.stdout);
    assert!(r.stdout.contains("\"log_pending\":true,"), "{}", r.stdout);
    let none = inspect_bytes(
        "log-none.vhdx",
        &ImageBuilder::new(4 * MB, 1 << 20, 512).build(),
        &[],
    );
    assert!(none.stdout.contains("\"log_pending\":false,"));
}

#[test]
fn a_repeated_max_entries_is_a_usage_error() {
    let r = cli(&[
        "inspect",
        "--max-entries",
        "1",
        "--max-entries",
        "2",
        "x.vhdx",
    ]);
    check_contract(&r);
    assert_eq!(r.code, 4, "{}", r.stdout);
    assert_eq!(kind_of(&r), "usage");
}

#[test]
#[allow(clippy::permissions_set_readonly_false)]
fn a_read_only_file_is_inspected() {
    let path = temp("attr-readonly.vhdx");
    std::fs::write(&path, ImageBuilder::new(4 * MB, 1 << 20, 512).build()).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms.clone()).unwrap();
    let r = cli(&["inspect", path.to_str().unwrap()]);
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).unwrap();
    let _ = std::fs::remove_file(&path);
    check_contract(&r);
    // Asking the OS for write access to a read-only file would fail with exit 4.
    assert_eq!(r.code, 0, "{}", r.stdout);
}

#[cfg(windows)]
#[test]
fn a_file_held_open_for_read_write_and_delete_can_still_be_inspected() {
    use std::os::windows::fs::OpenOptionsExt;
    let path = temp("shared-by-a-host.vhdx");
    std::fs::write(&path, ImageBuilder::new(4 * MB, 1 << 20, 512).build()).unwrap();
    // GENERIC_READ | GENERIC_WRITE | DELETE, shared read/write/delete, like a running host.
    let holder = std::fs::OpenOptions::new()
        .access_mode(0x8000_0000 | 0x4000_0000 | 0x0001_0000)
        .share_mode(7)
        .open(&path)
        .unwrap();
    let r = cli(&["inspect", path.to_str().unwrap()]);
    drop(holder);
    let _ = std::fs::remove_file(&path);
    check_contract(&r);
    assert_eq!(r.code, 0, "{}", r.stdout);
}

/// Found by an independent review: `std::env::args()` panics on a non-Unicode argument, outside the
/// panic handler, so the process exited 101 with no JSON.
#[test]
fn a_non_unicode_argument_is_a_usage_error_with_json() {
    #[cfg(windows)]
    let bad = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0x62, 0xD800, 0x78])
    };
    #[cfg(unix)]
    let bad = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![b'b', 0xFF, b'x'])
    };
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .arg("inspect")
        .arg(&bad)
        .output()
        .unwrap();
    let r = Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        elapsed: Duration::ZERO,
    };
    check_contract(&r);
    assert_eq!(r.code, 4, "{}", r.stdout);
    assert_eq!(kind_of(&r), "usage");
}

/// `File::lock` and `File::unlock` are stable only since Rust 1.89 and std offers no other way to
/// make a read fail after a successful open without `unsafe` (this crate forbids it), so the test
/// is behind the `stable-tests` feature, which is off by default so that 1.85 compiles the tests
/// (`docs/msrv.md`). Run it with `cargo test --features stable-tests`.
#[cfg(all(windows, feature = "stable-tests"))]
#[test]
fn a_read_error_after_a_successful_open_is_io_exit_4() {
    let path = temp("locked-range.vhdx");
    std::fs::write(&path, ImageBuilder::new(4 * MB, 1 << 20, 512).build()).unwrap();
    // An exclusive lock held through another handle: open and metadata succeed, every read fails
    // with a lock violation, which the library sees as `Error::Source`.
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    holder.lock().unwrap();
    let r = cli(&["inspect", path.to_str().unwrap()]);
    holder.unlock().unwrap();
    drop(holder);
    let _ = std::fs::remove_file(&path);
    check_contract(&r);
    assert_eq!(r.code, 4, "{}", r.stdout);
    assert_eq!(kind_of(&r), "io");
    assert!(!r.stdout.contains("cannot open"), "{}", r.stdout);
}

/// Run with extra environment and a 20 s watchdog, so a missing deadline fails instead of hanging.
#[cfg(debug_assertions)]
fn cli_env(args: &[&str], env: &[(&str, &str)]) -> Run {
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(args)
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(20) {
            child.kill().unwrap();
            panic!("the child outlived the watchdog");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        elapsed: started.elapsed(),
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_panic_is_caught_and_reported_as_invalid_exit_2() {
    let r = cli_env(
        &["inspect", "x.vhdx"],
        &[("VHDKIT_CLI_TEST_FAULT", "panic")],
    );
    assert_eq!(r.code, 2, "{} / {}", r.stdout, r.stderr);
    assert_eq!(
        r.stdout,
        "{\"ok\":false,\"error\":{\"kind\":\"invalid\",\"message\":\"internal error\"}}\n"
    );
    // The panic hook keeps the message short and off stdout.
    assert!(
        r.stderr.contains("vhdkit-cli: internal error"),
        "{}",
        r.stderr
    );
    assert!(!r.stderr.contains("panicked"), "{}", r.stderr);
}

#[cfg(debug_assertions)]
#[test]
fn the_deadline_ends_a_stalled_run_with_io_exit_4() {
    let r = cli_env(
        &["inspect", "x.vhdx"],
        &[
            ("VHDKIT_CLI_TEST_FAULT", "stall"),
            ("VHDKIT_CLI_TEST_DEADLINE_MS", "300"),
        ],
    );
    assert_eq!(r.code, 4, "{} / {}", r.stdout, r.stderr);
    assert_eq!(
        r.stdout,
        "{\"ok\":false,\"error\":{\"kind\":\"io\",\"message\":\"internal deadline exceeded\"}}\n"
    );
}
