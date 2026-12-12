//! ADR034 read boundary. F-043-UBI-01: canonical BOM-free bytes and fidelity;
//! F-043-UNW-01: failed reads/edits preserve the valid document. INV-001/004/007.
//! These tests cover the read component, not complete feature acceptance.

use super::*;
use proptest::prelude::*;

fn assert_range(source: &DocumentRope, oracle: &[u8], range: Range<usize>) {
    let mut cursor = range.start;
    let mut chunks = source.byte_chunks(range.clone()).unwrap();
    while let Some(bytes) = chunks.next() {
        assert_ne!(bytes, [] as [u8; 0], "nonempty progress before range end");
        assert!(bytes.len() <= range.end - cursor, "range end truncation");
        assert_eq!(bytes, &oracle[cursor..cursor + bytes.len()]);
        let (storage, start, _, _) = source.rope.chunk_at_byte(cursor);
        assert_eq!(
            bytes.as_ptr(),
            storage.as_bytes()[cursor - start..].as_ptr()
        );
        cursor += bytes.len();
        let (lower, upper) = chunks.size_hint();
        let remaining_items = source.byte_chunks(cursor..range.end).unwrap().count();
        assert!(lower <= remaining_items, "size_hint lower bound");
        if let Some(upper) = upper {
            assert!(upper >= remaining_items, "size_hint upper bound");
        }
    }
    assert_eq!(cursor, range.end, "exact coverage");
    assert_eq!(chunks.next(), None, "fused after exhaustion");
}

#[test]
fn borrowed_reads_accept_every_utf8_interior_and_repeated_offset() {
    let text = "aé中😀e\u{301}\r\n".repeat(500);
    let source = DocumentRope::from_bytes(text.as_bytes()).unwrap();
    assert!(
        source.rope.chunks().count() > 2,
        "actual multichunk fixture"
    );
    for offset in (0..text.len()).rev().chain(0..text.len()) {
        let bytes = source.bytes_at(offset).unwrap();
        assert_ne!(bytes, [] as [u8; 0]);
        assert_eq!(bytes, &text.as_bytes()[offset..offset + bytes.len()]);
        let (storage, start, _, _) = source.rope.chunk_at_byte(offset);
        assert_eq!(
            bytes.as_ptr(),
            storage.as_bytes()[offset - start..].as_ptr()
        );
    }
}

#[test]
fn borrowed_ranges_cover_interiors_and_actual_storage_boundaries_exactly() {
    let text = "é中😀\r\ne\u{301}".repeat(500);
    let source = DocumentRope::from_bytes(text.as_bytes()).unwrap();
    // Exhaust all endpoint combinations in a UTF-8/CRLF sample.
    for start in 0..=24 {
        for end in start..=24 {
            assert_range(&source, text.as_bytes(), start..end);
        }
    }
    let mut boundary = 0;
    let mut tested = 0;
    for chunk in source.rope.chunks() {
        boundary += chunk.len();
        if boundary < text.len() {
            assert_range(&source, text.as_bytes(), boundary - 3..boundary + 3);
            assert_range(&source, text.as_bytes(), boundary..boundary + 1);
            assert_range(&source, text.as_bytes(), boundary - 1..boundary);
            assert_range(&source, text.as_bytes(), boundary..text.len());
            assert_range(&source, text.as_bytes(), 1..boundary + 1);
            tested += 1;
        }
    }
    assert!(tested > 2);
    assert_range(&source, text.as_bytes(), 0..text.len());
    assert_range(&source, text.as_bytes(), 1..text.len() - 1);
}

#[test]
fn borrowed_eof_empty_ranges_and_bounds_are_distinct() {
    for text in ["", "é\r\n"] {
        let source = DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let len = text.len();
        assert_eq!(source.bytes_at(len).unwrap(), b"");
        for offset in [len + 1, usize::MAX] {
            assert_eq!(
                source.bytes_at(offset),
                Err(SourceOffsetError {
                    offset,
                    len_bytes: len
                })
            );
        }
        for position in 0..=len {
            assert_range(&source, text.as_bytes(), position..position);
        }
        for (start, end) in [
            (1, 0),
            (0, len + 1),
            (len + 1, len + 1),
            (usize::MAX, 0),
            (0, usize::MAX),
            (usize::MAX, usize::MAX),
        ] {
            assert_eq!(
                source.byte_chunks(start..end).unwrap_err(),
                SourceRangeError {
                    start,
                    end,
                    len_bytes: len
                }
            );
        }
        assert_eq!(source.to_bytes(), text.as_bytes());
    }
}

#[test]
fn borrowed_bytes_exclude_only_the_file_bom_and_preserve_crlf() {
    for text in ["", "é\r\n中\n\u{feff}z\r"] {
        for bom in [false, true] {
            let file: Vec<u8> = if bom { UTF8_BOM.as_slice() } else { &[] }
                .iter()
                .chain(text.as_bytes())
                .copied()
                .collect();
            let source = DocumentRope::from_bytes(&file).unwrap();
            assert_eq!(source.len_bytes(), text.len());
            assert_range(&source, text.as_bytes(), 0..text.len());
            assert_eq!(source.to_bytes(), file, "read never changes serialization");
        }
    }
}

#[test]
fn borrowed_interior_reads_do_not_relax_mutation_validation() {
    let mut source = DocumentRope::from_bytes("é中😀\r\n".as_bytes()).unwrap();
    let original = source.to_bytes();
    assert_ne!(source.bytes_at(1).unwrap(), [] as [u8; 0]);
    assert_range(&source, &original, 1..4);
    assert!(source.insert(1, "x").is_err());
    assert!(source.remove(1..4).is_err());
    assert!(source.replace(1..4, "x").is_err());
    assert_eq!(source.to_bytes(), original);
    source.replace(0..2, "a").unwrap();
    assert_range(&source, "a中😀\r\n".as_bytes(), 0..source.len_bytes());
}

#[test]
fn borrowed_chunks_can_be_retained_while_iterator_advances() {
    let text = "é中".repeat(2000);
    let source = DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let mut chunks = source.byte_chunks(1..text.len() - 1).unwrap();
    let first = chunks.next().unwrap();
    let second = chunks.next().unwrap();
    let rest: usize = chunks.map(<[u8]>::len).sum();
    assert_eq!(first, &text.as_bytes()[1..=first.len()]);
    assert_eq!(
        second,
        &text.as_bytes()[1 + first.len()..1 + first.len() + second.len()]
    );
    assert_eq!(first.len() + second.len() + rest, text.len() - 2);
}

#[test]
fn borrowed_diagnostics_are_bounded_and_do_not_print_source() {
    let source = DocumentRope::from_bytes(b"secret source").unwrap();
    let diagnostic = format!("{:?}", source.byte_chunks(0..5).unwrap());
    assert!(!diagnostic.contains("secret"));
    assert!(diagnostic.len() < 100);
    assert!(source.bytes_at(usize::MAX).unwrap_err().to_string().len() < 100);
    assert!(
        source
            .byte_chunks(0..usize::MAX)
            .unwrap_err()
            .to_string()
            .len()
            < 150
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]
    #[test]
    fn prop_borrowed_ranges_match_canonical_bytes(
        parts in prop::collection::vec(prop_oneof![Just("a"), Just("é"), Just("中"), Just("😀"), Just("e\u{301}"), Just("\r\n"), Just("\n")], 0..1200),
        a in any::<usize>(), b in any::<usize>()
    ) {
        let text = parts.concat();
        let source = DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let a = a % (text.len() + 1);
        let b = b % (text.len() + 1);
        assert_range(&source, text.as_bytes(), a.min(b)..a.max(b));
    }
}
