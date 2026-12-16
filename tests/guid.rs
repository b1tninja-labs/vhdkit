//! GUID text and byte forms (vhdx.guid). The textual forms are copied from MS-VHDX 2.2.3.2, 2.6.2 and
//! 2.6.2.6.3; the byte order is the MS-DTYP 2.3.4.2 packet representation, which MS-VHDX does not
//! state, so the byte expectations below are hand-derived from that rule and **not** checked against
//! a real image (see docs/sources.md).

use vhdkit::Guid;

#[test]
fn spec_constants_print_as_the_spec_text() {
    let table = [
        (Guid::REGION_BAT, "2DC27766-F623-4200-9D64-115E9BFD4A08"),
        (
            Guid::REGION_METADATA,
            "8B7CA206-4790-4B9A-B8FE-575F050F886E",
        ),
        (
            Guid::ITEM_FILE_PARAMETERS,
            "CAA16737-FA36-4D43-B3B6-33F0AA44E76B",
        ),
        (
            Guid::ITEM_VIRTUAL_DISK_SIZE,
            "2FA54224-CD1B-4876-B211-5DBED83BF4B8",
        ),
        (
            Guid::ITEM_VIRTUAL_DISK_ID,
            "BECA12AB-B2E6-4523-93EF-C309E000C746",
        ),
        (
            Guid::ITEM_LOGICAL_SECTOR_SIZE,
            "8141BF1D-A96F-4709-BA47-F233A8FAAB5F",
        ),
        (
            Guid::ITEM_PHYSICAL_SECTOR_SIZE,
            "CDA348C7-445D-4471-9CC9-E9885251C556",
        ),
        (
            Guid::ITEM_PARENT_LOCATOR,
            "A8D35F2D-B30B-454D-ABF7-D3D84834AB0C",
        ),
        (
            Guid::LOCATOR_TYPE_VHDX,
            "B04AEFB7-D19E-4A81-B789-25B8E9445913",
        ),
    ];
    for (guid, text) in table {
        assert_eq!(guid.to_string(), text);
    }
}

#[test]
fn first_three_fields_are_little_endian_in_the_file() {
    // Data1 = 2DC27766, Data2 = F623, Data3 = 4200, Data4 = 9D64115E9BFD4A08.
    assert_eq!(
        Guid::REGION_BAT.as_bytes(),
        &[
            0x66, 0x77, 0xC2, 0x2D, 0x23, 0xF6, 0x00, 0x42, 0x9D, 0x64, 0x11, 0x5E, 0x9B, 0xFD,
            0x4A, 0x08
        ]
    );
}

#[test]
fn zero_guid_is_zero() {
    assert!(Guid::ZERO.is_zero());
    assert!(Guid::from_bytes([0; 16]).is_zero());
    assert!(!Guid::REGION_BAT.is_zero());
    // A GUID is zero only when every one of its 16 bytes is: a non-zero byte anywhere counts.
    for at in 0..16 {
        let mut bytes = [0u8; 16];
        bytes[at] = 1;
        assert!(!Guid::from_bytes(bytes).is_zero(), "byte {at}");
    }
}

#[test]
fn from_str_round_trips_and_matches_fields() {
    let text = "2DC27766-F623-4200-9D64-115E9BFD4A08";
    let g: Guid = text.parse().unwrap();
    assert_eq!(g, Guid::REGION_BAT);
    assert_eq!(g.to_string(), text);
    assert_eq!(
        format!("{{{}}}", text.to_lowercase()).parse::<Guid>(),
        Ok(g)
    );
    assert_eq!(text.to_lowercase().parse::<Guid>(), Ok(g));
    for bad in [
        "",
        "{2DC27766-F623-4200-9D64-115E9BFD4A08",
        "2DC27766F6234200-9D64-115E9BFD4A08",
        "2DC27766-F623-4200-9D64-115E9BFD4A0G",
        "{{2DC27766-F623-4200-9D64-115E9BFD4A08}}",
    ] {
        assert!(bad.parse::<Guid>().is_err(), "{bad}");
    }
}

#[test]
fn byte_conversions_and_order() {
    let bytes: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let g = Guid::from(bytes);
    assert_eq!(g, Guid::from_bytes(bytes));
    assert_eq!(<[u8; 16]>::from(g), bytes);
    assert!(Guid::ZERO < g);
    assert!(g < Guid::from_bytes([0xFF; 16]));
}
