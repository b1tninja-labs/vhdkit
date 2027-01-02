//! `import` and `child`: make a new image. The inputs are opened read-only; the image is written
//! under a partial name and published when it is complete.

use std::path::{Component, Path};

use vhdkit::Guid;
use vhdkit::disk::{DEFAULT_MAX_CHAIN_DEPTH, Image};
use vhdkit::write::{
    ChildIdentity, ChildOptions, CreateOptions, DEFAULT_BLOCK_SIZE, DEFAULT_CHILD_BLOCK_SIZE,
    NewIdentity, ParentPaths, create_child, import,
};

use crate::chain::{self, Inputs};
use crate::input::FileSource;
use crate::output::{Existing, Sink};
use crate::store::FileStore;
use crate::{Failure, args};

/// A fresh random GUID from the operating system; never zero.
fn new_guid() -> Result<Guid, Failure> {
    let mut bytes = [0u8; 16];
    loop {
        getrandom::fill(&mut bytes).map_err(|_| Failure::io("cannot get random bytes"))?;
        if bytes != [0u8; 16] {
            return Ok(Guid::from_bytes(bytes));
        }
    }
}

fn guid_text(g: Guid) -> String {
    g.to_string().to_ascii_lowercase()
}

/// `--block-size`, checked here so that a bad one is a usage error.
fn block_size(parsed: &args::Parsed, default: u32) -> Result<u32, Failure> {
    let Some(n) = parsed.number("--block-size")? else {
        return Ok(default);
    };
    u32::try_from(n)
        .ok()
        .filter(|n| n.is_power_of_two() && (1 << 20..=256 << 20).contains(n))
        .ok_or_else(|| {
            Failure::usage("--block-size must be a power of two from 1048576 to 268435456")
        })
}

fn sector_size(parsed: &args::Parsed, name: &str, default: u32) -> Result<u32, Failure> {
    match parsed.number(name)? {
        None => Ok(default),
        Some(512) => Ok(512),
        Some(4096) => Ok(4096),
        Some(_) => Err(Failure::usage("a sector size must be 512 or 4096")),
    }
}

/// `--output`, which must be a file.
fn output_of(parsed: &args::Parsed) -> Result<&str, Failure> {
    match parsed.value("--output") {
        Some("-") => Err(Failure::usage(
            "an image cannot be written to standard output",
        )),
        Some(output) => Ok(output),
        None => Err(Failure::usage("--output is required")),
    }
}

fn create_sink(output: &str, force: bool, inputs: &Inputs) -> Result<Sink, Failure> {
    // An image this run never opened may depend on an existing VHDX file.
    let existing = Existing {
        inputs,
        keep_vhdx: Some(
            "the output is a VHDX file that may be the parent of another image; remove it first",
        ),
    };
    Sink::create(output, force, &existing)
}

/// Write the image into the partial file of `sink` with `build`, then publish it.
fn write_and_publish(
    sink: Sink,
    build: impl FnOnce(&mut FileStore) -> Result<(), vhdkit::Error>,
) -> Result<(), Failure> {
    let mut store = FileStore::new(sink.store_file()?);
    let result = build(&mut store);
    if let Some(kind) = store.error {
        return Err(Failure::io(format!("cannot write the output: {kind}")));
    }
    result?;
    drop(store);
    sink.publish()
}

pub fn run_import(args: &[String]) -> Result<String, Failure> {
    let parsed = args::parse(
        args,
        &[
            "--block-size",
            "--logical-sector-size",
            "--physical-sector-size",
        ],
        &["--output"],
        &["--fixed", "--force"],
    )?;
    let output = output_of(&parsed)?;
    let defaults = CreateOptions::new();
    let block = block_size(&parsed, DEFAULT_BLOCK_SIZE)?;
    let options = defaults
        .with_block_size(block)
        .with_logical_sector_size(sector_size(&parsed, "--logical-sector-size", 512)?)
        .with_physical_sector_size(sector_size(&parsed, "--physical-sector-size", 4096)?)
        .with_fixed(parsed.switch("--fixed"));
    let path = Path::new(&parsed.path);
    let raw = FileSource::open(path)
        .map_err(|e| Failure::io(format!("cannot open the file: {}", e.kind())))?;
    let mut inputs = Inputs::default();
    inputs.add(path.to_path_buf(), &raw);
    let identity = NewIdentity {
        file_write_guid: new_guid()?,
        data_write_guid: new_guid()?,
        virtual_disk_id: new_guid()?,
    };
    let sink = create_sink(output, parsed.switch("--force"), &inputs)?;
    let size = vhdkit::ByteSource::len(&raw);
    write_and_publish(sink, |store| import(store, &raw, &identity, &options))?;
    Ok(format!(
        "{{\"ok\":true,\"virtual_size\":{size},\"block_size\":{block},\"virtual_disk_id\":\"{}\",\
         \"data_write_guid\":\"{}\",\"file_write_guid\":\"{}\"}}",
        guid_text(identity.virtual_disk_id),
        guid_text(identity.data_write_guid),
        guid_text(identity.file_write_guid),
    ))
}

/// The `relative_path` from the directory `from` to the file `to`, both absolute with links
/// resolved, `\` separated (2.6.2.6.3). `None` when they share no root (another drive or share) or
/// a component cannot be written in such a path.
fn relative_path(from: &Path, to: &Path) -> Option<String> {
    let from: Vec<Component<'_>> = from.components().collect();
    let to: Vec<Component<'_>> = to.components().collect();
    let (name, dirs) = to.split_last()?;
    if from.first() != dirs.first() {
        return None;
    }
    let common = from.iter().zip(dirs).take_while(|(a, b)| a == b).count();
    let mut parts = if common == from.len() {
        vec!["."]
    } else {
        vec![".."; from.len() - common]
    };
    for c in dirs[common..].iter().chain([name]) {
        let s = c.as_os_str().to_str()?;
        if s.contains(['\\', ':']) {
            return None;
        }
        parts.push(s);
    }
    Some(parts.join("\\"))
}

/// The paths a child at `output` records for the parent at `parent`.
struct Paths {
    relative: Option<String>,
    absolute: Option<String>,
}

impl Paths {
    fn find(output: &Path, parent: &Path) -> Result<Self, Failure> {
        let cannot = |e: std::io::Error| {
            Failure::io(format!("cannot resolve the parent path: {}", e.kind()))
        };
        let parent = std::fs::canonicalize(parent).map_err(cannot)?;
        let dir = match output.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => Path::new("."),
        };
        let dir = std::fs::canonicalize(dir).map_err(cannot)?;
        let unusable = || Failure::usage("the parent's path cannot be recorded in a child");
        // `--parent-dir` looks a parent up by the final name, so it must be one it accepts.
        let name = parent
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(unusable)?;
        if chain::file_name(name) != Some(name) {
            return Err(unusable());
        }
        let relative = relative_path(&dir, &parent);
        // `canonicalize` gives the `\\?\` form on Windows. There is no Win32 path elsewhere.
        let absolute = if cfg!(windows) {
            Some(parent.to_str().ok_or_else(unusable)?.to_owned())
        } else {
            None
        };
        if relative.is_none() && absolute.is_none() {
            return Err(unusable());
        }
        Ok(Self { relative, absolute })
    }
}

/// The number of files in the chain of `image`, itself included.
fn depth(image: &Image<FileSource>) -> usize {
    let mut n = 1;
    let mut link = image.parent();
    while let Some(parent) = link {
        n += 1;
        link = parent.parent();
    }
    n
}

pub fn run_child(args: &[String]) -> Result<String, Failure> {
    let parsed = args::parse(
        args,
        &["--block-size"],
        &["--output", "--parent-dir"],
        &["--force"],
    )?;
    let output = output_of(&parsed)?;
    let block = block_size(&parsed, DEFAULT_CHILD_BLOCK_SIZE)?;
    let opened = chain::open(&parsed.path, parsed.value("--parent-dir"))?;
    let parent = &opened.image;
    if parent.has_parent() && parent.parent().is_none() {
        return Err(Failure::usage(
            "the parent is a differencing image; pass --parent-dir",
        ));
    }
    if depth(parent) >= DEFAULT_MAX_CHAIN_DEPTH {
        return Err(Failure::new(
            "limit",
            3,
            "a child would make the parent chain too deep",
        ));
    }
    let identity = ChildIdentity {
        file_write_guid: new_guid()?,
        data_write_guid: new_guid()?,
    };
    let sink = create_sink(output, parsed.switch("--force"), &opened.inputs)?;
    // After the sink: the directory of the output now certainly exists.
    let paths = Paths::find(Path::new(output), Path::new(&parsed.path))?;
    let paths = ParentPaths {
        relative: paths.relative.as_deref(),
        volume: None,
        absolute_win32: paths.absolute.as_deref(),
    };
    let options = ChildOptions::new().with_block_size(block);
    write_and_publish(sink, |store| {
        create_child(store, parent, &identity, &paths, &options)
    })?;
    Ok(format!(
        "{{\"ok\":true,\"virtual_size\":{},\"block_size\":{block},\"data_write_guid\":\"{}\",\
         \"file_write_guid\":\"{}\",\"parent_linkage\":\"{}\"}}",
        parent.virtual_size(),
        guid_text(identity.data_write_guid),
        guid_text(identity.file_write_guid),
        guid_text(parent.data_write_guid()),
    ))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::relative_path;

    #[test]
    fn relative_paths_use_backslashes() {
        let root = if cfg!(windows) { r"\\?\C:\" } else { "/" };
        let at = |parts: &[&str]| {
            let mut p = Path::new(root).to_path_buf();
            p.extend(parts);
            p
        };
        for (from, to, want) in [
            (&["a"][..], &["a", "p.vhdx"][..], r".\p.vhdx"),
            (&["a"], &["a", "s", "p.vhdx"], r".\s\p.vhdx"),
            (&["a", "b", "c"], &["a", "p.vhdx"], r"..\..\p.vhdx"),
            (&["a", "b"], &["a", "d", "p.vhdx"], r"..\d\p.vhdx"),
            (&[], &["p.vhdx"], r".\p.vhdx"),
        ] {
            assert_eq!(relative_path(&at(from), &at(to)).as_deref(), Some(want));
        }
        #[cfg(windows)]
        assert_eq!(
            relative_path(Path::new(r"\\?\C:\a"), Path::new(r"\\?\D:\a\p.vhdx")),
            None
        );
        #[cfg(unix)]
        for bad in ["a:b", r"a\b"] {
            assert_eq!(relative_path(&at(&[]), &at(&[bad, "p.vhdx"])), None);
        }
    }
}
