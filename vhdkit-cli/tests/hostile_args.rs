//! Command-line edge cases found by review: option values that look like options, an output that
//! names a directory, and a success line that could not be delivered.

#![allow(clippy::unreadable_literal)]

#[path = "../../tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use common::{ImageBuilder, MB};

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
        "vhdkit-cli-ha-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

/// The image `a.vhdx` in a fresh directory.
fn setup() -> TempDir {
    let d = dir();
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.present_block(0, |i| u8::try_from(i % 251).unwrap());
    std::fs::write(d.join("a.vhdx"), b.build()).unwrap();
    d
}

/// Run in `d`, so that a relative output lands there and never in the package directory.
fn run_in(d: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"))
        .args(args)
        .current_dir(d)
        .output()
        .unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn files(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

/// `--output --force` is a missing file name, not a file called `--force`.
#[test]
fn a_text_option_never_takes_an_option_as_its_value() {
    let d = setup();
    for args in [
        [
            "read", "--offset", "0", "--length", "4", "--output", "--force", "a.vhdx",
        ],
        [
            "read", "--offset", "0", "--length", "4", "--output", "--", "a.vhdx",
        ],
    ] {
        let (code, out, _) = run_in(&d, &args);
        assert_eq!(code, 4, "{out}");
        assert!(out.contains("\"kind\":\"usage\""), "{out}");
        assert!(out.contains("option needs a value"), "{out}");
        assert_eq!(files(&d), ["a.vhdx"]);
    }
    let (code, out, _) = run_in(&d, &["blocks", "--parent-dir", "--max-runs", "a.vhdx"]);
    assert_eq!(code, 4, "{out}");
    assert!(out.contains("option needs a value"), "{out}");
    // A name that starts with dashes is still reachable, spelled as a path.
    let (code, out, _) = run_in(
        &d,
        &[
            "read",
            "--offset",
            "0",
            "--length",
            "4",
            "--output",
            "./--force",
            "a.vhdx",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(files(&d), ["--force", "a.vhdx"]);
}

/// A trailing separator, or a final `.`, names a directory; it must not create a file of that name.
#[test]
fn an_output_that_names_a_directory_is_refused() {
    let d = setup();
    let mut spellings = vec!["newdir/", "newdir/.", "newdir/./"];
    if cfg!(windows) {
        spellings.extend(["newdir\\", "newdir\\."]);
    }
    for out in spellings {
        let (code, text, _) = run_in(
            &d,
            &[
                "read", "--offset", "0", "--length", "4", "--output", out, "a.vhdx",
            ],
        );
        assert_eq!(code, 4, "{text}");
        assert!(text.contains("\"kind\":\"usage\""), "{text}");
        assert_eq!(files(&d), ["a.vhdx"]);
    }
}

/// When the one line of `inspect` cannot be delivered the run did not succeed, whatever the file said.
#[test]
fn a_success_line_that_cannot_be_written_is_not_exit_0() {
    let d = setup();
    let mut command = Command::new(env!("CARGO_BIN_EXE_vhdkit-cli"));
    command.args(["inspect", "a.vhdx"]).current_dir(&*d);
    // On Unix the reader is gone before the process starts, so there is no race with its write.
    #[cfg(unix)]
    let mut child = {
        let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(reader);
        let writer = std::os::fd::OwnedFd::from(writer);
        command.stdout(Stdio::from(writer)).spawn().unwrap()
    };
    // Windows: the reader goes away before the process has got as far as writing.
    #[cfg(not(unix))]
    let mut child = {
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        drop(child.stdout.take());
        child
    };
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(4));
}
