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

/// A file read through positioned reads: the image is never loaded whole and is opened read-only.
struct FileSource {
    file: std::fs::File,
    len: u64,
}

impl FileSource {
    fn open(path: &Path) -> FileSource {
        let file = std::fs::OpenOptions::new().read(true).open(path).unwrap();
        let len = file.metadata().unwrap().len();
        FileSource { file, len }
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(Error::Truncated)?;
        if end > self.len {
            return Err(Error::Truncated);
        }
        #[cfg(windows)]
        let mut done = 0;
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            while done < buf.len() {
                let n = self
                    .file
                    .seek_read(&mut buf[done..], offset + done as u64)
                    .map_err(|_| Error::Truncated)?;
                if n == 0 {
                    return Err(Error::Truncated);
                }
                done += n;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file
                .read_exact_at(buf, offset)
                .map_err(|_| Error::Truncated)?;
        }
        Ok(())
    }
}

/// `VHDKIT_REAL_IMAGE` names one large Windows-written VHDX (a Windows Server evaluation base image, read-only,
/// kept outside every repository). Opened read-only through positioned reads. The reader's claims are checked
/// against bytes that are defined by other standards: the protective MBR signature in the first sector and the
/// GPT header signature in the second. `docs/sources.md`, "Windows-written images".
#[test]
fn large_real_image_reads_through_the_virtual_disk() {
    let Some(path) = std::env::var_os("VHDKIT_REAL_IMAGE") else {
        return;
    };
    let src = FileSource::open(Path::new(&path));
    let img = Image::open(src, &OpenOptions::new()).unwrap_or_else(|e| panic!("open: {e:?}"));
    assert!(img.virtual_size() > 0);
    let mut s0 = [0u8; 512];
    img.read_at(0, &mut s0).unwrap();
    assert_eq!(&s0[510..512], &[0x55, 0xAA], "protective MBR signature");
    let mut s1 = [0u8; 512];
    img.read_at(512, &mut s1).unwrap();
    assert_eq!(&s1[0..8], b"EFI PART", "GPT header signature");
    eprintln!("real image ok, virtual size {}", img.virtual_size());
}

/// Resolves the parent by the candidate paths and opens it read-only through `FileSource`.
struct PathOpener;

impl ParentOpener<FileSource> for PathOpener {
    fn open_parent(&mut self, candidates: &[Candidate<'_>]) -> Result<Option<FileSource>, Error> {
        for c in candidates {
            let p = Path::new(c.path);
            if p.is_file() {
                return Ok(Some(FileSource::open(p)));
            }
        }
        Ok(None)
    }
}

/// `VHDKIT_REAL_CHILD` names a freshly created, empty differencing child (Hyper-V `New-VHD -Differencing`) of the
/// large base image named by `VHDKIT_REAL_IMAGE`. Every virtual byte of the child is a Parent extent, so a read
/// through the chain must equal the same read of the base opened on its own. Both are opened read-only.
#[test]
fn differencing_child_of_a_large_real_image_reads_the_parents_bytes() {
    let (Some(child), Some(base)) = (
        std::env::var_os("VHDKIT_REAL_CHILD"),
        std::env::var_os("VHDKIT_REAL_IMAGE"),
    ) else {
        return;
    };
    let chain = Image::open_chain(
        FileSource::open(Path::new(&child)),
        &OpenOptions::new(),
        &mut PathOpener,
    )
    .unwrap_or_else(|e| panic!("open_chain: {e:?}"));
    let solo = Image::open(FileSource::open(Path::new(&base)), &OpenOptions::new()).unwrap();
    assert_eq!(chain.virtual_size(), solo.virtual_size());
    let size = solo.virtual_size();
    let mut offsets = vec![0u64, 512, 1 << 20, (1 << 20) - 512, size - 4096];
    // A fixed stride across the whole disk, never the same block twice in a row.
    let mut o = 3 << 20;
    while o < size - 4096 {
        offsets.push(o + 512 * (o % 7));
        o += 1_000_003 * 4096;
    }
    let mut compared = 0;
    let mut nonzero = 0;
    for off in offsets {
        let mut a = [0u8; 4096];
        let mut b = [0u8; 4096];
        chain
            .read_at(off, &mut a)
            .unwrap_or_else(|e| panic!("chain read at {off}: {e:?}"));
        solo.read_at(off, &mut b)
            .unwrap_or_else(|e| panic!("base read at {off}: {e:?}"));
        assert_eq!(a, b, "child and base differ at virtual offset {off}");
        compared += 1;
        if a.iter().any(|&x| x != 0) {
            nonzero += 1;
        }
    }
    assert!(compared > 20, "{compared}");
    assert!(
        nonzero > 2,
        "the comparison must include real data, not only zeros ({nonzero} of {compared})"
    );
    eprintln!("compared {compared} offsets, {nonzero} with data");
}
