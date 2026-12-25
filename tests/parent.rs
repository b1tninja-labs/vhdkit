//! Parent locator, linkage and chain guard (MS-VHDX 2.6.2.6 to 2.6.2.6.3; vhdx.parent.*). Every item
//! here is hand-built from the layouts of 2.6.2.6.1 and 2.6.2.6.2 (header 20 bytes, entries 12 bytes,
//! UTF-16LE strings at offsets from the start of the item); the specification has no structure
//! example (section 3 is "None") and no vector is a capture from a real image.

use vhdkit::Error;
use vhdkit::Guid;
use vhdkit::parent::{Candidate, ChainGuard, ParentLocator, PathKind};

mod common;

const TYPE_VHDX: [u8; 16] = [
    // B04AEFB7-D19E-4A81-B789-25B8E9445913, first three fields little-endian (docs/sources.md R7).
    0xB7, 0xEF, 0x4A, 0xB0, 0x9E, 0xD1, 0x81, 0x4A, 0xB7, 0x89, 0x25, 0xB8, 0xE9, 0x44, 0x59, 0x13,
];

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Build an item from (key bytes, value bytes) pairs: strings are packed after the entry table.
fn item_raw(ty: [u8; 16], pairs: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut b = vec![0u8; 20 + 12 * pairs.len()];
    b[..16].copy_from_slice(&ty);
    b[18..20].copy_from_slice(&u16::try_from(pairs.len()).unwrap().to_le_bytes());
    for (i, (k, v)) in pairs.iter().enumerate() {
        let at = 20 + 12 * i;
        let ko = u32::try_from(b.len()).unwrap();
        b.extend_from_slice(k);
        let vo = u32::try_from(b.len()).unwrap();
        b.extend_from_slice(v);
        b[at..at + 4].copy_from_slice(&ko.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&vo.to_le_bytes());
        b[at + 8..at + 10].copy_from_slice(&u16::try_from(k.len()).unwrap().to_le_bytes());
        b[at + 10..at + 12].copy_from_slice(&u16::try_from(v.len()).unwrap().to_le_bytes());
    }
    b
}

fn item(pairs: &[(&str, &str)]) -> Vec<u8> {
    let p: Vec<_> = pairs.iter().map(|(k, v)| (utf16(k), utf16(v))).collect();
    item_raw(TYPE_VHDX, &p)
}

const LINK: &str = "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfb}";
const LINK2: &str = "{11111111-2222-3333-4444-555555555555}";

fn guid_of_link() -> Guid {
    Guid::from_fields(
        0x83ed_0ec3,
        0x24c8,
        0x49a6,
        [0xa9, 0x59, 0x5e, 0x4b, 0xf1, 0x28, 0x8b, 0xfb],
    )
}

fn valid() -> Vec<u8> {
    item(&[
        ("parent_linkage", LINK),
        ("absolute_win32_path", "\\\\?\\d:\\p\\parent.vhdx"),
        ("relative_path", "..\\parent.vhdx"),
        (
            "volume_path",
            "\\\\?\\Volume{26A21BDA-A627-11D7-9931-806E6F6E6963}\\parent.vhdx",
        ),
    ])
}

fn err(r: Result<ParentLocator, Error>) -> Error {
    r.unwrap_err()
}

// ---- vhdx.parent.locator ----

#[test]
fn missing_locator_with_has_parent_rejected() {
    assert!(matches!(
        ParentLocator::require(true, None),
        Err(Error::Invalid(_))
    ));
    // HasParent clear: nothing is required, and a stray item is ignored.
    assert_eq!(ParentLocator::require(false, None).unwrap(), None);
    assert_eq!(
        ParentLocator::require(false, Some(&[1, 2, 3])).unwrap(),
        None
    );
    // HasParent set with an item parses it.
    let v = valid();
    let l = ParentLocator::require(true, Some(&v)).unwrap().unwrap();
    assert_eq!(l.entries().len(), 4);
}

#[test]
fn entries_are_decoded_in_file_order() {
    let l = ParentLocator::parse(&valid()).unwrap();
    let keys: Vec<_> = l.entries().iter().map(|e| e.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "parent_linkage",
            "absolute_win32_path",
            "relative_path",
            "volume_path"
        ]
    );
    assert_eq!(l.get("relative_path"), Some("..\\parent.vhdx"));
    assert_eq!(l.get("nope"), None);
}

#[test]
fn entry_outside_item_rejected() {
    let base = item(&[("parent_linkage", LINK)]);
    // Value length one unit too long: leaves the item.
    let mut b = base.clone();
    let vl = u16::from_le_bytes([b[30], b[31]]) + 2;
    b[30..32].copy_from_slice(&vl.to_le_bytes());
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    // Key offset past the end, and one that wraps a 32-bit sum.
    for off in [u32::try_from(base.len()).unwrap(), u32::MAX] {
        let mut b = base.clone();
        b[20..24].copy_from_slice(&off.to_le_bytes());
        assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    }
    // Zero offsets and zero lengths are refused (2.6.2.6.2: "MUST be greater than zero").
    for (at, n) in [(20, 4), (24, 4), (28, 2), (30, 2)] {
        let mut b = base.clone();
        b[at..at + n].fill(0);
        assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    }
    // The control: untouched, it parses.
    assert!(ParentLocator::parse(&base).is_ok());
}

/// An offset and length that leave the item report one error on every target. `u32::MAX` plus a
/// length overflows a 32-bit `usize` and does not overflow a 64-bit one.
#[test]
fn an_overlong_offset_reports_the_same_error_on_every_target() {
    let base = item(&[("parent_linkage", LINK)]);
    let past = u32::try_from(base.len()).unwrap();
    for off in [past, u32::MAX - 1, u32::MAX] {
        // The key offset at 20, then the value offset at 24.
        for at in [20, 24] {
            let mut b = base.clone();
            b[at..at + 4].copy_from_slice(&off.to_le_bytes());
            assert_eq!(
                err(ParentLocator::parse(&b)),
                Error::Invalid("parent locator entry outside the item"),
                "offset {off:#x} at {at}"
            );
        }
    }
}

#[test]
fn count_larger_than_item_rejected_before_allocating() {
    let mut b = item(&[("parent_linkage", LINK)]);
    b[18..20].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    // A bare header claiming entries.
    let mut h = vec![0u8; 20];
    h[..16].copy_from_slice(&TYPE_VHDX);
    h[18] = 1;
    assert!(matches!(err(ParentLocator::parse(&h)), Error::Invalid(_)));
}

#[test]
fn short_item_is_truncated() {
    assert_eq!(err(ParentLocator::parse(&[0u8; 19])), Error::Truncated);
}

#[test]
fn duplicate_keys_rejected() {
    let b = item(&[("parent_linkage", LINK), ("parent_linkage", LINK2)]);
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    // Keys are case sensitive: a different case is a different key.
    let b = item(&[("parent_linkage", LINK), ("Parent_Linkage", LINK2)]);
    let l = ParentLocator::parse(&b).unwrap();
    assert_eq!(l.entries().len(), 2);
    // Lookup is case sensitive too: each spelling finds its own entry, a third finds none.
    assert_eq!(l.get("parent_linkage"), Some(LINK));
    assert_eq!(l.get("Parent_Linkage"), Some(LINK2));
    assert_eq!(l.get("PARENT_LINKAGE"), None);
}

/// A zero offset is refused whatever the length, even when the bytes it would point at (the start
/// of the item, here the locator type GUID) would decode as a string.
#[test]
fn a_zero_offset_is_refused_even_when_the_bytes_there_would_decode() {
    let base = item(&[("parent_linkage", LINK)]);
    // Key offset 0, key length 4: the first four bytes of the type GUID are two valid UTF-16 units.
    let mut b = base.clone();
    b[20..24].fill(0);
    b[28..30].copy_from_slice(&4u16.to_le_bytes());
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    // The same for the value.
    let mut b = base.clone();
    b[24..28].fill(0);
    b[30..32].copy_from_slice(&4u16.to_le_bytes());
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
}

/// A locator of a header and no entries is a whole item (the table ends where the item does).
#[test]
fn an_item_that_is_only_a_header_is_a_locator_with_no_entries() {
    let b = item(&[]);
    assert_eq!(b.len(), 20);
    assert_eq!(ParentLocator::parse(&b).unwrap().entries(), []);
    // The same header claiming one entry is refused.
    let mut b = b;
    b[18] = 1;
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
}

#[test]
fn unknown_locator_type_refused() {
    let mut b = valid();
    b[0] ^= 1;
    assert!(matches!(
        err(ParentLocator::parse(&b)),
        Error::Unsupported(_)
    ));
}

#[test]
fn reserved_must_be_zero() {
    let mut b = valid();
    b[16] = 1;
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    let mut b = valid();
    b[17] = 1;
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
}

#[test]
fn bad_strings_are_refused() {
    // Odd length.
    let mut odd = utf16("parent_linkage");
    odd.push(0x41);
    let b = item_raw(TYPE_VHDX, &[(odd, utf16(LINK))]);
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    // Unpaired surrogate (a lone high surrogate).
    let b = item_raw(TYPE_VHDX, &[(utf16("k"), vec![0x00, 0xD8])]);
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    // Internal NUL and trailing NUL.
    let b = item_raw(TYPE_VHDX, &[(utf16("a\0b"), utf16("v"))]);
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    let b = item_raw(TYPE_VHDX, &[(utf16("k"), utf16("v\0"))]);
    assert!(matches!(err(ParentLocator::parse(&b)), Error::Invalid(_)));
    // A valid surrogate pair is decoded.
    let b = item_raw(TYPE_VHDX, &[(utf16("k"), utf16("a\u{1F600}"))]);
    assert_eq!(
        ParentLocator::parse(&b).unwrap().get("k"),
        Some("a\u{1F600}")
    );
}

// ---- vhdx.parent.vhdx-type ----

#[test]
fn candidates_are_offered_in_spec_order() {
    // The item lists the paths in the opposite order; the offer is relative, volume, absolute.
    let p = ParentLocator::parse(&valid()).unwrap().vhdx().unwrap();
    let got: Vec<_> = p.candidates().collect();
    assert_eq!(
        got,
        [
            Candidate {
                kind: PathKind::Relative,
                path: "..\\parent.vhdx"
            },
            Candidate {
                kind: PathKind::Volume,
                path: "\\\\?\\Volume{26A21BDA-A627-11D7-9931-806E6F6E6963}\\parent.vhdx"
            },
            Candidate {
                kind: PathKind::AbsoluteWin32,
                path: "\\\\?\\d:\\p\\parent.vhdx"
            },
        ]
    );
    // Absent entries are skipped, order kept.
    let b = item(&[
        ("parent_linkage", LINK),
        ("absolute_win32_path", "\\\\?\\x"),
        ("relative_path", "r"),
    ]);
    let p = ParentLocator::parse(&b).unwrap().vhdx().unwrap();
    let kinds: Vec<_> = p.candidates().map(|c| c.kind).collect();
    assert_eq!(kinds, [PathKind::Relative, PathKind::AbsoluteWin32]);
}

#[test]
fn no_path_entry_is_an_error() {
    let b = item(&[("parent_linkage", LINK)]);
    let l = ParentLocator::parse(&b).unwrap();
    assert!(matches!(l.vhdx(), Err(Error::Invalid(_))));
}

#[test]
fn parent_linkage_is_required_and_must_be_a_braced_guid() {
    let l = ParentLocator::parse(&item(&[("relative_path", "r")])).unwrap();
    assert!(matches!(l.vhdx(), Err(Error::Invalid(_))));
    for bad in [
        "83ed0ec3-24c8-49a6-a959-5e4bf1288bfb",
        "{83ed0ec3-24c8-49a6-a9595e4bf1288bfb}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfg}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bf}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfbb}",
        "(83ed0ec3-24c8-49a6-a959-5e4bf1288bfb)",
        "x83ed0ec3-24c8-49a6-a959-5e4bf1288bfb}",
        "{83ed0ec3x24c8-49a6-a959-5e4bf1288bfb}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfb]",
    ] {
        let l = ParentLocator::parse(&item(&[("parent_linkage", bad), ("relative_path", "r")]))
            .unwrap();
        assert!(matches!(l.vhdx(), Err(Error::Invalid(_))), "{bad}");
    }
    // A bad linkage2 is refused too, rather than skipped.
    let l = ParentLocator::parse(&item(&[
        ("parent_linkage", LINK),
        ("parent_linkage2", "zz"),
        ("relative_path", "r"),
    ]))
    .unwrap();
    assert!(matches!(l.vhdx(), Err(Error::Invalid(_))));
}

#[test]
fn linkage_text_parses_to_the_guid_printed_back() {
    let p = ParentLocator::parse(&valid()).unwrap().vhdx().unwrap();
    assert_eq!(p.linkage, guid_of_link());
    assert_eq!(
        p.linkage.to_string(),
        "83ED0EC3-24C8-49A6-A959-5E4BF1288BFB"
    );
    // Upper-case hex (the text's own example) is accepted and equal.
    let up = item(&[
        ("parent_linkage", "{83ED0EC3-24C8-49A6-A959-5E4BF1288BFB}"),
        ("relative_path", "r"),
    ]);
    assert_eq!(
        ParentLocator::parse(&up).unwrap().vhdx().unwrap().linkage,
        guid_of_link()
    );
}

// ---- vhdx.parent.linkage ----

#[test]
fn linkage_mismatch_refused() {
    let p = ParentLocator::parse(&valid()).unwrap().vhdx().unwrap();
    assert!(p.check_linkage(guid_of_link()).is_ok());
    assert!(matches!(
        p.check_linkage(Guid::ZERO),
        Err(Error::Invalid(_))
    ));
    // With no linkage2 present, a stranger GUID is refused as well.
    let mut other = *guid_of_link().as_bytes();
    other[15] ^= 0x80;
    assert!(p.check_linkage(Guid::from_bytes(other)).is_err());
}

#[test]
fn linkage2_accepted() {
    let b = item(&[
        ("parent_linkage", LINK),
        ("parent_linkage2", LINK2),
        ("relative_path", "r"),
    ]);
    let p = ParentLocator::parse(&b).unwrap().vhdx().unwrap();
    let second = Guid::from_fields(
        0x1111_1111,
        0x2222,
        0x3333,
        [0x44, 0x44, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55],
    );
    assert_eq!(p.linkage2, Some(second));
    assert!(p.check_linkage(second).is_ok());
    assert!(p.check_linkage(guid_of_link()).is_ok());
    assert!(p.check_linkage(Guid::ZERO).is_err());
}

#[test]
fn an_all_zero_linkage2_names_no_parent() {
    // Windows writes `parent_linkage2` as the zero GUID on every child. It is no second linkage, so
    // a parent whose DataWriteGuid is zero must not satisfy it.
    let b = item(&[
        ("parent_linkage", LINK),
        ("parent_linkage2", "{00000000-0000-0000-0000-000000000000}"),
        ("relative_path", "r"),
    ]);
    let p = ParentLocator::parse(&b).unwrap().vhdx().unwrap();
    assert_eq!(p.linkage2, Some(Guid::ZERO));
    assert!(p.check_linkage(guid_of_link()).is_ok());
    assert!(p.check_linkage(Guid::ZERO).is_err());
}

// ---- vhdx.parent.chain (guard) ----

fn id(n: u8) -> Guid {
    Guid::from_bytes([n; 16])
}

#[test]
fn self_referencing_chain_rejected() {
    let mut g = ChainGuard::new(8);
    g.enter(id(1)).unwrap();
    assert!(matches!(g.enter(id(1)), Err(Error::Corrupt(_))));
    assert_eq!(g.depth(), 1);
}

#[test]
fn depth_cap_enforced() {
    let mut g = ChainGuard::new(3);
    for n in 1..=3 {
        g.enter(id(n)).unwrap();
    }
    assert!(matches!(g.enter(id(4)), Err(Error::Limit(_))));
    assert_eq!(g.depth(), 3);
    // A cap of zero admits nothing.
    assert!(matches!(
        ChainGuard::new(0).enter(id(1)),
        Err(Error::Limit(_))
    ));
    // The default cap is generous but finite.
    let mut g = ChainGuard::default();
    for n in 0..vhdkit::parent::DEFAULT_MAX_DEPTH {
        let mut b = [0u8; 16];
        b[0] = u8::try_from(n).unwrap();
        g.enter(Guid::from_bytes(b)).unwrap();
    }
    assert!(g.enter(id(255)).is_err());
}

#[test]
fn cycle_through_two_files_rejected() {
    // child A -> parent B -> A again.
    let mut g = ChainGuard::new(8);
    g.enter(id(1)).unwrap();
    g.enter(id(2)).unwrap();
    assert!(matches!(g.enter(id(1)), Err(Error::Corrupt(_))));
    // A long cycle is still found well before the cap.
    let mut g = ChainGuard::new(100);
    for n in 1..=10 {
        g.enter(id(n)).unwrap();
    }
    assert!(g.enter(id(5)).is_err());
}

// Chain integration: an image opened with its parents through a caller-supplied opener. The images
// are hand-built by `tests/common/mod.rs` (docs/sources.md R1 to R6, R8, R12), not captured.

#[allow(
    clippy::cast_possible_truncation,
    clippy::unreadable_literal,
    clippy::doc_markdown,
    clippy::large_stack_arrays
)]
mod chain {
    use super::common::{self, ImageBuilder, MB, PathOpener, braced, locator};
    use vhdkit::disk::{Image, OpenOptions};
    use vhdkit::parent::PathKind::{AbsoluteWin32, Relative, Volume};
    use vhdkit::{Error, Guid};

    /// A 4 MB file with the given identities whose parent (if any) is the file named `parent` and
    /// whose recorded linkage is `linkage`.
    fn file(data_write: u8, disk_id: u8, parent: Option<(&str, Guid)>) -> Vec<u8> {
        let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
        if let Some((path, linkage)) = parent {
            b = b.differencing(locator(&[
                ("parent_linkage", &braced(linkage)),
                ("relative_path", path),
            ]));
        }
        b.data_write = common::guid(data_write);
        b.disk_id = common::guid(disk_id);
        b.file_write = b.disk_id;
        b.build()
    }

    fn open<'a>(
        child: &'a [u8],
        files: Vec<(&'static str, &'a [u8])>,
        options: &OpenOptions,
    ) -> Result<Image<&'a [u8]>, Error> {
        Image::open_chain(child, options, &mut PathOpener::new(files))
    }

    #[test]
    fn chain_linkage_mismatch_refused() {
        let root = file(0x20, 0x21, None);
        // The child records 0x99, the root's DataWriteGuid is 0x20.
        let child = file(0x10, 0x11, Some(("root.vhdx", common::guid(0x99))));
        let err = open(&child, vec![("root.vhdx", &root)], &OpenOptions::new())
            .err()
            .unwrap();
        assert_eq!(
            err,
            Error::Invalid("parent DataWriteGuid does not match the linkage")
        );
        let child = file(0x10, 0x11, Some(("root.vhdx", common::guid(0x20))));
        let image = open(&child, vec![("root.vhdx", &root)], &OpenOptions::new()).unwrap();
        assert!(image.parent().is_some());
    }

    #[test]
    fn chain_parent_not_found_is_an_error() {
        let child = file(0x10, 0x11, Some(("root.vhdx", common::guid(0x20))));
        let err = open(&child, vec![], &OpenOptions::new()).err().unwrap();
        assert_eq!(err, Error::Invalid("parent not found"));
    }

    #[test]
    fn chain_self_referencing_rejected() {
        // The child names itself: its linkage is its own DataWriteGuid and the opener hands the
        // same bytes back.
        let child = file(0x10, 0x11, Some(("me.vhdx", common::guid(0x10))));
        let err = open(&child, vec![("me.vhdx", &child)], &OpenOptions::new())
            .err()
            .unwrap();
        assert_eq!(err, Error::Corrupt("parent chain loop"));
    }

    #[test]
    fn chain_cycle_through_two_files_rejected() {
        let a = file(0x10, 0x11, Some(("b.vhdx", common::guid(0x20))));
        let b = file(0x20, 0x21, Some(("a.vhdx", common::guid(0x10))));
        let err = open(
            &a,
            vec![("a.vhdx", &a), ("b.vhdx", &b)],
            &OpenOptions::new(),
        )
        .err()
        .unwrap();
        assert_eq!(err, Error::Corrupt("parent chain loop"));
    }

    #[test]
    fn chain_depth_cap_enforced() {
        let root = file(0x30, 0x31, None);
        let mid = file(0x20, 0x21, Some(("root.vhdx", common::guid(0x30))));
        let top = file(0x10, 0x11, Some(("mid.vhdx", common::guid(0x20))));
        let files = || vec![("mid.vhdx", mid.as_slice()), ("root.vhdx", root.as_slice())];
        // Three files: a cap of 3 allows it, a cap of 2 does not.
        let image = open(&top, files(), &OpenOptions::new().with_max_chain_depth(3)).unwrap();
        let depth = std::iter::successors(Some(&image), |i| i.parent()).count();
        assert_eq!(depth, 3);
        let err = open(&top, files(), &OpenOptions::new().with_max_chain_depth(2))
            .err()
            .unwrap();
        assert_eq!(err, Error::Limit("parent chain depth"));
    }

    #[test]
    fn chain_candidates_reach_the_opener_in_spec_order() {
        let root = file(0x20, 0x21, None);
        let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
            ("absolute_win32_path", r"C:\abs.vhdx"),
            ("parent_linkage", &braced(common::guid(0x20))),
            ("volume_path", r"\\?\Volume{1}\vol.vhdx"),
            ("relative_path", "rel.vhdx"),
        ]));
        b.data_write = common::guid(0x10);
        let child = b.build();
        let mut opener = PathOpener::new(vec![("vol.vhdx", root.as_slice())]);
        // Only the relative path is looked up by name here; none matches, so the opener is asked once
        // with all three candidates in the order of 2.6.2.6.3.
        let err = Image::open_chain(child.as_slice(), &OpenOptions::new(), &mut opener)
            .err()
            .unwrap();
        assert_eq!(err, Error::Invalid("parent not found"));
        let kinds: Vec<_> = opener.asked[0].iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, [Relative, Volume, AbsoluteWin32]);
    }
}

/// Entries whose strings share the same bytes decode into far more than the item holds; the sum of
/// the string lengths is capped at the item length (a limit, not an allocation of that size).
#[test]
fn strings_sharing_bytes_are_capped_at_the_item_length() {
    let count = 3000usize;
    let table = 20 + 12 * count;
    let mut v = vec![0u8; table];
    v[..16].copy_from_slice(&TYPE_VHDX);
    v[18..20].copy_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    for i in 0..count {
        v.extend_from_slice(&(u16::try_from(i).unwrap() + 1).to_le_bytes());
    }
    let filler = v.len();
    v.extend(std::iter::repeat_n([0x61u8, 0], 32_767).flatten());
    for i in 0..count {
        let at = 20 + 12 * i;
        v[at..at + 4].copy_from_slice(&u32::try_from(table + 2 * i).unwrap().to_le_bytes());
        v[at + 4..at + 8].copy_from_slice(&u32::try_from(filler).unwrap().to_le_bytes());
        v[at + 8..at + 10].copy_from_slice(&2u16.to_le_bytes());
        v[at + 10..at + 12].copy_from_slice(&65_534u16.to_le_bytes());
    }
    assert!(matches!(ParentLocator::parse(&v), Err(Error::Limit(_))));
}

/// Tens of thousands of distinct one-character keys are legal within the item cap; the check for a
/// repeated key must not compare every key with every earlier one (quadratic work from a 16-bit
/// count). The bound is generous: the sorted check takes milliseconds, the pairwise one many seconds.
#[test]
fn many_distinct_keys_are_checked_in_near_linear_time() {
    let count = 50_000usize;
    let table = 20 + 12 * count;
    let mut v = vec![0u8; table];
    v[..16].copy_from_slice(&TYPE_VHDX);
    v[18..20].copy_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    let value = table;
    v.extend_from_slice(&[0x61, 0]);
    let keys = v.len();
    for i in 0..count {
        // Units 1 to 50,000: distinct, below the surrogates, no NUL.
        let unit = u16::try_from(i + 1).unwrap();
        v.extend_from_slice(&unit.to_le_bytes());
        let at = 20 + 12 * i;
        v[at..at + 4].copy_from_slice(&u32::try_from(keys + 2 * i).unwrap().to_le_bytes());
        v[at + 4..at + 8].copy_from_slice(&u32::try_from(value).unwrap().to_le_bytes());
        v[at + 8..at + 10].copy_from_slice(&2u16.to_le_bytes());
        v[at + 10..at + 12].copy_from_slice(&2u16.to_le_bytes());
    }
    let start = std::time::Instant::now();
    let parsed = ParentLocator::parse(&v);
    let took = start.elapsed();
    assert!(parsed.is_ok(), "{parsed:?}");
    assert!(took.as_secs_f64() < 2.0, "parse took {took:?}");
}
