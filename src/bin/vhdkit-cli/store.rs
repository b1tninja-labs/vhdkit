//! The file a new image is written into: the partial output of [`crate::output::Sink`], as a
//! [`ByteStore`].

use std::fs::File;
use std::io::ErrorKind;
use std::sync::atomic::Ordering;

use vhdkit::{ByteSource, ByteStore, Error};

use crate::PROGRESS;
use crate::output::SYNC_EVERY;

/// A file written by position. `flush` is `sync_all`.
pub struct FileStore {
    file: File,
    len: u64,
    unsynced: u64,
    /// Everything below this has been written, if only with zeros.
    #[cfg(windows)]
    filled: u64,
    /// The first operating system error, so that the report can name its kind.
    pub error: Option<ErrorKind>,
}

impl FileStore {
    /// Over an empty file open for writing.
    pub fn new(file: File) -> Self {
        Self {
            file,
            len: 0,
            unsynced: 0,
            #[cfg(windows)]
            filled: 0,
            error: None,
        }
    }

    fn keep(&mut self, result: std::io::Result<()>) -> Result<(), Error> {
        result.map_err(|e| {
            self.error.get_or_insert(e.kind());
            Error::Source
        })
    }

    fn write_all(&mut self, offset: u64, buf: &[u8]) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            let mut done = 0usize;
            while done < buf.len() {
                match std::os::windows::fs::FileExt::seek_write(
                    &self.file,
                    &buf[done..],
                    offset + done as u64,
                ) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(n) => done += n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
        }
        #[cfg(unix)]
        std::os::unix::fs::FileExt::write_all_at(&self.file, buf, offset)?;
        // Flushing as it goes keeps the last flush short (see `SYNC_EVERY`).
        self.unsynced += buf.len() as u64;
        if self.unsynced >= SYNC_EVERY {
            self.file.sync_data()?;
            self.unsynced = 0;
        }
        PROGRESS.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// NTFS zero-fills everything between the last byte written and a write beyond it, inside that
    /// one call. A fixed image can skip many gigabytes of zeros, so write them here in pieces,
    /// which the deadline can see.
    #[cfg(windows)]
    fn fill_to(&mut self, offset: u64) -> std::io::Result<()> {
        if offset <= self.filled {
            return Ok(());
        }
        let zeros = vec![0u8; 1 << 20];
        while self.filled < offset {
            let n = usize::try_from(offset - self.filled)
                .map_or(zeros.len(), |left| left.min(zeros.len()));
            self.write_all(self.filled, &zeros[..n])?;
            self.filled += n as u64;
        }
        Ok(())
    }
}

impl ByteSource for FileStore {
    fn len(&self) -> u64 {
        self.len
    }

    /// The writer never reads what it writes, and the partial file is opened for writing only.
    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<(), Error> {
        Err(Error::Source)
    }
}

impl ByteStore for FileStore {
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error> {
        let end = offset
            .checked_add(buf.len() as u64)
            .filter(|&end| end <= self.len)
            .ok_or(Error::Source)?;
        #[cfg(windows)]
        {
            let filled = self.fill_to(offset);
            self.keep(filled)?;
            self.filled = self.filled.max(end);
        }
        #[cfg(not(windows))]
        let _ = end;
        let written = self.write_all(offset, buf);
        self.keep(written)?;
        #[cfg(debug_assertions)]
        crate::test_fault("mid");
        Ok(())
    }

    fn set_len(&mut self, len: u64) -> Result<(), Error> {
        let set = self.file.set_len(len);
        self.keep(set)?;
        self.len = len;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        let synced = self.file.sync_all();
        self.keep(synced)?;
        self.unsynced = 0;
        Ok(())
    }
}
