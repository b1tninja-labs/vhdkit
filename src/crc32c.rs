//! CRC-32C (Castagnoli), the checksum every [MS-VHDX] structure uses (section 2).
//!
//! Section 2 names CRC-32C and "the Castagnoli polynomial, code 0x1EDC6F41". RFC 7143 section 13.1
//! (the successor of RFC 3720 section 12.1) gives the same generator as 0x11edc6f41, with the leading
//! term, and defines the computation: complement the leading 32 bits, divide, complement the
//! remainder. That is the reflected, table-driven CRC with an initial value and a final XOR of all
//! ones, which is what this module computes. It is checked against the examples of RFC 7143
//! Appendix A.4 in `tests/crc.rs`.

/// The generator polynomial without its leading term, as named in [MS-VHDX] section 2.
const POLYNOMIAL: u32 = 0x1EDC_6F41;

/// The same polynomial with its bits reversed, for the reflected (least significant bit first)
/// algorithm.
const REFLECTED: u32 = POLYNOMIAL.reverse_bits();

const TABLE: [u32; 256] = build_table();

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i: u32 = 0;
    while i < 256 {
        let mut crc = i;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ REFLECTED
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i as usize] = crc;
        i += 1;
    }
    table
}

/// An incremental CRC-32C.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crc32c(u32);

impl Default for Crc32c {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32c {
    /// Start a new checksum.
    #[must_use]
    pub const fn new() -> Self {
        Self(!0)
    }

    /// Feed bytes.
    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.0;
        for &byte in data {
            crc = (crc >> 8) ^ TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize];
        }
        self.0 = crc;
    }

    /// The checksum of everything fed so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        !self.0
    }
}

/// The CRC-32C of `data`.
#[must_use]
pub fn checksum(data: &[u8]) -> u32 {
    let mut crc = Crc32c::new();
    crc.update(data);
    crc.finish()
}

/// The CRC-32C of `data` with the four bytes at `field_offset` taken as zero, the rule every
/// structure of [MS-VHDX] states for its own `Checksum` field (2.2.2, 2.2.3.1, 2.3.1.1). The input
/// is not copied or modified.
///
/// When `data` is shorter than `field_offset + 4` the missing bytes are simply absent from the sum;
/// callers pass whole structures.
#[must_use]
pub fn checksum_with_zeroed_field(data: &[u8], field_offset: usize) -> u32 {
    let mut crc = Crc32c::new();
    let split = field_offset.min(data.len());
    crc.update(&data[..split]);
    let rest = field_offset.saturating_add(4);
    if rest <= data.len() {
        crc.update(&[0; 4]);
        crc.update(&data[rest..]);
    }
    crc.finish()
}
