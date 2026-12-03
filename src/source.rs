//! The caller-supplied byte source: the only way bytes enter the crate.
//!
//! The crate never opens a file. A caller implements [`ByteSource`] over whatever holds the image (a
//! slice, a memory map, positioned reads on a file, a network range request) and the reader asks for
//! exactly the ranges it needs. Reads are exact: either the whole buffer is filled or an error is
//! returned.

use crate::Error;

/// Random-access, read-only bytes of one image file.
pub trait ByteSource {
    /// The length of the file in bytes.
    fn len(&self) -> u64;

    /// Whether the file is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fill `buf` with the bytes starting at `offset`.
    ///
    /// # Errors
    ///
    /// [`Error::Truncated`] when `offset + buf.len()` is past [`len`](Self::len) (or overflows);
    /// [`Error::Source`] when the source holds the bytes but cannot deliver them.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error>;
}

impl ByteSource for [u8] {
    fn len(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(Error::Truncated)?;
        if end > ByteSource::len(self) {
            return Err(Error::Truncated);
        }
        // `end` fits in `usize` because it is at most `self.len()`.
        let start = usize::try_from(offset).map_err(|_| Error::Truncated)?;
        let end = usize::try_from(end).map_err(|_| Error::Truncated)?;
        buf.copy_from_slice(&self[start..end]);
        Ok(())
    }
}

impl<T: ByteSource + ?Sized> ByteSource for &T {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        (**self).read_at(offset, buf)
    }
}

/// Read exactly `N` bytes at `offset` into a fixed array. The size is a compile-time constant, so no
/// field of the file can size this buffer.
///
/// # Errors
///
/// As [`ByteSource::read_at`].
pub fn read_array<const N: usize, S: ByteSource + ?Sized>(
    source: &S,
    offset: u64,
) -> Result<[u8; N], Error> {
    let mut buf = [0u8; N];
    source.read_at(offset, &mut buf)?;
    Ok(buf)
}
