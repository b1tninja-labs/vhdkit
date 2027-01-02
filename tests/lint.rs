//! The core does no I/O and has no unsafe code (vhdx.hostile.noio). `unsafe_code = "forbid"` in the
//! manifest's lint table stops the second at compile time; this test greps the sources for the
//! first and for any use of a clock or randomness, so a dependency-free `no_std` core stays that way.

use std::fs;
use std::path::Path;

fn sources() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        // `src/bin` is the command-line binary (feature `cli`), which does I/O by design. Any other
        // directory would hide library modules from this scan.
        assert!(
            !path.is_dir() || path.file_name().is_some_and(|n| n == "bin"),
            "{} is not scanned",
            path.display()
        );
        if path.extension().is_some_and(|e| e == "rs") {
            out.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                fs::read_to_string(&path).unwrap(),
            ));
        }
    }
    assert!(out.len() >= 10, "found {} source files", out.len());
    out
}

#[test]
fn core_has_no_io_and_no_unsafe() {
    // Needles are assembled so that this file does not contain them either.
    let needles = [
        ["std", "::", "fs"].concat(),
        ["std", "::", "net"].concat(),
        ["std", "::", "io"].concat(),
        ["std", "::", "time"].concat(),
        ["std", "::", "env"].concat(),
        ["std", "::", "process"].concat(),
        ["System", "Time"].concat(),
        ["Inst", "ant"].concat(),
        ["get", "random"].concat(),
        ["rand", "::"].concat(),
        ["unsa", "fe"].concat(),
        ["extern ", "crate std"].concat(),
    ];
    for (name, text) in sources() {
        for needle in &needles {
            assert!(
                !text.contains(needle.as_str()),
                "{name} contains `{needle}`"
            );
        }
    }
    // The crate is `no_std`.
    let lib = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs")).unwrap();
    assert!(lib.contains("#![no_std]"));
}
