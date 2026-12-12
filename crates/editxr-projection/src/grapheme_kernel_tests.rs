//! Oracle and seam tests for the bounded grapheme search candidate.

use editxr_document::DocumentRope;
use unicode_segmentation::UnicodeSegmentation;

use crate::grapheme_kernel::{Answer, GraphemeSearch, KernelError, Query, Step};

fn document(text: &str) -> DocumentRope {
    DocumentRope::from_bytes(text.as_bytes()).expect("valid UTF-8 fixture")
}

fn drive(source: &DocumentRope, offset: usize, query: Query, window: usize) -> (Answer, usize) {
    let mut search =
        GraphemeSearch::with_window_bytes(source, offset, query, window).expect("valid query");
    let mut pending = 0;
    for _ in 0..200_000 {
        match search.step().expect("cursor/source contract") {
            Step::Pending => pending += 1,
            Step::Ready(answer) => return (answer, pending),
        }
    }
    panic!("search failed to make bounded progress");
}

fn oracle_boundaries(text: &str) -> Vec<usize> {
    // Flat-string segmentation is test-only. Production never flattens source.
    let mut boundaries = vec![0];
    for (offset, _) in text.grapheme_indices(true) {
        if offset != 0 {
            boundaries.push(offset);
        }
    }
    if boundaries.last().copied() != Some(text.len()) {
        boundaries.push(text.len());
    }
    boundaries
}

fn assert_matches_oracle(text: &str, window: usize) {
    let source = document(text);
    let boundaries = oracle_boundaries(text);
    let mut offsets: Vec<usize> = text.char_indices().map(|(offset, _)| offset).collect();
    offsets.push(text.len());
    offsets.sort_unstable();
    offsets.dedup();
    for offset in offsets {
        let next = boundaries
            .iter()
            .copied()
            .find(|boundary| *boundary > offset);
        let previous = boundaries
            .iter()
            .copied()
            .rev()
            .find(|boundary| *boundary < offset);
        assert_eq!(
            drive(&source, offset, Query::Next, window).0,
            Answer::Next(next),
            "next at {offset} in {text:?}"
        );
        assert_eq!(
            drive(&source, offset, Query::Previous, window).0,
            Answer::Previous(previous),
            "previous at {offset} in {text:?}"
        );
        assert_eq!(
            drive(&source, offset, Query::IsBoundary, window).0,
            Answer::IsBoundary(boundaries.contains(&offset)),
            "is_boundary at {offset} in {text:?}"
        );
    }
}

#[test]
fn flat_oracle_combining_ri_zwj_crlf_and_empty() {
    for text in [
        "",
        "a",
        "e\u{301}",
        "\u{301}",
        "a\u{301}b",
        "👩\u{200d}🔬",
        "👨\u{200d}👩\u{200d}👧\u{200d}👦",
        "🇺🇸🇬🇧",
        "\r\n",
        "a\r\nb",
    ] {
        assert_matches_oracle(text, 7);
    }
}

#[test]
fn artificial_two_window_split_inside_one_egc() {
    let text = "👩\u{200d}🔬";
    let source = document(text);
    // The 7-byte first window is "👩" plus ZWJ. The second is "🔬".
    // Both windows are valid UTF-8, and their seam is inside one EGC.
    assert_eq!(text.len(), 11);
    assert!(!oracle_boundaries(text).contains(&7));
    let (next, pending) = drive(&source, 0, Query::Next, 7);
    assert_eq!(next, Answer::Next(Some(11)));
    assert!(pending >= 3, "must resume across the artificial seam");
    assert_eq!(
        drive(&source, 11, Query::Previous, 7).0,
        Answer::Previous(Some(0))
    );
    assert_eq!(
        drive(&source, 7, Query::IsBoundary, 7).0,
        Answer::IsBoundary(false)
    );
}

#[test]
fn actual_document_chunk_seam_inside_combining_cluster() {
    let text = format!("{}e{}z", "a".repeat(4090), "\u{301}".repeat(6000));
    let source = document(&text);
    let cluster_start = 4090;
    let cluster_end = text.len() - 1;
    let mut offset = 0;
    let mut seam = None;
    for chunk in source
        .byte_chunks(0..source.len_bytes())
        .expect("valid range")
    {
        offset += chunk.len();
        if offset > cluster_start && offset < cluster_end {
            seam = Some(offset);
            break;
        }
    }
    let seam = seam.expect("fixture must discover a real Ropey chunk seam inside EGC");
    assert!(!oracle_boundaries(&text).contains(&seam));
    assert_eq!(
        drive(&source, seam, Query::IsBoundary, 4096).0,
        Answer::IsBoundary(false)
    );
    assert_eq!(
        drive(&source, cluster_start, Query::Next, 4096).0,
        Answer::Next(Some(cluster_end))
    );
    assert_eq!(
        drive(&source, cluster_end, Query::Previous, 4096).0,
        Answer::Previous(Some(cluster_start))
    );
}

#[test]
fn long_cluster_continues_without_total_cutoff() {
    let text = format!("a{}b", "\u{301}".repeat(40_000));
    let source = document(&text);
    let cluster_end = text.len() - 1;
    let (answer, pending) = drive(&source, 0, Query::Next, 4096);
    assert_eq!(answer, Answer::Next(Some(cluster_end)));
    assert!(pending > 20, "long EGC must span many bounded steps");
    assert_eq!(
        drive(&source, cluster_end, Query::Previous, 4096).0,
        Answer::Previous(Some(0))
    );
}

#[test]
fn long_regional_indicator_context_uses_requested_endpoints() {
    let text = "🇺".repeat(5_000);
    let source = document(&text);
    let offset = 4 * 4_999;
    let expected = oracle_boundaries(&text).contains(&offset);
    let (answer, pending) = drive(&source, offset, Query::IsBoundary, 64);
    assert_eq!(answer, Answer::IsBoundary(expected));
    assert!(pending > 2, "RI parity must request earlier context");
}

#[test]
fn bom_free_offsets_empty_source_and_invalid_scalar_positions() {
    let empty = document("");
    assert_eq!(drive(&empty, 0, Query::Next, 7).0, Answer::Next(None));
    assert_eq!(
        drive(&empty, 0, Query::Previous, 7).0,
        Answer::Previous(None)
    );
    assert_eq!(
        drive(&empty, 0, Query::IsBoundary, 7).0,
        Answer::IsBoundary(true)
    );

    let source = document("é");
    for query in [Query::Next, Query::Previous, Query::IsBoundary] {
        assert!(matches!(
            GraphemeSearch::new(&source, 1, query),
            Err(KernelError::NotScalarBoundary { offset: 1 })
        ));
    }
    assert!(matches!(
        GraphemeSearch::new(&source, 3, Query::Next),
        Err(KernelError::OutOfBounds {
            offset: 3,
            len_bytes: 2
        })
    ));
    assert!(matches!(
        GraphemeSearch::with_window_bytes(&source, 0, Query::Next, 3),
        Err(KernelError::InvalidWindowBudget { requested: 3 })
    ));

    let bom = DocumentRope::from_bytes(b"\xef\xbb\xbfe\xcc\x81").expect("UTF-8 BOM fixture");
    assert_eq!(bom.len_bytes(), 3);
    assert_eq!(drive(&bom, 0, Query::Next, 7).0, Answer::Next(Some(3)));
}
