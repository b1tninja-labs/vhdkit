//! The virtual-disk reader: where the bytes of a virtual range are (sections 2.4, 2.5.1.1).
//!
//! A read is planned as a list of [`Extent`]s that tile the requested range, never as a copy: a 64 TB
//! run of zeros is one extent. The planner itself is open (`ROADMAP.md` rows `vhdx.read.*`,
//! milestone M2); this module holds the vocabulary it will return.

/// Where a run of virtual-disk bytes comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extent {
    /// The run reads as zeros: a zero block, or an unallocated block under the zeros policy
    /// (2.5.1.1 and Appendix A note 11).
    Zero {
        /// Length of the run in bytes.
        len: u64,
    },
    /// The run is stored in this file.
    File {
        /// File offset of the first byte.
        offset: u64,
        /// Length of the run in bytes.
        len: u64,
    },
    /// The run is defined by the parent of a differencing image (2.5.1.1).
    Parent {
        /// Length of the run in bytes.
        len: u64,
    },
}

impl Extent {
    /// The length of the run in bytes.
    #[must_use]
    pub const fn len(&self) -> u64 {
        match *self {
            Self::Zero { len } | Self::File { len, .. } | Self::Parent { len } => len,
        }
    }

    /// Whether the run is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
