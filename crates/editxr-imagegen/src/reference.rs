//! Markdown image reference and terminal-safe display (ADR-039 sections 3 and 6).
//!
//! The filesystem path and the Markdown destination stay separate: the
//! destination is always `./` plus a percent-encoded relative path.

use std::fmt;
use std::path::{Component, Path};

/// Why an image reference could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceError {
    /// The path was empty, or only `.` components.
    Empty,
    /// The path was absolute (a root or a prefix).
    Absolute,
    /// The path contains a forbidden `..` component.
    ParentDir,
    /// A path component was not valid UTF-8.
    NotUtf8,
}

impl fmt::Display for ReferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "image asset path is empty",
            Self::Absolute => "image asset path is absolute",
            Self::ParentDir => "image asset path contains ..",
            Self::NotUtf8 => "image asset path is not UTF-8",
        })
    }
}

impl std::error::Error for ReferenceError {}

/// Build `![alt](./path)` with escaped alt text and a percent-encoded destination.
///
/// Line breaks and the specified terminal/bidi controls in alt text become
/// spaces. Ampersands are escaped to keep character references literal.
/// Use [`display_safe`] for lossless control-escaped prompt previews.
///
/// # Errors
///
/// Returns [`ReferenceError`] when `asset_rel_path` is empty, absolute, not
/// UTF-8, or contains a `..` component.
pub fn image_reference(alt: &str, asset_rel_path: &Path) -> Result<String, ReferenceError> {
    let relative = normalize_relative(asset_rel_path)?;
    let mut out = String::from("![");
    push_escaped_alt(&mut out, alt);
    out.push_str("](./");
    push_percent_encoded(&mut out, &relative);
    out.push(')');
    Ok(out)
}

/// Encode ESC, other C0, DEL, C1, and the specified bidi controls as `\u{..}`.
///
/// Literal backslashes are encoded too, distinguishing escape-looking text
/// from encoded controls. This preserves distinct scalar strings, not visual
/// glyph distinctions in otherwise permitted text. LF, CR and TAB are escaped;
/// unlisted characters, including U+2028/U+2029, are preserved.
#[must_use]
pub fn display_safe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden_display_char(c) {
            push_unicode_escape(&mut out, c);
        } else {
            out.push(c);
        }
    }
    out
}

fn is_hidden_display_char(c: char) -> bool {
    let u = c as u32;
    c == '\\'
        || u <= 0x1F
        || u == 0x7F
        || (0x80..=0x9F).contains(&u)
        || (0x202A..=0x202E).contains(&u)
        || (0x2066..=0x2069).contains(&u)
        || matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}')
}

fn push_unicode_escape(out: &mut String, c: char) {
    out.push_str("\\u{");
    let hex = format!("{:x}", u32::from(c));
    out.push_str(&hex);
    out.push('}');
}

fn push_escaped_alt(out: &mut String, alt: &str) {
    let mut chars = alt.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push(' ');
            continue;
        }
        if matches!(
            c,
            '\n' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        ) {
            out.push(' ');
            continue;
        }
        if is_hidden_display_char(c) && c != '\\' {
            out.push(' ');
            continue;
        }
        if matches!(
            c,
            '\\' | '[' | ']' | '`' | '*' | '_' | '<' | '>' | '!' | '|' | '&'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
}

fn normalize_relative(path: &Path) -> Result<String, ReferenceError> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(if path.is_absolute() {
            ReferenceError::Absolute
        } else {
            ReferenceError::Empty
        });
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or(ReferenceError::NotUtf8)?;
                parts.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir => return Err(ReferenceError::ParentDir),
            Component::RootDir | Component::Prefix(_) => return Err(ReferenceError::Absolute),
        }
    }
    if parts.is_empty() {
        return Err(ReferenceError::Empty);
    }
    Ok(parts.join("/"))
}

fn push_percent_encoded(out: &mut String, relative: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in relative.bytes() {
        if byte == b'/' || is_unreserved(byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
}

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn dest_of(reference: &str) -> &str {
        let open = reference.rfind('(').expect("destination");
        let close = reference.rfind(')').expect("end");
        &reference[open + 1..close]
    }

    fn percent_decode(encoded: &str) -> String {
        let body = encoded.strip_prefix("./").unwrap_or(encoded);
        let bytes = body.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    // traceability: untraced - image reference builder is mapped by the #471 closeout slice
    #[test]
    fn image_reference_escapes_brackets_backslash_and_newlines_in_alt() {
        let cases = [
            ("a]b", "![a\\]b](./x.png)"),
            ("&", "![\\&](./x.png)"),
            ("a&amp;b", "![a\\&amp;b](./x.png)"),
            ("a&#x1b;b", "![a\\&#x1b;b](./x.png)"),
            ("a&#27;b", "![a\\&#27;b](./x.png)"),
            ("a&#x9b;b", "![a\\&#x9b;b](./x.png)"),
            ("a&#x202e;b", "![a\\&#x202e;b](./x.png)"),
            ("a&NewLine;b", "![a\\&NewLine;b](./x.png)"),
            (
                "a&#x1b;]52;c;x&#7;b&#x202E;",
                "![a\\&#x1b;\\]52;c;x\\&#7;b\\&#x202E;](./x.png)",
            ),
            ("a\x1bb", "![a b](./x.png)"),
            ("a\x07b", "![a b](./x.png)"),
            ("a\0b", "![a b](./x.png)"),
            ("a\tb", "![a b](./x.png)"),
            ("a\u{9b}b", "![a b](./x.png)"),
            ("a\u{202e}b", "![a b](./x.png)"),
            ("a\u{2066}b", "![a b](./x.png)"),
            ("a[b", "![a\\[b](./x.png)"),
            ("a\\b", "![a\\\\b](./x.png)"),
            ("a`b", "![a\\`b](./x.png)"),
            ("a*b_c", "![a\\*b\\_c](./x.png)"),
            ("a<b>c", "![a\\<b\\>c](./x.png)"),
            ("a!b|c", "![a\\!b\\|c](./x.png)"),
            ("line\nb", "![line b](./x.png)"),
            ("line\r\nb", "![line b](./x.png)"),
            ("line\rb", "![line b](./x.png)"),
            ("a\u{85}b\u{b}c\u{c}d", "![a b c d](./x.png)"),
            ("a\u{2028}b\u{2029}c", "![a b c](./x.png)"),
            ("", "![](./x.png)"),
            (
                "界e\u{301}👩\u{200d}💻",
                "![界e\u{301}👩\u{200d}💻](./x.png)",
            ),
            (
                "](![evil](https://example.test))",
                "![\\](\\!\\[evil\\](https://example.test))](./x.png)",
            ),
        ];
        for (alt, expected) in cases {
            let actual = image_reference(alt, Path::new("x.png")).unwrap();
            assert_eq!(actual, expected, "alt {alt:?}");
        }
        for code in (0..=0x1f)
            .chain(0x7f..=0x9f)
            .chain(0x202a..=0x202e)
            .chain(0x2066..=0x2069)
            .chain([0x200e, 0x200f, 0x061c])
        {
            let c = char::from_u32(code).unwrap();
            assert_eq!(
                image_reference(&format!("a{c}b"), Path::new("x.png")).unwrap(),
                "![a b](./x.png)",
                "U+{code:04X}"
            );
        }
    }

    // traceability: untraced - image reference builder is mapped by the #471 closeout slice
    #[test]
    fn image_reference_percent_encodes_unsafe_bytes_and_keeps_slash() {
        let cases = [
            ("my dir/a.png", "./my%20dir/a.png"),
            ("dir (1)/a.png", "./dir%20%281%29/a.png"),
            ("100%/a.png", "./100%25/a.png"),
            ("dir/a:b.png", "./dir/a%3Ab.png"),
            ("café/a.png", "./caf%C3%A9/a.png"),
            ("a\nb.png", "./a%0Ab.png"),
            ("AZaz09-._~/x.png", "./AZaz09-._~/x.png"),
            ("[x]#?&/a.png", "./%5Bx%5D%23%3F%26/a.png"),
            ("./dir//sub/./x.png", "./dir/sub/x.png"),
        ];
        for (path, expected_dest) in cases {
            let actual = image_reference("alt", Path::new(path)).unwrap();
            assert_eq!(actual, format!("![alt]({expected_dest})"), "path {path:?}");
        }
        #[cfg(windows)]
        assert_eq!(
            image_reference("a", Path::new(r"dir\sub\x.png")).unwrap(),
            "![a](./dir/sub/x.png)"
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                image_reference("a", Path::new("a:b/a.png")).unwrap(),
                "![a](./a%3Ab/a.png)"
            );
            assert_eq!(
                image_reference("a", Path::new("a\\b.png")).unwrap(),
                "![a](./a%5Cb.png)"
            );
            let non_utf8 = Path::new(std::ffi::OsStr::from_bytes(b"a\xff.png"));
            assert_eq!(image_reference("a", non_utf8), Err(ReferenceError::NotUtf8));
        }
    }

    // traceability: untraced - image reference builder is mapped by the #471 closeout slice
    #[test]
    fn image_reference_destination_round_trips_to_the_relative_path() {
        let paths = [
            "a/café",
            "a/ ",
            "é",
            "my dir/a.png",
            "dir (1)/a.png",
            "100%/a.png",
            "dir/a:b.png",
            "café/a.png",
            "a\nb.png",
            "AZaz09-._~/x.png",
            "[x]#?&/a.png",
            "界/e\u{301}/👩\u{200d}💻.png",
        ];
        for path in paths {
            let actual = image_reference("p", Path::new(path)).unwrap();
            assert!(dest_of(&actual).starts_with("./"));
            assert_eq!(percent_decode(dest_of(&actual)), path);
        }
    }

    // traceability: untraced - image reference builder is mapped by the #471 closeout slice
    #[test]
    fn image_reference_rejects_parent_absolute_and_empty_paths() {
        assert_eq!(
            image_reference("a", Path::new("")).unwrap_err(),
            ReferenceError::Empty
        );
        assert_eq!(
            image_reference("a", Path::new(".")).unwrap_err(),
            ReferenceError::Empty
        );
        assert_eq!(
            image_reference("a", Path::new("foo/../bar.png")).unwrap_err(),
            ReferenceError::ParentDir
        );
        #[cfg(windows)]
        for path in [r"\a.png", r"C:a.png", r"C:\a.png", r"\\srv\share\a.png"] {
            assert_eq!(
                image_reference("a", Path::new(path)),
                Err(ReferenceError::Absolute)
            );
        }
        let absolute = std::env::current_dir().unwrap().join("a.png");
        assert_eq!(
            image_reference("a", &absolute),
            Err(ReferenceError::Absolute)
        );
        for path in ["..", "../a.png", "foo/../bar.png", "a/../../b", "./.."] {
            assert_eq!(
                image_reference("a", Path::new(path)),
                Err(ReferenceError::ParentDir)
            );
        }
        for path in ["", ".", "./", "././"] {
            assert_eq!(
                image_reference("a", Path::new(path)),
                Err(ReferenceError::Empty)
            );
        }
        for path in ["x.png", "a/..hidden.png", ".hidden/x.png", "a/.../x.png"] {
            assert!(image_reference("a", Path::new(path)).is_ok(), "{path:?}");
        }
        assert_eq!(
            ReferenceError::Empty.to_string(),
            "image asset path is empty"
        );
        assert_eq!(
            ReferenceError::Absolute.to_string(),
            "image asset path is absolute"
        );
        assert_eq!(
            ReferenceError::ParentDir.to_string(),
            "image asset path contains .."
        );
        assert_eq!(
            ReferenceError::NotUtf8.to_string(),
            "image asset path is not UTF-8"
        );
    }

    // traceability: untraced - image reference builder is mapped by the #471 closeout slice
    #[test]
    fn display_safe_makes_osc52_c1_and_bidi_visible_and_distinct() {
        let osc = "pasted\u{1b}]52;c2VjcmV0\u{7}";
        let shown = display_safe(osc);
        assert!(!shown.contains('\u{1b}'), "{shown}");
        assert!(!shown.contains('\u{7}'), "{shown}");
        assert!(shown.contains("\\u{1b}"), "{shown}");
        assert!(shown.contains("\\u{7}"), "{shown}");
        assert!(shown.contains("52;c2VjcmV0"), "{shown}");

        let c1 = display_safe("x\u{9b}y");
        assert!(!c1.contains('\u{9b}'), "{c1}");
        assert!(c1.contains("\\u{9b}"), "{c1}");

        let bidi = display_safe("a\u{202e}b");
        assert!(!bidi.contains('\u{202e}'), "{bidi}");
        assert!(bidi.contains("\\u{202e}"), "{bidi}");

        assert_ne!(display_safe("\u{1b}"), display_safe("\\u{1b}"));
        assert_ne!(display_safe("\u{9b}"), display_safe("\u{9c}"));
        assert_eq!(display_safe("plain"), "plain");
        assert_eq!(display_safe(""), "");
        assert_eq!(
            display_safe("界e\u{301}👩\u{200d}💻"),
            "界e\u{301}👩\u{200d}💻"
        );
        let forbidden = (0..=0x1f)
            .chain(0x7f..=0x9f)
            .chain(0x202a..=0x202e)
            .chain(0x2066..=0x2069)
            .chain([0x200e, 0x200f, 0x061c, 0x5c]);
        let mut distinct = std::collections::HashSet::new();
        for code in forbidden {
            let c = char::from_u32(code).unwrap();
            let expected = format!("\\u{{{code:x}}}");
            let actual = display_safe(&c.to_string());
            assert_eq!(actual, expected, "U+{code:04X}");
            assert!(distinct.insert(actual.clone()));
            assert_ne!(
                actual,
                display_safe(&expected),
                "literal escape must stay distinct"
            );
        }
        for c in [
            ' ',
            '~',
            '\u{a0}',
            '\u{2028}',
            '\u{2029}',
            '\u{202f}',
            '\u{2065}',
            '\u{206a}',
            '\u{061b}',
            '\u{061d}',
            '\u{200b}',
            '\u{feff}',
            '\u{ad}',
            '\u{e0001}',
        ] {
            assert_eq!(display_safe(&c.to_string()), c.to_string());
        }
        assert_eq!(display_safe("\x1b[31m"), "\\u{1b}[31m");
        assert_eq!(
            display_safe("\u{9d}52;c;secret\u{9c}"),
            "\\u{9d}52;c;secret\\u{9c}"
        );
    }
}
