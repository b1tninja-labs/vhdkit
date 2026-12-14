//! JSON text written by hand. Every character that a terminal or a line splitter might act on is
//! escaped, so a string taken from an image cannot move a cursor, reorder text or break a line.

use std::fmt::Write as _;

use crate::Failure;

/// Characters written as `\u` escapes besides `"` and `\`: C0 and C1 controls, DEL, line and
/// paragraph separators, and the invisible format characters (bidirectional controls, zero-width
/// characters, byte order mark, tags).
fn needs_escape(c: char) -> bool {
    matches!(
        u32::from(c),
        0..=0x1F
            | 0x7F..=0x9F
            | 0xAD
            | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0xE0000..=0xE007F
    )
}

/// Escape a string as a JSON string literal.
pub fn string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if needs_escape(c) => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The error line.
pub fn failure(f: &Failure) -> String {
    let mut o = String::from("{\"ok\":false,\"error\":{\"kind\":\"");
    o.push_str(f.kind);
    o.push_str("\",\"message\":");
    string(&mut o, &f.message);
    o.push_str("}}");
    o
}
