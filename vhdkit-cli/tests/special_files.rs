//! Paths that are not a regular, readable file: each is an `io` error, exit 4, promptly, and the
//! message never carries the path. Run as a child process over the temp directory.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vhdkit-cli-special-{}", std::process::id()));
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

fn inspect(path: &str) -> Run {
    cli(&["inspect", "--", path])
}

/// Exit 4, kind io, one line, and neither stream holds the path (raw or JSON-escaped).
fn assert_io(r: &Run, path: &str) {
    assert_eq!(r.code, 4, "{} / {}", r.stdout, r.stderr);
    assert!(r.stdout.contains("\"kind\":\"io\""), "{}", r.stdout);
    assert_eq!(r.stdout.matches('\n').count(), 1, "{:?}", r.stdout);
    assert!(r.stdout.ends_with('\n'));
    assert!(!r.stderr.contains("internal error"), "{}", r.stderr);
    if !path.is_empty() {
        let escaped = path.replace('\\', "\\\\");
        for text in [&r.stdout, &r.stderr] {
            assert!(!text.contains(path) && !text.contains(&escaped), "{text}");
        }
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn a_directory_is_io() {
    let d = temp("a-directory");
    std::fs::create_dir_all(&d).unwrap();
    assert_io(&inspect(s(&d)), s(&d));
    let _ = std::fs::remove_dir(&d);
}

#[test]
fn a_symlink_to_a_directory_is_io() {
    let d = temp("link-target-dir");
    let l = temp("link-to-dir");
    std::fs::create_dir_all(&d).unwrap();
    let _ = std::fs::remove_dir(&l);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(&d, &l);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&d, &l);
    // Creating a symlink needs a privilege on Windows: skip silently without it.
    if made.is_ok() {
        assert_io(&inspect(s(&l)), s(&l));
        let _ = std::fs::remove_dir(&l);
        let _ = std::fs::remove_file(&l);
    }
    let _ = std::fs::remove_dir(&d);
}

#[test]
fn a_nonexistent_path_is_io() {
    let p = temp("never-created.vhdx");
    assert_io(&inspect(s(&p)), s(&p));
}

#[test]
fn a_trailing_separator_is_io() {
    let f = temp("file-with-slash.vhdx");
    std::fs::write(&f, b"x").unwrap();
    let with_sep = format!("{}{}", s(&f), std::path::MAIN_SEPARATOR);
    assert_io(&inspect(&with_sep), &with_sep);
    let d = temp("dir-with-slash");
    std::fs::create_dir_all(&d).unwrap();
    let with_sep = format!("{}{}", s(&d), std::path::MAIN_SEPARATOR);
    assert_io(&inspect(&with_sep), &with_sep);
    let _ = std::fs::remove_file(&f);
    let _ = std::fs::remove_dir(&d);
}

#[test]
fn an_empty_path_is_io_without_a_panic() {
    assert_io(&inspect(""), "");
}

#[test]
fn a_zero_byte_file_is_a_clean_error() {
    let f = temp("zero.vhdx");
    std::fs::write(&f, b"").unwrap();
    let r = inspect(s(&f));
    let _ = std::fs::remove_file(&f);
    // A file with no bytes is a truncated image: invalid (2), never a panic or a hang.
    assert_eq!(r.code, 2, "{} / {}", r.stdout, r.stderr);
    assert!(r.stdout.contains("\"kind\":\"invalid\""), "{}", r.stdout);
    assert!(!r.stderr.contains("internal error"), "{}", r.stderr);
}

#[cfg(windows)]
#[test]
fn a_path_longer_than_max_path_is_io() {
    // Well past MAX_PATH (260) in the verbatim form, which Windows accepts, but never present.
    let long = format!(r"\\?\{}\{}", s(&temp("x")), "a".repeat(300));
    assert_io(&inspect(&long), &long);
    // The verbatim form of a real, empty file opens and is then an invalid (truncated) image.
    let real = temp("long-ok.vhdx");
    std::fs::write(&real, b"").unwrap();
    let r = inspect(&format!(r"\\?\{}", s(&real)));
    let _ = std::fs::remove_file(&real);
    assert_eq!(r.code, 2, "{} / {}", r.stdout, r.stderr);
}

#[cfg(unix)]
#[test]
fn a_fifo_is_io_promptly() {
    let f = temp("a-fifo");
    let _ = std::fs::remove_file(&f);
    let made = Command::new("mkfifo").arg(&f).status();
    if !matches!(made, Ok(st) if st.success()) {
        return; // no mkfifo on this system
    }
    let start = std::time::Instant::now();
    let r = inspect(s(&f));
    let took = start.elapsed();
    let _ = std::fs::remove_file(&f);
    assert_io(&r, s(&f));
    assert!(took < std::time::Duration::from_secs(5), "took {took:?}");
}

#[cfg(unix)]
#[test]
fn a_device_node_is_io_promptly() {
    let start = std::time::Instant::now();
    let r = inspect("/dev/null");
    assert_io(&r, "/dev/null");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
}
