//! File names as text, without losing any. A Unix name is bytes and a Windows
//! one is UTF-16, and neither has to be valid Unicode. A valid name is stored
//! as it is. Any other starts with U+FFFD and has the bad units (and every
//! backslash) escaped, so two different names never become the same text and
//! the stored name still leads back to the file.

use std::ffi::{OsStr, OsString};

const MARK: char = '\u{FFFD}';

/// A name as the index stores it.
pub fn to_text(name: &OsStr) -> String {
    match name.to_str() {
        Some(s) => s.to_string(),
        None => escape(name),
    }
}

/// The name [`to_text`] was given.
pub fn from_text(text: &str) -> OsString {
    text.strip_prefix(MARK)
        .and_then(unescape)
        .unwrap_or_else(|| OsString::from(text))
}

#[cfg(unix)]
fn escape(name: &OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from(MARK);
    for chunk in name.as_bytes().utf8_chunks() {
        out.push_str(&chunk.valid().replace('\\', "\\\\"));
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out
}

#[cfg(windows)]
fn escape(name: &OsStr) -> String {
    use std::os::windows::ffi::OsStrExt;
    let mut out = String::from(MARK);
    for unit in char::decode_utf16(name.encode_wide()) {
        match unit {
            Ok('\\') => out.push_str("\\\\"),
            Ok(c) => out.push(c),
            Err(e) => out.push_str(&format!("\\x{:04x}", e.unpaired_surrogate())),
        }
    }
    out
}

// `None` for text that only looks escaped: then it is an ordinary name.
fn unescape(text: &str) -> Option<OsString> {
    let digits = if cfg!(windows) { 4 } else { 2 };
    let mut units: Vec<Unit> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('\\') {
        units.push(Unit::Text(rest[..i].to_string()));
        let after = &rest[i + 1..];
        if let Some(tail) = after.strip_prefix('\\') {
            units.push(Unit::Text("\\".into()));
            rest = tail;
        } else {
            let hex = after.strip_prefix('x')?.get(..digits)?;
            units.push(Unit::Raw(u16::from_str_radix(hex, 16).ok()?));
            rest = &after[1 + digits..];
        }
    }
    units.push(Unit::Text(rest.to_string()));
    // `escape` only runs on a name with a bad unit in it, so text without one was never escaped.
    let escaped = units.iter().any(|u| matches!(u, Unit::Raw(_)));
    escaped.then(|| join(units))
}

enum Unit {
    Text(String),
    Raw(u16),
}

#[cfg(unix)]
fn join(units: Vec<Unit>) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    let mut out = Vec::new();
    for u in units {
        match u {
            Unit::Text(t) => out.extend(t.into_bytes()),
            Unit::Raw(b) => out.push(b as u8),
        }
    }
    OsString::from_vec(out)
}

#[cfg(windows)]
fn join(units: Vec<Unit>) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    let mut out: Vec<u16> = Vec::new();
    for u in units {
        match u {
            Unit::Text(t) => out.extend(t.encode_utf16()),
            Unit::Raw(w) => out.push(w),
        }
    }
    OsString::from_wide(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn odd(last: u8) -> OsString {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![b'a', b'\\', 0xFF, b'x', last])
    }

    #[cfg(windows)]
    fn odd(last: u8) -> OsString {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[97, 92, 0xD800, 120, 0xDC00 + last as u16])
    }

    #[test]
    fn two_names_that_differ_only_in_bad_units_stay_apart_and_lead_back() {
        let (a, b) = (odd(0xFE), odd(0xFD));
        assert_eq!(a.to_string_lossy(), b.to_string_lossy());
        assert_ne!(to_text(&a), to_text(&b));
        assert_eq!(from_text(&to_text(&a)), a);
        assert_eq!(from_text(&to_text(&b)), b);
    }

    #[test]
    fn ordinary_names_are_stored_as_they_are() {
        for name in [
            "a.txt",
            "50% \\x41",
            "\u{e9}t\u{e9}",
            "\u{FFFD}",
            "\u{FFFD}\\q",
        ] {
            assert_eq!(to_text(OsStr::new(name)), name);
            assert_eq!(from_text(name), OsStr::new(name));
        }
    }
}
