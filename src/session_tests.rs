//! Unit tests of what the block writer will use: commits through the log, the file's growth and
//! the `DataWriteGuid`. The public open, replay and close are tested in `tests/write.rs`.
//!
//! The image is a 3 MB disk in 1 MB blocks. Changes are made to unused space of its metadata
//! region, so that any mix of old and new values is still an image, and a state can be judged
//! sector by sector.
#![allow(clippy::cast_possible_truncation, clippy::too_many_lines)]

use alloc::vec::Vec;

use super::*;
use crate::disk::{Image, OpenOptions};
use crate::write::{CreateOptions, NewIdentity, create};

#[allow(dead_code)]
#[path = "../tests/common/fault.rs"]
mod fault;
use fault::{Disk, Op, Shared, cut_everywhere};

/// Unused space in the metadata region, which starts at 2 MB and is 1 MB long.
const FREE: u64 = 2 * MIB + 512 * KIB;

const LOG: u64 = MIB;

fn guid(n: u8) -> Guid {
    Guid::from_bytes([n; 16])
}

fn identity(n: u8) -> SessionIdentity {
    SessionIdentity {
        file_write_guid: guid(n),
        data_write_guid: guid(n + 1),
        log_guid: guid(n + 2),
    }
}

fn base() -> Disk {
    let mut disk = Disk::default();
    let ids = NewIdentity {
        file_write_guid: guid(1),
        data_write_guid: guid(2),
        virtual_disk_id: guid(3),
    };
    create(
        &mut disk,
        3 * MIB,
        &ids,
        &CreateOptions::new().with_block_size(1 << 20),
    )
    .unwrap();
    disk.fresh()
}

/// `base` with both headers saying there is no log.
fn without_log(mut disk: Disk) -> Disk {
    for at in [HEADER_1_OFFSET, HEADER_2_OFFSET] {
        let raw: [u8; 4096] = disk.bytes(at, 4096).try_into().unwrap();
        let mut h = Header::parse(&raw).unwrap();
        h.log_length = 0;
        h.log_offset = 0;
        disk.put(at, &write::encode_header(&h));
    }
    disk
}

fn open(disk: &Disk, n: u8) -> Session<Disk> {
    Session::open(disk.fresh(), &identity(n), &SessionOptions::new()).unwrap()
}

fn disk_of(session: &mut Session<Disk>) -> &Disk {
    session.image.store_mut().unwrap()
}

/// The sectors `0..count` of the free space, sector `i` filled with a value of `tag` and `i`.
fn fill(count: u64, tag: u8) -> Vec<(u64, Box<[u8; SECTOR_SIZE]>)> {
    (0..count)
        .map(|i| {
            let mut s = Box::new([tag; SECTOR_SIZE]);
            s[..8].copy_from_slice(&i.to_le_bytes());
            s[SECTOR_SIZE - 4..].copy_from_slice(&[tag, !tag, 3, 4]);
            (FREE + i * SECTOR, s)
        })
        .collect()
}

fn changes(set: &[(u64, Box<[u8; SECTOR_SIZE]>)]) -> Vec<Change<'_>> {
    set.iter()
        .map(|(offset, bytes)| Change::Sector {
            offset: *offset,
            bytes,
        })
        .collect()
}

/// The sectors that the commits of a test change.
const WATCHED: u64 = 130;

fn watched<S: ByteSource + ?Sized>(source: &S) -> Vec<u8> {
    let mut out = alloc::vec![0u8; (WATCHED * SECTOR) as usize];
    source.read_at(FREE, &mut out).unwrap();
    out
}

/// What the watched sectors hold after each commit, and how many operations had been made when it
/// returned.
struct History {
    models: Vec<Vec<u8>>,
    done: Vec<usize>,
}

impl History {
    fn new<S: ByteSource + ?Sized>(disk: &S) -> Self {
        Self {
            models: alloc::vec![watched(disk)],
            done: alloc::vec![0],
        }
    }

    fn commit(&mut self, session: &mut Session<Disk>, set: &[Change<'_>]) {
        session.commit(set, Visibility::Invisible).unwrap();
        let mut model = self.models.last().unwrap().clone();
        for change in set {
            let from = (change.offset() - FREE) as usize;
            match *change {
                Change::Sector { bytes, .. } => {
                    model[from..from + SECTOR_SIZE].copy_from_slice(bytes);
                }
                Change::Zero { len, .. } => model[from..from + len as usize].fill(0),
            }
        }
        assert!(watched(session.image.backing()) == model, "applied");
        self.models.push(model);
        self.done.push(disk_of(session).ops.len());
    }

    /// The commits that were complete when `cut` operations had been issued.
    fn complete(&self, cut: usize) -> usize {
        self.done.iter().filter(|&&d| d <= cut).count() - 1
    }

    /// A cut state opens with the log replayed, and the watched sectors are as after the last
    /// commit that had returned, or after the one that was running.
    fn judge(&self, disk: &Disk, cut: usize) -> usize {
        let image = Image::open(disk, &OpenOptions::new().with_log_replay(true))
            .unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        image.validate_bat(1 << 20, 1 << 20).unwrap();
        let got = watched(image.backing());
        let complete = self.complete(cut);
        for k in [complete, complete + 1] {
            if self.models.get(k).is_some_and(|m| *m == got) {
                return k;
            }
        }
        panic!("cut {cut}: neither the old nor the new metadata, {complete} commits done");
    }
}

/// Seven commits in one session, over a log they fill more than twice: one of one sector, sets
/// at the largest an entry takes, and one with a zero descriptor.
fn long_session(disk: &Disk) -> (History, Vec<Op>) {
    let mut session = open(disk, 10);
    let mut history = History::new(session.image.backing());
    history.commit(&mut session, &changes(&fill(1, 0x11)));
    history.commit(&mut session, &changes(&fill(3, 0x22)));
    history.commit(&mut session, &changes(&fill(126, 0x33)));
    history.commit(&mut session, &changes(&fill(126, 0x44)));
    let mut set = fill(2, 0x55);
    set[1].0 = FREE + 129 * SECTOR;
    let mut mixed = changes(&set);
    mixed.push(Change::Zero {
        offset: FREE + 4 * SECTOR,
        len: 100 * SECTOR,
    });
    history.commit(&mut session, &mixed);
    history.commit(&mut session, &changes(&fill(126, 0x66)));
    history.commit(&mut session, &changes(&fill(50, 0x77)));
    let ops = session.into_store().ops;
    (history, ops)
}

#[test]
fn commits_write_the_entry_flush_apply_flush() {
    let disk = base();
    let mut session = open(&disk, 10);
    let opened = disk_of(&mut session).ops.len();
    let set = fill(2, 9);
    session
        .commit(&changes(&set), Visibility::Invisible)
        .unwrap();
    let ops = disk_of(&mut session).ops[opened..].to_vec();
    let places: Vec<u64> = ops
        .iter()
        .map(|op| match op {
            Op::Write(at, _) => *at,
            Op::SetLen(_) => panic!("no growth"),
            Op::Flush => 0,
        })
        .collect();
    let first = 64 * KIB;
    let second = 128 * KIB;
    // The empty entry, then the headers that name the log, then the entry and its changes.
    assert_eq!(
        places,
        [
            LOG,
            0,
            first,
            0,
            second,
            0,
            LOG + 4096,
            0,
            FREE,
            FREE + SECTOR,
            0
        ]
    );
    let h = *session.header();
    assert_eq!(h.log_guid, guid(12));
    assert_eq!(h.data_write_guid, guid(2));

    // The entry is what 2.3.1 describes, and this crate's reader takes it.
    let Op::Write(_, entry) = &ops[6] else {
        panic!("entry")
    };
    assert_eq!(entry.len(), 3 * 4096);
    let head = crate::log::EntryHeader::parse(entry[..64].try_into().unwrap()).unwrap();
    assert_eq!(
        (head.tail, head.descriptor_count, head.log_guid),
        (4096, 2, guid(12))
    );
    assert_eq!(
        (head.flushed_file_offset, head.last_file_offset),
        (4 * MIB, 4 * MIB)
    );
    let Op::Write(_, empty) = &ops[0] else {
        panic!("empty entry")
    };
    let empty = crate::log::EntryHeader::parse(empty[..64].try_into().unwrap()).unwrap();
    assert_eq!((empty.tail, empty.descriptor_count), (0, 0));
    assert_eq!(head.sequence_number, empty.sequence_number + 1);

    // Closing leaves the log: nothing is replayed, and the changes are in the file.
    let disk = session.close().unwrap();
    let image = Image::open(&disk, &OpenOptions::new()).unwrap();
    assert!(image.header().log_guid.is_zero());
    assert_eq!(disk.bytes(FREE + SECTOR, 4096), set[1].1.to_vec());
}

#[test]
fn a_commit_is_all_or_nothing_at_every_cut() {
    let disk = base();
    let (history, ops) = long_session(&disk);

    // The entries did wrap: one was written in two parts, the second at the start of the log.
    let wrapped = ops.windows(2).any(|w| {
        matches!((&w[0], &w[1]), (Op::Write(a, x), Op::Write(b, _))
            if *b == LOG && *a > LOG && a + x.len() as u64 == 2 * MIB)
    });
    assert!(wrapped);
    // No entry is over half the log.
    assert!(ops.iter().all(|op| match op {
        Op::Write(at, bytes) => !(LOG..2 * MIB).contains(at) || bytes.len() <= 512 * 1024,
        _ => true,
    }));

    let mut seen = alloc::vec![false; history.models.len()];
    cut_everywhere(&disk, &ops, 512, 16, &mut |state, cut| {
        seen[history.judge(state, cut)] = true;
        true
    });
    assert!(seen.iter().all(|&s| s), "{seen:?}");
}

#[test]
fn a_session_after_a_crash_is_as_safe_as_the_first() {
    let disk = base();
    let (history, ops) = long_session(&disk);
    // Every fortieth cut state is opened writably, which replays its log into the file; that and
    // one more commit are cut again.
    let mut states = Vec::new();
    let mut n = 0u32;
    cut_everywhere(&disk, &ops, 512, 8, &mut |state, cut| {
        n += 1;
        if n % 40 == 0 {
            states.push((state.fresh(), history.judge(state, cut)));
        }
        true
    });
    assert!(states.len() > 10);
    let mut replayed = 0;
    for (i, (state, k)) in states.iter().enumerate() {
        let pending = Image::open(state, &OpenOptions::new()).is_err();
        replayed += u32::from(pending);
        let mut session = open(state, 20);
        let opened = disk_of(&mut session).ops.len();
        assert!(watched(session.image.backing()) == history.models[*k]);
        let mut after = History {
            models: alloc::vec![history.models[*k].clone()],
            done: alloc::vec![0],
        };
        after.commit(&mut session, &changes(&fill(5, 0x80 + i as u8)));
        let ops = session.into_store().ops;
        assert!(ops.len() > opened);
        cut_everywhere(state, &ops, 4096, 8, &mut |twice, cut| {
            after.judge(twice, cut);
            true
        });
    }
    assert!(replayed > 5, "{replayed}");
}

#[test]
fn entries_of_an_earlier_session_under_the_same_log_guid_are_not_replayed() {
    // Only a caller that reuses a `LogGuid` can make this: the region still holds the entries.
    let disk = base();
    let mut session = open(&disk, 10);
    let mut first = History::new(session.image.backing());
    for tag in 1..6 {
        first.commit(&mut session, &changes(&fill(3, tag)));
    }
    let closed = session.close().unwrap();
    let again = SessionIdentity {
        log_guid: identity(10).log_guid,
        ..identity(40)
    };
    let mut session = Session::open(closed.fresh(), &again, &SessionOptions::new()).unwrap();
    let mut history = History::new(session.image.backing());
    history.commit(&mut session, &changes(&fill(1, 0x70)));
    let ops = session.into_store().ops;
    cut_everywhere(&closed, &ops, 512, 64, &mut |state, cut| {
        history.judge(state, cut);
        true
    });
}

#[test]
fn a_structure_past_the_end_of_the_file_is_refused() {
    let mut disk = base();
    for at in [HEADER_1_OFFSET, HEADER_2_OFFSET] {
        let raw: [u8; 4096] = disk.bytes(at, 4096).try_into().unwrap();
        let mut h = Header::parse(&raw).unwrap();
        h.log_offset = 100 * MIB;
        disk.put(at, &write::encode_header(&h));
    }
    let shared = Shared::new(disk.fresh());
    let result = Session::open(shared.clone(), &identity(10), &SessionOptions::new());
    assert_eq!(
        result.map(|_| ()),
        Err(Error::Invalid("structure past the end of the file"))
    );
    assert!(shared.disk().ops.is_empty());
}

#[test]
fn a_session_of_an_image_without_a_log_makes_one() {
    let disk = without_log(base());
    let mut session = open(&disk, 10);
    let mut history = History::new(session.image.backing());
    history.commit(&mut session, &changes(&fill(4, 1)));
    let h = *session.header();
    assert_eq!((h.log_offset, h.log_length), (4 * MIB, 1 << 20));
    assert_eq!(disk_of(&mut session).len, 5 * MIB);
    // The new log is not space to give out, nor to write over.
    assert_eq!(session.extend(1).unwrap(), 5 * MIB);
    assert_eq!(
        session.write_raw(4 * MIB, &[1]),
        Err(Error::Invalid("write over the log"))
    );
    history.commit(&mut session, &changes(&fill(4, 2)));
    let ops = session.into_store().ops;
    cut_everywhere(&disk, &ops, 512, 64, &mut |state, cut| {
        history.judge(state, cut);
        true
    });
}

#[test]
fn a_failed_store_operation_poisons_the_session() {
    let disk = base();
    let set = fill(3, 5);
    let (count, opened) = {
        let mut session = open(&disk, 10);
        let opened = disk_of(&mut session).ops.len();
        session.commit(&changes(&set), Visibility::Visible).unwrap();
        (disk_of(&mut session).ops.len(), opened)
    };
    let before = History::new(&disk).models.remove(0);
    let mut after = before.clone();
    for (i, (_, sector)) in set.iter().enumerate() {
        after[i * SECTOR_SIZE..][..SECTOR_SIZE].copy_from_slice(sector.as_slice());
    }
    for fail in opened..count {
        let mut session = open(&disk, 10);
        session.image.store_mut().unwrap().fail_at = Some(fail);
        assert_eq!(
            session.commit(&changes(&set), Visibility::Visible),
            Err(Error::Source),
            "operation {fail}"
        );
        assert!(session.is_poisoned());
        assert_eq!(
            session.commit(&changes(&set), Visibility::Visible),
            Err(POISONED)
        );
        assert_eq!(session.mark_visible_change(), Err(POISONED));
        assert_eq!(session.extend(1), Err(POISONED));
        assert_eq!(session.write_raw(3 * MIB, &[1]), Err(POISONED));
        assert_eq!(session.flush(), Err(POISONED));
        assert_eq!(session.read_at(0, &mut [0]), Err(POISONED));
        let stopped = disk_of(&mut session).ops.len();
        assert_eq!(stopped, fail, "nothing after the failure");
        assert_eq!(session.close().map(|_| ()), Err(POISONED));
    }
    // What is left opens as old or new, whether or not the last operations landed.
    for fail in opened..count {
        let shared = Shared::new(disk.fresh());
        let mut session: Session<Shared> =
            Session::open(shared.clone(), &identity(10), &SessionOptions::new()).unwrap();
        shared.0.borrow_mut().fail_at = Some(fail);
        assert!(session.commit(&changes(&set), Visibility::Visible).is_err());
        assert_eq!(session.close().map(|_| ()), Err(POISONED));
        let left = shared.disk();
        assert_eq!(left.ops.len(), fail, "close wrote nothing");
        let image = Image::open(&left, &OpenOptions::new().with_log_replay(true)).unwrap();
        let got = watched(image.backing());
        assert!(got == before || got == after);
    }
}

#[test]
fn the_steps_of_one_operation_nest_and_a_dropped_failure_still_poisons() {
    let disk = base();
    let mut session = open(&disk, 10);
    let set = fill(2, 3);
    session
        .operation(|s| {
            let at = s.extend(1)?;
            s.mark_visible_change()?;
            s.write_raw(at, &[1])?;
            s.commit(&changes(&set), Visibility::Visible)?;
            s.commit(&changes(&fill(2, 4)), Visibility::Visible)
        })
        .unwrap();
    assert!(!session.is_poisoned());

    let fail = disk_of(&mut session).ops.len();
    session.image.store_mut().unwrap().fail_at = Some(fail);
    let done = session.operation(|s| {
        assert_eq!(s.extend(1), Err(Error::Source));
        assert_eq!(s.commit(&changes(&set), Visibility::Visible), Err(POISONED));
        Ok(())
    });
    assert_eq!(done, Ok(()));
    assert!(session.is_poisoned());
    assert_eq!(session.flush(), Err(POISONED));
}

#[test]
fn a_refused_commit_leaves_the_session_as_it_was() {
    let disk = base();
    let mut session = open(&disk, 10);
    assert_eq!(session.max_changes_per_commit(), 126);
    let opened = disk_of(&mut session).ops.len();
    let s = [1u8; SECTOR_SIZE];
    let at = |offset| Change::Sector { offset, bytes: &s };
    for (set, error) in [
        (alloc::vec![at(FREE + 512)], "log change alignment"),
        (
            alloc::vec![Change::Zero {
                offset: FREE,
                len: 0
            }],
            "log change alignment",
        ),
        (alloc::vec![at(64 * KIB)], "write outside the file"),
        (alloc::vec![at(4 * MIB)], "write outside the file"),
        (alloc::vec![at(LOG + 4096)], "write over the log"),
        (alloc::vec![at(FREE), at(FREE)], "log changes overlap"),
        (
            alloc::vec![
                at(FREE + SECTOR),
                Change::Zero {
                    offset: FREE,
                    len: 2 * SECTOR
                }
            ],
            "log changes overlap",
        ),
    ] {
        assert_eq!(
            session.commit(&set, Visibility::Visible),
            Err(Error::Invalid(error))
        );
    }
    let over = fill(127, 1);
    assert_eq!(
        session.commit(&changes(&over), Visibility::Visible),
        Err(Error::Limit("log entry over half the log"))
    );
    session.commit(&[], Visibility::Visible).unwrap();
    assert_eq!(disk_of(&mut session).ops.len(), opened, "nothing written");
    assert!(!session.is_poisoned());
    session
        .commit(&changes(&fill(126, 2)), Visibility::Invisible)
        .unwrap();
}

#[test]
fn the_data_write_guid_is_published_once_before_a_visible_change() {
    let disk = base();
    let mut session = open(&disk, 10);
    assert_eq!(session.header().data_write_guid, guid(2));
    session
        .commit(&changes(&fill(1, 1)), Visibility::Invisible)
        .unwrap();
    assert_eq!(session.header().data_write_guid, guid(2));
    let before = disk_of(&mut session).ops.len();
    let sequence = session.header().sequence_number;
    session
        .commit(&changes(&fill(1, 2)), Visibility::Visible)
        .unwrap();
    assert_eq!(session.header().data_write_guid, guid(11));
    assert_eq!(session.header().sequence_number, sequence + 2);
    // Both headers, each flushed, come first, and they keep the log in use.
    let ops = &disk_of(&mut session).ops[before..];
    assert!(matches!(
        ops,
        [
            Op::Write(a, _),
            Op::Flush,
            Op::Write(b, _),
            Op::Flush,
            ..
        ] if [*a, *b] == [128 * KIB, 64 * KIB] || [*a, *b] == [64 * KIB, 128 * KIB]
    ));
    assert_eq!(session.header().log_guid, guid(12));
    let sequence = session.header().sequence_number;
    session
        .commit(&changes(&fill(1, 3)), Visibility::Visible)
        .unwrap();
    session.mark_visible_change().unwrap();
    assert_eq!(session.header().sequence_number, sequence);
    for at in [HEADER_1_OFFSET, HEADER_2_OFFSET] {
        let raw: [u8; 4096] = disk_of(&mut session).bytes(at, 4096).try_into().unwrap();
        assert_eq!(Header::parse(&raw).unwrap().data_write_guid, guid(11));
    }
}

#[test]
fn space_is_added_at_the_end_and_data_writes_stay_clear_of_structures() {
    let mut disk = base();
    // A file that is not a multiple of 1 MB long.
    disk.len += 100;
    let mut session = open(&disk, 10);
    assert_eq!(session.extend(1).unwrap(), 5 * MIB);
    assert_eq!(disk_of(&mut session).len, 6 * MIB);
    session.write_raw(5 * MIB, &[7; 10]).unwrap();
    for (offset, error) in [
        (2 * MIB, "data write over a structure"),
        (3 * MIB, "data write over a structure"),
        (LOG, "write over the log"),
        (192 * KIB, "write outside the file"),
        (6 * MIB - 1, "write outside the file"),
    ] {
        assert_eq!(
            session.write_raw(offset, &[1, 2]),
            Err(Error::Invalid(error)),
            "{offset}"
        );
    }
    assert!(!session.is_poisoned());

    // The length and the data are flushed before the entry that speaks of them.
    let before = disk_of(&mut session).ops.len();
    session
        .commit(&changes(&fill(1, 1)), Visibility::Invisible)
        .unwrap();
    assert!(matches!(disk_of(&mut session).ops[before], Op::Flush));

    // A file length that is not a multiple of 1 MB is rounded up before anything is logged.
    let mut session = open(&disk, 10);
    let mut history = History::new(session.image.backing());
    history.commit(&mut session, &changes(&fill(2, 4)));
    assert_eq!(disk_of(&mut session).len, 5 * MIB);
    let ops = session.into_store().ops;
    cut_everywhere(&disk, &ops, 512, 64, &mut |state, cut| {
        history.judge(state, cut);
        true
    });
}
