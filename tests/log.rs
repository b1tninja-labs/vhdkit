//! The log (MS-VHDX 2.3 to 2.3.3; vhdx.log.*). Every image here is hand-built from the layouts of
//! 2.3.1.1 to 2.3.1.4 (recorded in `docs/sources.md`, R6); the specification has no structure example
//! (section 3 is "None"), so no vector is a capture from a real image. The builder computes each
//! entry's CRC with the plain `crc32c::checksum` over a buffer whose checksum field is zero, not with
//! the parser's helper, so it does not share the parser's logic.
//!
//! Images are 4 MiB; the log is the 1 MiB at 1 MiB (256 sectors of 4 KB).

use vhdkit::ByteSource;
use vhdkit::crc32c::checksum;
use vhdkit::header::Header;
use vhdkit::log::{
    Descriptor, ENTRY_HEADER_SIZE, EntryHeader, Overlay, ReplayLimits, WRITE_OVERHEAD,
    assemble_sector, needed, replay,
};
use vhdkit::{Error, Guid, MIB};

const LOG_OFF: usize = 1 << 20;
const LOG_LEN: usize = 1 << 20;
const SECTORS: usize = LOG_LEN / 4096;
const IMAGE_LEN: usize = 4 << 20;
const M3: usize = 3 << 20;

fn guid(n: u8) -> Guid {
    Guid::from_bytes([n; 16])
}

fn header(log_guid: Guid) -> Header {
    Header {
        checksum: 0,
        sequence_number: 1,
        file_write_guid: Guid::ZERO,
        data_write_guid: Guid::ZERO,
        log_guid,
        log_version: 0,
        version: 1,
        log_length: u32::try_from(LOG_LEN).unwrap(),
        log_offset: LOG_OFF as u64,
    }
}

#[derive(Clone)]
enum D {
    Zero { offset: u64, len: u64 },
    Data { offset: u64, payload: Vec<u8> },
}

#[derive(Clone)]
struct E {
    seq: u64,
    tail: u32,
    guid: Guid,
    descs: Vec<D>,
    flushed: u64,
    last: u64,
    count: Option<u32>,
    desc_seq: Option<u64>,
    sector_seq: Option<u64>,
}

impl E {
    fn new(seq: u64, tail_sector: usize, descs: Vec<D>) -> Self {
        Self {
            seq,
            tail: u32::try_from(tail_sector * 4096).unwrap(),
            guid: guid(7),
            descs,
            flushed: 2 * MIB,
            last: 2 * MIB,
            count: None,
            desc_seq: None,
            sector_seq: None,
        }
    }
}

fn pattern(seed: u8) -> Vec<u8> {
    (0..4096usize)
        .map(|i| u8::try_from(i % 251).unwrap().wrapping_add(seed))
        .collect()
}

/// Descriptor `i` lives in sector 0 after the 64-byte header (126 slots), then 128 per sector.
fn slot(i: usize) -> (usize, usize) {
    if i < 126 {
        (0, 64 + 32 * i)
    } else {
        (1 + (i - 126) / 128, ((i - 126) % 128) * 32)
    }
}

#[allow(clippy::many_single_char_names)]
fn build(e: &E) -> Vec<u8> {
    let n = e.descs.len();
    let desc_sectors = (64 + 32 * n).div_ceil(4096);
    let data: Vec<&D> = e
        .descs
        .iter()
        .filter(|d| matches!(d, D::Data { .. }))
        .collect();
    let mut b = vec![0u8; (desc_sectors + data.len()) * 4096];
    b[0..4].copy_from_slice(b"loge");
    let total = u32::try_from(b.len()).unwrap();
    b[8..12].copy_from_slice(&total.to_le_bytes());
    b[12..16].copy_from_slice(&e.tail.to_le_bytes());
    b[16..24].copy_from_slice(&e.seq.to_le_bytes());
    let count = e.count.unwrap_or_else(|| u32::try_from(n).unwrap());
    b[24..28].copy_from_slice(&count.to_le_bytes());
    b[32..48].copy_from_slice(e.guid.as_bytes());
    b[48..56].copy_from_slice(&e.flushed.to_le_bytes());
    b[56..64].copy_from_slice(&e.last.to_le_bytes());
    let dseq = e.desc_seq.unwrap_or(e.seq);
    let sseq = e.sector_seq.unwrap_or(e.seq);
    let mut k = 0;
    for (i, d) in e.descs.iter().enumerate() {
        let (s, at) = slot(i);
        let at = s * 4096 + at;
        match d {
            D::Zero { offset, len } => {
                b[at..at + 4].copy_from_slice(b"zero");
                b[at + 8..at + 16].copy_from_slice(&len.to_le_bytes());
                b[at + 16..at + 24].copy_from_slice(&offset.to_le_bytes());
            }
            D::Data { offset, payload } => {
                b[at..at + 4].copy_from_slice(b"desc");
                b[at + 4..at + 8].copy_from_slice(&payload[4092..]);
                b[at + 8..at + 16].copy_from_slice(&payload[..8]);
                b[at + 16..at + 24].copy_from_slice(&offset.to_le_bytes());
                let ds = (desc_sectors + k) * 4096;
                b[ds..ds + 4].copy_from_slice(b"data");
                b[ds + 4..ds + 8]
                    .copy_from_slice(&u32::try_from(sseq >> 32).unwrap().to_le_bytes());
                b[ds + 8..ds + 4092].copy_from_slice(&payload[8..4092]);
                b[ds + 4092..ds + 4096]
                    .copy_from_slice(&u32::try_from(sseq & 0xFFFF_FFFF).unwrap().to_le_bytes());
                k += 1;
            }
        }
        b[at + 24..at + 32].copy_from_slice(&dseq.to_le_bytes());
    }
    let crc = checksum(&b);
    b[4..8].copy_from_slice(&crc.to_le_bytes());
    b
}

/// Write an entry at ring sector `sector`, wrapping past the end of the ring sector by sector.
fn put(img: &mut [u8], sector: usize, entry: &[u8]) {
    for (i, chunk) in entry.chunks(4096).enumerate() {
        let at = LOG_OFF + ((sector + i) % SECTORS) * 4096;
        img[at..at + 4096].copy_from_slice(chunk);
    }
}

fn image_with(entries: &[(usize, E)]) -> Vec<u8> {
    let mut img = vec![0u8; IMAGE_LEN];
    for (s, e) in entries {
        put(&mut img, *s, &build(e));
    }
    img
}

fn run(img: &[u8], h: &Header) -> Result<Option<Overlay>, Error> {
    replay(img, h, ReplayLimits::default())
}

fn read(ov: &Overlay, img: &[u8], offset: u64, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    ov.over(img).read_at(offset, &mut buf).unwrap();
    buf
}

fn data_at(offset: u64, seed: u8) -> D {
    D::Data {
        offset,
        payload: pattern(seed),
    }
}

// ---- vhdx.log.detect ----

#[test]
fn zero_guid_is_not_replayed() {
    // A perfectly good entry sits in the log, but the header's LogGuid is zero: no log, never replayed.
    let img = image_with(&[(0, E::new(1, 0, vec![data_at(3 * MIB, 1)]))]);
    let h = header(Guid::ZERO);
    assert!(!needed(&h));
    assert!(run(&img, &h).unwrap().is_none());
    // The same holds for a non-zero LogGuid with an empty (zero length) log.
    let mut h = header(guid(7));
    h.log_length = 0;
    h.log_offset = 0;
    assert!(!needed(&h));
    assert!(run(&img, &h).unwrap().is_none());
}

#[test]
fn needed_is_reported_when_not_requested() {
    let img = image_with(&[(0, E::new(1, 0, vec![data_at(3 * MIB, 1)]))]);
    let h = header(guid(7));
    assert!(needed(&h));
    // Detection reads nothing and writes nothing; replay only reads, and the image is not changed.
    let before = img.clone();
    let ov = run(&img, &h).unwrap().unwrap();
    assert_eq!(img, before);
    assert_eq!(ov.entry_count(), 1);
}

// ---- vhdx.log.entry ----

#[test]
fn entry_with_bad_checksum_rejected() {
    let h = header(guid(7));
    let e = E::new(1, 0, vec![data_at(3 * MIB, 1)]);
    // A flipped payload byte, and a flipped checksum byte.
    for flip in [4096 + 100, 4] {
        let mut img = image_with(&[(0, e.clone())]);
        img[LOG_OFF + flip] ^= 1;
        assert!(
            matches!(run(&img, &h), Err(Error::Corrupt(_))),
            "flip {flip}"
        );
    }
    // The control: untouched, it replays.
    assert!(run(&image_with(&[(0, e)]), &h).unwrap().is_some());
}

#[test]
fn checksum_covers_the_whole_entry_including_unused_descriptor_space() {
    // 2.3.1.1: the CRC-32C is "computed over the entire entry" (EntryLength bytes). A byte in the
    // descriptor sector past the last used descriptor slot changes nothing else, so only the
    // checksum can refuse it.
    let h = header(guid(7));
    let e = E::new(1, 0, vec![data_at(3 * MIB, 1)]);
    for flip in [64 + 32, 3000, 4095] {
        let mut img = image_with(&[(0, e.clone())]);
        img[LOG_OFF + flip] ^= 1;
        assert!(
            matches!(run(&img, &h), Err(Error::Corrupt(_))),
            "flip {flip}"
        );
    }
    // Bytes after the entry's EntryLength are not part of it.
    let mut img = image_with(&[(0, e)]);
    img[LOG_OFF + 2 * 4096 + 17] ^= 1;
    assert!(run(&img, &h).unwrap().is_some());
}

#[test]
fn guid_mismatch_entry_invalid() {
    let mut e = E::new(1, 0, vec![data_at(3 * MIB, 1)]);
    e.guid = guid(8);
    let img = image_with(&[(0, e)]);
    assert!(matches!(
        run(&img, &header(guid(7))),
        Err(Error::Corrupt(_))
    ));
    // Of two chained entries the second carries a foreign guid: the sequence ends at the first.
    let mut second = E::new(2, 0, vec![]);
    second.guid = guid(8);
    let img = image_with(&[(0, E::new(1, 0, vec![])), (1, second)]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.entry_count(), 1);
    assert_eq!(ov.head_sequence_number(), 1);
}

#[test]
fn descriptor_count_beyond_entry_rejected() {
    let h = header(guid(7));
    // 0xFFFF_FFFF descriptors in a one-sector entry, with a correct CRC: refused without reading or
    // allocating on the count's account.
    let mut e = E::new(1, 0, vec![]);
    e.count = Some(u32::MAX);
    assert!(matches!(
        run(&image_with(&[(0, e)]), &h),
        Err(Error::Corrupt(_))
    ));
    // 127 descriptors do not fit the first sector (126) plus nothing else, so a one-sector entry is
    // invalid. The next sector of the ring holds a well-formed descriptor for this sequence number,
    // so only the fit check (not a bad signature) can refuse the entry.
    let full = (0..126)
        .map(|i| D::Zero {
            offset: 2 * MIB + i * 4096,
            len: 4096,
        })
        .collect();
    let mut e = E::new(1, 0, full);
    e.count = Some(127);
    let mut img = image_with(&[(0, e)]);
    let at = LOG_OFF + 4096;
    img[at..at + 4].copy_from_slice(b"zero");
    img[at + 8..at + 16].copy_from_slice(&4096u64.to_le_bytes());
    img[at + 16..at + 24].copy_from_slice(&(2 * MIB).to_le_bytes());
    img[at + 24..at + 32].copy_from_slice(&1u64.to_le_bytes());
    assert!(matches!(run(&img, &h), Err(Error::Corrupt(_))));
    // 126 do (all zero descriptors needing no data sector); the count is not inflated by the builder.
    let descs = (0..126)
        .map(|i| D::Zero {
            offset: 2 * MIB + i * 4096,
            len: 4096,
        })
        .collect();
    assert!(
        run(&image_with(&[(0, E::new(1, 0, descs))]), &h)
            .unwrap()
            .is_some()
    );
}

#[test]
fn entry_header_fields_are_checked() {
    let good = build(&E::new(1, 0, vec![]));
    let parse = |edit: &dyn Fn(&mut [u8])| {
        let mut b = good.clone();
        edit(&mut b);
        EntryHeader::parse(b[..ENTRY_HEADER_SIZE].try_into().unwrap())
    };
    let h = parse(&|_| {}).unwrap();
    assert_eq!(h.sequence_number, 1);
    assert_eq!(h.entry_length, 4096);
    assert_eq!(h.log_guid, guid(7));
    assert_eq!(h.flushed_file_offset, 2 * MIB);
    assert!(parse(&|b| b[0] = b'x').is_err(), "signature");
    assert!(parse(&|b| b[8..12].copy_from_slice(&4097u32.to_le_bytes())).is_err());
    assert!(parse(&|b| b[8..12].copy_from_slice(&0u32.to_le_bytes())).is_err());
    assert!(parse(&|b| b[12..16].copy_from_slice(&100u32.to_le_bytes())).is_err());
    assert!(parse(&|b| b[16..24].copy_from_slice(&0u64.to_le_bytes())).is_err());
    assert!(parse(&|b| b[28] = 1).is_err(), "reserved");
    assert!(parse(&|b| b[48..56].copy_from_slice(&(MIB + 4096).to_le_bytes())).is_err());
    assert!(parse(&|b| b[56..64].copy_from_slice(&(MIB + 4096).to_le_bytes())).is_err());
}

// ---- vhdx.log.descriptors ----

#[test]
fn data_sector_reassembled_with_leading_and_trailing_bytes() {
    let payload = pattern(9);
    let e = E::new(
        0x0000_0002_0000_0005,
        0,
        vec![D::Data {
            offset: 3 * MIB,
            payload: payload.clone(),
        }],
    );
    let built = build(&e);
    // The data sector (sector 1) carries bytes 8..4092 only; the sequence number is split high/low.
    assert_eq!(&built[4096..4100], b"data");
    assert_eq!(&built[4100..4104], &2u32.to_le_bytes());
    assert_eq!(&built[4096 + 8..4096 + 4092], &payload[8..4092]);
    assert_eq!(&built[4096 + 4092..], &5u32.to_le_bytes());
    let img = image_with(&[(0, e)]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    // The leading eight and trailing four bytes come back from the descriptor.
    assert_eq!(read(&ov, &img, 3 * MIB, 4096), payload);
    // The public helper does the same.
    let sector: [u8; 4096] = built[4096..8192].try_into().unwrap();
    let out = assemble_sector(
        payload[..8].try_into().unwrap(),
        payload[4092..].try_into().unwrap(),
        &sector,
        e_seq(),
    )
    .unwrap();
    assert_eq!(out.as_slice(), payload.as_slice());
    assert!(assemble_sector(&[0; 8], &[0; 4], &sector, 1).is_err());
}

fn e_seq() -> u64 {
    0x0000_0002_0000_0005
}

#[test]
fn descriptor_sequence_mismatch_invalid() {
    let h = header(guid(7));
    // A descriptor with another sequence number than the header's.
    let mut e = E::new(4, 0, vec![data_at(3 * MIB, 1)]);
    e.desc_seq = Some(5);
    assert!(matches!(
        run(&image_with(&[(0, e)]), &h),
        Err(Error::Corrupt(_))
    ));
    // A data sector whose low sequence number is wrong, and one whose high half is wrong.
    for bad in [4 | (1 << 32), 5] {
        let mut e = E::new(4, 0, vec![data_at(3 * MIB, 1)]);
        e.sector_seq = Some(bad);
        assert!(matches!(
            run(&image_with(&[(0, e)]), &h),
            Err(Error::Corrupt(_))
        ));
    }
    // Descriptor field rules, on their own.
    let mut z = [0u8; 32];
    z[..4].copy_from_slice(b"zero");
    z[8..16].copy_from_slice(&8192u64.to_le_bytes());
    z[16..24].copy_from_slice(&4096u64.to_le_bytes());
    z[24..32].copy_from_slice(&7u64.to_le_bytes());
    assert_eq!(
        Descriptor::parse(&z, 7).unwrap(),
        Descriptor::Zero {
            length: 8192,
            file_offset: 4096
        }
    );
    assert!(Descriptor::parse(&z, 8).is_err(), "sequence");
    let mut bad = z;
    bad[4] = 1;
    assert!(
        Descriptor::parse(&bad, 7).is_err(),
        "zero descriptor reserved"
    );
    let mut bad = z;
    bad[8..16].copy_from_slice(&100u64.to_le_bytes());
    assert!(Descriptor::parse(&bad, 7).is_err(), "zero length alignment");
    let mut bad = z;
    bad[16..24].copy_from_slice(&100u64.to_le_bytes());
    assert!(Descriptor::parse(&bad, 7).is_err(), "offset alignment");
    let mut bad = z;
    bad[..4].copy_from_slice(b"junk");
    assert!(Descriptor::parse(&bad, 7).is_err(), "signature");
}

#[test]
fn data_sector_count_must_equal_data_descriptors() {
    // Two data descriptors but only one data sector: build, then cut the entry short and re-sign.
    let e = E::new(1, 0, vec![data_at(3 * MIB, 1), data_at(3 * MIB + 4096, 2)]);
    let mut b = build(&e);
    b.truncate(2 * 4096);
    b[8..12].copy_from_slice(&8192u32.to_le_bytes());
    b[4..8].fill(0);
    let crc = checksum(&b);
    b[4..8].copy_from_slice(&crc.to_le_bytes());
    let mut img = vec![0u8; IMAGE_LEN];
    put(&mut img, 0, &b);
    assert!(matches!(
        run(&img, &header(guid(7))),
        Err(Error::Corrupt(_))
    ));
}

#[test]
fn second_descriptor_sector_has_no_header() {
    // 130 zero descriptors: 126 in the first sector, 4 at the start of the second.
    let descs: Vec<D> = (0..130u64)
        .map(|i| D::Zero {
            offset: 2 * MIB + i * 4096,
            len: 4096,
        })
        .collect();
    let mut img = image_with(&[(0, E::new(1, 0, descs))]);
    for i in 0..130u64 {
        let at = usize::try_from(2 * MIB + i * 4096).unwrap();
        img[at..at + 4096].fill(0xEE);
    }
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.write_count(), 130);
    for i in [0u64, 125, 126, 129] {
        assert_eq!(
            read(&ov, &img, 2 * MIB + i * 4096, 4096),
            vec![0; 4096],
            "{i}"
        );
    }
}

// ---- vhdx.log.sequence ----

#[test]
fn active_sequence_selected_from_ring() {
    // An old sequence (10, 11) at sectors 0 and 1, a newer one (20, 21) at sectors 100 and 101.
    let old = [
        (0, E::new(10, 0, vec![data_at(3 * MIB, 1)])),
        (2, E::new(11, 0, vec![data_at(3 * MIB + 4096, 2)])),
    ];
    let new = [
        (100, E::new(20, 100, vec![data_at(3 * MIB, 3)])),
        (102, E::new(21, 100, vec![data_at(3 * MIB + 4096, 4)])),
    ];
    let mut entries = old.to_vec();
    entries.extend(new);
    let img = image_with(&entries);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.head_sequence_number(), 21);
    assert_eq!(ov.entry_count(), 2);
    assert_eq!(read(&ov, &img, 3 * MIB, 4096), pattern(3));
    assert_eq!(read(&ov, &img, 3 * MIB + 4096, 4096), pattern(4));
}

#[test]
fn replay_starts_at_the_head_entrys_tail() {
    // Three entries 20, 21, 22; the head's Tail names entry 21, so entry 20 is not replayed.
    let img = image_with(&[
        (0, E::new(20, 0, vec![data_at(3 * MIB, 1)])),
        (2, E::new(21, 2, vec![data_at(3 * MIB + 4096, 2)])),
        (4, E::new(22, 2, vec![data_at(3 * MIB + 8192, 3)])),
    ]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.entry_count(), 2);
    assert_eq!(read(&ov, &img, 3 * MIB, 4096), vec![0; 4096]);
    assert_eq!(read(&ov, &img, 3 * MIB + 4096, 4096), pattern(2));
    assert_eq!(read(&ov, &img, 3 * MIB + 8192, 4096), pattern(3));
}

#[test]
fn sequence_numbers_must_be_consecutive() {
    // 5 then 7: not written as a sequence. Each is its own sequence; the larger head wins.
    let img = image_with(&[
        (0, E::new(5, 0, vec![data_at(3 * MIB, 1)])),
        (2, E::new(7, 2, vec![data_at(3 * MIB + 4096, 2)])),
    ]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.head_sequence_number(), 7);
    assert_eq!(ov.entry_count(), 1);
}

#[test]
fn torn_tail_entry_ends_the_sequence_before_it() {
    let mut img = image_with(&[
        (0, E::new(1, 0, vec![data_at(3 * MIB, 1)])),
        (2, E::new(2, 0, vec![data_at(3 * MIB + 4096, 2)])),
        (4, E::new(3, 0, vec![data_at(3 * MIB + 8192, 3)])),
    ]);
    // Tear the third entry: its data sector is half old content.
    let at = LOG_OFF + 5 * 4096 + 2000;
    img[at..at + 2000].fill(0);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.head_sequence_number(), 2);
    assert_eq!(ov.entry_count(), 2);
    assert_eq!(read(&ov, &img, 3 * MIB + 8192, 4096), vec![0; 4096]);
}

#[test]
fn entries_and_sequences_wrap_around_the_ring() {
    // Entry 5 starts at the last sector and its data sector wraps to sector 0; entry 6 follows at
    // sector 1 and its Tail names entry 5.
    let last = SECTORS - 1;
    let img = image_with(&[
        (last, E::new(5, last, vec![data_at(3 * MIB, 5)])),
        (1, E::new(6, last, vec![data_at(3 * MIB + 4096, 6)])),
    ]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.head_sequence_number(), 6);
    assert_eq!(ov.entry_count(), 2);
    assert_eq!(read(&ov, &img, 3 * MIB, 4096), pattern(5));
    assert_eq!(read(&ov, &img, 3 * MIB + 4096, 4096), pattern(6));
}

#[test]
fn no_valid_sequence_is_corrupt() {
    let h = header(guid(7));
    // An empty (zeroed) log.
    assert!(matches!(
        run(&vec![0u8; IMAGE_LEN], &h),
        Err(Error::Corrupt(_))
    ));
    // A valid entry whose Tail is not inside its own sequence.
    let img = image_with(&[(0, E::new(1, 50, vec![]))]);
    assert!(matches!(run(&img, &h), Err(Error::Corrupt(_))));
    // Valid entries for another LogGuid only.
    let img = image_with(&[(0, E::new(1, 0, vec![]))]);
    assert!(matches!(
        run(&img, &header(guid(9))),
        Err(Error::Corrupt(_))
    ));
}

#[test]
fn scan_terminates_on_adversarial_ring() {
    let h = header(guid(7));
    // (a) A sequence that fills the ring exactly: one-sector entries 1..=256, the head's Tail at the
    // first. The scan wraps to its starting point without progress and must stop.
    let all: Vec<(usize, E)> = (0..SECTORS)
        .map(|i| (i, E::new(1 + i as u64, 0, vec![])))
        .collect();
    let ov = run(&image_with(&all), &h).unwrap().unwrap();
    assert_eq!(ov.entry_count(), SECTORS as u64);
    assert_eq!(ov.head_sequence_number(), SECTORS as u64);

    // (b) Every byte 0xFF, and every sector a copy of one entry.
    assert!(run(&vec![0xFFu8; IMAGE_LEN], &h).is_err());
    let one = build(&E::new(1, 0, vec![]));
    let mut img = vec![0u8; IMAGE_LEN];
    for s in 0..SECTORS {
        put(&mut img, s, &one);
    }
    let ov = run(&img, &h).unwrap().unwrap();
    assert_eq!(ov.entry_count(), 1);

    // (c) A long chain of valid, consecutive entries whose Tail never lies in the sequence: every
    // start position walks the rest of the chain. Each position is validated once, so this ends in
    // "no valid sequence" and not in the work budget.
    let chain: Vec<(usize, E)> = (0..255)
        .map(|i| (i, E::new(1 + i as u64, 255, vec![])))
        .collect();
    assert!(matches!(
        run(&image_with(&chain), &h),
        Err(Error::Corrupt(_))
    ));
}

#[test]
fn a_long_valid_sequence_that_wraps_the_ring_is_found() {
    // Found by an independent review: sectors 150..255 hold sequence 1..=106 and sectors 0..99
    // hold 107..=206, every Tail at sector 150, sectors 100..149 empty. That is one valid sequence
    // (tail at 150, head at 99). The scan starts at sector 0, where the chain is not yet valid, and
    // used to re-validate the rest of it from every sector until the work budget ran out.
    let mut entries: Vec<(usize, E)> = Vec::new();
    for i in 0..106 {
        entries.push((150 + i, E::new(1 + i as u64, 150, vec![])));
    }
    for i in 0..100 {
        entries.push((i, E::new(107 + i as u64, 150, vec![])));
    }
    let ov = run(&image_with(&entries), &header(guid(7)))
        .unwrap()
        .unwrap();
    assert_eq!(ov.head_sequence_number(), 206);
    assert_eq!(ov.entry_count(), 206);
}

#[test]
fn file_shorter_than_flushed_file_offset_is_truncated() {
    let mut e = E::new(1, 0, vec![]);
    e.flushed = 8 * MIB;
    e.last = 8 * MIB;
    let img = image_with(&[(0, e)]);
    assert!(matches!(run(&img, &header(guid(7))), Err(Error::Truncated)));
    // A log that does not fit the file at all.
    let short = vec![0u8; LOG_OFF + 4096];
    assert!(matches!(
        run(&short, &header(guid(7))),
        Err(Error::Truncated)
    ));
}

// ---- vhdx.log.overlay ----

#[test]
fn overlay_changes_read_not_file() {
    // Figure 5's shape: three data descriptors and one zero descriptor in one entry.
    let img0 = {
        let mut img = image_with(&[(
            0,
            E::new(
                1,
                0,
                vec![
                    data_at(3 * MIB, 1),
                    D::Zero {
                        offset: 3 * MIB + 4096,
                        len: 8192,
                    },
                    data_at(3 * MIB + 16384, 2),
                    data_at(3 * MIB + 20480, 3),
                ],
            ),
        )]);
        img[M3..M3 + 24576].fill(0xAA);
        img
    };
    let before = img0.clone();
    let ov = run(&img0, &header(guid(7))).unwrap().unwrap();
    // The file itself is untouched.
    assert_eq!(img0, before);
    assert_eq!(read(&ov, &img0, 3 * MIB, 4096), pattern(1));
    assert_eq!(read(&ov, &img0, 3 * MIB + 4096, 8192), vec![0; 8192]);
    assert_eq!(read(&ov, &img0, 3 * MIB + 12288, 4096), vec![0xAA; 4096]);
    assert_eq!(read(&ov, &img0, 3 * MIB + 16384, 4096), pattern(2));
    assert_eq!(read(&ov, &img0, 3 * MIB + 20480, 4096), pattern(3));
    // A read straddling a boundary of two writes and untouched bytes.
    let r = read(&ov, &img0, 3 * MIB + 4000, 200);
    assert_eq!(&r[..96], &pattern(1)[4000..]);
    assert_eq!(&r[96..], &[0u8; 104][..]);
    // The same read straight from the file shows the old bytes.
    assert_eq!(img0[M3], 0xAA);
}

#[test]
fn later_descriptors_override_earlier_ones() {
    let img = image_with(&[
        (0, E::new(1, 0, vec![data_at(3 * MIB, 1)])),
        (
            2,
            E::new(
                2,
                0,
                vec![
                    D::Zero {
                        offset: 3 * MIB,
                        len: 4096,
                    },
                    data_at(3 * MIB, 2),
                ],
            ),
        ),
    ]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(read(&ov, &img, 3 * MIB, 4096), pattern(2));
}

#[test]
fn offsets_past_eof_extend_virtual_file() {
    let base_len = IMAGE_LEN as u64;
    let mut e = E::new(1, 0, vec![data_at(6 * MIB, 4)]);
    e.last = 8 * MIB;
    let img = image_with(&[(0, e)]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    // LastFileOffset (8 MiB) is past the descriptor's end (6 MiB + 4 KiB), and both past the base.
    assert_eq!(ov.virtual_len(), 8 * MIB);
    let r = ov.over(&img[..]);
    assert_eq!(ByteSource::len(&r), 8 * MIB);
    assert!(base_len < 8 * MIB);
    assert_eq!(read(&ov, &img, 6 * MIB, 4096), pattern(4));
    assert_eq!(read(&ov, &img, 7 * MIB, 4096), vec![0; 4096]);
    // A read across the base's end into the extension.
    assert_eq!(read(&ov, &img, base_len - 8, 16), vec![0; 16]);
    // Past the virtual end is still an error.
    let mut buf = [0u8; 1];
    assert!(matches!(
        r.read_at(8 * MIB, &mut buf),
        Err(Error::Truncated)
    ));
    // A descriptor alone extends the file (LastFileOffset not past it).
    let mut e = E::new(1, 0, vec![data_at(5 * MIB, 5)]);
    e.last = 2 * MIB;
    let img = image_with(&[(0, e)]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.virtual_len(), 5 * MIB + 4096);
    // A zero descriptor extends it as a range.
    let mut e = E::new(
        1,
        0,
        vec![D::Zero {
            offset: 9 * MIB,
            len: MIB,
        }],
    );
    e.last = 2 * MIB;
    let img = image_with(&[(0, e)]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.virtual_len(), 10 * MIB);
}

#[test]
fn overlay_cap_charges_the_segment_index() {
    // 100 disjoint zero descriptors: 32 bytes of payload each, but each also costs a list slot and
    // index entries. A cap of 100 * 32 used to accept them; the index is now charged.
    let h = header(guid(7));
    let zeros: Vec<D> = (0..100u64)
        .map(|i| D::Zero {
            offset: 3 * MIB + i * 8192,
            len: 4096,
        })
        .collect();
    let img = image_with(&[(0, E::new(1, 0, zeros))]);
    let payload_only = ReplayLimits::new().with_overlay_cap(100 * 32);
    assert!(matches!(
        replay(&img[..], &h, payload_only),
        Err(Error::Limit(_))
    ));
    let charged = ReplayLimits::new().with_overlay_cap(100 * (32 + WRITE_OVERHEAD));
    let ov = replay(&img[..], &h, charged).unwrap().unwrap();
    assert_eq!(ov.charged(), 100 * (32 + WRITE_OVERHEAD));
}

#[test]
fn overlay_cap_enforced() {
    let h = header(guid(7));
    let three = vec![
        data_at(3 * MIB, 1),
        data_at(3 * MIB + 4096, 2),
        data_at(3 * MIB + 8192, 3),
    ];
    let img = image_with(&[(0, E::new(1, 0, three))]);
    let each = 4096 + WRITE_OVERHEAD;
    let tight = ReplayLimits::new().with_overlay_cap(3 * each - 1);
    assert!(matches!(replay(&img[..], &h, tight), Err(Error::Limit(_))));
    let exact = ReplayLimits::new().with_overlay_cap(3 * each);
    assert!(replay(&img[..], &h, exact).unwrap().is_some());
    // A huge zero descriptor is one range, not a buffer: replays under a small cap.
    let big = E::new(
        1,
        0,
        vec![D::Zero {
            offset: 0,
            len: 1 << 40,
        }],
    );
    let img = image_with(&[(0, big)]);
    let small = ReplayLimits::new().with_overlay_cap(4096);
    let ov = replay(&img[..], &h, small).unwrap().unwrap();
    assert_eq!(ov.write_count(), 1);
    assert_eq!(ov.virtual_len(), 1 << 40);
    // Extending the file beyond the file length cap is refused, as is a wrapping offset.
    let limit = ReplayLimits::new().with_max_file_len(1 << 30);
    assert!(matches!(replay(&img[..], &h, limit), Err(Error::Limit(_))));
    let wrap = E::new(
        1,
        0,
        vec![D::Zero {
            offset: u64::MAX - 4095,
            len: 8192,
        }],
    );
    let img = image_with(&[(0, wrap)]);
    assert!(run(&img, &h).is_err());
}

/// Overlapping writes of both kinds, in every order of cutting (a zero range inside a sector, a
/// sector across the edge of a range, a range over several sectors), read back in odd-sized pieces,
/// must equal the writes applied one after another to a plain copy.
#[test]
fn overlapping_writes_read_as_applied_in_order() {
    let base = 2 * MIB;
    let descs = vec![
        data_at(base, 1),
        data_at(base + 4096, 2),
        data_at(base + 8192, 3),
        D::Zero {
            offset: base + 4096,
            len: 8192,
        },
        data_at(base + 8192, 4),
        D::Zero {
            offset: base,
            len: 4096,
        },
        data_at(base, 5),
        data_at(base + 16384, 6),
        D::Zero {
            offset: base + 12288,
            len: 16384,
        },
        data_at(base + 20480, 7),
    ];
    let mut img = image_with(&[(0, E::new(1, 0, descs.clone()))]);
    let b = usize::try_from(base).unwrap();
    let mut model = img.clone();
    model.resize(b + 8 * 4096, 0);
    img[b..b + 8 * 4096].fill(0xEE);
    model[b..b + 8 * 4096].fill(0xEE);
    for d in &descs {
        match d {
            D::Zero { offset, len } => {
                let at = usize::try_from(*offset).unwrap();
                model[at..at + usize::try_from(*len).unwrap()].fill(0);
            }
            D::Data { offset, payload } => {
                let at = usize::try_from(*offset).unwrap();
                model[at..at + 4096].copy_from_slice(payload);
            }
        }
    }
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    let over = ov.over(&img[..]);
    for step in [1usize, 7, 1000, 4095, 4097, 12345] {
        let mut at = b - 100;
        while at + step <= b + 8 * 4096 {
            let mut buf = vec![0u8; step];
            over.read_at(at as u64, &mut buf).unwrap();
            assert_eq!(buf, model[at..at + step], "step {step} at {at}");
            at += step;
        }
    }
}

/// A read through the overlay must not walk every replayed write: a 1 MB log holds about 30,000
/// zero descriptors, and the cost of one small read is then a product of two file-controlled numbers
/// (writes times reads) unless the overlay is indexed. The bound is generous: indexed, the reads take
/// milliseconds; scanning every write for each read takes many seconds.
#[test]
fn reads_through_many_writes_do_not_scan_every_write() {
    let n = 30_000u64;
    let descs: Vec<D> = (0..n)
        .map(|i| D::Zero {
            offset: 2 * MIB + i * 4096,
            len: 4096,
        })
        .collect();
    let mut img = image_with(&[(0, E::new(1, 0, descs))]);
    img[usize::try_from(2 * MIB).unwrap() + 4096..][..4096].fill(0xEE);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    assert_eq!(ov.write_count(), 30_000);
    let over = ov.over(&img[..]);
    let start = std::time::Instant::now();
    let mut buf = [0u8; 8];
    for i in 0..50_000u64 {
        over.read_at(2 * MIB + (i % n) * 4096 + 8, &mut buf)
            .unwrap();
        assert_eq!(buf, [0; 8]);
    }
    let took = start.elapsed();
    assert!(took.as_secs_f64() < 2.0, "50,000 reads took {took:?}");
}

/// A long run of consecutive entries whose head names a tail outside the run is one invalid
/// sequence, and so is every suffix of it. Walking each suffix again is quadratic in the log and
/// reads nothing, so the scan budget never ends it.
#[test]
fn long_invalid_run_is_scanned_in_linear_time() {
    const LEN: usize = 64 << 20;
    let entries = LEN / 4096 - 1;
    let mut img = vec![0u8; LOG_OFF + LEN];
    for i in 0..entries {
        let entry = build(&E::new(i as u64 + 1, entries, vec![]));
        img[LOG_OFF + i * 4096..][..4096].copy_from_slice(&entry);
    }
    let mut h = header(guid(7));
    h.log_length = u32::try_from(LEN).unwrap();
    let start = std::time::Instant::now();
    assert!(matches!(run(&img, &h), Err(Error::Corrupt(_))));
    let took = start.elapsed();
    assert!(took.as_secs() < 10, "{took:?}");
}

// ---- limits and error paths the sequence tests above do not reach ----

/// The replayed length is capped on its own, not only per write: a source longer than the cap, or a
/// `LastFileOffset` past it, is a limit even when the entry has no descriptors at all.
#[test]
fn the_replayed_length_is_capped_with_no_writes_at_all() {
    let h = header(guid(7));
    let mut e = E::new(1, 0, vec![]);
    e.last = 8 * MIB;
    let img = image_with(&[(0, e)]);
    let capped = |cap| replay(&img[..], &h, ReplayLimits::new().with_max_file_len(cap));
    assert_eq!(
        capped(6 * MIB).map(|_| ()),
        Err(Error::Limit("replayed file length"))
    );
    assert_eq!(capped(8 * MIB).unwrap().unwrap().virtual_len(), 8 * MIB);
    // The base itself (4 MiB) is over a 2 MiB cap.
    let img = image_with(&[(0, E::new(1, 0, vec![]))]);
    assert_eq!(
        replay(&img[..], &h, ReplayLimits::new().with_max_file_len(2 * MIB)).map(|_| ()),
        Err(Error::Limit("replayed file length"))
    );
}

/// A data sector must carry the signature "data" (2.3.1.4), even when its sequence number and the
/// entry checksum (recomputed here over the altered bytes) are right.
#[test]
fn a_data_sector_without_the_data_signature_invalidates_the_entry() {
    let mut b = build(&E::new(1, 0, vec![data_at(3 * MIB, 1)]));
    assert_eq!(&b[4096..4100], b"data");
    b[4096..4100].copy_from_slice(b"datb");
    b[4..8].fill(0);
    let crc = checksum(&b);
    b[4..8].copy_from_slice(&crc.to_le_bytes());
    let mut img = vec![0u8; IMAGE_LEN];
    put(&mut img, 0, &b);
    assert!(matches!(
        run(&img, &header(guid(7))),
        Err(Error::Corrupt(_))
    ));
}

/// A source that fails any read covering byte `bad` with `error`.
struct Flaky<'a> {
    bytes: &'a [u8],
    bad: u64,
    error: Error,
}

impl ByteSource for Flaky<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        if offset <= self.bad && self.bad < offset + buf.len() as u64 {
            return Err(self.error);
        }
        self.bytes.read_at(offset, buf)
    }
}

/// A read that fails while the log is scanned is the source's failure, not an invalid entry: the
/// scan must report it, whichever kind of error the source gives, and not fall back to "no valid
/// sequence".
#[test]
fn source_errors_during_the_scan_are_reported_not_swallowed() {
    let img = image_with(&[(0, E::new(1, 0, vec![data_at(3 * MIB, 1)]))]);
    let h = header(guid(7));
    for error in [Error::Truncated, Error::Limit("test"), Error::Source] {
        let src = Flaky {
            bytes: &img,
            bad: (LOG_OFF + 5 * 4096) as u64,
            error,
        };
        assert_eq!(
            replay(&src, &h, ReplayLimits::default()).map(|_| ()),
            Err(error)
        );
    }
}

/// The buffer a read is given is wholly overwritten: the part past the base file's end, which only
/// the overlay's length reaches, reads as zeros whatever the buffer held.
#[test]
fn reads_past_the_base_overwrite_the_whole_buffer() {
    let mut e = E::new(1, 0, vec![data_at(6 * MIB, 4)]);
    e.last = 8 * MIB;
    let img = image_with(&[(0, e)]);
    let ov = run(&img, &header(guid(7))).unwrap().unwrap();
    let over = ov.over(&img[..]);
    let mut buf = vec![0xFFu8; 4096];
    over.read_at(7 * MIB, &mut buf).unwrap();
    assert_eq!(buf, vec![0u8; 4096]);
    let mut buf = vec![0xFFu8; 16];
    over.read_at(IMAGE_LEN as u64 - 8, &mut buf).unwrap();
    assert_eq!(buf, vec![0u8; 16]);
}

/// The default overlay cap is the documented 64 MiB (it is what a caller gets without asking).
#[test]
fn the_default_overlay_cap_is_64_mib() {
    assert_eq!(ReplayLimits::default().overlay_cap(), 64 * MIB);
}
