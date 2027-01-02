//! `blocks` and `read`, run as a child process over derived images (the library's test builder,
//! `tests/common`). None is from a real image.

#![allow(clippy::unreadable_literal, clippy::too_many_lines)]

#[path = "../../tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use common::{ImageBuilder, MB, STATE_PARTIALLY_PRESENT, STATE_ZERO, braced, locator};

struct Run {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl Run {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.stdout).unwrap()
    }

    fn lines(&self) -> Vec<&str> {
        self.text().lines().collect()
    }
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
        "vhdkit-cli-br-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

fn put(d: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = d.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn finish(out: std::process::Output) -> Run {
    Run {
        code: out.status.code().unwrap(),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn cli(args: &[&str]) -> Run {
    finish(
        Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
            .args(args)
            .output()
            .unwrap(),
    )
}

fn read(image: &Path, offset: u64, length: u64, output: &str, extra: &[&str]) -> Run {
    let (offset, length) = (offset.to_string(), length.to_string());
    let mut args = vec![
        "read", "--offset", &offset, "--length", &length, "--output", output,
    ];
    args.extend_from_slice(extra);
    args.push(s(image));
    cli(&args)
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

fn assert_error(r: &Run, code: i32, kind: &str, message: &str) {
    assert_eq!(r.code, code, "{} / {}", r.text(), r.stderr);
    let last = r.lines().last().copied().unwrap_or("");
    assert!(
        last.starts_with(&format!(
            "{{\"ok\":false,\"error\":{{\"kind\":\"{kind}\",\"message\":"
        )),
        "{last}"
    );
    assert!(last.contains(message), "{last}");
    assert!(!r.stderr.contains("internal error"), "{}", r.stderr);
}

const BS: usize = 1 << 20;

fn pattern(block: usize) -> impl Fn(usize) -> u8 {
    move |i| u8::try_from((i + 17 * block) % 251).unwrap()
}

/// 8 MiB, 1 MiB blocks: blocks 0, 1 and 5 present, 2 explicitly zero.
fn sample() -> (ImageBuilder, Vec<u8>) {
    let mut b = ImageBuilder::new(8 * MB, 1 << 20, 512);
    let mut disk = vec![0u8; 8 * BS];
    for block in [0usize, 1, 5] {
        b.present_block(block as u64, pattern(block));
        for (i, x) in disk[block * BS..(block + 1) * BS].iter_mut().enumerate() {
            *x = pattern(block)(i);
        }
    }
    b.set_payload(2, STATE_ZERO, 0);
    (b, disk)
}

#[test]
fn blocks_reports_merged_runs_and_a_trailer() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let r = cli(&["blocks", s(&p)]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert_eq!(
        r.lines(),
        [
            r#"{"ok":true,"type":"disk","virtual_size":8388608,"block_size":1048576,"logical_sector_size":512,"differencing":false,"parents_opened":0}"#,
            // Blocks 0 and 1 are adjacent in the disk: one run.
            r#"{"type":"file","offset":0,"length":2097152,"depth":0}"#,
            r#"{"type":"zero","offset":2097152,"length":3145728}"#,
            r#"{"type":"file","offset":5242880,"length":1048576,"depth":0}"#,
            r#"{"type":"zero","offset":6291456,"length":2097152}"#,
            r#"{"type":"end","runs":4,"covered":8388608,"truncated":false}"#,
        ]
    );
}

#[test]
fn blocks_caps_the_runs_and_says_so() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let r = cli(&["blocks", "--max-runs", "2", s(&p)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let lines = r.lines();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(
        lines[3],
        r#"{"type":"end","runs":2,"covered":5242880,"truncated":true}"#
    );
    // Exactly as many runs as the cap is not truncation.
    let r = cli(&["blocks", "--max-runs", "4", s(&p)]);
    assert!(
        r.text()
            .ends_with("\"runs\":4,\"covered\":8388608,\"truncated\":false}\n")
    );
    let r = cli(&["blocks", "--max-runs", "0", s(&p)]);
    assert!(
        r.text()
            .ends_with("\"runs\":0,\"covered\":0,\"truncated\":true}\n")
    );
}

#[test]
fn blocks_of_a_64_tib_disk_is_prompt() {
    let d = dir();
    let p = put(
        &d,
        "huge.vhdx",
        &ImageBuilder::new(1 << 46, 1 << 28, 512).build(),
    );
    let start = std::time::Instant::now();
    let r = cli(&["blocks", s(&p)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.lines()[1],
        r#"{"type":"zero","offset":0,"length":70368744177664}"#
    );
    assert!(start.elapsed().as_secs() < 30);
}

#[test]
fn read_copies_the_range_to_a_file_and_to_stdout() {
    let d = dir();
    let (b, disk) = sample();
    let p = put(&d, "a.vhdx", &b.build());
    let out = d.join("out.bin");
    // Unaligned, across present, zero and more than one buffer.
    let (off, len) = (BS as u64 - 3, 5 * BS as u64 + 7);
    let want = &disk[BS - 3..BS - 3 + 5 * BS + 7];
    let r = read(&p, off, len, s(&out), &[]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert_eq!(
        r.text(),
        format!("{{\"ok\":true,\"offset\":{off},\"length\":{len}}}\n")
    );
    assert!(std::fs::read(&out).unwrap() == want);
    assert_eq!(names(&d), ["a.vhdx", "out.bin"], "no partial file is left");
    let r = read(&p, off, len, "-", &[]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout == want);
    let empty = d.join("empty.bin");
    let r = read(&p, 8 * MB, 0, s(&empty), &[]);
    assert_eq!(r.code, 0, "{}", r.text());
    assert_eq!(std::fs::metadata(&empty).unwrap().len(), 0);
}

#[test]
fn read_refuses_bad_ranges_and_lengths_over_the_cap() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let out = d.join("out.bin");
    let r = read(&p, 8 * MB - 1, 2, s(&out), &[]);
    assert_error(&r, 4, "usage", "passes the end");
    let r = read(&p, u64::MAX, 2, s(&out), &[]);
    assert_error(&r, 4, "usage", "passes the end");
    let r = read(&p, 0, 1025, s(&out), &["--max-length", "1024"]);
    assert_error(&r, 3, "limit", "--max-length");
    // The default cap is 1 GiB.
    let r = read(&p, 0, (1 << 30) + 1, s(&out), &[]);
    assert_error(&r, 3, "limit", "--max-length");
    let r = read(&p, 0, 1024, s(&out), &["--max-length", "1024"]);
    assert_eq!(r.code, 0, "{}", r.text());
    assert_eq!(names(&d), ["a.vhdx", "out.bin"]);
    for args in [
        vec!["read", s(&p)],
        vec!["read", "--offset", "0", "--length", "1", s(&p)],
        vec![
            "read",
            "--offset",
            "x",
            "--length",
            "1",
            "--output",
            "o",
            s(&p),
        ],
        vec!["read", "--force", "--force", s(&p)],
        vec!["blocks", "--max-runs", "a", s(&p)],
        vec!["blocks", "--force", s(&p)],
    ] {
        assert_error(&cli(&args), 4, "usage", "");
    }
}

#[test]
fn an_existing_output_needs_force() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let out = put(&d, "out.bin", b"keep me");
    let r = read(&p, 0, 16, s(&out), &[]);
    assert_error(&r, 4, "usage", "--force");
    assert_eq!(std::fs::read(&out).unwrap(), b"keep me");
    let r = read(&p, 0, 16, s(&out), &["--force"]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert_eq!(std::fs::read(&out).unwrap().len(), 16);
    assert_eq!(names(&d), ["a.vhdx", "out.bin"]);
    // A directory is never an output.
    let r = read(&p, 0, 16, s(&d), &["--force"]);
    assert_error(&r, 4, "usage", "not a regular file");
}

/// The input, by its own name, another spelling or a hard link, is refused even with `--force`.
#[test]
fn the_input_is_never_the_output() {
    let d = dir();
    let img = sample().0.build();
    let p = put(&d, "a.vhdx", &img);
    let link = d.join("hard-link.bin");
    std::fs::hard_link(&p, &link).unwrap();
    let dotted = d.join(".").join("a.vhdx");
    let mut spellings = vec![p.clone(), link.clone(), dotted];
    if cfg!(windows) {
        spellings.push(d.join("A.VHDX"));
    }
    for out in &spellings {
        let r = read(&p, 0, 16, s(out), &["--force"]);
        assert_error(&r, 4, "usage", "input files");
        assert!(std::fs::read(&p).unwrap() == img, "{out:?}");
    }
    assert!(std::fs::read(&link).unwrap() == img);
    assert_eq!(names(&d), ["a.vhdx", "hard-link.bin"]);
}

#[cfg(windows)]
#[test]
fn a_stream_of_the_input_is_not_an_output() {
    let d = dir();
    let img = sample().0.build();
    let p = put(&d, "a.vhdx", &img);
    let stream = format!("{}:extra", s(&p));
    let r = read(&p, 0, 16, &stream, &["--force"]);
    assert_error(&r, 4, "usage", "file name is not usable");
    assert!(std::fs::metadata(&stream).is_err());
    for bad in ["NUL", "CON", r"\\.\NUL"] {
        let r = read(&p, 0, 16, bad, &["--force"]);
        assert_error(&r, 4, "usage", "");
    }
}

/// Appending standard output to the image would corrupt it.
#[test]
fn stdout_redirected_onto_the_input_is_refused() {
    let d = dir();
    let img = sample().0.build();
    let p = put(&d, "a.vhdx", &img);
    let append = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(["read", "--offset", "0", "--length", "16", "--output", "-"])
        .arg(&p)
        .stdout(Stdio::from(append))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("input files"));
    assert!(std::fs::read(&p).unwrap() == img);
    // Redirection into another file works.
    let file = std::fs::File::create(d.join("redirected.bin")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(["read", "--offset", "0", "--length", "16", "--output", "-"])
        .arg(&p)
        .stdout(Stdio::from(file))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(std::fs::read(d.join("redirected.bin")).unwrap().len(), 16);
}

/// Block 2 has a reserved state, met only after two buffers have been written.
fn broken_in_the_middle() -> Vec<u8> {
    let (mut b, _) = sample();
    b.set_payload(2, 4, 0);
    b.build()
}

#[test]
fn a_failure_part_way_leaves_no_output() {
    let d = dir();
    let p = put(&d, "a.vhdx", &broken_in_the_middle());
    let out = d.join("out.bin");
    let r = read(&p, 0, 4 * MB, s(&out), &[]);
    assert_error(&r, 2, "invalid", "reserved payload block state");
    assert_eq!(names(&d), ["a.vhdx"]);
    // With --force the old file survives a failure.
    std::fs::write(&out, b"old").unwrap();
    let r = read(&p, 0, 4 * MB, s(&out), &["--force"]);
    assert_eq!(r.code, 2);
    assert_eq!(std::fs::read(&out).unwrap(), b"old");
    assert_eq!(names(&d), ["a.vhdx", "out.bin"]);
    // On stdout the bytes already sent cannot be taken back: the exit code and stderr say so, and
    // no JSON is mixed into them.
    let r = read(&p, 0, 4 * MB, "-", &[]);
    assert_eq!(r.code, 2);
    assert_eq!(r.stdout.len(), 2 * BS);
    assert!(r.stderr.contains("\"kind\":\"invalid\""), "{}", r.stderr);
}

#[cfg(debug_assertions)]
fn with_fault(image: &Path, output: &str, fault: &str) -> Run {
    finish(
        Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
            .args(["read", "--offset", "0", "--length", "4194304", "--output"])
            .args([output, s(image)])
            .env("VHDKIT_CLI_TEST_FAULT", fault)
            .env("VHDKIT_CLI_TEST_DEADLINE_MS", "1000")
            .output()
            .unwrap(),
    )
}

#[cfg(debug_assertions)]
#[test]
fn a_deadline_or_panic_part_way_leaves_no_output() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let out = d.join("out.bin");
    let r = with_fault(&p, s(&out), "stall-mid");
    assert_error(&r, 4, "io", "internal deadline exceeded");
    assert_eq!(names(&d), ["a.vhdx"]);
    let r = with_fault(&p, s(&out), "panic-mid");
    assert_eq!(r.code, 2, "{}", r.text());
    assert!(r.text().contains("\"message\":\"internal error\""));
    assert_eq!(names(&d), ["a.vhdx"]);
    let r = with_fault(&p, "-", "stall-mid");
    assert_eq!(r.code, 4);
    assert_eq!(r.stdout.len(), BS, "only the bytes of the disk on stdout");
}

/// `parent.vhdx` with blocks 0 and 1 present, and `child.vhdx` over it: block 1 its own, block 2
/// zero, block 3 partially present (sectors 0..8 its own), block 0 from the parent.
fn family(relative: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut parent = ImageBuilder::new(4 * MB, 1 << 20, 512);
    parent.data_write = common::guid(0x51);
    parent.file_write = common::guid(0x52);
    parent.present_block(0, pattern(0));
    parent.present_block(1, pattern(1));
    let mut child = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("relative_path", relative),
        ("parent_linkage", &braced(common::guid(0x51))),
    ]));
    child.present_block(1, pattern(9));
    child.set_payload(2, STATE_ZERO, 0);
    let mine = child.alloc(&vec![0x77; BS]);
    child.set_payload(3, STATE_PARTIALLY_PRESENT, mine);
    let mut bits = vec![0u8; BS];
    bits[3 * 2048 / 8] = 0xFF;
    child.set_bitmap(0, &bits);

    let mut disk = vec![0u8; 4 * BS];
    for (i, x) in disk[..BS].iter_mut().enumerate() {
        *x = pattern(0)(i);
    }
    for (i, x) in disk[BS..2 * BS].iter_mut().enumerate() {
        *x = pattern(9)(i);
    }
    disk[3 * BS..3 * BS + 8 * 512].fill(0x77);
    (parent.build(), child.build(), disk)
}

#[test]
fn without_parent_dir_parent_extents_are_reported_and_never_read() {
    let d = dir();
    let (parent, child, disk) = family(r".\parent.vhdx");
    // The parent sits beside the child and is still not opened.
    put(&d, "parent.vhdx", &parent);
    let p = put(&d, "child.vhdx", &child);
    let r = cli(&["blocks", s(&p)]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert_eq!(
        &r.lines()[1..],
        [
            r#"{"type":"parent","offset":0,"length":1048576}"#,
            r#"{"type":"file","offset":1048576,"length":1048576,"depth":0}"#,
            r#"{"type":"zero","offset":2097152,"length":1048576}"#,
            r#"{"type":"file","offset":3145728,"length":4096,"depth":0}"#,
            r#"{"type":"parent","offset":3149824,"length":1044480}"#,
            r#"{"type":"end","runs":5,"covered":4194304,"truncated":false}"#,
        ]
    );
    let out = d.join("out.bin");
    // Block 0 is the parent's: refused before any output exists, even if later bytes are its own.
    let r = read(&p, MB - 512, 1024, s(&out), &[]);
    assert_error(&r, 4, "usage", "--parent-dir");
    assert!(!out.exists());
    assert_eq!(names(&d), ["child.vhdx", "parent.vhdx"]);
    // A range wholly in the child needs no parent.
    let r = read(&p, MB, 2 * MB, s(&out), &[]);
    assert_eq!(r.code, 0, "{}", r.text());
    assert!(std::fs::read(&out).unwrap() == disk[BS..3 * BS]);
    // The parent is unknown to this run, so no VHDX file is replaced.
    let r = read(&p, MB, 16, s(&d.join("parent.vhdx")), &["--force"]);
    assert_error(&r, 4, "usage", "may be a parent");
    assert!(std::fs::read(d.join("parent.vhdx")).unwrap() == parent);
}

#[test]
fn with_parent_dir_the_chain_is_read() {
    let d = dir();
    let parents = d.join("parents");
    std::fs::create_dir(&parents).unwrap();
    let (parent, child, disk) = family(r".\parent.vhdx");
    put(&parents, "parent.vhdx", &parent);
    let p = put(&d, "child.vhdx", &child);
    let out = d.join("out.bin");
    let r = read(&p, 0, 4 * MB, s(&out), &["--parent-dir", s(&parents)]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert!(std::fs::read(&out).unwrap() == disk);
    let r = cli(&["blocks", "--parent-dir", s(&parents), s(&p)]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert!(r.lines()[0].ends_with("\"differencing\":true,\"parents_opened\":1}"));
    assert_eq!(
        &r.lines()[1..],
        [
            r#"{"type":"file","offset":0,"length":1048576,"depth":1}"#,
            r#"{"type":"file","offset":1048576,"length":1048576,"depth":0}"#,
            r#"{"type":"zero","offset":2097152,"length":1048576}"#,
            r#"{"type":"file","offset":3145728,"length":4096,"depth":0}"#,
            r#"{"type":"zero","offset":3149824,"length":1044480}"#,
            r#"{"type":"end","runs":5,"covered":4194304,"truncated":false}"#,
        ]
    );
    // An opened parent is an input: never the output.
    let target = parents.join("parent.vhdx");
    let r = read(
        &p,
        0,
        16,
        s(&target),
        &["--force", "--parent-dir", s(&parents)],
    );
    assert_error(&r, 4, "usage", "input files");
    assert!(std::fs::read(&target).unwrap() == parent);
}

/// Only the final name of an image's parent path is used, inside `--parent-dir`.
#[test]
fn a_hostile_parent_path_stays_inside_parent_dir() {
    let d = dir();
    let allowed = d.join("allowed");
    std::fs::create_dir(&allowed).unwrap();
    let (parent, _, disk) = family("x");
    put(&d, "secret.vhdx", &parent);
    let absolute = s(&d.join("secret.vhdx")).to_owned();
    for (i, hostile) in [r"..\secret.vhdx", "../secret.vhdx", &absolute]
        .into_iter()
        .enumerate()
    {
        let (_, child, _) = family(hostile);
        let p = put(&d, &format!("child{i}.vhdx"), &child);
        let out = d.join(format!("out{i}.bin"));
        let r = read(&p, 0, 16, s(&out), &["--parent-dir", s(&allowed)]);
        assert_error(&r, 4, "io", "parent not found in --parent-dir");
        assert!(!r.text().contains("secret"), "{}", r.text());
        assert!(!out.exists());
    }
    // The same name inside the directory is the one opened.
    put(&allowed, "secret.vhdx", &parent);
    let (_, child, _) = family(r"..\secret.vhdx");
    let p = put(&d, "child.vhdx", &child);
    let r = read(&p, 0, 4 * MB, "-", &["--parent-dir", s(&allowed)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout == disk);
    // Names that are not plain file names are never looked up.
    for hostile in ["..", r".\a:b", r"dir\"] {
        let (_, child, _) = family(hostile);
        let p = put(&d, "odd.vhdx", &child);
        let r = cli(&["blocks", "--parent-dir", s(&allowed), s(&p)]);
        assert_error(&r, 4, "io", "usable file name");
    }
}

#[test]
fn a_wrong_parent_is_invalid() {
    let d = dir();
    let (_, child, _) = family(r".\parent.vhdx");
    let p = put(&d, "child.vhdx", &child);
    let mut other = ImageBuilder::new(4 * MB, 1 << 20, 512);
    other.data_write = common::guid(0x99);
    put(&d, "parent.vhdx", &other.build());
    let r = cli(&["blocks", "--parent-dir", s(&d), s(&p)]);
    assert_error(&r, 2, "invalid", "linkage");
}

#[cfg(unix)]
#[test]
fn a_linked_parent_is_refused() {
    let d = dir();
    let (parent, child, _) = family(r".\parent.vhdx");
    put(&d, "real.vhdx", &parent);
    std::os::unix::fs::symlink(d.join("real.vhdx"), d.join("parent.vhdx")).unwrap();
    let p = put(&d, "child.vhdx", &child);
    let r = cli(&["blocks", "--parent-dir", s(&d), s(&p)]);
    assert_error(&r, 4, "io", "link");
}

#[cfg(windows)]
#[test]
fn a_linked_parent_is_refused() {
    let d = dir();
    let (parent, child, _) = family(r".\parent.vhdx");
    put(&d, "real.vhdx", &parent);
    // Creating a symlink needs a privilege: without it there is nothing to test here.
    if std::os::windows::fs::symlink_file(d.join("real.vhdx"), d.join("parent.vhdx")).is_err() {
        eprintln!("skipped: no symlink privilege");
        return;
    }
    let p = put(&d, "child.vhdx", &child);
    let r = cli(&["blocks", "--parent-dir", s(&d), s(&p)]);
    assert_error(&r, 4, "io", "link");
}

/// Opening a pipe name, even to look at it, connects to its server, which could then impersonate
/// this process. No command may do that, whatever the spelling.
#[cfg(windows)]
#[test]
fn a_named_pipe_is_refused_without_connecting() {
    use std::io::{BufRead as _, BufReader, Write as _};
    let name = format!("vhdkit-cli-test-{}", std::process::id());
    // std cannot make a pipe server, so PowerShell holds one and reports whether anyone connected.
    let script = format!(
        "$p = New-Object System.IO.Pipes.NamedPipeServerStream('{name}', \
         [System.IO.Pipes.PipeDirection]::InOut, 1, [System.IO.Pipes.PipeTransmissionMode]::Byte, \
         [System.IO.Pipes.PipeOptions]::Asynchronous); $w = $p.WaitForConnectionAsync(); \
         Write-Output ready; $null = [Console]::In.ReadLine(); Write-Output $w.IsCompleted"
    );
    let mut server = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "ready");
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    for pipe in [
        format!(r"\\.\pipe\{name}"),
        format!("//./pipe/{name}"),
        format!(r"\\?\pipe\{name}"),
        format!(r"\??\pipe\{name}"),
        format!(r"\\?\GLOBALROOT\Device\NamedPipe\{name}"),
    ] {
        assert_error(&cli(&["inspect", &pipe]), 4, "io", "cannot open");
        assert_error(&cli(&["blocks", &pipe]), 4, "io", "cannot open");
        assert_error(&read(&p, 0, 16, &pipe, &["--force"]), 4, "usage", "");
    }
    server.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert_eq!(
        lines.next().unwrap().unwrap(),
        "False",
        "a client connected"
    );
    server.wait().unwrap();
}

/// Text from an image cannot reach a terminal as controls, reorder a line or split it.
#[test]
fn control_and_bidirectional_characters_are_escaped() {
    let d = dir();
    let hostile =
        ".\\a\u{1b}[2J\u{9b}31m\u{202e}\u{2066}\u{2028}\u{85}\u{200b}\u{feff}\u{e0041}b.vhdx";
    let (_, child, _) = family(hostile);
    let p = put(&d, "child.vhdx", &child);
    let r = cli(&["inspect", s(&p)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let text = r.text();
    assert!(
        text.trim_end_matches('\n')
            .chars()
            .all(|c| (' '..='~').contains(&c)),
        "{text:?}"
    );
    assert!(
        text.contains(r"a\u001b[2J\u009b31m\u202e\u2066\u2028\u0085\u200b\ufeff\udb40\udc41b.vhdx"),
        "{text}"
    );
}

// ---------------------------------------------------------------------------------------------
// Added by the mutation audit of the command-line crate: each test below fails when the guard it
// names is broken (see the audit note in `ROADMAP.md`).
// ---------------------------------------------------------------------------------------------

/// Every character that `json::string` must write as `\u` escapes, other than NUL (which cannot be
/// carried in a parent path). A range end is as likely to be off by one as its start.
fn escaped_characters() -> Vec<char> {
    let mut v: Vec<char> = Vec::new();
    for range in [
        0x01..=0x1F,
        0x7F..=0x9F,
        0xAD..=0xAD,
        0x600..=0x605,
        0x61C..=0x61C,
        0x6DD..=0x6DD,
        0x70F..=0x70F,
        0x180E..=0x180E,
        0x200B..=0x200F,
        0x2028..=0x202E,
        0x2060..=0x2064,
        0x2066..=0x206F,
        0xFEFF..=0xFEFF,
        0xFFF9..=0xFFFB,
        0xE0000..=0xE007F,
    ] {
        v.extend(range.filter_map(char::from_u32));
    }
    v
}

/// Every escaped class, each character, in one string from an image: `inspect` prints it as ASCII
/// escapes only, so it can neither drive a terminal nor reorder or split a line.
#[test]
fn every_escaped_character_is_escaped() {
    use std::fmt::Write as _;
    let d = dir();
    let escaped = escaped_characters();
    let mut hostile = String::from(".\\a");
    hostile.extend(&escaped);
    hostile.push_str("z\"q\\r.vhdx");
    let (_, child, _) = family(&hostile);
    let p = put(&d, "child.vhdx", &child);
    let r = cli(&["inspect", s(&p)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let text = r.text();
    assert_eq!(text.matches('\n').count(), 1, "one line");
    assert!(
        text.trim_end_matches('\n')
            .chars()
            .all(|c| (' '..='~').contains(&c)),
        "{text:?}"
    );
    let mut want = String::from("a");
    for c in &escaped {
        match c {
            '\n' => want.push_str("\\n"),
            '\r' => want.push_str("\\r"),
            '\t' => want.push_str("\\t"),
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(want, "\\u{unit:04x}");
                }
            }
        }
    }
    want.push_str("z\\\"q\\\\r.vhdx");
    assert!(text.contains(&want), "{text}\n{want}");
}

/// Names that are not plain file names are never looked up, whichever character makes them so.
#[test]
fn parent_names_with_reserved_characters_are_never_looked_up() {
    let d = dir();
    let allowed = d.join("allowed");
    std::fs::create_dir(&allowed).unwrap();
    for (i, hostile) in [
        r".\a*b.vhdx",
        r".\a?b.vhdx",
        ".\\a\"b.vhdx",
        r".\a<b.vhdx",
        r".\a>b.vhdx",
        r".\a|b.vhdx",
        ".\\a\u{1}b.vhdx",
        ".\\a\u{7f}b.vhdx",
        r".\.",
        ".",
    ]
    .into_iter()
    .enumerate()
    {
        let (_, child, _) = family(hostile);
        let p = put(&d, &format!("odd{i}.vhdx"), &child);
        let r = cli(&["blocks", "--parent-dir", s(&allowed), s(&p)]);
        assert_error(&r, 4, "io", "usable file name");
    }
}

/// Windows drops a trailing dot or space from a name, so `p.vhdx.` would open `p.vhdx`.
#[cfg(windows)]
#[test]
fn a_parent_name_with_a_trailing_dot_or_space_is_not_looked_up() {
    let d = dir();
    let allowed = d.join("allowed");
    std::fs::create_dir(&allowed).unwrap();
    let (parent, _, _) = family("x");
    put(&allowed, "p.vhdx", &parent);
    for (i, hostile) in [r".\p.vhdx.", r".\p.vhdx ", r".\p.vhdx. ."]
        .into_iter()
        .enumerate()
    {
        let (_, child, _) = family(hostile);
        let p = put(&d, &format!("odd{i}.vhdx"), &child);
        let r = cli(&["blocks", "--parent-dir", s(&allowed), s(&p)]);
        assert_error(&r, 4, "io", "usable file name");
    }
}

/// A `--parent-dir` in a device namespace makes every parent a device path: refused before any
/// call looks at it, since looking at a pipe connects to its server.
#[cfg(windows)]
#[test]
fn a_parent_dir_in_a_device_namespace_is_refused() {
    let d = dir();
    let (_, child, _) = family(r".\vhdkit-no-such-pipe");
    let p = put(&d, "child.vhdx", &child);
    for pipe_dir in [
        r"\\.\pipe",
        "//./pipe",
        r"\\?\pipe",
        r"\\?\GLOBALROOT\Device\NamedPipe",
    ] {
        let r = cli(&["blocks", "--parent-dir", pipe_dir, s(&p)]);
        assert_error(&r, 4, "io", "a parent name is not a regular file");
    }
}

/// A UNC pipe path is a device path, refused by its text: the host is never looked up.
#[cfg(windows)]
#[test]
fn a_unc_pipe_path_is_refused_by_its_text() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    for pipe in [
        r"\\vhdkit-no-such-host\pipe\x",
        "//vhdkit-no-such-host/pipe/x",
        r"\\?\UNC\vhdkit-no-such-host\pipe\x",
    ] {
        let start = std::time::Instant::now();
        let r = cli(&["inspect", pipe]);
        assert_error(&r, 4, "io", "cannot open the file: other");
        assert_error(
            &cli(&["blocks", pipe]),
            4,
            "io",
            "cannot open the file: other",
        );
        assert_error(
            &read(&p, 0, 16, pipe, &["--force"]),
            4,
            "usage",
            "not a regular file",
        );
        assert!(start.elapsed().as_secs() < 20, "{pipe}");
    }
}

/// Trailing dots and spaces name another file on Windows.
#[cfg(windows)]
#[test]
fn an_output_with_a_trailing_dot_or_space_is_refused() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    for name in ["out.bin.", "out.bin ", "out.bin. "] {
        let r = read(&p, 0, 16, s(&d.join(name)), &["--force"]);
        assert_error(&r, 4, "usage", "file name is not usable");
        assert_eq!(names(&d), ["a.vhdx"], "{name:?}");
    }
}

/// Standard output appended to an opened parent would corrupt it, as it would the image.
#[test]
fn stdout_redirected_onto_a_parent_is_refused() {
    let d = dir();
    let parents = d.join("parents");
    std::fs::create_dir(&parents).unwrap();
    let (parent, child, _) = family(r".\parent.vhdx");
    let target = put(&parents, "parent.vhdx", &parent);
    let p = put(&d, "child.vhdx", &child);
    let append = std::fs::OpenOptions::new()
        .append(true)
        .open(&target)
        .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(["read", "--offset", "0", "--length", "16", "--output", "-"])
        .args(["--parent-dir", s(&parents)])
        .arg(&p)
        .stdout(Stdio::from(append))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("input files"));
    assert!(std::fs::read(&target).unwrap() == parent);
}

/// A VHDX file is protected only when it might be a parent this run never opened: with no parent
/// to find, or with the whole chain open, an unrelated one is replaced like any other file.
#[test]
fn force_replaces_an_unrelated_vhdx_when_no_parent_can_be_missed() {
    let d = dir();
    let (builder, disk) = sample();
    let image = put(&d, "a.vhdx", &builder.build());
    let other = put(&d, "other.vhdx", &sample().0.build());
    let r = read(&image, 0, 16, s(&other), &["--force"]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert!(std::fs::read(&other).unwrap() == disk[..16]);

    let parents = d.join("parents");
    std::fs::create_dir(&parents).unwrap();
    let (parent, child, disk) = family(r".\parent.vhdx");
    put(&parents, "parent.vhdx", &parent);
    let image = put(&d, "child.vhdx", &child);
    let other = put(&d, "other2.vhdx", &sample().0.build());
    let r = read(
        &image,
        0,
        16,
        s(&other),
        &["--force", "--parent-dir", s(&parents)],
    );
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert!(std::fs::read(&other).unwrap() == disk[..16]);
}

/// The grammar of the options is enforced, with the message that says which rule.
#[test]
fn option_grammar_violations_are_usage_errors_that_say_which() {
    fn with<'a>(output: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
        let mut v = vec!["read", "--offset", "0", "--length", "1", "--output", output];
        v.extend_from_slice(extra);
        v
    }
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let p = s(&p);
    let o = d.join("o.bin");
    let o = s(&o);
    // The same command without the fault succeeds.
    assert_eq!(cli(&with(o, &[p])).code, 0);
    assert_error(
        &cli(&with(o, &["--force", "--force", p])),
        4,
        "usage",
        "repeated option",
    );
    assert_error(
        &cli(&with(o, &["--max-length", "9", "--max-length", "9", p])),
        4,
        "usage",
        "repeated option",
    );
    assert_error(
        &cli(&["inspect", "--bogus", p]),
        4,
        "usage",
        "unknown option",
    );
    assert_error(&cli(&["inspect", "--bogus"]), 4, "usage", "unknown option");
    assert_error(&cli(&["inspect", p, p]), 4, "usage", "exactly one path");
    assert_error(
        &cli(&["inspect", "--", p, p]),
        4,
        "usage",
        "exactly one path",
    );
    assert_error(
        &cli(&["inspect", p, "--", p]),
        4,
        "usage",
        "exactly one path",
    );
    assert_error(&cli(&["inspect", "--"]), 4, "usage", "exactly one path");
    assert_error(&cli(&["inspect"]), 4, "usage", "a path is required");
    assert_error(
        &cli(&["inspect", "--max-bytes", "x", p]),
        4,
        "usage",
        "needs a number",
    );
    assert_error(
        &cli(&["inspect", "--max-bytes"]),
        4,
        "usage",
        "needs a number",
    );
    assert_error(&cli(&["read", "--output"]), 4, "usage", "needs a value");
    // After `--` even an option-looking name is the path (so it is an open failure, not usage).
    assert_error(&cli(&["inspect", "--", "--bogus"]), 4, "io", "cannot open");
    assert_eq!(cli(&["inspect", "--", p]).code, 0);
}

/// A differencing image of 34 partially present blocks whose sector bitmap alternates, so that
/// `blocks` meets 69632 one-sector runs (more than the default cap of 65536).
fn many_runs() -> Vec<u8> {
    const BLOCKS: usize = 34;
    let mut b = ImageBuilder::new(BLOCKS as u64 * MB, 1 << 20, 512).differencing(locator(&[
        ("relative_path", r".\parent.vhdx"),
        ("parent_linkage", &braced(common::guid(0x51))),
    ]));
    let mine = b.alloc(&vec![0x77; BS]);
    for block in 0..BLOCKS as u64 {
        b.set_payload(block, STATE_PARTIALLY_PRESENT, mine);
    }
    let mut bits = vec![0u8; BS];
    bits[..BLOCKS * 2048 / 8].fill(0x55);
    b.set_bitmap(0, &bits);
    b.build()
}

#[test]
fn blocks_stops_at_the_default_cap_of_runs() {
    let d = dir();
    let p = put(&d, "many.vhdx", &many_runs());
    let r = cli(&["blocks", s(&p)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let lines = r.lines();
    assert_eq!(lines.len(), 65536 + 2);
    assert_eq!(
        lines[0],
        r#"{"ok":true,"type":"disk","virtual_size":35651584,"block_size":1048576,"logical_sector_size":512,"differencing":true,"parents_opened":0}"#
    );
    assert_eq!(
        lines[1..3],
        [
            r#"{"type":"file","offset":0,"length":512,"depth":0}"#,
            r#"{"type":"parent","offset":512,"length":512}"#
        ]
    );
    assert_eq!(
        lines[65537],
        r#"{"type":"end","runs":65536,"covered":33554432,"truncated":true}"#
    );
    // Raising the cap shows the rest.
    let r = cli(&["blocks", "--max-runs", "70000", s(&p)]);
    assert_eq!(r.lines().len(), 69632 + 2);
    assert!(
        r.text()
            .ends_with("\"runs\":69632,\"covered\":35651584,\"truncated\":false}\n")
    );
}

/// A consumer that stops reading blocks the worker inside a write that holds the output lock. The
/// deadline must still end the process (exit 4, `internal deadline exceeded` on stderr) and not wait
/// for that lock, and for `blocks` it must not try to add a line to the stream.
#[cfg(debug_assertions)]
#[test]
fn blocks_to_a_consumer_that_stopped_reading_ends_at_the_deadline() {
    use std::io::Read as _;
    let d = dir();
    let p = put(&d, "many.vhdx", &many_runs());
    let mut child = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(["blocks", s(&p)])
        .env("VHDKIT_CLI_TEST_DEADLINE_MS", "1000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed().as_secs() > 20 {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let status = status.expect("the deadline did not end the process: it waited for the lock");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(status.code(), Some(4), "{stderr}");
    assert!(stderr.contains("internal deadline exceeded"), "{stderr}");
    // Nothing was added to what the consumer had not read: no error line mixed into the stream.
    let mut rest = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut rest).unwrap();
    assert!(
        !String::from_utf8_lossy(&rest).contains("internal deadline"),
        "an error line was written to the stream"
    );
}

/// A disk of zeros large enough for the longest reads below, cheap to build.
fn big_zero_disk() -> Vec<u8> {
    ImageBuilder::new(1 << 40, 1 << 28, 512).build()
}

/// Under the 1 GiB default cap, and long enough that the copy takes a good part of a second.
const LONG: u64 = 1000 * MB;

/// Without `--force` a file that appears at the output name while the copy runs is never replaced:
/// the copy fails and the file stays as it is.
#[test]
fn a_file_that_appears_while_reading_is_never_replaced() {
    let d = dir();
    let p = put(&d, "big.vhdx", &big_zero_disk());
    let out = d.join("out.bin");
    let start = std::time::Instant::now();
    let child = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(["read", "--offset", "0", "--length", &LONG.to_string()])
        .args(["--output", s(&out), s(&p)])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The copy is under its partial name; now someone else makes the final name.
    while !names(&d).iter().any(|n| n.starts_with("out.bin.partial-")) {
        assert!(start.elapsed().as_secs() < 60, "no partial file appeared");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    std::fs::write(&out, b"keep me").unwrap();
    let run = finish(child.wait_with_output().unwrap());
    assert_eq!(run.code, 4, "{} / {}", run.text(), run.stderr);
    assert!(
        run.text().contains("cannot finish the output"),
        "{}",
        run.text()
    );
    assert_eq!(std::fs::read(&out).unwrap(), b"keep me");
    assert_eq!(
        names(&d),
        ["big.vhdx", "out.bin"],
        "the partial file is removed"
    );
}

/// A copy that takes much longer than the deadline in total, but never goes a whole deadline without
/// finishing a piece, is not stopped: the deadline of `read` is one of no progress. The consumer
/// of standard output sets the pace, 100 ms a piece against a deadline of 2 s.
#[cfg(debug_assertions)]
#[test]
fn a_slow_read_that_keeps_progressing_is_not_stopped() {
    use std::io::Read as _;
    let d = dir();
    let p = put(&d, "big.vhdx", &big_zero_disk());
    let length = 64 * MB;
    let mut child = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(["read", "--offset", "0", "--length", &length.to_string()])
        .args(["--output", "-", s(&p)])
        .env("VHDKIT_CLI_TEST_DEADLINE_MS", "2000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let start = std::time::Instant::now();
    let (mut total, mut since_pause) = (0u64, 0usize);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = stdout.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        total += n as u64;
        since_pause += n;
        if since_pause >= BS {
            since_pause = 0;
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let elapsed = start.elapsed();
    let run = finish(child.wait_with_output().unwrap());
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(total, length);
    assert!(
        elapsed.as_millis() > 4000,
        "the copy must outlast the deadline by far to prove anything: {elapsed:?}"
    );
}

/// The length cap is checked before the image is opened: a request over it is a `limit` error even
/// when the image does not exist, and no output is created.
#[test]
fn the_length_cap_is_checked_before_anything_is_opened() {
    let d = dir();
    let missing = d.join("missing.vhdx");
    let out = d.join("out.bin");
    let r = read(&missing, 0, (1 << 30) + 1, s(&out), &[]);
    assert_error(&r, 3, "limit", "--max-length");
    let r = read(&missing, 0, 1025, s(&out), &["--max-length", "1024"]);
    assert_error(&r, 3, "limit", "--max-length");
    assert_eq!(names(&d), Vec::<String>::new());
}

/// An open failure names the kind of the OS error and never the path (a broker logs the message).
#[test]
fn open_failures_never_name_the_path() {
    let d = dir();
    let secret = d.join("secret-name-9f3a.vhdx");
    let out = d.join("out.bin");
    for args in [
        vec!["inspect", s(&secret)],
        vec!["blocks", s(&secret)],
        vec![
            "read",
            "--offset",
            "0",
            "--length",
            "1",
            "--output",
            s(&out),
            s(&secret),
        ],
    ] {
        let r = cli(&args);
        assert_error(&r, 4, "io", "cannot open the file");
        assert!(!r.text().contains("secret-name"), "{}", r.text());
        assert!(!r.stderr.contains("secret-name"), "{}", r.stderr);
    }
    // Nor does a missing parent.
    let (_, child, _) = family(r".\secret-parent-77c1.vhdx");
    let p = put(&d, "child.vhdx", &child);
    let r = cli(&["blocks", "--parent-dir", s(&d), s(&p)]);
    assert_error(&r, 4, "io", "parent not found");
    assert!(!r.text().contains("secret-parent"), "{}", r.text());
    assert!(!r.stderr.contains("secret-parent"), "{}", r.stderr);
}

/// The content of a disk is not for other users: the output is created with mode 0o600, and the
/// umask can only remove bits from that. `--force` publishes a new file over the old one, so a
/// looser mode on the file it replaces is not inherited.
#[cfg(unix)]
#[test]
fn an_output_file_is_not_readable_by_group_or_others() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode();
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let out = d.join("out.bin");
    let r = read(&p, 0, 16, s(&out), &[]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert_eq!(mode(&out) & 0o077, 0, "mode {:o}", mode(&out));

    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(mode(&out) & 0o777, 0o666);
    let r = read(&p, 0, 16, s(&out), &["--force"]);
    assert_eq!(r.code, 0, "{} / {}", r.text(), r.stderr);
    assert_eq!(std::fs::read(&out).unwrap().len(), 16);
    assert_eq!(mode(&out) & 0o077, 0, "mode {:o}", mode(&out));
}

/// A handle that writes to the end of `path`, as the shell's `>>` gives.
fn append_to(path: &Path) -> std::fs::File {
    std::fs::OpenOptions::new().append(true).open(path).unwrap()
}

/// The exit code and stderr of a run whose standard output is `stdout`.
fn redirected(args: &[&str], stdout: std::fs::File) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(args)
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Every command writes a line to standard output, so none may run with it on the image.
#[test]
fn no_command_appends_its_output_to_the_image() {
    let d = dir();
    let img = sample().0.build();
    let p = put(&d, "a.vhdx", &img);
    let link = d.join("hard-link.bin");
    std::fs::hard_link(&p, &link).unwrap();
    let out = d.join("out.bin");
    let commands: [&[&str]; 3] = [
        &["inspect", s(&p)],
        &["blocks", s(&p)],
        &[
            "read",
            "--offset",
            "0",
            "--length",
            "16",
            "--output",
            s(&out),
            s(&p),
        ],
    ];
    for args in commands {
        for target in [&p, &link] {
            // `>>`, and `1<>`, which writes from the start.
            let over = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(target)
                .unwrap();
            for stdout in [append_to(target), over] {
                let (code, stderr) = redirected(args, stdout);
                assert_eq!(code, 4, "{args:?} {stderr}");
                assert!(stderr.contains("input files"), "{stderr}");
                assert!(std::fs::read(&p).unwrap() == img, "{args:?} {target:?}");
            }
        }
    }
    assert_eq!(names(&d), ["a.vhdx", "hard-link.bin"]);
}

/// The error line is output too.
#[test]
fn a_failing_command_appends_no_error_line_to_the_image() {
    let d = dir();
    let junk = vec![0xA5u8; 4096];
    let p = put(&d, "junk.vhdx", &junk);
    let commands: [&[&str]; 4] = [
        &["inspect", s(&p)],
        &["blocks", s(&p)],
        &["inspect", "--no-such-option", s(&p)],
        &["no-such-command", s(&p)],
    ];
    for args in commands {
        let (code, stderr) = redirected(args, append_to(&p));
        assert_eq!(code, 4, "{args:?} {stderr}");
        assert!(stderr.contains("input files"), "{stderr}");
        assert!(std::fs::read(&p).unwrap() == junk, "{args:?}");
    }
}

/// `>> image 2>&1`, and `2>> image` alone: nothing may be written to the image by either stream.
#[test]
fn diagnostics_are_not_appended_to_the_image_either() {
    let d = dir();
    let img = sample().0.build();
    let p = put(&d, "a.vhdx", &img);
    for command in ["inspect", "blocks"] {
        let status = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
            .args([command, s(&p)])
            .stdout(Stdio::from(append_to(&p)))
            .stderr(Stdio::from(append_to(&p)))
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(4), "{command}");
        assert!(std::fs::read(&p).unwrap() == img, "{command}");
        let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
            .args([command, s(&p)])
            .stderr(Stdio::from(append_to(&p)))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(4), "{command}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("input files"));
        assert!(std::fs::read(&p).unwrap() == img, "{command}");
    }
}

/// Every opened parent of a chain is an input too, under any of its names.
#[test]
fn no_command_appends_its_output_to_a_parent() {
    let d = dir();
    let parents = d.join("parents");
    std::fs::create_dir(&parents).unwrap();
    let (parent, child, _) = family(r".\parent.vhdx");
    let target = put(&parents, "parent.vhdx", &parent);
    let link = d.join("parent-link.bin");
    std::fs::hard_link(&target, &link).unwrap();
    let p = put(&d, "child.vhdx", &child);
    let out = d.join("out.bin");
    let commands: [&[&str]; 2] = [
        &["blocks", "--parent-dir", s(&parents), s(&p)],
        &[
            "read",
            "--offset",
            "0",
            "--length",
            "16",
            "--output",
            s(&out),
            "--parent-dir",
            s(&parents),
            s(&p),
        ],
    ];
    for args in commands {
        for to in [&target, &link] {
            let (code, stderr) = redirected(args, append_to(to));
            assert_eq!(code, 4, "{args:?} {stderr}");
            assert!(stderr.contains("input files"), "{stderr}");
            assert!(std::fs::read(&target).unwrap() == parent, "{args:?}");
            assert!(std::fs::read(&p).unwrap() == child, "{args:?}");
        }
    }
    assert!(!out.exists());
}

/// Another process writing the image (a running machine) does not stop a redirection elsewhere.
#[test]
fn stdout_to_another_file_works_while_the_image_is_being_written() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    let _writer = append_to(&p);
    let report = d.join("report.json");
    for args in [
        ["inspect", s(&p)].as_slice(),
        &["blocks", s(&p)],
        &[
            "read",
            "--offset",
            "0",
            "--length",
            "16",
            "--output",
            "-",
            s(&p),
        ],
    ] {
        let file = std::fs::File::create(&report).unwrap();
        let (code, stderr) = redirected(args, file);
        assert_eq!(code, 0, "{args:?} {stderr}");
        assert!(std::fs::metadata(&report).unwrap().len() > 0);
    }
}

/// A handle that appends to `path` and lets nobody else read it, so that this program cannot open
/// the file to examine it.
fn append_unreadable(path: &Path) -> std::fs::File {
    let mut options = std::fs::OpenOptions::new();
    options.append(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    let file = options.open(path).unwrap();
    // Root can open it anyway, and then the ordinary refusal applies.
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o200)).unwrap();
    file
}

/// Undo [`append_unreadable`], after its handle is gone.
fn readable_again(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    std::fs::read(path).unwrap()
}

/// An input that cannot be opened is still an input: the line saying so must not be appended to it.
#[test]
fn an_input_that_cannot_be_opened_gets_no_error_line() {
    let d = dir();
    let img = sample().0.build();
    let p = put(&d, "a.vhdx", &img);
    for command in ["inspect", "blocks"] {
        let (code, stderr) = redirected(&[command, s(&p)], append_unreadable(&p));
        assert_eq!(code, 4, "{command} {stderr}");
        assert!(stderr.contains("input files"), "{stderr}");
        assert!(readable_again(&p) == img, "{command}");
    }
}

/// The same for a parent.
#[test]
fn a_parent_that_cannot_be_opened_gets_no_error_line() {
    let d = dir();
    let (parent, child, _) = family(r".\parent.vhdx");
    let target = put(&d, "parent.vhdx", &parent);
    let p = put(&d, "child.vhdx", &child);
    let args = ["blocks", "--parent-dir", s(&d), s(&p)];
    let (code, stderr) = redirected(&args, append_unreadable(&target));
    assert_eq!(code, 4, "{stderr}");
    assert!(stderr.contains("input files"), "{stderr}");
    assert!(readable_again(&target) == parent);
}

/// The command word is not a file the command line names, so a report may be saved under it.
#[test]
fn stdout_to_a_file_named_like_the_command_works() {
    let d = dir();
    let p = put(&d, "a.vhdx", &sample().0.build());
    for command in ["inspect", "blocks"] {
        let report = std::fs::File::create(d.join(command)).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
            .args([command, s(&p)])
            .current_dir(&*d)
            .stdout(Stdio::from(report))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{command}");
        assert!(std::fs::metadata(d.join(command)).unwrap().len() > 0);
    }
}
