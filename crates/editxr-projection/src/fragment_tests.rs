use std::cell::RefCell;
use std::ops::Range;

use editxr_document::{BufferRevision, DocumentRope};

use crate::fragment::*;
use crate::reflow::{ChromePolicy, ReflowLayout};

pub(crate) fn request(source: Range<usize>) -> (FragmentRequest, FragmentContext) {
    let identity = FragmentIdentity {
        document: 7,
        revision: BufferRevision::INITIAL,
    };
    let context = FragmentContext {
        identity,
        source: source.clone(),
        first_source_line: 0,
    };
    let request = FragmentRequest {
        identity,
        source,
        rows: 0..1,
        columns: 0..32,
        limits: FragmentLimits::default(),
    };
    (request, context)
}

struct RecordingSource {
    rope: DocumentRope,
    permitted: Range<usize>,
    reads: RefCell<Vec<Range<usize>>>,
}

impl FragmentSource for RecordingSource {
    fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }
    fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }
    fn byte_of_row(&self, row: usize) -> usize {
        self.rope.byte_of_row(row)
    }
    fn copy_window(&self, range: Range<usize>) -> Result<String, FragmentError> {
        assert_eq!(range, self.permitted, "unrequested prefix/suffix read");
        self.reads.borrow_mut().push(range.clone());
        self.rope
            .slice_to_string(range)
            .map_err(|_| FragmentError::InvalidWindow)
    }
}

// traceability: untraced - BPF-02/BPF-05 recording source rejects hidden whole scans (EX-386).
// mutant: copy the entire document in FragmentInput::read.
#[test]
fn r1250_fixed_window_reads_and_retained_capacity_ignore_suffix_growth() {
    let heading = "# Héllo 中\n";
    let mut observations = Vec::new();
    for suffix in [1, 8192] {
        let source = RecordingSource {
            rope: DocumentRope::from_bytes(
                format!("{heading}{}", "suffix\n".repeat(suffix)).as_bytes(),
            )
            .unwrap(),
            permitted: 0..heading.len(),
            reads: RefCell::default(),
        };
        let (request, context) = request(0..heading.len());
        let result = ReflowLayout::compute_fragment(
            &source,
            &request,
            Some(&context),
            32,
            &ChromePolicy::default(),
            &[],
        )
        .unwrap();
        assert_eq!(source.reads.borrow().len(), 1);
        assert_eq!(source.reads.borrow()[0], 0..heading.len());
        assert_eq!(result.items.len(), 1);
        assert!(result.work.retained_bytes <= request.limits.output_bytes);
        assert!(result.work.peak_capacity_bound <= MAX_WORK_BYTES);
        observations.push(result.work);
    }
    assert_eq!(observations[0], observations[1]);
}

// traceability: untraced - BPF-04 stale/missing context and over-limit input never read (EX-386).
// mutant: bypass FragmentInput context identity and input admission.
#[test]
fn r1250_context_and_input_refusals_happen_before_copying() {
    let source = RecordingSource {
        rope: DocumentRope::from_bytes(b"# hi\nsuffix").unwrap(),
        permitted: 0..5,
        reads: RefCell::default(),
    };
    let (mut request, mut context) = request(0..5);
    assert!(matches!(
        FragmentInput::read(&source, &request, None),
        Err(FragmentError::ContextRequired)
    ));
    context.identity.document += 1;
    assert!(matches!(
        FragmentInput::read(&source, &request, Some(&context)),
        Err(FragmentError::StaleContext)
    ));
    context.identity = request.identity;
    context.identity.revision = context.identity.revision.next();
    assert!(matches!(
        FragmentInput::read(&source, &request, Some(&context)),
        Err(FragmentError::StaleContext)
    ));
    context.identity = request.identity;
    request.limits.input_bytes = 9;
    assert!(matches!(
        FragmentInput::read(&source, &request, Some(&context)),
        Err(FragmentError::InputLimit)
    ));
    assert!(source.reads.borrow().is_empty());
    request.limits.input_bytes = 10;
    assert_eq!(
        FragmentInput::read(&source, &request, Some(&context))
            .unwrap()
            .text(),
        "# hi\n"
    );
    request.limits.input_bytes = 11;
    assert_eq!(
        FragmentInput::read(&source, &request, Some(&context))
            .unwrap()
            .text(),
        "# hi\n"
    );
}

// traceability: untraced - BPF-02 long-line rejection precedes a whole-line allocation (EX-386).
// mutant: remove the pre-copy source-length bound.
#[test]
fn r1250_long_line_and_empty_request_do_not_copy_source() {
    let source = RecordingSource {
        rope: DocumentRope::from_bytes("x".repeat(MAX_INPUT_BYTES + 1).as_bytes()).unwrap(),
        permitted: 0..0,
        reads: RefCell::default(),
    };
    let (mut request, mut context) = request(0..source.len_bytes());
    assert!(matches!(
        FragmentInput::read(&source, &request, Some(&context)),
        Err(FragmentError::InputLimit)
    ));
    request.source = 0..1;
    context.source = request.source.clone();
    request.rows = 0..0;
    let empty = ReflowLayout::compute_fragment(
        &source,
        &request,
        Some(&context),
        32,
        &ChromePolicy::default(),
        &[],
    )
    .unwrap();
    assert!(empty.items.is_empty());
    assert_eq!(empty.work.reads, 0);
    assert!(source.reads.borrow().is_empty());
}

// traceability: untraced - BPF-03/BPF-04 bounded wrap and grapheme/source mapping (EX-386).
// mutant: return a whole layout or split a wide grapheme at the requested column.
#[test]
fn r1250_reflow_matches_cold_wrap_and_nonzero_source_anchor() {
    let text = "prefix\n\nHéllo 中 e\u{301} 👩‍💻 tail\r\nsecond\n";
    let rope = DocumentRope::from_bytes(text.as_bytes()).unwrap();
    let policy = ChromePolicy {
        show_gutter: false,
        ..ChromePolicy::default()
    };
    let cold = ReflowLayout::compute(&rope, BufferRevision::INITIAL, 10, 6, &policy);
    let start = rope.byte_of_row(2);
    let (mut request, mut context) = request(start..rope.len_bytes());
    request.rows = 0..8;
    request.columns = 0..10;
    context.first_source_line = 2;
    let fragment =
        ReflowLayout::compute_fragment(&rope, &request, Some(&context), 10, &policy, &[]).unwrap();
    let expected: Vec<_> = cold
        .visual_lines
        .iter()
        .filter(|row| row.source_line_idx >= 2)
        .cloned()
        .collect();
    assert_eq!(fragment.items, expected);
    assert!(fragment
        .items
        .iter()
        .all(|row| rope.is_char_boundary(row.source_byte_start)
            && rope.is_char_boundary(row.source_byte_end)));
    let wide = DocumentRope::from_bytes("中x".as_bytes()).unwrap();
    let (mut request, context) = self::request(0..wide.len_bytes());
    request.columns = 1..3;
    assert!(matches!(
        ReflowLayout::compute_fragment(&wide, &request, Some(&context), 10, &policy, &[],),
        Err(FragmentError::InvalidWindow)
    ));
    let bare = DocumentRope::from_bytes("\u{301}x\n".as_bytes()).unwrap();
    let (request, context) = self::request(0..bare.len_bytes());
    let fragment =
        ReflowLayout::compute_fragment(&bare, &request, Some(&context), 10, &policy, &[]).unwrap();
    assert_eq!(fragment.items[0].text, "\u{301}x");
    assert_eq!(fragment.items[0].source_byte_start, 0);
    for width in [1, 2, 3, 10] {
        let (mut request, mut context) = self::request(start..rope.len_bytes());
        request.rows = 0..128;
        request.columns = 0..32;
        context.first_source_line = 2;
        let fragment =
            ReflowLayout::compute_fragment(&rope, &request, Some(&context), width, &policy, &[])
                .unwrap();
        let cold = ReflowLayout::compute(&rope, BufferRevision::INITIAL, width, 6, &policy);
        let expected: Vec<_> = cold
            .visual_lines
            .into_iter()
            .filter(|row| row.source_line_idx >= 2)
            .collect();
        assert_eq!(fragment.items, expected, "width {width}");
    }
}

// traceability: untraced - BPF-04 output admission and invalid UTF-8 windows are typed (EX-386).
// mutant: remove output-bound admission.
#[test]
fn r1250_output_and_boundary_limits_do_not_publish_partial_fragments() {
    let rope = DocumentRope::from_bytes("éx\n".as_bytes()).unwrap();
    let (mut request, mut context) = request(0..rope.len_bytes());
    request.limits.output_bytes = 0;
    assert!(matches!(
        ReflowLayout::compute_fragment(
            &rope,
            &request,
            Some(&context),
            32,
            &ChromePolicy::default(),
            &[],
        ),
        Err(FragmentError::OutputLimit)
    ));
    request.limits.output_bytes = MAX_OUTPUT_BYTES + 1;
    assert!(matches!(
        FragmentInput::read(&rope, &request, Some(&context)),
        Err(FragmentError::OutputLimit)
    ));
    request.limits = FragmentLimits::default();
    request.source.end = 1;
    context.source = request.source.clone();
    assert!(matches!(
        FragmentInput::read(&rope, &request, Some(&context)),
        Err(FragmentError::InvalidWindow)
    ));
    request.source.end = 2;
    context.source = request.source.clone();
    assert!(matches!(
        FragmentInput::read(&rope, &request, Some(&context)),
        Err(FragmentError::ContextRequired)
    ));
}

fn r1251_identity() -> FragmentIdentity {
    FragmentIdentity {
        document: 71,
        revision: BufferRevision::INITIAL,
    }
}

fn r1251_limits() -> MarkdownProviderLimits {
    MarkdownProviderLimits {
        input_bytes: MAX_INPUT_BYTES,
        output_bytes: MAX_OUTPUT_BYTES,
        retained_bytes: MAX_OUTPUT_BYTES,
    }
}

fn r1251_checkpoint(source: &DocumentRope, first: usize, end: usize) -> MarkdownCheckpoint {
    MarkdownCheckpoint {
        source: FragmentContext {
            identity: r1251_identity(),
            source: source.byte_of_row(first)..if end == source.len_lines() {
                source.len_bytes()
            } else {
                source.byte_of_row(end)
            },
            first_source_line: first,
        },
        end_source_line: end,
        start: if first == 0 {
            MarkdownCheckpointStart::DocumentStart
        } else {
            MarkdownCheckpointStart::BlockBoundary
        },
    }
}

fn r1251_query(source: &DocumentRope, rows: Range<usize>) -> MarkdownContextRequest {
    MarkdownContextRequest {
        identity: r1251_identity(),
        allowed_source: 0..source.len_bytes(),
        source_rows: rows,
        columns: 0..32,
        requires_references: false,
        limits: FragmentLimits::default(),
    }
}

// traceability: untraced - SCP-02/SCP-04 established anchors require no source read as prefix/suffix grow (EX-386).
// mutant: read the full source while resolving a checkpoint.
#[test]
fn r1251_checkpoint_lookup_is_bounded_and_selects_nearest_complete_context() {
    let mut observed = Vec::new();
    for growth in [1, 4096] {
        let text = format!(
            "{}\n# Héllo 中\n\n{}",
            "prefix\n".repeat(growth),
            "suffix\n".repeat(growth)
        );
        let rope = DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let first = growth + 1;
        let checkpoint = r1251_checkpoint(&rope, first, first + 2);
        let source = RecordingSource {
            rope,
            permitted: checkpoint.source.source.clone(),
            reads: RefCell::default(),
        };
        let mut provider =
            MarkdownCheckpointProvider::new(r1251_identity(), r1251_limits()).unwrap();
        provider
            .replace_evidence(
                &[
                    r1251_checkpoint(&source.rope, 0, first + 2),
                    checkpoint.clone(),
                ],
                None,
            )
            .unwrap();
        let mut query = r1251_query(&source.rope, first..first + 1);
        let result = provider.resolve(&source, &query).unwrap();
        query.allowed_source = checkpoint.source.source.clone();
        assert_eq!(
            provider.resolve(&source, &query).unwrap().source,
            result.source
        );
        assert_eq!(result.source, checkpoint.source);
        assert_eq!(result.request.rows, 0..1);
        assert_eq!(result.work.source_reads, 0);
        assert_eq!(result.work.checkpoints_visited, 2);
        assert!(source.reads.borrow().is_empty());
        assert!(result.work.retained_bytes <= r1251_limits().retained_bytes);
        observed.push(result.work);
    }
    assert_eq!(observed[0], observed[1]);
}

// traceability: untraced - SCP-03/SCP-05 missing, stale, unsupported and invalid anchors are typed (EX-386).
// mutant: accept checkpoint evidence from a different revision.
#[test]
fn r1251_provider_rejects_stale_unsupported_and_missing_evidence() {
    let rope = DocumentRope::from_bytes(b"intro\n\n# hi\n\n").unwrap();
    let mut provider = MarkdownCheckpointProvider::new(r1251_identity(), r1251_limits()).unwrap();
    let query = r1251_query(&rope, 2..3);
    assert!(matches!(
        provider.resolve(&rope, &query),
        Err(FragmentError::ContextRequired)
    ));
    let checkpoint = r1251_checkpoint(&rope, 2, rope.len_lines());
    provider
        .replace_evidence(std::slice::from_ref(&checkpoint), None)
        .unwrap();
    for stale_document in [true, false] {
        let mut stale = checkpoint.clone();
        if stale_document {
            stale.source.identity.document += 1;
        } else {
            stale.source.identity.revision = stale.source.identity.revision.next();
        }
        assert_eq!(
            provider.replace_evidence(&[stale], None),
            Err(FragmentError::StaleContext)
        );
        let mut stale_query = query.clone();
        if stale_document {
            stale_query.identity.document += 1;
        } else {
            stale_query.identity.revision = stale_query.identity.revision.next();
        }
        assert!(matches!(
            provider.resolve(&rope, &stale_query),
            Err(FragmentError::StaleContext)
        ));
    }
    let mut unsupported = checkpoint.clone();
    unsupported.start = MarkdownCheckpointStart::Unsupported;
    assert_eq!(
        provider.replace_evidence(&[unsupported], None),
        Err(FragmentError::ContextRequired)
    );
    assert!(
        provider.resolve(&rope, &query).is_ok(),
        "failed updates are atomic"
    );
    let mut malformed = checkpoint.clone();
    malformed.source.source.start += 1;
    provider.replace_evidence(&[malformed], None).unwrap();
    assert!(matches!(
        provider.resolve(&rope, &query),
        Err(FragmentError::InvalidWindow)
    ));
    provider.replace_evidence(&[checkpoint], None).unwrap();
    let mut new_identity = r1251_identity();
    new_identity.revision = new_identity.revision.next();
    provider.reset(new_identity);
    assert!(matches!(
        provider.resolve(&rope, &query),
        Err(FragmentError::StaleContext)
    ));
    let mut new_query = query;
    new_query.identity = new_identity;
    assert!(matches!(
        provider.resolve(&rope, &new_query),
        Err(FragmentError::ContextRequired)
    ));
    let mut fresh = r1251_checkpoint(&rope, 2, rope.len_lines());
    fresh.source.identity = new_identity;
    provider.replace_evidence(&[fresh], None).unwrap();
    assert!(provider.resolve(&rope, &new_query).is_ok());
}

// traceability: untraced - SCP-07 completeness comes only from the authoritative matching index (EX-386).
// mutant: mark every retained reference catalogue complete.
#[test]
fn r1251_reference_evidence_requires_matching_complete_bounded_index() {
    let rope = DocumentRope::from_bytes(b"[x][ref]\n\n").unwrap();
    let checkpoint = r1251_checkpoint(&rope, 0, rope.len_lines());
    let mut query = r1251_query(&rope, 0..1);
    query.requires_references = true;
    let mut provider = MarkdownCheckpointProvider::new(r1251_identity(), r1251_limits()).unwrap();
    for complete in [false, true] {
        provider
            .replace_evidence(
                std::slice::from_ref(&checkpoint),
                Some(MarkdownReferenceUpdate {
                    identity: r1251_identity(),
                    hashes: &[3],
                    complete,
                }),
            )
            .unwrap();
        let result = provider.resolve(&rope, &query);
        if complete {
            assert_eq!(result.unwrap().reference_hashes, vec![3]);
        } else {
            assert!(matches!(result, Err(FragmentError::ContextRequired)));
        }
    }
    let mut stale = r1251_identity();
    stale.revision = stale.revision.next();
    assert_eq!(
        provider.replace_evidence(
            std::slice::from_ref(&checkpoint),
            Some(MarkdownReferenceUpdate {
                identity: stale,
                hashes: &[3],
                complete: true
            })
        ),
        Err(FragmentError::StaleContext)
    );
    for count in [48, 49] {
        let hashes = vec![1; count];
        let result = provider.replace_evidence(
            std::slice::from_ref(&checkpoint),
            Some(MarkdownReferenceUpdate {
                identity: r1251_identity(),
                hashes: &hashes,
                complete: true,
            }),
        );
        if count == 48 {
            assert!(result.is_ok());
        } else {
            assert_eq!(result, Err(FragmentError::InputLimit));
        }
    }
}

// traceability: untraced - SCP-01/SCP-03/SCP-04 zero/exact/one-over storage, input and output limits (EX-386).
// mutant: bypass provider evidence and result capacity admission.
#[test]
fn r1251_provider_capacity_limits_are_explicit_and_include_metadata() {
    let rope = DocumentRope::from_bytes(b"# hi\n\n").unwrap();
    let checkpoint = r1251_checkpoint(&rope, 0, rope.len_lines());
    let query = r1251_query(&rope, 0..1);
    let mut provider = MarkdownCheckpointProvider::new(r1251_identity(), r1251_limits()).unwrap();
    provider
        .replace_evidence(std::slice::from_ref(&checkpoint), None)
        .unwrap();
    let work = provider.resolve(&rope, &query).unwrap().work;
    for shortage in [0, 1] {
        let mut limits = r1251_limits();
        limits.retained_bytes = work.retained_bytes - shortage;
        let mut store = MarkdownCheckpointProvider::new(r1251_identity(), limits).unwrap();
        let result = store.replace_evidence(std::slice::from_ref(&checkpoint), None);
        assert_eq!(result.is_ok(), shortage == 0);
        let mut limits = r1251_limits();
        limits.output_bytes = work.output_bytes - shortage;
        let mut store = MarkdownCheckpointProvider::new(r1251_identity(), limits).unwrap();
        store
            .replace_evidence(std::slice::from_ref(&checkpoint), None)
            .unwrap();
        assert_eq!(store.resolve(&rope, &query).is_ok(), shortage == 0);
        let mut limits = r1251_limits();
        limits.input_bytes = std::mem::size_of::<MarkdownCheckpoint>() - shortage;
        let mut store = MarkdownCheckpointProvider::new(r1251_identity(), limits).unwrap();
        assert_eq!(
            store
                .replace_evidence(std::slice::from_ref(&checkpoint), None)
                .is_ok(),
            shortage == 0
        );
    }
    r1251_assert_provider_hard_caps();
    let mut zero_input = r1251_limits();
    zero_input.input_bytes = 0;
    let mut empty = MarkdownCheckpointProvider::new(r1251_identity(), zero_input).unwrap();
    assert_eq!(
        empty.replace_evidence(std::slice::from_ref(&checkpoint), None),
        Err(FragmentError::InputLimit)
    );
    let mut zero_output = r1251_limits();
    zero_output.output_bytes = 0;
    let mut empty = MarkdownCheckpointProvider::new(r1251_identity(), zero_output).unwrap();
    empty
        .replace_evidence(std::slice::from_ref(&checkpoint), None)
        .unwrap();
    assert!(matches!(
        empty.resolve(&rope, &query),
        Err(FragmentError::OutputLimit)
    ));
    let mut empty_rows = query.clone();
    empty_rows.source_rows = 0..0;
    assert!(matches!(
        provider.resolve(&rope, &empty_rows),
        Err(FragmentError::InvalidWindow)
    ));
    let mut limits = r1251_limits();
    limits.retained_bytes = 0;
    assert!(matches!(
        MarkdownCheckpointProvider::new(r1251_identity(), limits),
        Err(FragmentError::OutputLimit)
    ));
    for input in [0, rope.len_bytes() * 2 - 1, rope.len_bytes() * 2] {
        let mut query = query.clone();
        query.limits.input_bytes = input;
        assert_eq!(
            provider.resolve(&rope, &query).is_ok(),
            input == rope.len_bytes() * 2
        );
    }
    let oversized =
        DocumentRope::from_bytes(format!("{}\n", "x".repeat(MAX_INPUT_BYTES)).as_bytes()).unwrap();
    provider
        .replace_evidence(
            &[r1251_checkpoint(&oversized, 0, oversized.len_lines())],
            None,
        )
        .unwrap();
    assert!(matches!(
        provider.resolve(&oversized, &r1251_query(&oversized, 0..1)),
        Err(FragmentError::InputLimit)
    ));
}

// traceability: untraced - SCP-06 a table/front-matter cut never invents a closer checkpoint (EX-386).
// mutant: ignore the declared allowed source window when choosing context.
#[test]
fn r1251_complete_context_must_fit_declared_window() {
    for text in [
        "| a | b |\n|---|---|\n| c | d |\n\n",
        "---\ntitle: x\n---\n\n",
    ] {
        let rope = DocumentRope::from_bytes(text.as_bytes()).unwrap();
        let mut provider =
            MarkdownCheckpointProvider::new(r1251_identity(), r1251_limits()).unwrap();
        provider
            .replace_evidence(&[r1251_checkpoint(&rope, 0, rope.len_lines())], None)
            .unwrap();
        let mut query = r1251_query(&rope, 1..2);
        assert_eq!(
            provider
                .resolve(&rope, &query)
                .unwrap()
                .source
                .first_source_line,
            0
        );
        query.allowed_source.start = rope.byte_of_row(1);
        assert!(matches!(
            provider.resolve(&rope, &query),
            Err(FragmentError::ContextRequired)
        ));
        query.allowed_source = 0..rope.byte_of_row(2);
        assert!(matches!(
            provider.resolve(&rope, &query),
            Err(FragmentError::ContextRequired)
        ));
        query.allowed_source = 0..rope.len_bytes();
        query.limits.input_bytes = 0;
        assert!(matches!(
            provider.resolve(&rope, &query),
            Err(FragmentError::InputLimit)
        ));
    }
}

fn r1251_assert_provider_hard_caps() {
    for (input_bytes, output_bytes, retained_bytes, accepted) in [
        (MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, MAX_OUTPUT_BYTES, true),
        (
            MAX_INPUT_BYTES + 1,
            MAX_OUTPUT_BYTES,
            MAX_OUTPUT_BYTES,
            false,
        ),
        (
            MAX_INPUT_BYTES,
            MAX_OUTPUT_BYTES + 1,
            MAX_OUTPUT_BYTES,
            false,
        ),
        (
            MAX_INPUT_BYTES,
            MAX_OUTPUT_BYTES,
            MAX_OUTPUT_BYTES + 1,
            false,
        ),
    ] {
        let limits = MarkdownProviderLimits {
            input_bytes,
            output_bytes,
            retained_bytes,
        };
        assert_eq!(
            MarkdownCheckpointProvider::new(r1251_identity(), limits).is_ok(),
            accepted
        );
    }
}
