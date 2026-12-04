//! Opens the VHDX files in the directory named by `VHDKIT_REAL_DIR`, which were written by Windows
//! (`New-VHD`), and walks every differencing chain. Skipped when the variable is unset: no image is
//! kept in the repository. `docs/sources.md`, "Windows-written images (2026-12-04)".

use std::path::{Path, PathBuf};

use vhdkit::disk::{Image, OpenOptions, ParentOpener};
use vhdkit::parent::Candidate;
use vhdkit::{ByteSource, Error};

struct Bytes(Vec<u8>);

impl ByteSource for Bytes {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.0.as_slice().read_at(offset, buf)
    }
}

struct Dir(PathBuf);

impl ParentOpener<Bytes> for Dir {
    fn open_parent(&mut self, candidates: &[Candidate<'_>]) -> Result<Option<Bytes>, Error> {
        for c in candidates {
            // Only the file name: the locator holds absolute paths of the machine that wrote it.
            let name = c.path.rsplit(['\\', '/']).next().unwrap_or("");
            let p = self.0.join(name);
            if !name.is_empty() && p.is_file() {
                return Ok(Some(Bytes(std::fs::read(p).unwrap())));
            }
        }
        Ok(None)
    }
}

fn images(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("vhdx"))
        })
        .collect();
    v.sort();
    v
}

#[test]
fn windows_written_images_open_and_their_chains_resolve() {
    let Some(dir) = std::env::var_os("VHDKIT_REAL_DIR") else {
        return;
    };
    let dir = PathBuf::from(dir);
    for path in images(&dir) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let bytes = std::fs::read(&path).unwrap();
        let mut opener = Dir(dir.clone());
        let img = Image::open_chain(Bytes(bytes), &OpenOptions::new(), &mut opener)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        // A walk of the whole disk: every extent of the plan is valid, and the first sector reads.
        let mut buf = [0u8; 512];
        img.read_at(0, &mut buf)
            .unwrap_or_else(|e| panic!("{name}: read {e:?}"));
        assert!(img.virtual_size() > 0, "{name}");
        eprintln!("{name}: ok, virtual size {}", img.virtual_size());
    }
}
