//! `import` and `child`, run as a child process over generated files in the temp directory.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const MB: usize = 1 << 20;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

/// A new empty directory for one test, removed when the test ends.
struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dir() -> TempDir {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "vhdkit-cli-ic-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn command(args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"));
    c.args(args);
    c
}

fn run(mut c: Command) -> Run {
    let out = c.output().unwrap();
    Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn cli(args: &[&str]) -> Run {
    run(command(args))
}

fn import(raw: &Path, output: &Path, extra: &[&str]) -> Run {
    let mut args = vec!["import", "--block-size", "1048576", "--output", s(output)];
    args.extend_from_slice(extra);
    args.push(s(raw));
    cli(&args)
}

fn child(parent: &Path, output: &Path, extra: &[&str]) -> Run {
    let mut args = vec!["child", "--output", s(output)];
    args.extend_from_slice(extra);
    args.push(s(parent));
    cli(&args)
}

fn ok(r: &Run) {
    assert_eq!(r.code, 0, "{} / {}", r.stdout, r.stderr);
    assert!(r.stdout.starts_with("{\"ok\":true,"), "{}", r.stdout);
    assert_eq!(r.stdout.lines().count(), 1, "{}", r.stdout);
}

fn assert_error(r: &Run, code: i32, kind: &str, message: &str) {
    assert_eq!(r.code, code, "{} / {}", r.stdout, r.stderr);
    let start = format!("{{\"ok\":false,\"error\":{{\"kind\":\"{kind}\",\"message\":");
    assert!(r.stdout.starts_with(&start), "{}", r.stdout);
    assert!(r.stdout.contains(message), "{}", r.stdout);
    assert!(!r.stderr.contains("internal error"), "{}", r.stderr);
}

/// The text of a string field of a one-line report, unescaped enough for paths.
fn field(line: &str, name: &str) -> String {
    let start = format!("\"{name}\":\"");
    let rest = &line[line.find(&start).expect(name) + start.len()..];
    rest[..rest.find('"').unwrap()].replace("\\\\", "\\")
}

/// Every file in `d`, sorted.
fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

/// 5 MiB: data in the first block and at the very end, zeros between (blocks of 1 MiB).
fn disk() -> Vec<u8> {
    let mut d = vec![0u8; 5 * MB];
    for (i, b) in d.iter_mut().enumerate().take(3000) {
        *b = u8::try_from(i % 251).unwrap();
    }
    let end = d.len();
    d[end - 512..].fill(0xa5);
    d
}

fn raw_file(d: &Path) -> PathBuf {
    let p = d.join("raw.img");
    std::fs::write(&p, disk()).unwrap();
    p
}

/// The whole virtual disk, through `read`.
fn contents(image: &Path, extra: &[&str]) -> Vec<u8> {
    let length = (5 * MB).to_string();
    let mut args = vec![
        "read", "--offset", "0", "--length", &length, "--output", "-",
    ];
    args.extend_from_slice(extra);
    args.push(s(image));
    let out = command(&args).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn inspect(image: &Path) -> String {
    let r = cli(&["inspect", s(image)]);
    ok(&r);
    r.stdout
}

#[test]
fn import_makes_an_image_of_the_raw_bytes() {
    let d = dir();
    let raw = raw_file(&d);
    let mut ids = Vec::new();
    for (name, extra, kind, sector) in [
        ("dynamic.vhdx", &[][..], "dynamic", "512"),
        ("fixed.vhdx", &["--fixed"], "fixed", "512"),
        (
            "sectors.vhdx",
            &[
                "--logical-sector-size",
                "4096",
                "--physical-sector-size",
                "512",
            ],
            "dynamic",
            "4096",
        ),
    ] {
        let out = d.join(name);
        let r = import(&raw, &out, extra);
        ok(&r);
        assert!(
            r.stdout
                .starts_with("{\"ok\":true,\"virtual_size\":5242880,\"block_size\":1048576,"),
            "{}",
            r.stdout
        );
        assert!(contents(&out, &[]) == disk(), "{name}");
        let report = inspect(&out);
        assert!(
            report.contains(&format!("\"disk_type\":\"{kind}\"")),
            "{report}"
        );
        assert!(
            report.contains(&format!("\"logical_sector_size\":{sector},")),
            "{report}"
        );
        for name in ["virtual_disk_id", "data_write_guid", "file_write_guid"] {
            let id = field(&r.stdout, name);
            assert_eq!(id, field(&report, name));
            assert_ne!(id, "00000000-0000-0000-0000-000000000000");
            ids.push(id);
        }
    }
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count, "every GUID is new");
    // A fixed image holds every block.
    assert!(std::fs::metadata(d.join("fixed.vhdx")).unwrap().len() >= 9 * MB as u64);
    assert!(std::fs::read(&raw).unwrap() == disk());
    assert_eq!(
        names(&d),
        ["dynamic.vhdx", "fixed.vhdx", "raw.img", "sectors.vhdx"]
    );
    // The default block size.
    let out = d.join("default.vhdx");
    let r = cli(&["import", "--output", s(&out), s(&raw)]);
    ok(&r);
    assert!(
        r.stdout.contains("\"block_size\":33554432,"),
        "{}",
        r.stdout
    );
}

#[test]
fn a_child_reads_as_its_parent_and_records_where_it_is() {
    let d = dir();
    let base = d.join("base.vhdx");
    ok(&import(&raw_file(&d), &base, &[]));
    let before = std::fs::read(&base).unwrap();
    let sub = d.join("vm");
    std::fs::create_dir(&sub).unwrap();
    let kid = sub.join("kid.vhdx");
    let r = child(&base, &kid, &[]);
    ok(&r);
    assert!(r.stdout.contains("\"block_size\":2097152,"), "{}", r.stdout);
    let parent = inspect(&base);
    let report = inspect(&kid);
    assert!(
        report.contains("\"disk_type\":\"differencing\""),
        "{report}"
    );
    assert_eq!(
        field(&report, "parent_linkage"),
        field(&parent, "data_write_guid")
    );
    assert_eq!(
        field(&r.stdout, "parent_linkage"),
        field(&parent, "data_write_guid")
    );
    assert_eq!(
        field(&report, "virtual_disk_id"),
        field(&parent, "virtual_disk_id")
    );
    for name in ["data_write_guid", "file_write_guid"] {
        assert_eq!(field(&report, name), field(&r.stdout, name));
        assert_ne!(field(&report, name), field(&parent, name));
    }
    let relative = report
        .split("\"parent_paths\":[\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .replace("\\\\", "\\");
    assert_eq!(relative, r"..\base.vhdx");
    if cfg!(windows) {
        let real = std::fs::canonicalize(&base).unwrap();
        assert!(s(&real).starts_with(r"\\?\"));
        assert_eq!(
            report.matches("\"key\":\"absolute_win32_path\"").count(),
            1,
            "{report}"
        );
        assert!(report.contains(&s(&real).replace('\\', "\\\\")), "{report}");
    } else {
        assert!(!report.contains("absolute_win32_path"), "{report}");
    }
    assert!(contents(&kid, &["--parent-dir", s(&d)]) == disk());
    // Beside its parent.
    let near = d.join("near.vhdx");
    ok(&child(&base, &near, &["--block-size", "4194304"]));
    assert!(inspect(&near).contains(r#""parent_paths":[".\\base.vhdx""#));
    assert!(std::fs::read(&base).unwrap() == before);
}

#[test]
fn a_differencing_parent_needs_parent_dir() {
    let d = dir();
    let base = d.join("base.vhdx");
    ok(&import(&raw_file(&d), &base, &[]));
    let one = d.join("one.vhdx");
    ok(&child(&base, &one, &[]));
    let two = d.join("two.vhdx");
    let r = child(&one, &two, &[]);
    assert_error(&r, 4, "usage", "--parent-dir");
    assert!(!two.exists());
    ok(&child(&one, &two, &["--parent-dir", s(&d)]));
    assert!(contents(&two, &["--parent-dir", s(&d)]) == disk());
}

/// `vhdx.write.cli`: no input is written, by its own name, another spelling or a hard link.
#[test]
fn the_cli_never_overwrites_an_input() {
    let d = dir();
    let raw = raw_file(&d);
    let base = d.join("base.vhdx");
    ok(&import(&raw, &base, &[]));
    let mid = d.join("mid.vhdx");
    ok(&child(&base, &mid, &[]));
    let inputs: Vec<(PathBuf, Vec<u8>)> = [&raw, &base, &mid]
        .iter()
        .map(|p| ((*p).clone(), std::fs::read(p).unwrap()))
        .collect();
    let spellings = |p: &Path| {
        let name = p.file_name().unwrap().to_str().unwrap();
        let link = d.join(format!("link-{name}"));
        std::fs::hard_link(p, &link).unwrap();
        let mut v = vec![p.to_path_buf(), link, d.join(".").join(name)];
        if cfg!(windows) {
            v.push(d.join(name.to_uppercase()));
        }
        v
    };
    let raw_names = spellings(&raw);
    let mid_names = spellings(&mid);
    let base_names = spellings(&base);
    let listing = names(&d);
    let pd = ["--parent-dir", s(&d)];
    let mut tries: Vec<Run> = Vec::new();
    for force in [&[][..], &["--force"]] {
        for out in &raw_names {
            tries.push(import(&raw, out, force));
        }
        // The parent itself, and the grandparent that only `--parent-dir` opens.
        for out in mid_names.iter().chain(&base_names) {
            tries.push(child(&mid, out, &[&pd[..], force].concat()));
        }
    }
    for r in &tries {
        assert_eq!(r.code, 4, "{} / {}", r.stdout, r.stderr);
        assert!(
            r.stdout.contains("--force") || r.stdout.contains("input files"),
            "{}",
            r.stdout
        );
    }
    for (path, bytes) in &inputs {
        assert!(std::fs::read(path).unwrap() == *bytes, "{path:?}");
    }
    assert_eq!(names(&d), listing);
}

#[test]
fn an_existing_output_needs_force_and_a_vhdx_is_never_replaced() {
    let d = dir();
    let raw = raw_file(&d);
    let base = d.join("base.vhdx");
    ok(&import(&raw, &base, &[]));
    for make in ["import", "child"] {
        let (input, out) = (if make == "import" { &raw } else { &base }, d.join(make));
        let go = |extra: &[&str]| {
            if make == "import" {
                import(input, &out, extra)
            } else {
                child(input, &out, extra)
            }
        };
        std::fs::write(&out, b"keep me").unwrap();
        assert_error(&go(&[]), 4, "usage", "--force");
        assert_eq!(std::fs::read(&out).unwrap(), b"keep me");
        ok(&go(&["--force"]));
        // Now it is a VHDX, which may be another image's parent.
        let made = std::fs::read(&out).unwrap();
        assert_error(&go(&["--force"]), 4, "usage", "parent of another image");
        assert!(std::fs::read(&out).unwrap() == made);
        std::fs::remove_file(&out).unwrap();
    }
    assert_error(&import(&raw, &d, &["--force"]), 4, "usage", "regular file");
    assert_eq!(names(&d), ["base.vhdx", "raw.img"]);
}

#[test]
fn streams_redirected_onto_an_input_are_refused() {
    let d = dir();
    let raw = raw_file(&d);
    let base = d.join("base.vhdx");
    ok(&import(&raw, &base, &[]));
    let mid = d.join("mid.vhdx");
    ok(&child(&base, &mid, &[]));
    let listing = names(&d);
    let out = d.join("new.vhdx");
    let import_args = vec!["import", "--output", s(&out), s(&raw)];
    let child_args = vec!["child", "--output", s(&out), "--parent-dir", s(&d), s(&mid)];
    for (args, victim) in [
        (&import_args, &raw),
        (&child_args, &mid),
        (&child_args, &base),
    ] {
        let before = std::fs::read(victim).unwrap();
        for on_stdout in [true, false] {
            let append = OpenOptions::new().append(true).open(victim).unwrap();
            let mut c = command(args);
            if on_stdout {
                c.stdout(Stdio::from(append));
            } else {
                c.stderr(Stdio::from(append));
            }
            let r = run(c);
            assert_eq!(r.code, 4, "{} / {}", r.stdout, r.stderr);
            assert!(std::fs::read(victim).unwrap() == before, "{victim:?}");
            assert_eq!(names(&d), listing);
        }
    }
}

#[test]
fn bad_arguments_and_inputs_leave_nothing() {
    let d = dir();
    let raw = raw_file(&d);
    let out = d.join("out.vhdx");
    let o = s(&out);
    let r = s(&raw);
    for (args, message) in [
        (vec!["import", r], "--output is required"),
        (vec!["import", "--output", "-", r], "standard output"),
        (vec!["child", "--output", "-", r], "standard output"),
        (vec!["import", "--output", o], "a path is required"),
        (
            vec!["import", "--output", o, "--block-size", "3145728", r],
            "--block-size",
        ),
        (
            vec!["import", "--output", o, "--block-size", "524288", r],
            "--block-size",
        ),
        (
            vec!["import", "--output", o, "--block-size", "4296015872", r],
            "--block-size",
        ),
        (
            vec!["import", "--output", o, "--logical-sector-size", "1024", r],
            "sector size",
        ),
        (
            vec!["import", "--output", o, "--physical-sector-size", "0", r],
            "sector size",
        ),
        (
            vec!["import", "--output", o, "--parent-dir", o, r],
            "unknown",
        ),
        (vec!["child", "--output", o, "--fixed", r], "unknown"),
    ] {
        assert_error(&cli(&args), 4, "usage", message);
    }
    // A raw disk that is not whole sectors, or empty, and a parent that is not a VHDX.
    for (name, bytes) in [("odd.img", &b"abc"[..]), ("empty.img", b"")] {
        let p = d.join(name);
        std::fs::write(&p, bytes).unwrap();
        assert_error(&import(&p, &out, &[]), 2, "invalid", "");
        std::fs::remove_file(&p).unwrap();
    }
    assert_error(&child(&raw, &out, &[]), 2, "invalid", "");
    assert_error(&import(&d, &out, &[]), 4, "io", "cannot open");
    assert_error(&child(&d, &out, &[]), 4, "io", "cannot open");
    assert_error(
        &import(&raw, &d.join("missing").join("o.vhdx"), &[]),
        4,
        "io",
        "cannot create",
    );
    if cfg!(windows) {
        for device in ["NUL", r"\\.\NUL", r"\\.\pipe\vhdkit-none"] {
            assert_error(&import(Path::new(device), &out, &[]), 4, "io", "");
            assert_error(&child(Path::new(device), &out, &[]), 4, "io", "");
            assert_error(
                &import(&raw, Path::new(device), &["--force"]),
                4,
                "usage",
                "",
            );
        }
        assert_error(
            &import(&raw, &d.join("raw.img:stream"), &[]),
            4,
            "usage",
            "not usable",
        );
    }
    assert_eq!(names(&d), ["raw.img"]);
}

/// The chain a child would make must still be one that opens (64 files).
#[test]
fn a_chain_is_not_made_deeper_than_it_can_be_opened() {
    let d = dir();
    let raw = d.join("raw.img");
    std::fs::write(&raw, vec![7u8; MB]).unwrap();
    let mut last = d.join("1.vhdx");
    ok(&import(&raw, &last, &[]));
    let pd = ["--parent-dir", s(&d)];
    for n in 2..=64 {
        let next = d.join(format!("{n}.vhdx"));
        ok(&child(&last, &next, &pd));
        last = next;
    }
    let r = child(&last, &d.join("65.vhdx"), &pd);
    assert_error(&r, 3, "limit", "too deep");
    assert!(!d.join("65.vhdx").exists());
}

#[cfg(debug_assertions)]
#[test]
fn a_deadline_or_panic_part_way_leaves_no_output() {
    let d = dir();
    let raw = raw_file(&d);
    let base = d.join("base.vhdx");
    ok(&import(&raw, &base, &[]));
    let out = d.join("out.vhdx");
    for args in [
        vec!["import", "--force", "--output", s(&out), s(&raw)],
        vec!["child", "--force", "--output", s(&out), s(&base)],
    ] {
        for (fault, code, message) in [
            ("stall-mid", 4, "internal deadline exceeded"),
            ("panic-mid", 2, "internal error"),
        ] {
            // With `--force` the old file survives a failure.
            std::fs::write(&out, b"old").unwrap();
            let mut c = command(&args);
            c.env("VHDKIT_CLI_TEST_FAULT", fault)
                .env("VHDKIT_CLI_TEST_DEADLINE_MS", "1000");
            let r = run(c);
            assert_eq!(r.code, code, "{} / {}", r.stdout, r.stderr);
            assert!(r.stdout.contains(message), "{}", r.stdout);
            assert_eq!(std::fs::read(&out).unwrap(), b"old");
            assert_eq!(names(&d), ["base.vhdx", "out.vhdx", "raw.img"]);
        }
    }
}
