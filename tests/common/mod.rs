//! A hand-built VHDX image writer shared by the reader tests. Every layout below is read from the
//! figures recovered in `docs/sources.md` (R1 to R6, R8, R12): the specification has no structure
//! example (section 3 is "None"), so no image here is a capture of one written by Windows. The
//! builder computes its own BAT sizes and checksums (the plain `crc32c::checksum` over a buffer
//! whose checksum field is zero) and does not call the parser's helpers, so a parser bug does not
//! cancel against the same bug here.
#![allow(
    clippy::cast_possible_truncation,
    clippy::unreadable_literal,
    clippy::doc_markdown,
    clippy::large_stack_arrays,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::unused_self
)]
#![allow(dead_code)]

use vhdkit::Guid;
use vhdkit::crc32c::checksum;

pub const MB: u64 = 1 << 20;

pub const STATE_NOT_PRESENT: u64 = 0;
pub const STATE_UNDEFINED: u64 = 1;
pub const STATE_ZERO: u64 = 2;
pub const STATE_UNMAPPED: u64 = 3;
pub const STATE_FULLY_PRESENT: u64 = 6;
pub const STATE_PARTIALLY_PRESENT: u64 = 7;

pub fn guid(n: u8) -> Guid {
    Guid::from_bytes([n; 16])
}

/// `{xxxxxxxx-...}` in lowercase, the form of the linkage values (2.6.2.6.3).
pub fn braced(g: Guid) -> String {
    format!("{{{}}}", g.to_string().to_lowercase())
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn seal(b: &mut [u8], checksum_at: usize) {
    b[checksum_at..checksum_at + 4].fill(0);
    let crc = checksum(b);
    put32(b, checksum_at, crc);
}

/// A parent locator item of the VHDX type (2.6.2.6): header 20 bytes, entries 12 bytes, UTF-16LE
/// strings after the table.
pub fn locator(entries: &[(&str, &str)]) -> Vec<u8> {
    let table = 20 + 12 * entries.len();
    let mut out = vec![0u8; table];
    out[..16].copy_from_slice(vhdkit::Guid::LOCATOR_TYPE_VHDX.as_bytes());
    out[18..20].copy_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
    for (i, (k, v)) in entries.iter().enumerate() {
        let at = 20 + 12 * i;
        let mut text = |s: &str| {
            let off = out.len();
            let units: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
            out.extend_from_slice(&units);
            (
                u32::try_from(off).unwrap(),
                u16::try_from(units.len()).unwrap(),
            )
        };
        let (ko, kl) = text(k);
        let (vo, vl) = text(v);
        out[at..at + 4].copy_from_slice(&ko.to_le_bytes());
        out[at + 4..at + 8].copy_from_slice(&vo.to_le_bytes());
        out[at + 8..at + 10].copy_from_slice(&kl.to_le_bytes());
        out[at + 10..at + 12].copy_from_slice(&vl.to_le_bytes());
    }
    out
}

pub struct ImageBuilder {
    pub disk_size: u64,
    pub block_size: u32,
    pub lss: u32,
    pub pss: u32,
    pub has_parent: bool,
    pub leave_allocated: bool,
    pub disk_id: Guid,
    pub data_write: Guid,
    pub file_write: Guid,
    pub locator: Option<Vec<u8>>,
    pub log_guid: Guid,
    log: Option<(u64, u64)>,
    bat: Vec<u64>,
    data: Vec<(u64, Vec<u8>)>,
    next_mb: u64,
    bat_len: u64,
}

impl ImageBuilder {
    pub fn new(disk_size: u64, block_size: u32, lss: u32) -> Self {
        let mut b = Self {
            disk_size,
            block_size,
            lss,
            pss: 4096,
            has_parent: false,
            leave_allocated: false,
            disk_id: guid(0xD1),
            data_write: guid(0xD2),
            file_write: guid(0xD3),
            locator: None,
            log_guid: Guid::ZERO,
            log: None,
            bat: Vec::new(),
            data: Vec::new(),
            next_mb: 0,
            bat_len: 0,
        };
        b.layout();
        b
    }

    /// Make the image differencing (`HasParent`, BAT sized for sector bitmap entries).
    pub fn differencing(mut self, locator: Vec<u8>) -> Self {
        self.has_parent = true;
        self.locator = Some(locator);
        self.layout();
        self
    }

    pub fn ratio(&self) -> u64 {
        (1u64 << 23) * u64::from(self.lss) / u64::from(self.block_size)
    }

    pub fn blocks(&self) -> u64 {
        self.disk_size.div_ceil(u64::from(self.block_size))
    }

    pub fn total_entries(&self) -> u64 {
        let (blocks, ratio) = (self.blocks(), self.ratio());
        if self.has_parent {
            blocks.div_ceil(ratio) * (ratio + 1)
        } else {
            blocks + (blocks - 1) / ratio
        }
    }

    fn layout(&mut self) {
        self.bat = vec![0; usize::try_from(self.total_entries()).unwrap()];
        self.bat_len = (self.total_entries() * 8).div_ceil(MB).max(1) * MB;
        // header section 1 MB, BAT, metadata region 1 MB, then payload.
        self.next_mb = 1 + self.bat_len / MB + 1;
        self.data.clear();
        self.log = None;
    }

    pub fn bat_offset(&self) -> u64 {
        MB
    }

    pub fn metadata_offset(&self) -> u64 {
        MB + self.bat_len
    }

    pub fn payload_index(&self, block: u64) -> usize {
        usize::try_from(block + block / self.ratio()).unwrap()
    }

    pub fn bitmap_index(&self, chunk: u64) -> usize {
        usize::try_from(chunk * (self.ratio() + 1) + self.ratio()).unwrap()
    }

    /// Reserve whole megabytes for `bytes` at the end of the file; returns the offset in MB.
    pub fn alloc(&mut self, bytes: &[u8]) -> u64 {
        let mb = self.next_mb;
        self.next_mb += (bytes.len() as u64).div_ceil(MB).max(1);
        self.data.push((mb * MB, bytes.to_vec()));
        mb
    }

    /// Place `bytes` as the log (rounded up to whole megabytes) and give the header a non-zero
    /// `LogGuid`; returns the log's file offset.
    pub fn set_log(&mut self, bytes: &[u8]) -> u64 {
        let mb = self.alloc(bytes);
        let len = (bytes.len() as u64).div_ceil(MB).max(1) * MB;
        self.log = Some((mb * MB, len));
        self.log_guid = guid(0x1C);
        mb * MB
    }

    pub fn set_raw(&mut self, index: usize, state: u64, offset_mb: u64) {
        self.bat[index] = state | (offset_mb << 20);
    }

    pub fn set_payload(&mut self, block: u64, state: u64, offset_mb: u64) {
        let i = self.payload_index(block);
        self.set_raw(i, state, offset_mb);
    }

    /// Allocate a block of `block_size` bytes holding `fill(i)` at byte i and mark it fully present.
    pub fn present_block(&mut self, block: u64, fill: impl Fn(usize) -> u8) -> u64 {
        let bytes: Vec<u8> = (0..self.block_size as usize).map(fill).collect();
        let mb = self.alloc(&bytes);
        self.set_payload(block, STATE_FULLY_PRESENT, mb);
        mb
    }

    pub fn set_bitmap(&mut self, chunk: u64, bits: &[u8]) -> u64 {
        let mb = self.alloc(bits);
        let i = self.bitmap_index(chunk);
        self.set_raw(i, STATE_FULLY_PRESENT, mb);
        mb
    }

    fn header(&self, sequence: u64) -> [u8; 4096] {
        let mut h = [0u8; 4096];
        h[0..4].copy_from_slice(b"head");
        put64(&mut h, 8, sequence);
        h[16..32].copy_from_slice(self.file_write.as_bytes());
        h[32..48].copy_from_slice(self.data_write.as_bytes());
        h[48..64].copy_from_slice(self.log_guid.as_bytes());
        h[66..68].copy_from_slice(&1u16.to_le_bytes());
        if let Some((off, len)) = self.log {
            put32(&mut h, 68, u32::try_from(len).unwrap());
            put64(&mut h, 72, off);
        }
        seal(&mut h, 4);
        h
    }

    fn metadata(&self) -> Vec<u8> {
        // Items at 64 KB + 4 KB * i, so the table (32 + 32 * 6 bytes) never touches them.
        let mut items: Vec<(Guid, Vec<u8>, u32)> = Vec::new();
        let mut fp = vec![0u8; 8];
        fp[0..4].copy_from_slice(&self.block_size.to_le_bytes());
        let flags = u32::from(self.leave_allocated) | (u32::from(self.has_parent) << 1);
        fp[4..8].copy_from_slice(&flags.to_le_bytes());
        items.push((Guid::ITEM_FILE_PARAMETERS, fp, 4));
        items.push((
            Guid::ITEM_VIRTUAL_DISK_SIZE,
            self.disk_size.to_le_bytes().to_vec(),
            6,
        ));
        items.push((
            Guid::ITEM_VIRTUAL_DISK_ID,
            self.disk_id.as_bytes().to_vec(),
            6,
        ));
        items.push((
            Guid::ITEM_LOGICAL_SECTOR_SIZE,
            self.lss.to_le_bytes().to_vec(),
            6,
        ));
        items.push((
            Guid::ITEM_PHYSICAL_SECTOR_SIZE,
            self.pss.to_le_bytes().to_vec(),
            6,
        ));
        if let Some(l) = &self.locator {
            items.push((Guid::ITEM_PARENT_LOCATOR, l.clone(), 4));
        }
        let mut region = vec![0u8; 1 << 20];
        region[0..8].copy_from_slice(b"metadata");
        region[10..12].copy_from_slice(&u16::try_from(items.len()).unwrap().to_le_bytes());
        for (i, (id, bytes, flags)) in items.iter().enumerate() {
            let at = 32 + 32 * i;
            let off = 65536 + 4096 * i;
            region[at..at + 16].copy_from_slice(id.as_bytes());
            put32(&mut region, at + 16, u32::try_from(off).unwrap());
            put32(&mut region, at + 20, u32::try_from(bytes.len()).unwrap());
            put32(&mut region, at + 24, *flags);
            region[off..off + bytes.len()].copy_from_slice(bytes);
        }
        region
    }

    fn region_table(&self) -> [u8; 65536] {
        let mut t = [0u8; 65536];
        t[0..4].copy_from_slice(b"regi");
        put32(&mut t, 8, 2);
        let entries = [
            (Guid::REGION_BAT, self.bat_offset(), self.bat_len),
            (Guid::REGION_METADATA, self.metadata_offset(), MB),
        ];
        for (i, (id, off, len)) in entries.iter().enumerate() {
            let at = 16 + 32 * i;
            t[at..at + 16].copy_from_slice(id.as_bytes());
            put64(&mut t, at + 16, *off);
            put32(&mut t, at + 24, u32::try_from(*len).unwrap());
            put32(&mut t, at + 28, 1);
        }
        seal(&mut t, 4);
        t
    }

    pub fn build(&self) -> Vec<u8> {
        let len = usize::try_from(self.next_mb * MB).unwrap();
        let mut img = vec![0u8; len];
        img[0..8].copy_from_slice(b"vhdxfile");
        let h = self.header(1);
        img[65536..65536 + 4096].copy_from_slice(&h);
        let h2 = self.header(2);
        img[131072..131072 + 4096].copy_from_slice(&h2);
        let t = self.region_table();
        img[196608..196608 + 65536].copy_from_slice(&t);
        img[262144..262144 + 65536].copy_from_slice(&t);
        let bat_at = usize::try_from(self.bat_offset()).unwrap();
        for (i, e) in self.bat.iter().enumerate() {
            img[bat_at + 8 * i..bat_at + 8 * i + 8].copy_from_slice(&e.to_le_bytes());
        }
        let meta = self.metadata();
        let meta_at = usize::try_from(self.metadata_offset()).unwrap();
        img[meta_at..meta_at + meta.len()].copy_from_slice(&meta);
        for (off, bytes) in &self.data {
            let at = usize::try_from(*off).unwrap();
            img[at..at + bytes.len()].copy_from_slice(bytes);
        }
        img
    }
}

/// One log entry (2.3.1) of 8 KB: the 64-byte header, one data descriptor and one data sector that
/// overwrites the 4 KB at `file_offset` with `sector`. Layout from R6: entry header Signature 0,
/// Checksum 4, EntryLength 8, Tail 12, SequenceNumber 16, DescriptorCount 24, LogGuid 32,
/// FlushedFileOffset 48, LastFileOffset 56; data descriptor Signature 0, TrailingBytes 4,
/// LeadingBytes 8, FileOffset 16, SequenceNumber 24; data sector Signature 0, SequenceHigh 4, Data 8
/// (4084 bytes), SequenceLow 4092.
pub fn log_entry_overwrite(
    log_guid: Guid,
    sequence: u64,
    file_offset: u64,
    sector: &[u8; 4096],
) -> Vec<u8> {
    let mut e = vec![0u8; 8192];
    e[0..4].copy_from_slice(b"loge");
    put32(&mut e, 8, 8192);
    put64(&mut e, 16, sequence);
    put32(&mut e, 24, 1);
    e[32..48].copy_from_slice(log_guid.as_bytes());
    put64(&mut e, 48, MB);
    put64(&mut e, 56, MB);
    e[64..68].copy_from_slice(b"desc");
    e[68..72].copy_from_slice(&sector[4092..4096]);
    e[72..80].copy_from_slice(&sector[0..8]);
    put64(&mut e, 80, file_offset);
    put64(&mut e, 88, sequence);
    e[4096..4100].copy_from_slice(b"data");
    put32(&mut e, 4100, u32::try_from(sequence >> 32).unwrap());
    e[4104..8188].copy_from_slice(&sector[8..4092]);
    put32(&mut e, 8188, u32::try_from(sequence & 0xFFFF_FFFF).unwrap());
    seal(&mut e, 4);
    e
}

/// Opens parents by the path text in the candidates, from a fixed table; records what it was asked.
pub struct PathOpener<'a> {
    pub files: Vec<(&'static str, &'a [u8])>,
    pub asked: Vec<Vec<(vhdkit::parent::PathKind, String)>>,
}

impl<'a> PathOpener<'a> {
    pub fn new(files: Vec<(&'static str, &'a [u8])>) -> Self {
        Self {
            files,
            asked: Vec::new(),
        }
    }
}

impl<'a> vhdkit::disk::ParentOpener<&'a [u8]> for PathOpener<'a> {
    fn open_parent(
        &mut self,
        candidates: &[vhdkit::parent::Candidate<'_>],
    ) -> Result<Option<&'a [u8]>, vhdkit::Error> {
        self.asked.push(
            candidates
                .iter()
                .map(|c| (c.kind, c.path.to_string()))
                .collect(),
        );
        for c in candidates {
            if let Some((_, bytes)) = self.files.iter().find(|(n, _)| *n == c.path) {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }
}
