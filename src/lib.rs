//! Sans-I/O reader for VHDX virtual disk images, built from [MS-VHDX]. The optional `write`
//! feature, off by default, creates new images and opens existing ones writably (`vhdkit::write`);
//! the reader is read-only.
//!
//! `vhdkit` owns no file, socket, clock or random source. The caller supplies bytes through
//! [`ByteSource`]; the crate checks every length, count and offset against the source and a cap
//! before it allocates or loops, and the reader never writes an image. Every layout is read from the
//! specification and recorded in `docs/sources.md`; no specification text is held here.
//!
//! Section numbers in the documentation are those of [MS-VHDX] (April 2024 revision).
#![no_std]

extern crate alloc;

pub mod bat;
pub mod crc32c;
pub mod disk;
pub mod guid;
pub mod header;
pub mod inspect;
pub mod log;
#[cfg(feature = "write")]
mod logwrite;
pub mod meta;
pub mod parent;
pub mod region;
#[cfg(feature = "write")]
mod session;
pub mod source;
#[cfg(feature = "write")]
pub mod write;

mod error;

pub use error::Error;
pub use guid::Guid;
pub use source::ByteSource;
#[cfg(feature = "write")]
pub use write::ByteStore;

/// One kibibyte, the unit the specification uses for the header section layout.
pub const KIB: u64 = 1024;

/// One mebibyte: every object in the file is aligned to it (section 2.1).
pub const MIB: u64 = 1024 * KIB;
