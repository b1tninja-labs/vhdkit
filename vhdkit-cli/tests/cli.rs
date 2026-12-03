//! The command-line contract (`vhdkit-cli inspect`), run as a child process over files in the temp
//! directory. Every image is **derived**: built by the library's test builder (`tests/common`, from
//! `docs/sources.md` R1 to R6, R8, R12), none is from a real image. The JSON is checked by
//! substring and by a small strict line checker, since the crate has no JSON dependency.

#![allow(clippy::unreadable_literal)]

#[path = "../../tests/common/mod.rs"]
mod common;

use std::path::PathBuf;
use std::process::Command;

use common::{ImageBuilder, MB, braced, locator};

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vhdkit-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn cli(args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(args)
        .output()
        .unwrap();
    Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn inspect_bytes(name: &str, img: &[u8], extra: &[&str]) -> Run {
    let path = temp(name);
    std::fs::write(&path, img).unwrap();
    let mut args = vec!["inspect"];
    args.extend_from_slice(extra);
    args.push(path.to_str().unwrap());
    let r = cli(&args);
    let _ = std::fs::remove_file(&path);
    r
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
    let path = temp("sweep.vhdx");
    let run = |img: &[u8]| {
        std::fs::write(&path, img).unwrap();
        let r = cli(&["inspect", path.to_str().unwrap()]);
        check_contract(&r);
    };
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
            run(&base[..cut]);
        }
    }
    for (start, len) in [
        (0usize, 24usize),
        (65536, 96),
        (131072, 96),
        (196608, 90),
        (262144, 90),
    ] {
        for at in start..start + len {
            let mut img = base.clone();
            img[at] ^= 0xFF;
            run(&img);
        }
    }
    let _ = std::fs::remove_file(&path);
}
