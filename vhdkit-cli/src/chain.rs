//! Opening an image for `blocks` and `read`, with its parents only when `--parent-dir` says where.
//!
//! The parent paths in an image are untrusted text. Only the final file name of a path is used, and
//! it is looked up directly inside the named directory, so `..`, absolute and UNC paths are never
//! followed.

use std::path::{Path, PathBuf};

use vhdkit::Error;
use vhdkit::disk::{Image, OpenOptions, ParentOpener};
use vhdkit::parent::Candidate;

use crate::Failure;
use crate::input::{FileSource, is_device};
use crate::output::check_streams;

/// The files that were opened, kept so the output of `read` is never one of them.
#[derive(Default)]
pub struct Inputs {
    /// The image and every parent opened.
    pub paths: Vec<PathBuf>,
    /// Their device and inode numbers.
    #[cfg(unix)]
    pub ids: Vec<(u64, u64)>,
}

impl Inputs {
    pub fn add(&mut self, path: PathBuf, source: &FileSource) {
        self.paths.push(path);
        #[cfg(unix)]
        self.ids.push(source.id);
        #[cfg(not(unix))]
        let _ = source;
    }
}

/// The final component of a parent path from an image, or `None` when it is not a plain file name.
/// Both separators split, whatever the host.
pub fn file_name(path: &str) -> Option<&str> {
    let name = path.rsplit(['\\', '/']).next()?;
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        // Drive-relative paths and alternate data streams.
        && !name.contains([':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        // Windows strips these, which would change the name.
        && !(cfg!(windows) && (name.ends_with('.') || name.ends_with(' ')));
    plain.then_some(name)
}

struct DirOpener<'a> {
    dir: &'a Path,
    inputs: &'a mut Inputs,
    failure: Option<Failure>,
}

impl DirOpener<'_> {
    fn find(&mut self, candidates: &[Candidate<'_>]) -> Result<FileSource, Failure> {
        let mut named = false;
        for name in candidates.iter().filter_map(|c| file_name(c.path)) {
            named = true;
            let path = self.dir.join(name);
            let cannot =
                |e: std::io::Error| Failure::io(format!("cannot open a parent file: {}", e.kind()));
            if is_device(&path) {
                return Err(Failure::io("a parent name is not a regular file"));
            }
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_symlink() => {
                    return Err(Failure::io("a parent file in --parent-dir is a link"));
                }
                // Before the open, which may fail on the very file a stream is redirected onto.
                Ok(_) => check_streams(&path)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(cannot(e)),
            }
            let source = FileSource::open(&path).map_err(cannot)?;
            self.inputs.add(path, &source);
            return Ok(source);
        }
        Err(Failure::io(if named {
            "parent not found in --parent-dir"
        } else {
            "no parent path has a usable file name"
        }))
    }
}

impl ParentOpener<FileSource> for DirOpener<'_> {
    fn open_parent(&mut self, candidates: &[Candidate<'_>]) -> Result<Option<FileSource>, Error> {
        match self.find(candidates) {
            Ok(source) => Ok(Some(source)),
            Err(f) => {
                self.failure = Some(f);
                Ok(None)
            }
        }
    }
}

/// An opened image and the files behind it.
pub struct Opened {
    pub image: Image<FileSource>,
    pub inputs: Inputs,
}

/// Open the image at `path`; with `parent_dir`, its whole chain.
pub fn open(path: &str, parent_dir: Option<&str>) -> Result<Opened, Failure> {
    let source = FileSource::open(Path::new(path))
        .map_err(|e| Failure::io(format!("cannot open the file: {}", e.kind())))?;
    let mut inputs = Inputs::default();
    inputs.add(PathBuf::from(path), &source);
    let options = OpenOptions::new();
    let image = match parent_dir {
        None => Image::open(source, &options)?,
        Some(dir) => {
            let mut opener = DirOpener {
                dir: Path::new(dir),
                inputs: &mut inputs,
                failure: None,
            };
            let chain = Image::open_chain(source, &options, &mut opener);
            if let Some(f) = opener.failure {
                return Err(f);
            }
            chain?
        }
    };
    Ok(Opened { image, inputs })
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn only_a_plain_final_name_survives() {
        for (path, name) in [
            (r".\p.vhdx", Some("p.vhdx")),
            (r"..\..\secret\p.vhdx", Some("p.vhdx")),
            (r"\\server\share\p.vhdx", Some("p.vhdx")),
            (r"C:\vm\p.vhdx", Some("p.vhdx")),
            ("/etc/passwd", Some("passwd")),
            (r".\..", None),
            ("..", None),
            (".", None),
            (r"dir\", None),
            ("C:p.vhdx", None),
            (r".\p.vhdx:stream", None),
            (".\\a\u{1b}b", None),
        ] {
            assert_eq!(file_name(path), name, "{path:?}");
        }
        #[cfg(windows)]
        for path in [r".\.. ", r".\...", r".\p.vhdx.", r".\p.vhdx "] {
            assert_eq!(file_name(path), None, "{path:?}");
        }
    }
}
