//! The BAT geometry and entry layout (MS-VHDX 2.4, 2.5, 2.5.1; vhdx.bat.*). The equations are the
//! ones read from the equation images of 2.5 (docs/sources.md); every expected number below is worked
//! by hand from them. Figure 6 gives the chunk-ratio-4 interleave. The state and offset tests
//! (vhdx.bat.offsets, vhdx.bat.payload-states) use images hand-built from the layouts R1 to R5 and R12
//! of docs/sources.md: the specification has no structure example (section 3 is "None"), so none is a
//! capture of a real image. The BAT sits at 1 MiB and the blocks after it; the file body is zeros.

use vhdkit::bat::{Bat, BatEntry, Geometry, PayloadState, SectorBitmapState};
use vhdkit::{ByteSource, Error, MIB};

const GIB: u64 = 1 << 30;

/// Block size 1 MB with 512-byte sectors gives chunk ratio 2^23 * 512 / 2^20 = 4096; a geometry
/// with chunk ratio 4 does not exist in the legal parameter range (the smallest ratio is 16), so
/// Figure 6's ratio is exercised through the index functions on the smallest legal ratio below and
/// checked against the figure's pattern with the ratio read from the geometry.
#[test]
fn equations_by_hand() {
    // 1 GiB, 1 MiB blocks, 512 B sectors: ratio 4096; 1024 payload blocks; ceil(1024/4096) = 1 bitmap
    // block; dynamic total = 1024 + Fl(1023/4096) = 1024; differencing total = 1 * 4097.
    let g = Geometry::new(GIB, 1 << 20, 512).unwrap();
    assert_eq!(g.chunk_ratio(), 4096);
    assert_eq!(g.payload_blocks(), 1024);
    assert_eq!(g.sector_bitmap_blocks(), 1);
    assert_eq!(g.total_entries(false), 1024);
    assert_eq!(g.total_entries(true), 4097);
    assert_eq!(g.chunk_size(), 1 << 32);

    // 16 GiB, 256 MiB blocks, 512 B sectors: ratio 2^32/2^28 = 16; 64 payload blocks; 4 bitmap
    // blocks; dynamic total = 64 + Fl(63/16) = 67; differencing = 4 * 17 = 68.
    let g = Geometry::new(16 * GIB, 256 << 20, 512).unwrap();
    assert_eq!(g.chunk_ratio(), 16);
    assert_eq!(g.payload_blocks(), 64);
    assert_eq!(g.sector_bitmap_blocks(), 4);
    assert_eq!(g.total_entries(false), 67);
    assert_eq!(g.total_entries(true), 68);

    // 4096 B sectors: ratio 2^23 * 4096 / 2^20 = 32768 for 1 MiB blocks.
    let g = Geometry::new(MIB, 1 << 20, 4096).unwrap();
    assert_eq!(g.chunk_ratio(), 32768);
    assert_eq!((g.payload_blocks(), g.sector_bitmap_blocks()), (1, 1));
    assert_eq!(g.total_entries(false), 1);
    assert_eq!(g.total_entries(true), 32769);

    // A disk that is not a whole number of blocks rounds up: 1 MiB + 512 B -> 2 blocks.
    let g = Geometry::new(MIB + 512, 1 << 20, 512).unwrap();
    assert_eq!(g.payload_blocks(), 2);
    assert_eq!(g.total_entries(false), 2);
}

/// Figure 6: with chunk ratio 4 the entries run PB0 PB1 PB2 PB3 SB0 PB4 PB5 PB6 PB7 SB1. The legal
/// ratio is at least 16, so the pattern is checked on the ratio-16 geometry: payload block n sits at
/// n + n/16 and the entry of bitmap block c at c * 17 + 16, which for ratio 4 would be n + n/4 and
/// c * 5 + 4, the indices of the figure (SB0 at 4, PB4 at 5, PB7 at 8, SB1 at 9).
#[test]
fn interleave_with_chunk_ratio_four() {
    let g = Geometry::new(16 * GIB, 256 << 20, 512).unwrap();
    assert_eq!(g.chunk_ratio(), 16);
    // Chunk 0: payload blocks 0..16 at indices 0..16, then SB0 at 16.
    assert_eq!(g.payload_entry_index(0), Some(0));
    assert_eq!(g.payload_entry_index(15), Some(15));
    assert_eq!(g.bitmap_entry_index(0), Some(16));
    // Chunk 1 starts right after.
    assert_eq!(g.payload_entry_index(16), Some(17));
    assert_eq!(g.payload_entry_index(31), Some(32));
    assert_eq!(g.bitmap_entry_index(1), Some(33));
    // The last payload block of a dynamic image is the last entry (2.5).
    let last = g.payload_blocks() - 1;
    assert_eq!(
        g.payload_entry_index(last),
        Some(g.total_entries(false) - 1)
    );
    // The last bitmap entry of a differencing image is the last entry (2.5).
    let last_chunk = g.sector_bitmap_blocks() - 1;
    assert_eq!(
        g.bitmap_entry_index(last_chunk),
        Some(g.total_entries(true) - 1)
    );
    // Out of range.
    assert_eq!(g.payload_entry_index(g.payload_blocks()), None);
    assert_eq!(g.bitmap_entry_index(g.sector_bitmap_blocks()), None);
}

#[test]
fn too_small_region_rejected() {
    let g = Geometry::new(GIB, 1 << 20, 512).unwrap();
    // 1024 entries of 8 bytes for a dynamic image.
    assert!(g.check_region_length(1024 * 8, false).is_ok());
    assert_eq!(
        g.check_region_length(1024 * 8 - 1, false),
        Err(Error::Invalid("BAT region too small"))
    );
    // A differencing image needs 4097 entries.
    assert!(g.check_region_length(4096 * 8, true).is_err());
    assert!(g.check_region_length(4097 * 8, true).is_ok());
}

#[test]
fn geometry_refuses_out_of_range_parameters() {
    assert!(Geometry::new(0, 1 << 20, 512).is_err());
    assert!(Geometry::new(GIB, (1 << 20) - 1, 512).is_err());
    assert!(Geometry::new(GIB, 3 << 20, 512).is_err());
    assert!(Geometry::new(GIB, 512 << 20, 512).is_err());
    assert!(Geometry::new(GIB, 1 << 20, 1024).is_err());
    assert!(Geometry::new(GIB + 1, 1 << 20, 512).is_err());
    // The largest legal disk is 64 TiB with 1 MiB blocks and 4096-byte sectors: no overflow.
    let g = Geometry::new(64 * MIB * MIB, 1 << 20, 4096).unwrap();
    assert_eq!(g.payload_blocks(), 1 << 26);
    assert!(g.check_region_length(u64::MAX, true).is_ok());
}

#[test]
fn entry_bit_layout() {
    // State in the low 3 bits, 17 reserved bits, FileOffsetMB in bits 20..64 (2.5.1).
    let raw = (0x1234u64 << 20) | 6;
    let e = BatEntry::decode(raw).unwrap();
    assert_eq!((e.state, e.file_offset_mb), (6, 0x1234));
    assert_eq!(e.file_offset(), 0x1234 * MIB);
    assert_eq!(
        BatEntry::decode(raw | (1 << 3)),
        Err(Error::Invalid("BAT entry reserved bits"))
    );
    assert_eq!(
        BatEntry::decode(raw | (1 << 19)),
        Err(Error::Invalid("BAT entry reserved bits"))
    );
    // The largest entry: 44 offset bits shifted by 20 do not overflow.
    let e = BatEntry::decode((((1u64 << 44) - 1) << 20) | 7).unwrap();
    assert_eq!(e.state, 7);
    assert_eq!(e.file_offset_mb, (1u64 << 44) - 1);
    assert_eq!(e.file_offset(), 0xFFFF_FFFF_FFF0_0000);
}

// ---- BAT entries on a hand-built image -------------------------------------------------------

const BAT_OFFSET: u64 = MIB;
const BAT_LEN: u64 = MIB;
const FILE_LEN: u64 = 64 * MIB;
/// 2 MiB blocks, 512-byte sectors: chunk ratio 2^23 * 512 / 2^21 = 2048; an 8 MiB disk is 4 payload
/// blocks, 1 bitmap block; dynamic total 4 entries, differencing total 2049 (bitmap entry at 2048).
const BLOCK: u64 = 2 * MIB;

/// A file of `len` bytes whose only non-zero bytes are the BAT at 1 MiB.
struct Img {
    len: u64,
    bat: Vec<u8>,
}

impl Img {
    fn new() -> Self {
        Self {
            len: FILE_LEN,
            bat: vec![0; 2049 * 8],
        }
    }
    fn set(&mut self, index: usize, state: u64, offset_mb: u64) -> &mut Self {
        self.set_raw(index, (offset_mb << 20) | state)
    }
    fn set_raw(&mut self, index: usize, raw: u64) -> &mut Self {
        self.bat[index * 8..index * 8 + 8].copy_from_slice(&raw.to_le_bytes());
        self
    }
}

impl ByteSource for Img {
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
        buf.fill(0);
        for (i, b) in buf.iter_mut().enumerate() {
            let at = offset + i as u64;
            if at >= BAT_OFFSET && at < BAT_OFFSET + self.bat.len() as u64 {
                *b = self.bat[usize::try_from(at - BAT_OFFSET).unwrap()];
            }
        }
        Ok(())
    }
}

fn geometry() -> Geometry {
    let g = Geometry::new(4 * BLOCK, u32::try_from(BLOCK).unwrap(), 512).unwrap();
    assert_eq!((g.chunk_ratio(), g.payload_blocks()), (2048, 4));
    g
}

fn bat(img: &Img, differencing: bool) -> Bat {
    Bat::new(geometry(), differencing, BAT_OFFSET, BAT_LEN, img.len).unwrap()
}

#[test]
fn state_values_are_those_of_the_tables() {
    for (raw, want) in [
        (0, PayloadState::NotPresent),
        (1, PayloadState::Undefined),
        (2, PayloadState::Zero),
        (3, PayloadState::Unmapped),
        (6, PayloadState::FullyPresent),
        (7, PayloadState::PartiallyPresent),
    ] {
        assert_eq!(PayloadState::from_raw(raw), Ok(want));
    }
    assert_eq!(
        SectorBitmapState::from_raw(0),
        Ok(SectorBitmapState::NotPresent)
    );
    assert_eq!(
        SectorBitmapState::from_raw(6),
        Ok(SectorBitmapState::Present)
    );
}

#[test]
fn reserved_states_refused() {
    let mut img = Img::new();
    // Payload states 4 and 5 are reserved (2.5.1.1).
    img.set(0, 4, 0).set(1, 5, 0);
    for differencing in [false, true] {
        let b = bat(&img, differencing);
        for n in 0..2 {
            assert_eq!(
                b.payload_entry(&img, n),
                Err(Error::Invalid("reserved payload block state"))
            );
        }
    }
    // Sector bitmap states 1 to 5 and 7 are reserved (2.5.1.2); the bitmap entry is at index 2048.
    for state in [1, 2, 3, 4, 5, 7] {
        let mut img = Img::new();
        img.set(2048, state, 0);
        let b = bat(&img, true);
        assert_eq!(
            b.bitmap_entry(&img, 0),
            Err(Error::Invalid("reserved sector bitmap block state"))
        );
    }
}

#[test]
fn payload_states_read_back() {
    let mut img = Img::new();
    img.set(0, 0, 0).set(1, 2, 0).set(2, 6, 4).set(3, 3, 0);
    let b = bat(&img, false);
    let e = |n| b.payload_entry(&img, n).unwrap();
    assert_eq!(
        (e(0).state, e(0).file_offset),
        (PayloadState::NotPresent, None)
    );
    assert_eq!((e(1).state, e(1).file_offset), (PayloadState::Zero, None));
    assert_eq!(
        (e(2).state, e(2).file_offset),
        (PayloadState::FullyPresent, Some(4 * MIB))
    );
    assert_eq!(
        (e(3).state, e(3).file_offset),
        (PayloadState::Unmapped, None)
    );
    assert_eq!(
        b.payload_entry(&img, 4),
        Err(Error::Invalid("payload block index"))
    );
}

/// The offset field is reserved for not present and zero and may be stale for undefined and
/// unmapped (2.5.1.1): it is not checked or exposed, so a stale offset past the end of the file does
/// not fail a read.
#[test]
fn offsets_of_states_without_contents_are_ignored() {
    let mut img = Img::new();
    let past = FILE_LEN / MIB + 100;
    img.set(0, 0, past)
        .set(1, 1, past)
        .set(2, 2, past)
        .set(3, 3, past);
    let b = bat(&img, false);
    for n in 0..4 {
        assert_eq!(b.payload_entry(&img, n).unwrap().file_offset, None);
    }
    b.validate_all(&img, &[], 100, 100).unwrap();
}

#[test]
fn partially_present_in_dynamic_rejected() {
    let mut img = Img::new();
    img.set(0, 7, 4);
    let b = bat(&img, false);
    assert_eq!(
        b.payload_entry(&img, 0),
        Err(Error::Invalid(
            "partially present block in a fixed or dynamic image"
        ))
    );
    assert!(b.validate_all(&img, &[], 100, 100).is_err());
}

#[test]
fn partially_present_in_differencing_needs_its_bitmap_block() {
    let mut img = Img::new();
    img.set(0, 7, 4);
    // Bitmap entry (index 2048) not present: refused (2.5.1.1, 2.5.1.2).
    let b = bat(&img, true);
    assert_eq!(
        b.payload_entry(&img, 0),
        Err(Error::Invalid(
            "partially present block without a sector bitmap block"
        ))
    );
    // With the bitmap block present it reads, and the bitmap entry reports its own offset.
    img.set(2048, 6, 8);
    let b = bat(&img, true);
    let e = b.payload_entry(&img, 0).unwrap();
    assert_eq!(
        (e.state, e.file_offset),
        (PayloadState::PartiallyPresent, Some(4 * MIB))
    );
    let s = b.bitmap_entry(&img, 0).unwrap();
    assert_eq!(
        (s.state, s.file_offset),
        (SectorBitmapState::Present, Some(8 * MIB))
    );
}

/// A source whose only non-zero bytes are a BAT at 1 MiB, in a file of the stated length.
struct Small(Vec<u8>, u64);
impl ByteSource for Small {
    fn len(&self) -> u64 {
        self.1
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        buf.fill(0);
        if offset >= MIB && offset < MIB + self.0.len() as u64 {
            let at = usize::try_from(offset - MIB).unwrap();
            buf.copy_from_slice(&self.0[at..at + buf.len()]);
        }
        Ok(())
    }
}

/// A present sector bitmap block is invalid in a fixed or dynamic image (2.5.1.2) and valid in a
/// differencing one. Ratio 16 (16 GiB, 256 MiB blocks) puts chunk 0's bitmap entry at index 16, inside
/// a dynamic table of 67 entries.
#[test]
fn bitmap_present_in_dynamic_rejected() {
    // 4 payload blocks and the interleave: with a smaller ratio the bitmap entry exists in a dynamic
    // table. 16 GiB with 256 MiB blocks has ratio 16 and 64 blocks: chunk 0's bitmap entry is index
    // 16, inside the dynamic table of 67 entries.
    let g = Geometry::new(16 * GIB, 256 << 20, 512).unwrap();
    let len = 8 * GIB;
    let mut bat_bytes = vec![0u8; 67 * 8];
    bat_bytes[16 * 8..17 * 8].copy_from_slice(&((3u64 << 20) | 6).to_le_bytes());
    let src = Small(bat_bytes, len);
    let dynamic = Bat::new(g, false, MIB, MIB, len).unwrap();
    assert_eq!(
        dynamic.bitmap_entry(&src, 0),
        Err(Error::Invalid(
            "present sector bitmap block in a fixed or dynamic image"
        ))
    );
    // The same bytes in a differencing image are a present bitmap block at 3 MiB.
    let diff = Bat::new(g, true, MIB, MIB, len).unwrap();
    assert_eq!(
        diff.bitmap_entry(&src, 0).unwrap().file_offset,
        Some(3 * MIB)
    );
}

#[test]
fn offset_past_end_of_file_rejected() {
    let mut img = Img::new();
    // The last 2 MiB block that fits ends exactly at the file end: accepted.
    img.set(0, 6, (FILE_LEN - BLOCK) / MIB);
    // One megabyte further: the block runs 1 MiB past the end.
    img.set(1, 6, (FILE_LEN - BLOCK) / MIB + 1);
    // Entirely past the end, and the largest 44-bit value (the offset plus the block would overflow
    // if added unchecked).
    img.set(2, 6, FILE_LEN / MIB);
    img.set(3, 6, (1 << 44) - 1);
    let b = bat(&img, false);
    assert_eq!(
        b.payload_entry(&img, 0).unwrap().file_offset,
        Some(FILE_LEN - BLOCK)
    );
    for n in 1..4 {
        assert_eq!(
            b.payload_entry(&img, n),
            Err(Error::Invalid("BAT offset past the end of the file")),
            "block {n}"
        );
    }
    // A bitmap block is 1 MiB: one that ends exactly at the end is accepted, one megabyte on is not.
    let mut img = Img::new();
    img.set(2048, 6, FILE_LEN / MIB - 1);
    assert!(bat(&img, true).bitmap_entry(&img, 0).is_ok());
    img.set(2048, 6, FILE_LEN / MIB);
    assert_eq!(
        bat(&img, true).bitmap_entry(&img, 0),
        Err(Error::Invalid("BAT offset past the end of the file"))
    );
}

#[test]
fn offset_inside_header_section_rejected() {
    // The header section is the first 1 MiB, so the only offset in it is zero, which a block that
    // has contents cannot have.
    let mut img = Img::new();
    img.set(0, 6, 0);
    let b = bat(&img, false);
    assert_eq!(
        b.payload_entry(&img, 0),
        Err(Error::Invalid("present block without a file offset"))
    );
    let mut img = Img::new();
    img.set(2048, 6, 0);
    assert!(bat(&img, true).bitmap_entry(&img, 0).is_err());
    // The BAT region itself may not start in the header section, or run past the file.
    let img = Img::new();
    for start in [0, MIB - 1, 512 * 1024] {
        assert!(Bat::new(geometry(), false, start, BAT_LEN, img.len).is_err());
    }
    assert!(
        Bat::new(
            geometry(),
            false,
            BAT_OFFSET,
            BAT_LEN,
            BAT_OFFSET + BAT_LEN - 1
        )
        .is_err()
    );
    assert!(Bat::new(geometry(), false, u64::MAX - 10, BAT_LEN, img.len).is_err());
    assert!(Bat::new(geometry(), false, BAT_OFFSET, 31, img.len).is_err());
}

#[test]
fn reserved_bits_set_make_the_entry_invalid() {
    let mut img = Img::new();
    img.set_raw(0, (4 << 20) | (1 << 5) | 6);
    let b = bat(&img, false);
    assert_eq!(
        b.payload_entry(&img, 0),
        Err(Error::Invalid("BAT entry reserved bits"))
    );
}

#[test]
fn duplicate_offset_rejected() {
    let mut img = Img::new();
    img.set(0, 6, 4).set(1, 6, 4);
    let b = bat(&img, false);
    assert_eq!(
        b.validate_all(&img, &[], 100, 100),
        Err(Error::Invalid("BAT blocks overlap or share an offset"))
    );
    // Offsets 1 MiB apart overlap for 2 MiB blocks.
    let mut img = Img::new();
    img.set(0, 6, 4).set(1, 6, 5);
    assert!(bat(&img, false).validate_all(&img, &[], 100, 100).is_err());
    // Back to back is fine, whatever the order of the entries.
    let mut img = Img::new();
    img.set(0, 6, 8).set(1, 6, 6).set(2, 6, 4);
    bat(&img, false).validate_all(&img, &[], 100, 100).unwrap();
    // A payload block and a bitmap block may not share an offset either.
    let mut img = Img::new();
    img.set(0, 6, 4).set(2048, 6, 4);
    assert!(bat(&img, true).validate_all(&img, &[], 5000, 100).is_err());
}

#[test]
fn blocks_may_not_overlap_the_bat_or_other_structures() {
    // The BAT region is 1 MiB..2 MiB, so a block at offset 1 MiB overlaps it.
    let mut img = Img::new();
    img.set(0, 6, 1);
    assert_eq!(
        bat(&img, false).validate_all(&img, &[], 100, 100),
        Err(Error::Invalid("BAT block overlaps another structure"))
    );
    // Another structure the caller names, say the metadata region at 8 MiB for 1 MiB.
    let mut img = Img::new();
    img.set(0, 6, 4).set(1, 6, 8);
    let b = bat(&img, false);
    b.validate_all(&img, &[], 100, 100).unwrap();
    assert!(b.validate_all(&img, &[(8 * MIB, MIB)], 100, 100).is_err());
    // A block ending exactly where the other structure starts does not overlap it.
    b.validate_all(&img, &[(10 * MIB, MIB)], 100, 100).unwrap();
    assert!(b.validate_all(&img, &[(u64::MAX, 2)], 100, 100).is_err());
}

#[test]
fn validate_all_is_bounded_before_it_allocates() {
    let mut img = Img::new();
    img.set(0, 6, 4).set(1, 6, 6).set(2, 6, 8);
    let b = bat(&img, false);
    assert_eq!(
        b.validate_all(&img, &[], 3, 100),
        Err(Error::Limit("BAT entries scanned"))
    );
    assert_eq!(
        b.validate_all(&img, &[], 4, 2),
        Err(Error::Limit("BAT blocks tracked"))
    );
    b.validate_all(&img, &[], 4, 3).unwrap();
    // A differencing table of 2049 entries is over a cap of 100 before any entry is read.
    let bd = bat(&img, true);
    assert_eq!(
        bd.validate_all(&img, &[], 100, 100),
        Err(Error::Limit("BAT entries scanned"))
    );
}

/// A dynamic table of 4 entries has no entry for the bitmap block (index 2048): the last payload
/// entry ends the required table (2.5), so the read is refused with a message that says why, and
/// not made past the table. 2.5.1.2 makes every bitmap entry of a fixed or dynamic image
/// `SB_BLOCK_NOT_PRESENT`, so nothing is lost; `bitmap_entry` is meaningful for differencing images.
#[test]
fn entry_past_the_table_is_refused() {
    let img = Img::new();
    let msg = "sector bitmap entry past the last payload entry of a fixed or dynamic image";
    let b = bat(&img, false);
    assert_eq!(geometry().bitmap_entry_index(0), Some(2048));
    assert_eq!(b.total_entries(), 4);
    assert_eq!(b.bitmap_entry(&img, 0), Err(Error::Invalid(msg)));
    // A chunk past the last is still the plain index error.
    assert_eq!(
        b.bitmap_entry(&img, 1),
        Err(Error::Invalid("sector bitmap block index"))
    );
    // A differencing image does need that entry, and reads it.
    let b = bat(&img, true);
    assert_eq!(b.total_entries(), 2049);
    assert_eq!(
        b.bitmap_entry(&img, 0).map(|e| e.state),
        Ok(SectorBitmapState::NotPresent)
    );
}

/// A bitmap block is 1 MiB: with a file that does not end on a megabyte, a block that starts inside
/// the file but runs past its end is refused (a one-byte check would let it through).
#[test]
fn a_bitmap_block_running_past_an_unaligned_file_end_is_refused() {
    let mut img = Img::new();
    img.len = FILE_LEN + 4096;
    img.set(2048, 6, FILE_LEN / MIB);
    assert_eq!(
        bat(&img, true).bitmap_entry(&img, 0),
        Err(Error::Invalid("BAT offset past the end of the file"))
    );
    // The same for a payload block, which is `BLOCK` long.
    let mut img = Img::new();
    img.len = FILE_LEN + 4096;
    img.set(0, 6, FILE_LEN / MIB - 1);
    assert_eq!(
        bat(&img, false).payload_entry(&img, 0),
        Err(Error::Invalid("BAT offset past the end of the file"))
    );
}

/// The BAT region may end exactly where the file ends, and not one byte after.
#[test]
fn the_bat_region_may_end_at_the_end_of_the_file() {
    let g = geometry();
    assert!(Bat::new(g, false, BAT_OFFSET, BAT_LEN, BAT_OFFSET + BAT_LEN).is_ok());
    assert_eq!(
        Bat::new(g, false, BAT_OFFSET, BAT_LEN, BAT_OFFSET + BAT_LEN - 1),
        Err(Error::Invalid("BAT region outside the file"))
    );
    // And it cannot start in the header section.
    assert_eq!(
        Bat::new(g, false, MIB - 1, BAT_LEN, FILE_LEN),
        Err(Error::Invalid("BAT region outside the file"))
    );
}

/// `validate_all` checks the other structures only when they have a length: a zero-length one that
/// falls inside a block is nothing to overlap.
#[test]
fn a_zero_length_other_structure_overlaps_nothing() {
    let mut img = Img::new();
    img.set(0, 6, 4);
    let b = bat(&img, false);
    b.validate_all(&img, &[(5 * MIB, 0)], 100, 100).unwrap();
    assert!(b.validate_all(&img, &[(5 * MIB, 1)], 100, 100).is_err());
}

/// A zero-filled source of `len` bytes that refuses reads past its end and remembers the longest read.
struct Zeros {
    len: u64,
    longest: std::cell::Cell<usize>,
}

impl ByteSource for Zeros {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.longest.set(self.longest.get().max(buf.len()));
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|e| e > self.len)
        {
            return Err(Error::Truncated);
        }
        buf.fill(0);
        Ok(())
    }
}

/// The entry window: a 1 TiB dynamic disk of 1 MiB blocks has 1,048,831 BAT entries (8.4 MB).
fn big_bat() -> (Bat, Zeros) {
    let g = Geometry::new(1 << 40, 1 << 20, 512).unwrap();
    assert_eq!(g.total_entries(false), 1_048_831);
    let region = g.total_entries(false) * 8;
    let src = Zeros {
        len: MIB + region,
        longest: std::cell::Cell::new(0),
    };
    (Bat::new(g, false, MIB, region, src.len).unwrap(), src)
}

#[test]
fn the_entry_window_serves_a_read_before_its_start() {
    use vhdkit::bat::EntryWindow;
    let (b, src) = big_bat();
    let mut w = EntryWindow::new();
    // Load a window far from the start, then ask for an earlier entry: it must reload, not index
    // backwards into the held bytes.
    assert_eq!(
        b.payload_entry_windowed(&src, 50_000, &mut w)
            .unwrap()
            .state,
        PayloadState::NotPresent
    );
    assert_eq!(
        b.payload_entry_windowed(&src, 3, &mut w).unwrap(),
        b.payload_entry(&src, 3).unwrap()
    );
}

#[test]
fn the_entry_window_never_reads_past_the_region_or_over_64_kb() {
    use vhdkit::bat::EntryWindow;
    let (b, src) = big_bat();
    // The last payload entry: the window must stop at the end of the BAT region (which is the end of
    // this source), not run a full window past it.
    let last = b.geometry().payload_blocks() - 1;
    let mut w = EntryWindow::new();
    b.payload_entry_windowed(&src, last, &mut w).unwrap();
    // A window sized for every entry is still one window long.
    let mut w = EntryWindow::for_entries(1 << 21);
    src.longest.set(0);
    b.payload_entry_windowed(&src, 0, &mut w).unwrap();
    assert_eq!(src.longest.get(), 64 * 1024);
}

/// `validate_all` visits every payload entry of a full chunk, including the last one before the
/// bitmap entry (index 2047 at ratio 2048), and the bitmap entry itself at index 2048.
#[test]
fn validate_all_reaches_the_last_payload_entry_of_a_chunk() {
    let g = Geometry::new(2048 * BLOCK, u32::try_from(BLOCK).unwrap(), 512).unwrap();
    assert_eq!((g.chunk_ratio(), g.payload_blocks()), (2048, 2048));
    let mut img = Img::new();
    // Block 2047 in a reserved state (4).
    img.set(2047, 4, 0);
    let b = Bat::new(g, true, BAT_OFFSET, BAT_LEN, img.len).unwrap();
    assert_eq!(
        b.validate_all(&img, &[], 5000, 100),
        Err(Error::Invalid("reserved payload block state"))
    );
    // A reserved state in the bitmap entry is refused too.
    let mut img = Img::new();
    img.set(2048, 4, 0);
    let b = Bat::new(g, true, BAT_OFFSET, BAT_LEN, img.len).unwrap();
    assert_eq!(
        b.validate_all(&img, &[], 5000, 100),
        Err(Error::Invalid("reserved sector bitmap block state"))
    );
}
