//! Public blame formatter boundary: r1075-667 BPS-01..04, no Git or UI fixture.
use editxr_core::git::blame::{BlameTooltip, BLAME_FIELD_CHARS};

fn tooltip(hash: &str, author: &str, summary: &str) -> BlameTooltip {
    BlameTooltip {
        line_number: 17,
        commit_hash: hash.to_owned(),
        author: author.to_owned(),
        author_mail: Some("unchanged@example.invalid".to_owned()),
        timestamp: 123_456,
        summary: summary.to_owned(),
    }
}

// traceability: untraced - #667 BPS-01 public UTF-8 preview boundary, slice-only safety regression
#[test]
fn bps_01_utf8_hash_boundary_does_not_panic() {
    // Mutant M1: restore byte-indexed hash[..8].
    for (hash, expected_hash) in [
        ("aaaaaaa界more", "aaaaaaa界"),
        ("aaaaaaa🦀more", "aaaaaaa🦀"),
        ("aaaaaaa\u{301}more", "aaaaaaa\u{301}"),
        ("🙂🙂🙂", "🙂🙂🙂"),
        ("界界界", "界界界"),
        ("", ""),
        ("界", "界"),
    ] {
        let value = tooltip(hash, "José", "résumé");
        let before = value.clone();
        assert_eq!(
            value.formatted_preview(),
            format!("[{expected_hash}] José: résumé"),
            "hash={hash:?}"
        );
        assert_eq!(value, before);
    }
}

// traceability: untraced - #667 BPS-02 existing sanitizer's complete control/bidi classes at public boundary
#[test]
fn bps_02_public_fields_remove_controls() {
    // Mutant M2: format raw author/summary (or raw hash) instead of sanitizing.
    let controls = (0..=0x1f)
        .chain(0x7f..=0x9f)
        .chain(0x202a..=0x202e)
        .chain(0x2066..=0x2069);
    for codepoint in controls {
        let control = char::from_u32(codepoint).unwrap();
        let value = tooltip(
            &format!(" \ta{control}b \n"),
            &format!(" \tA{control}Z \n"),
            &format!(" \nS{control}T \t"),
        );
        let before = value.clone();
        let actual = value.formatted_preview();
        assert_eq!(actual, "[a?b] A?Z: S?T", "U+{codepoint:04X}");
        assert!(!actual.contains(control), "raw U+{codepoint:04X}");
        assert_eq!(value, before);
    }
}

// traceability: untraced - #667 BPS-03 public field scalar caps and eight-scalar hash bound
#[test]
fn bps_03_field_caps_and_unicode_scalar_hash_bound() {
    // Mutants M3a/M3b: bypass field caps or omit the hash abbreviation.
    let hash = format!("{}unbounded-tail", "h".repeat(65_536));
    for length in [
        BLAME_FIELD_CHARS - 1,
        BLAME_FIELD_CHARS,
        BLAME_FIELD_CHARS + 1,
        BLAME_FIELD_CHARS * 8,
    ] {
        let value = tooltip(&hash, &"界".repeat(length), &"🙂".repeat(length));
        let before = value.clone();
        let kept = length.min(BLAME_FIELD_CHARS);
        let actual = value.formatted_preview();
        assert_eq!(
            actual,
            format!("[hhhhhhhh] {}: {}", "界".repeat(kept), "🙂".repeat(kept)),
            "length={length}"
        );
        assert_eq!(actual.chars().count(), 8 + 5 + kept * 2);
        assert!(!actual.contains("unbounded-tail"));
        assert_eq!(value, before);
    }
}

// traceability: untraced - #667 BPS-04 ordinary read-only formatting compatibility, no new feature claim
#[test]
fn bps_04_ascii_compatibility_and_no_mutation() {
    // Mutant M4: change the established preview separators.
    for (hash, author, summary, expected) in [
        (
            "0123456789abcdef0123456789abcdef01234567",
            "Jane Doe",
            "fix parser",
            "[01234567] Jane Doe: fix parser",
        ),
        (
            "01234567",
            "Jane Doe",
            "fix parser",
            "[01234567] Jane Doe: fix parser",
        ),
        (
            "abc",
            "Jane Doe",
            "fix parser",
            "[abc] Jane Doe: fix parser",
        ),
        ("", "", "", "[] : "),
        ("ab", "李", "déjà vu", "[ab] 李: déjà vu"),
    ] {
        let value = tooltip(hash, author, summary);
        let before = value.clone();
        assert_eq!(value.formatted_preview(), expected);
        assert_eq!(value, before);
    }
}
