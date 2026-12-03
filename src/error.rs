//! The one error type of the reader.

use core::fmt;

/// Why an image could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// A read went past the end of the source, or the buffer ended before the structure did.
    Truncated,
    /// A field holds a value the specification does not permit.
    Invalid(&'static str),
    /// The image is well formed as far as it goes but uses something this crate refuses
    /// (an unknown required item, an unsupported version).
    Unsupported(&'static str),
    /// No usable copy of a structure exists, so the image is corrupt.
    Corrupt(&'static str),
    /// A count or length is valid for the format but exceeds a limit this crate enforces.
    Limit(&'static str),
    /// The caller's [`ByteSource`](crate::ByteSource) failed to deliver bytes it holds.
    Source,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated image"),
            Self::Invalid(what) => write!(f, "invalid {what}"),
            Self::Unsupported(what) => write!(f, "unsupported {what}"),
            Self::Corrupt(what) => write!(f, "corrupt {what}"),
            Self::Limit(what) => write!(f, "{what} over the limit"),
            Self::Source => f.write_str("byte source failed"),
        }
    }
}

impl core::error::Error for Error {}
