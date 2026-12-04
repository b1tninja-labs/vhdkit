//! `unsafe` is allowed in this crate in exactly one file, `src/counting_alloc.rs`. A separate test
//! binary, so it never shares the process-wide counters of `tests/probe.rs`.

use std::fs;
use std::path::Path;

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn unsafe_appears_only_in_counting_alloc() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("tests"), &mut files);
    // Mentions are spelled in pieces so this file does not match itself.
    let words = [["un", "safe"].concat(), ["allow(un", "safe_code"].concat()];
    for f in files {
        let name = f.file_name().unwrap().to_str().unwrap();
        if name == "counting_alloc.rs" || name == "unsafe_scope.rs" {
            continue;
        }
        let text = fs::read_to_string(&f).unwrap();
        for w in &words {
            // Prose may mention the word in a comment; code may not use it.
            for line in text.lines() {
                let code = line.split("//").next().unwrap();
                assert!(!code.contains(w.as_str()), "{}: {line}", f.display());
            }
        }
    }
}
