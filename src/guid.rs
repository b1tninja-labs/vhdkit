//! 128-bit GUIDs as they appear in the file (sections 2.2.2, 2.2.3.2, 2.6.1.2, 2.6.2).
//!
//! [MS-VHDX] calls these fields "a GUID in binary form" (2.2.3.2) and never states a byte order. This
//! crate stores the 16 bytes exactly as they sit in the file and converts to and from the textual form
//! with the packet representation of [MS-DTYP] 2.3.4.2: `Data1`, `Data2` and `Data3` little-endian,
//! the eight `Data4` bytes in order. That choice was confirmed against seven real images on
//! 2026-12-03 (`docs/sources.md`, "Real-image check"); the raw bytes are always available through [`Guid::as_bytes`].

use core::fmt;
use core::str::FromStr;

use crate::Error;

/// A GUID, held as the 16 bytes found in the file.
///
/// The ordering is the lexicographic order of those stored bytes, not of the textual form; it exists
/// so a GUID can key a sorted collection.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Guid([u8; 16]);

impl Guid {
    /// The all-zero GUID. A zero `LogGuid` means the log is empty (2.2.2).
    pub const ZERO: Self = Self([0; 16]);

    /// The BAT region (2.2.3.2): `2DC27766-F623-4200-9D64-115E9BFD4A08`.
    pub const REGION_BAT: Self = Self::from_fields(
        0x2DC2_7766,
        0xF623,
        0x4200,
        [0x9D, 0x64, 0x11, 0x5E, 0x9B, 0xFD, 0x4A, 0x08],
    );

    /// The metadata region (2.2.3.2): `8B7CA206-4790-4B9A-B8FE-575F050F886E`.
    pub const REGION_METADATA: Self = Self::from_fields(
        0x8B7C_A206,
        0x4790,
        0x4B9A,
        [0xB8, 0xFE, 0x57, 0x5F, 0x05, 0x0F, 0x88, 0x6E],
    );

    /// The File Parameters item (2.6.2): `CAA16737-FA36-4D43-B3B6-33F0AA44E76B`.
    pub const ITEM_FILE_PARAMETERS: Self = Self::from_fields(
        0xCAA1_6737,
        0xFA36,
        0x4D43,
        [0xB3, 0xB6, 0x33, 0xF0, 0xAA, 0x44, 0xE7, 0x6B],
    );

    /// The Virtual Disk Size item (2.6.2): `2FA54224-CD1B-4876-B211-5DBED83BF4B8`.
    pub const ITEM_VIRTUAL_DISK_SIZE: Self = Self::from_fields(
        0x2FA5_4224,
        0xCD1B,
        0x4876,
        [0xB2, 0x11, 0x5D, 0xBE, 0xD8, 0x3B, 0xF4, 0xB8],
    );

    /// The Virtual Disk ID item (2.6.2): `BECA12AB-B2E6-4523-93EF-C309E000C746`.
    pub const ITEM_VIRTUAL_DISK_ID: Self = Self::from_fields(
        0xBECA_12AB,
        0xB2E6,
        0x4523,
        [0x93, 0xEF, 0xC3, 0x09, 0xE0, 0x00, 0xC7, 0x46],
    );

    /// The Logical Sector Size item (2.6.2): `8141BF1D-A96F-4709-BA47-F233A8FAAB5F`.
    pub const ITEM_LOGICAL_SECTOR_SIZE: Self = Self::from_fields(
        0x8141_BF1D,
        0xA96F,
        0x4709,
        [0xBA, 0x47, 0xF2, 0x33, 0xA8, 0xFA, 0xAB, 0x5F],
    );

    /// The Physical Sector Size item (2.6.2): `CDA348C7-445D-4471-9CC9-E9885251C556`.
    pub const ITEM_PHYSICAL_SECTOR_SIZE: Self = Self::from_fields(
        0xCDA3_48C7,
        0x445D,
        0x4471,
        [0x9C, 0xC9, 0xE9, 0x88, 0x52, 0x51, 0xC5, 0x56],
    );

    /// The Parent Locator item (2.6.2): `A8D35F2D-B30B-454D-ABF7-D3D84834AB0C`.
    pub const ITEM_PARENT_LOCATOR: Self = Self::from_fields(
        0xA8D3_5F2D,
        0xB30B,
        0x454D,
        [0xAB, 0xF7, 0xD3, 0xD8, 0x48, 0x34, 0xAB, 0x0C],
    );

    /// The VHDX parent locator type (2.6.2.6.3): `B04AEFB7-D19E-4A81-B789-25B8E9445913`.
    pub const LOCATOR_TYPE_VHDX: Self = Self::from_fields(
        0xB04A_EFB7,
        0xD19E,
        0x4A81,
        [0xB7, 0x89, 0x25, 0xB8, 0xE9, 0x44, 0x59, 0x13],
    );

    /// Wrap the 16 bytes found in the file.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Build a GUID from the four members of the textual form (`Data1-Data2-Data3-Data4`), storing
    /// the first three little-endian ([MS-DTYP] 2.3.4.2).
    #[must_use]
    pub const fn from_fields(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        let d1 = data1.to_le_bytes();
        let d2 = data2.to_le_bytes();
        let d3 = data3.to_le_bytes();
        Self([
            d1[0], d1[1], d1[2], d1[3], d2[0], d2[1], d3[0], d3[1], data4[0], data4[1], data4[2],
            data4[3], data4[4], data4[5], data4[6], data4[7],
        ])
    }

    /// The 16 bytes as stored in the file.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Whether every byte is zero.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.0 == [0; 16]
    }
}

impl fmt::Display for Guid {
    /// The canonical upper-case hyphenated form, the one the specification prints.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let d2 = u16::from_le_bytes([b[4], b[5]]);
        let d3 = u16::from_le_bytes([b[6], b[7]]);
        write!(
            f,
            "{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Guid({self})")
    }
}

impl From<[u8; 16]> for Guid {
    /// The same as [`Guid::from_bytes`]: the 16 bytes as found in the file.
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl From<Guid> for [u8; 16] {
    /// The same as [`Guid::as_bytes`], by value.
    fn from(guid: Guid) -> Self {
        guid.0
    }
}

impl FromStr for Guid {
    type Err = Error;

    /// Parse the canonical `8-4-4-4-12` hexadecimal text, in either hex case, with or without one
    /// pair of surrounding braces. The inverse of [`Display`](fmt::Display), using the same
    /// field-to-byte mapping as [`Guid::from_fields`].
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for any other text.
    fn from_str(text: &str) -> Result<Self, Error> {
        let b = text.as_bytes();
        let inner = match b {
            [b'{', inner @ .., b'}'] => inner,
            _ => b,
        };
        parse_hyphenated(inner)
    }
}

/// Parse exactly 36 bytes of `8-4-4-4-12` hexadecimal text, either case, no braces. Shared by
/// [`FromStr`] and the parent locator's braced linkage text.
pub(crate) fn parse_hyphenated(b: &[u8]) -> Result<Guid, Error> {
    const BAD: Error = Error::Invalid("GUID text");
    if b.len() != 36 {
        return Err(BAD);
    }
    let mut nibbles = [0u8; 32];
    let mut n = 0;
    for (i, &c) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return Err(BAD);
            }
            continue;
        }
        nibbles[n] = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => return Err(BAD),
        };
        n += 1;
    }
    let byte = |k: usize| (nibbles[2 * k] << 4) | nibbles[2 * k + 1];
    let data1 = u32::from_be_bytes([byte(0), byte(1), byte(2), byte(3)]);
    let data2 = u16::from_be_bytes([byte(4), byte(5)]);
    let data3 = u16::from_be_bytes([byte(6), byte(7)]);
    let data4 = [
        byte(8),
        byte(9),
        byte(10),
        byte(11),
        byte(12),
        byte(13),
        byte(14),
        byte(15),
    ];
    Ok(Guid::from_fields(data1, data2, data3, data4))
}
