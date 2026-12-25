//! Opening an image: regular files only, read-only, by position. No device, pipe or socket is ever
//! opened.

use std::fs::{File, OpenOptions};
use std::path::Path;

use vhdkit::{ByteSource, Error};

#[cfg(not(any(windows, unix)))]
compile_error!(
    "vhdkit-cli reads by position and supports only Windows (seek_read) and Unix (read_at) targets"
);

/// A file opened read-only, read by position. Nothing here writes, seeks a shared cursor or opens
/// another file.
pub struct FileSource {
    file: File,
    len: u64,
    /// Device and inode, to recognise the file again (Windows uses share modes instead).
    #[cfg(unix)]
    pub id: (u64, u64),
    /// Creation time, which tells a redirection onto this file from one onto another.
    #[cfg(windows)]
    pub created: u64,
}

/// Whether the text of a path names a Windows device, pipe or other non-file namespace. This is
/// decided before any call that would open the path: opening a named pipe, even for its metadata,
/// connects to its server, which may then impersonate this process.
#[cfg(windows)]
fn is_device_text(path: &Path) -> bool {
    if path
        .to_string_lossy()
        .replace('/', r"\")
        .starts_with(r"\??\")
    {
        return true;
    }
    // `absolute` is text only. It turns `NUL` and `//./pipe/x` into `\\.\` form.
    let Ok(full) = std::path::absolute(path) else {
        return false;
    };
    let full = full
        .to_string_lossy()
        .replace('/', r"\")
        .to_ascii_lowercase();
    let unc_pipe = |rest: &str| rest.split('\\').nth(1) == Some("pipe");
    if let Some(rest) = full.strip_prefix(r"\\?\") {
        if let Some(unc) = rest.strip_prefix(r"unc\") {
            return unc_pipe(unc);
        }
        let b = rest.as_bytes();
        let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
        return !(drive || rest.starts_with("volume{"));
    }
    if full.starts_with(r"\\.\") {
        return true;
    }
    full.strip_prefix(r"\\").is_some_and(unc_pipe)
}

/// Whether `path`, or a link it names, is in a device namespace.
pub fn is_device(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut current = path.to_path_buf();
        for _ in 0..32 {
            if is_device_text(&current) {
                return true;
            }
            // `read_link` looks at the link itself and does not open its target.
            let Ok(target) = std::fs::read_link(&current) else {
                return false;
            };
            current = match current.parent() {
                Some(dir) => dir.join(target),
                None => target,
            };
        }
        true
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

impl FileSource {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let not_regular = || std::io::Error::other("not a regular file");
        if is_device(path) {
            return Err(not_regular());
        }
        // Look before opening: `metadata` follows symlinks and does not open the path for reading,
        // so a FIFO or a device node is refused here instead of blocking in `open` on Unix. A race
        // remains (the path may be swapped for a FIFO between this check and the open); without a
        // dependency or `unsafe` the file cannot be opened with `O_NONBLOCK`, and the internal
        // deadline is the backstop for that window. The check on the opened handle below stays.
        if !std::fs::metadata(path)?.is_file() {
            return Err(not_regular());
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE: never block a running host.
            options.share_mode(7);
        }
        let file = options.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(not_regular());
        }
        Ok(Self {
            len: meta.len(),
            #[cfg(unix)]
            id: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino())
            },
            #[cfg(windows)]
            created: std::os::windows::fs::MetadataExt::creation_time(&meta),
            file,
        })
    }

    fn read_some(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        #[cfg(windows)]
        {
            std::os::windows::fs::FileExt::seek_read(&self.file, buf, offset)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_at(&self.file, buf, offset)
        }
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
        let mut done = 0usize;
        while done < buf.len() {
            match self.read_some(&mut buf[done..], offset + done as u64) {
                Ok(0) => return Err(Error::Truncated),
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(Error::Source),
            }
        }
        Ok(())
    }
}
