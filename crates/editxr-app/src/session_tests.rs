//! The agreement between the file and the buffer.
//!
//! The two load-bearing tests here are
//! `a_failed_save_does_not_advance_saved_revision` and
//! `complete_save_marks_the_snapshot_revision_not_the_current_one`. They are
//! the clauses `editxr-fs` explicitly refused to claim, on the grounds that
//! they are the caller's to prove. This is the caller.
//!
//! Every refusal is paired with the acceptance it must be told apart from:
//! `saving_an_unedited_buffer_leaves_the_bytes_identical` and
//! `saving_after_an_edit_writes_the_edit_and_becomes_clean` are the positive
//! controls, and a `save` that failed unconditionally would pass every refusal
//! test here and fail exactly those two.

use editxr_core::command::{AppCommand, RpcEnvelope, RpcRequest};
use editxr_core::effect::Effect;
use editxr_core::reducer::reduce;
use editxr_core::state::EditorState;
use editxr_document::{BufferRevision, ClientId, DocumentState};
use editxr_fs::{FsError, MAX_OPEN_BYTES};

use super::effect_executor::apply;
use super::error::AppError;
use super::open_sequence::{open_loaded, OpenSequence};
use super::session::{SaveSnapshot, Session};
use super::testutil::{bytes_at, insert_at_start, ScratchDir};

// traceability: F-033-UBI-01 - untitled sessions have no disk identity
#[test]
fn untitled_optional_disk_accessors_are_none() {
    let session = Session::untitled();
    assert!(session.path_opt().is_none());
    assert!(session.resolved_path_opt().is_none());
    assert!(session.identity_opt().is_none());
}

// EX-108-B6 RED. ADR-003's literal demand is that `Session` cease owning a
// `DocumentState`, and that is a property of the TYPE rather than of any run,
// so it has no behavioural test: the duplication B6 removes is currently
// benign. Both copies are read only where they agree — `open_sequence` at
// open, `main.rs` before any edit — so a test claiming to fail "because the
// two disagree" would first have to invent a caller that reads the stale
// buffer, and would then be failing on a bug it added rather than measuring
// this change.
//
// This is the honest runnable alternative, and its limits are the point: it
// is a size proxy, so it states the claim only as "this type is not big
// enough to be carrying a document".
//
// # Why the bound is computed and not compared against `DocumentState`
//
// It first read `size_of::<Session>() < size_of::<DocumentState>()`, which
// passed on Linux and FAILED on the Windows leg: `Session` is 112 bytes
// there against a 104-byte document, because `FileIdentity` holds an
// `Option<SystemTime>` and a Windows `SystemTime` is not the same size as a
// Linux one. That formulation compared two quantities with no relation to
// each other and happened to be true on one platform — exactly the defect
// class the Windows leg exists to catch, found by it.
//
// So the bound is derived from the same field types instead: a `Session`
// that also carried a document would be at least `SessionFields` plus a
// `DocumentState` (all three field types align to 8, so the sum is the
// layout, not an estimate). Below that bound the document cannot be in
// there, on any target. It fails before — the old `Session` sat exactly ON
// the bound, being precisely those fields plus a document — passes after,
// and cannot pass by accident.
// traceability: untraced - EX-108-B6, Session must not embed a DocumentState
#[test]
fn session_does_not_embed_a_document() {
    use std::mem::size_of;
    use std::path::PathBuf;

    /// The fields `Session` declares, and nothing else. Their own sizes are
    /// platform-dependent, which is why nothing here is a literal.
    #[allow(dead_code)]
    struct SessionFields {
        path: PathBuf,
        resolved_path: PathBuf,
        identity: editxr_fs::FileIdentity,
    }

    let carrying_a_document = size_of::<SessionFields>() + size_of::<DocumentState>();
    assert!(
        size_of::<Session>() < carrying_a_document,
        "Session must not embed a document: size_of::<Session>() = {}, \
         its declared fields = {}, those + a DocumentState = {}",
        size_of::<Session>(),
        size_of::<SessionFields>(),
        carrying_a_document
    );
}

#[test]
fn open_reads_the_file_into_the_buffer() {
    let dir = ScratchDir::new("open");
    let p = dir.write("doc.md", b"# Title\n\nbody\n");
    let (_session, document) = Session::open(&p).expect("open");

    assert_eq!(document.rope().to_bytes(), b"# Title\n\nbody\n".to_vec());
    assert_eq!(document.revision(), BufferRevision::INITIAL);
    assert_eq!(document.saved_revision(), BufferRevision::INITIAL);
    assert!(document.is_clean(), "a freshly opened file is not dirty");
}

#[test]
fn open_of_a_missing_file_yields_no_session() {
    let dir = ScratchDir::new("open-missing");
    let err = Session::open(dir.path().join("nope.md")).expect_err("must fail");
    assert!(
        matches!(err, AppError::Open(FsError::NotFound { .. })),
        "got {err:?}"
    );
}

/// A sparse file one byte over `MAX_OPEN_BYTES`: `set_len` allocates no content
/// and nothing is written, so the test costs no disk or memory.
fn file_over_the_open_cap(dir: &ScratchDir) -> std::path::PathBuf {
    let path = dir.path().join("huge.md");
    let file = std::fs::File::create(&path).expect("create sparse fixture");
    file.set_len(MAX_OPEN_BYTES + 1)
        .expect("extend sparse fixture");
    path
}

// traceability: untraced - supplemental open-size boundary (open-size-guard1 R5); no features.yaml row owns the cap.
// mutant: pass `u64::MAX` instead of `MAX_OPEN_BYTES` from `editxr_fs::load`.
#[test]
fn open_of_a_file_over_the_cap_yields_no_session() {
    let dir = ScratchDir::new("open-too-large");
    let path = file_over_the_open_cap(&dir);
    let err = Session::open(&path).expect_err("must be refused");
    assert!(
        matches!(
            err,
            AppError::Open(FsError::TooLarge { bytes, limit, .. })
                if bytes == MAX_OPEN_BYTES + 1 && limit == MAX_OPEN_BYTES
        ),
        "got {err:?}"
    );
}

// traceability: untraced - supplemental open-size boundary (open-size-guard1 R5); no features.yaml row owns the cap.
// mutant: pass `u64::MAX` instead of `MAX_OPEN_BYTES` from `editxr_fs::load`.
#[test]
fn the_read_effect_refuses_a_file_over_the_cap() {
    let dir = ScratchDir::new("read-too-large");
    let path = file_over_the_open_cap(&dir);
    let err = apply(&Effect::ReadFile(path)).expect_err("must be refused");
    assert!(
        matches!(err, AppError::Read(FsError::TooLarge { .. })),
        "got {err:?}"
    );
}

#[test]
fn open_of_a_non_document_yields_no_session() {
    // F-001-UNW-01 at this layer: the only way to hold a Session is a complete
    // open, so a rejected decode cannot leave a half-initialised one behind.
    let dir = ScratchDir::new("open-badutf8");
    let p = dir.write("bad.md", b"ok\xffbad\n");
    let err = Session::open(&p).expect_err("must fail");
    assert!(
        matches!(err, AppError::Open(FsError::Rejected { .. })),
        "got {err:?}"
    );
}

#[test]
fn saving_an_unedited_buffer_leaves_the_bytes_identical() {
    // POSITIVE CONTROL for every refusal below.
    let dir = ScratchDir::new("save-clean");
    let original: &[u8] = b"# H\r\n\r\npara\r\n";
    let p = dir.write("doc.md", original);
    let (mut session, mut doc) = Session::open(&p).expect("open");

    // The caller-owned `doc` stands in for `EditorState.document`, exactly as
    // in `editing_makes_the_session_dirty_and_saving_makes_it_clean` above.
    // It is here so the "still clean afterwards" half of this control
    // survives the migration: that property did not disappear when
    // `Session::is_dirty` did, it moved to whoever owns the document.
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");
    assert_eq!(
        bytes_at(&p),
        original,
        "an unedited save is a byte round trip"
    );
    assert!(doc.is_clean(), "an unedited save leaves it clean");
}

#[test]
fn editing_makes_the_session_dirty_and_saving_makes_it_clean() {
    // Since editxr #108's app half, `Session` no longer owns the document of
    // record -- `EditorState.document` does, and this test's caller-owned
    // `doc` stands in for it. Edits and saved-revision bookkeeping live on
    // `doc`, not on `session`.
    let dir = ScratchDir::new("dirty");
    let p = dir.write("doc.md", b"body\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");
    assert!(doc.is_clean());

    insert_at_start(&mut doc, "new ");
    assert!(
        !doc.is_clean(),
        "a committed edit must make the document dirty"
    );
    assert_eq!(doc.revision(), BufferRevision::INITIAL.next());
    assert_eq!(
        doc.saved_revision(),
        BufferRevision::INITIAL,
        "the edit must not move saved_revision"
    );

    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");
    assert!(doc.is_clean(), "a successful save makes it clean");
}

#[test]
fn saving_after_an_edit_writes_the_edit_and_becomes_clean() {
    // The other positive control: proves the write path actually carries the
    // edited bytes, not just that it returns Ok.
    let dir = ScratchDir::new("save-edited");
    let p = dir.write("doc.md", b"body\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    insert_at_start(&mut doc, "new ");
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");

    assert_eq!(bytes_at(&p), b"new body\n".to_vec());
    assert_eq!(
        doc.saved_revision(),
        doc.revision(),
        "after a successful save the two revisions agree"
    );
}

#[test]
fn a_failed_save_does_not_advance_saved_revision() {
    // F-002-UNW-01. `editxr-fs` did not file this clause because it has no
    // revision to hold still; this crate does, and this is the test that holds
    // it.
    let dir = ScratchDir::new("failed-save");
    let p = dir.write("doc.md", b"body\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    insert_at_start(&mut doc, "new ");
    let revision_before = doc.revision();
    let saved_before = doc.saved_revision();

    // Someone else writes a different length, so the conflict does not rest on
    // filesystem timestamp granularity.
    std::fs::write(&p, b"changed by someone else\n").expect("external write");

    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    let err = session
        .complete_save(&snapshot)
        .expect_err("a conflicting save must fail");
    assert!(
        matches!(err, AppError::Save(FsError::Conflict { .. })),
        "got {err:?}"
    );

    assert_eq!(
        doc.saved_revision(),
        saved_before,
        "THE CLAUSE: a failed write must not advance saved_revision"
    );
    assert_eq!(
        doc.revision(),
        revision_before,
        "and it must not move the buffer revision either"
    );
    assert!(
        !doc.is_clean(),
        "the edit is still unsaved, so it is still dirty"
    );
    assert_eq!(
        bytes_at(&p),
        b"changed by someone else\n".to_vec(),
        "and the other writer must not be overwritten"
    );
}

#[test]
fn a_failed_save_leaves_the_recorded_identity_alone_so_a_retry_still_refuses() {
    // The quieter half of the same clause. If a failed save updated the
    // identity, the NEXT save would compare against the other writer's file and
    // succeed - silently overwriting exactly what the first refusal protected.
    let dir = ScratchDir::new("failed-twice");
    let p = dir.write("doc.md", b"body\n");
    let (mut session, document) = Session::open(&p).expect("open");
    let identity_before = session.identity();
    let snapshot = SaveSnapshot::new(document.rope().clone(), document.revision());

    std::fs::write(&p, b"changed by someone else\n").expect("external write");

    let first = session
        .complete_save(&snapshot)
        .expect_err("first save must refuse");
    assert!(
        matches!(first, AppError::Save(FsError::Conflict { .. })),
        "got {first:?}"
    );
    assert_eq!(
        session.identity(),
        identity_before,
        "a refused save must not adopt the other writer's identity"
    );

    let second = session
        .complete_save(&snapshot)
        .expect_err("and a retry must refuse for the same reason");
    assert!(
        matches!(second, AppError::Save(FsError::Conflict { .. })),
        "got {second:?}"
    );
    assert_eq!(bytes_at(&p), b"changed by someone else\n".to_vec());
}

#[test]
fn complete_save_marks_the_snapshot_revision_not_the_current_one() {
    // F-002-STA-01: "reconcile save completion against the revision actually
    // serialized". This is the test a single-call save() cannot have, because
    // with no gap between capture and write the two numbers are equal and the
    // wrong implementation is indistinguishable from the right one.
    let dir = ScratchDir::new("snapshot-rev");
    let p = dir.write("doc.md", b"body\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    insert_at_start(&mut doc, "one ");
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    let snapshot_revision = snapshot.revision();

    // Editing continues while the write is "in flight".
    insert_at_start(&mut doc, "two ");
    let current = doc.revision();
    assert_ne!(
        snapshot_revision, current,
        "the fixture must actually open a gap"
    );

    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");

    assert_eq!(
        doc.saved_revision(),
        snapshot_revision,
        "saved_revision must be the revision that was WRITTEN, not the current one"
    );
    assert!(
        !doc.is_clean(),
        "the second edit is not on disk, so the buffer is still dirty"
    );
    assert_eq!(
        bytes_at(&p),
        b"one body\n".to_vec(),
        "and the bytes on disk are the snapshot's, without the later edit"
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HistoricalEncodingSaveCapture {
    disk: Vec<u8>,
    saved_revision: BufferRevision,
    live_revision: BufferRevision,
    is_clean: bool,
    live_bytes: Vec<u8>,
    history: editxr_document::History,
}

impl HistoricalEncodingSaveCapture {
    fn capture(disk: &[u8], doc: &DocumentState) -> Self {
        Self {
            disk: disk.to_vec(),
            saved_revision: doc.saved_revision(),
            live_revision: doc.revision(),
            is_clean: doc.is_clean(),
            live_bytes: doc.rope().to_bytes(),
            history: doc.history().clone(),
        }
    }
}

fn historical_encoding_capture_matches(
    captured: &HistoricalEncodingSaveCapture,
    expected: &[u8],
    live_before: &[u8],
    history_before: &editxr_document::History,
) -> bool {
    captured.disk == expected
        && captured.saved_revision == BufferRevision::from_u64(1)
        && captured.live_revision == BufferRevision::from_u64(2)
        && !captured.is_clean
        && captured.live_bytes == live_before
        && &captured.history == history_before
}

fn historical_encoding_save_matches(
    disk: &[u8],
    doc: &DocumentState,
    expected: &[u8],
    live_before: &[u8],
    history_before: &editxr_document::History,
) -> bool {
    historical_encoding_capture_matches(
        &HistoricalEncodingSaveCapture::capture(disk, doc),
        expected,
        live_before,
        history_before,
    )
}

fn assert_historical_encoding_state_controls(
    disk: &[u8],
    doc: &DocumentState,
    expected: &[u8],
    live_before: &[u8],
    history_before: &editxr_document::History,
) {
    let baseline = HistoricalEncodingSaveCapture::capture(disk, doc);
    assert!(historical_encoding_capture_matches(
        &baseline,
        expected,
        live_before,
        history_before
    ));
    let mut history_doc = DocumentState::new(doc.rope().clone());
    insert_at_start(&mut history_doc, "different history ");
    let different_history = history_doc.history().clone();
    assert_ne!(different_history, baseline.history);

    // Fresh copies change one observed field, never the real document or disk.
    for (index, fault) in [
        "saved revision",
        "live revision",
        "clean flag",
        "live bytes",
        "History",
    ]
    .into_iter()
    .enumerate()
    {
        let mut corrupted = baseline.clone();
        match index {
            0 => corrupted.saved_revision = BufferRevision::INITIAL,
            1 => corrupted.live_revision = BufferRevision::INITIAL,
            2 => corrupted.is_clean = true,
            3 => corrupted.live_bytes = expected.to_vec(),
            4 => corrupted.history = different_history.clone(),
            _ => unreachable!("five state controls"),
        }
        assert_eq!(
            corrupted.disk, baseline.disk,
            "{fault} must retain disk bytes"
        );
        let mut only_this_field = [false; 5];
        only_this_field[index] = true;
        assert_eq!(
            [
                corrupted.saved_revision != baseline.saved_revision,
                corrupted.live_revision != baseline.live_revision,
                corrupted.is_clean != baseline.is_clean,
                corrupted.live_bytes != baseline.live_bytes,
                corrupted.history != baseline.history,
            ],
            only_this_field,
            "{fault} must change exactly one captured field"
        );
        assert!(
            !historical_encoding_capture_matches(&corrupted, expected, live_before, history_before),
            "historical state oracle accepted {fault}"
        );
    }
    assert_eq!(
        HistoricalEncodingSaveCapture::capture(disk, doc),
        baseline,
        "controls must leave the real post-save document and disk unchanged"
    );
}

// mutant: test-local oracle evidence: omit each saved/live revision, clean, live bytes or History conjunct separately.
// traceability: F-002-STA-01 - historical snapshot bytes preserve BOM/CRLF/Unicode and newer live state.
#[test]
fn a_snapshot_taken_before_an_edit_still_writes_the_snapshot_bytes() {
    // The converse of the test above, aimed at the rope rather than the
    // revision: a snapshot must carry its own bytes, not a live view that sees
    // later edits.
    let dir = ScratchDir::new("snapshot-bytes");
    let p = dir.write("doc.md", b"body\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    insert_at_start(&mut doc, "later ");
    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");

    assert_eq!(bytes_at(&p), b"body\n".to_vec());
    assert_eq!(doc.saved_revision(), BufferRevision::INITIAL);

    // A separate synchronous case captures an edited encoding-rich snapshot.
    let dir = ScratchDir::new("snapshot-encoding");
    let p = dir.write(
        "unicode.md",
        "\u{feff}一段 café\r\n第二行 🦀\r\n".as_bytes(),
    );
    let (mut session, mut doc) = Session::open(&p).expect("open BOM/CRLF fixture");
    insert_at_start(&mut doc, "初 ");
    let expected = "\u{feff}初 一段 café\r\n第二行 🦀\r\n".as_bytes().to_vec();
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    assert_eq!(snapshot.revision(), BufferRevision::from_u64(1));
    assert_eq!(snapshot.rope().to_bytes(), expected);

    insert_at_start(&mut doc, "後 🌙 ");
    let live_before = doc.rope().to_bytes();
    let history_before = doc.history().clone();
    assert_eq!(doc.revision(), BufferRevision::from_u64(2));
    assert_ne!(snapshot.rope().to_bytes(), live_before);
    assert_ne!(expected, live_before);

    session
        .complete_save(&snapshot)
        .expect("save historical BOM/CRLF snapshot");
    doc.mark_saved(snapshot.revision())
        .expect("mark captured revision saved");
    let disk = bytes_at(&p);
    assert!(
        historical_encoding_save_matches(&disk, &doc, &expected, &live_before, &history_before),
        "historical encoding oracle rejected disk bytes/state: {disk:?}, {doc:?}"
    );

    // Oracle controls corrupt captured results, never production or the file.
    let without_bom = disk[3..].to_vec();
    let normalized = String::from_utf8(disk.clone())
        .expect("UTF-8 disk bytes")
        .replace("\r\n", "\n")
        .into_bytes();
    for (fault, corrupted) in [
        ("missing BOM", without_bom),
        ("LF-normalized lines", normalized),
        ("later-edit bytes", live_before.clone()),
    ] {
        assert!(
            !historical_encoding_save_matches(
                &corrupted,
                &doc,
                &expected,
                &live_before,
                &history_before
            ),
            "historical encoding oracle accepted {fault}"
        );
    }

    assert_historical_encoding_state_controls(
        &disk,
        &doc,
        &expected,
        &live_before,
        &history_before,
    );
    assert_eq!(
        bytes_at(&p),
        disk,
        "controls must leave real disk bytes unchanged"
    );
}

// traceability: untraced - asserts how an error string READS; no F- clause governs message wording, and parking it against one would widen the claim past the artifact
#[test]
fn the_error_renders_something_a_user_can_act_on() {
    let dir = ScratchDir::new("err-render");
    let missing = dir.path().join("gone.md");
    let err = Session::open(&missing).expect_err("must fail");
    let rendered = err.to_string();
    assert!(rendered.contains("could not open"), "{rendered}");
    assert!(
        rendered.contains("gone.md"),
        "the message must name the file: {rendered}"
    );
}

#[test]
fn open_preserves_canonical_source_and_single_writer() {
    // F-001-UBI-01
    let dir = ScratchDir::new("open-preserves");
    let p = dir.write("doc.md", b"# Canonical Title\n\nBody paragraph.\n");
    let (_session, mut doc) = Session::open(&p).expect("open");

    assert_eq!(
        doc.rope().to_bytes(),
        b"# Canonical Title\n\nBody paragraph.\n".to_vec()
    );
    assert_eq!(doc.revision(), BufferRevision::INITIAL);

    // Single writer mutation. Since B6 `Session` holds no buffer at all —
    // `open` handed this one out — so the mutation happens on the document
    // this test received, which is the only copy there is.
    insert_at_start(&mut doc, "Prefix: ");
    assert_eq!(doc.revision(), BufferRevision::INITIAL.next());
    assert!(!doc.is_clean());
}

#[test]
fn open_user_visible_state_consistent_with_revision_and_workspace() {
    // F-001-UBI-02
    let dir = ScratchDir::new("open-consistent");
    let p = dir.write("test.md", b"Consistent content\n");
    let (session, document) = Session::open(&p).expect("open");

    assert_eq!(document.revision(), BufferRevision::INITIAL);
    assert_eq!(document.saved_revision(), BufferRevision::INITIAL);
    assert_eq!(session.path(), p.as_path());
    assert!(document.is_clean());
}

#[test]
fn open_when_file_selected_constructs_canonical_state_and_renders() {
    // F-001-EVT-01
    let dir = ScratchDir::new("open-render");
    let p = dir.write("render.md", b"# Header\n\nLine 1\nLine 2\n");
    let (_session, document) = Session::open(&p).expect("open");

    let rope = document.rope();
    assert_eq!(rope.len_bytes(), 24);
    assert_eq!(rope.len_lines(), 5);
}

#[test]
fn open_parsing_failure_keeps_source_open_and_editable() {
    // F-001-UNW-02
    let dir = ScratchDir::new("malformed-syntax");
    let malformed = b"```unclosed code fence\n* unmatched list item\n<unclosed html>\n";
    let p = dir.write("malformed.md", malformed);
    let (_session, mut doc) = Session::open(&p).expect("open malformed markdown");

    assert_eq!(doc.rope().to_bytes(), malformed.to_vec());
    insert_at_start(&mut doc, "# Heading\n\n");
    assert!(!doc.is_clean());
}

#[test]
fn scenario_open_unchanged_commonmark_file() {
    let dir = ScratchDir::new("commonmark");
    let content =
        b"# Heading 1\n\nParagraph with **bold** and *italic*.\n\n- List item 1\n- List item 2\n";
    let p = dir.write("spec.md", content);
    let (_session, document) = Session::open(&p).expect("open commonmark");

    assert_eq!(document.rope().to_bytes(), content.to_vec());
    assert!(document.is_clean());
    assert_eq!(document.revision(), BufferRevision::INITIAL);
}

#[test]
fn scenario_open_1_mib_file_and_render_first_viewport() {
    let dir = ScratchDir::new("large-file");
    let line = b"1234567890123456789012345678901\n"; // 32 bytes
    let mut large_content = Vec::with_capacity(1024 * 1024);
    for _ in 0..32768 {
        large_content.extend_from_slice(line);
    }
    assert_eq!(large_content.len(), 1024 * 1024);

    let p = dir.write("large.md", &large_content);
    let (_session, document) = Session::open(&p).expect("open 1 MiB file");

    assert_eq!(document.rope().len_bytes(), 1024 * 1024);
    let first_line = document.rope().line_to_string(0).unwrap();
    assert_eq!(first_line, "1234567890123456789012345678901\n");
    assert_eq!(document.revision(), BufferRevision::INITIAL);
}

#[test]
fn scenario_open_malformed_markdown() {
    let dir = ScratchDir::new("broken-md");
    let content = b"# Bad Markdown\n\n| Broken | Table\n| --- \nNo closing pipe\n";
    let p = dir.write("broken.md", content);
    let (_session, document) = Session::open(&p).expect("open broken markdown");

    assert_eq!(document.rope().to_bytes(), content.to_vec());
}

#[test]
fn scenario_open_unreadable_file() {
    let dir = ScratchDir::new("unreadable");
    let err = Session::open(dir.path().join("does_not_exist.md")).expect_err("must fail");
    assert!(matches!(err, AppError::Open(FsError::NotFound { .. })));
}

#[test]
fn scenario_open_symlinked_file_with_identity_validation() {
    let dir = ScratchDir::new("symlink-identity");
    let target = dir.write("target.md", b"target content\n");

    #[cfg(unix)]
    {
        // Declared inside the arm that uses it: on Windows this binding was
        // dead, and `-D warnings` makes a dead binding a build failure. It
        // went unnoticed because this file holds the only `cfg(windows)`
        // block in the tree (editxr #97) and nothing had ever compiled it.
        let link = dir.path().join("link.md");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let (session, document) = Session::open(&link).expect("open symlink");
        assert_eq!(document.rope().to_bytes(), b"target content\n".to_vec());
        assert_eq!(session.identity().len(), 15);
    }

    #[cfg(windows)]
    {
        let (session, document) = Session::open(&target).expect("open target");
        assert_eq!(document.rope().to_bytes(), b"target content\n".to_vec());
        assert_eq!(session.identity().len(), 15);
    }
}

#[test]
fn save_preserves_canonical_source_and_single_writer() {
    // F-002-UBI-01
    let dir = ScratchDir::new("save-preserves");
    let p = dir.write("doc.md", b"# Title\n\nOriginal text.\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    insert_at_start(&mut doc, "Prefix: ");
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");

    assert_eq!(
        bytes_at(&p),
        doc.rope().to_bytes(),
        "disk bytes must be identical to canonical document rope"
    );
    assert_eq!(doc.saved_revision(), doc.revision());
    assert!(doc.is_clean());
}

#[test]
fn save_user_visible_state_consistent_with_revision_and_workspace() {
    // F-002-UBI-02
    let dir = ScratchDir::new("save-consistent");
    let p = dir.write("consistent.md", b"# Document\n\nContent.\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");

    assert!(doc.is_clean());
    assert_eq!(session.path(), p.as_path());
    assert_eq!(doc.saved_revision(), doc.revision());
}

#[test]
fn scenario_save_cleanly() {
    let dir = ScratchDir::new("save-cleanly");
    let content = b"# Header\n\nBody.\n";
    let p = dir.write("clean.md", content);
    let (mut session, mut doc) = Session::open(&p).expect("open");

    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    session.complete_save(&snapshot).expect("save");
    doc.mark_saved(snapshot.revision()).expect("mark saved");

    assert!(doc.is_clean());
    assert_eq!(bytes_at(&p), content.to_vec());
}

#[test]
fn scenario_save_while_edits_continue_during_asynchronous_write() {
    let dir = ScratchDir::new("save-async");
    let p = dir.write("async.md", b"initial\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    insert_at_start(&mut doc, "edit1 ");
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    let snap_rev = snapshot.revision();

    // Next edit arrives before write completes
    insert_at_start(&mut doc, "edit2 ");
    session.complete_save(&snapshot).expect("save complete");
    doc.mark_saved(snap_rev).expect("mark saved");

    assert_eq!(bytes_at(&p), b"edit1 initial\n".to_vec());
    assert_eq!(doc.saved_revision(), snap_rev);
    assert!(!doc.is_clean());
}

#[test]
fn scenario_save_disk_changes_between_save_request_and_replacement() {
    let dir = ScratchDir::new("save-conflict");
    let p = dir.write("conflict.md", b"base content\n");
    let (mut session, doc) = Session::open(&p).expect("open");

    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());

    // External process writes to file
    std::fs::write(&p, b"external change\n").expect("write external");

    let err = session
        .complete_save(&snapshot)
        .expect_err("conflict expected");
    assert!(matches!(err, AppError::Save(FsError::Conflict { .. })));
    assert_eq!(bytes_at(&p), b"external change\n".to_vec());
}

#[test]
fn scenario_save_permission_denied() {
    let dir = ScratchDir::new("save-perm");
    let p = dir.write("readonly.md", b"data\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    // Make parent directory read-only so temp file creation fails with PermissionDenied
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555));
    }
    #[cfg(not(unix))]
    {
        // Windows ignores the read-only attribute on a DIRECTORY for the
        // purpose of creating files inside it, so the unix trick above
        // establishes nothing here. Measured on editxr #97, the first time
        // this repository was ever tested on Windows: the temp file was
        // created, the save succeeded, and this test's `res.is_err()` failed.
        //
        // The attribute IS honoured on a FILE, and a save finishes with
        // `fs::rename(temp, target)` (editxr-fs/src/save.rs), which Windows
        // refuses when the destination is read-only. Setting it on the target
        // denies the same operation for the same reason, so the requirement
        // stays covered on Windows rather than being gated away.
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_readonly(true);
        let _ = std::fs::set_permissions(&p, perms);
    }

    insert_at_start(&mut doc, "new data ");
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    let res = session.complete_save(&snapshot);

    // Restore permissions for cleanup
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755));
    }
    #[cfg(not(unix))]
    {
        // Clear it on the same path it was set on, or ScratchDir's cleanup
        // cannot remove the file.
        let mut restore_perms = std::fs::metadata(&p).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        restore_perms.set_readonly(false);
        let _ = std::fs::set_permissions(&p, restore_perms);
    }

    assert!(res.is_err());
}

#[test]
fn scenario_save_preserve_unchanged_bytes_outside_edited_ranges() {
    let dir = ScratchDir::new("save-preserve-outside");
    let original = b"# Header\n\nParagraph 1.\n\nParagraph 2.\n\nFooter.\n";
    let p = dir.write("preserve.md", original);
    let (mut session, mut doc) = Session::open(&p).expect("open");

    insert_at_start(&mut doc, "Note: ");
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    session.complete_save(&snapshot).expect("save");

    let written = bytes_at(&p);
    assert!(written.starts_with(b"Note: # Header"));
    assert!(written.ends_with(b"Paragraph 2.\n\nFooter.\n"));
}

#[test]
fn scenario_save_revision_n_while_editing_reaches_n_plus_3() {
    let dir = ScratchDir::new("save-n-plus-3");
    let p = dir.write("nplus3.md", b"base\n");
    let (mut session, mut doc) = Session::open(&p).expect("open");

    insert_at_start(&mut doc, "1 ");
    let snapshot = SaveSnapshot::new(doc.rope().clone(), doc.revision());
    let n = snapshot.revision();

    insert_at_start(&mut doc, "2 ");
    insert_at_start(&mut doc, "3 ");
    insert_at_start(&mut doc, "4 ");

    session.complete_save(&snapshot).expect("complete save");
    doc.mark_saved(n).expect("mark saved");
    assert_eq!(doc.saved_revision(), n);
    assert_eq!(doc.revision(), n.next().next().next());
    assert!(!doc.is_clean());
    assert_eq!(bytes_at(&p), b"1 base\n".to_vec());
}

// EX-108-B1 RED1: Session throws away the canonical path load() computed
// (session.rs:75-84 keeps `loaded.path()`, the as-given path). The
// reducer's PathKey comparison is exact equality (reducer.rs:1122), so
// feeding the as-given path would silently disable external-modify
// detection.
// traceability: untraced - EX-108-B1 RED1, no canonical-path accessor until B1 lands one
#[test]
fn open_reports_the_resolved_canonical_path_not_the_path_as_given() {
    let dir = ScratchDir::new("open-canonical");
    let canonical = dir.write("doc.md", b"body\n");
    // A path that reaches the same file without BEING that path.
    //
    // The first draft of this used a redundant `.` component, and CI proved
    // that is not a gap at all: `PathBuf` equality compares COMPONENTS, and
    // `Path::components()` drops a `.`, so `dir/./doc.md == dir/doc.md` and
    // the guard below fired on its own fixture. A `..` back out of a real
    // subdirectory is a genuine difference, because `components()` keeps
    // `ParentDir`, and `canonicalize` still resolves it to the same file.
    //
    // It also needs no symlink, which would want privileges on the Windows
    // leg added in #131, and no `std::env::set_current_dir`, which would
    // mutate the whole process's working directory while other tests run on
    // other threads.
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).expect("create nested dir");
    let given = nested.join("..").join("doc.md");
    assert_ne!(
        given, canonical,
        "the fixture must actually open a canonical-form gap"
    );

    let (session, _document) = Session::open(&given).expect("open");

    // MISSING API: `Session` has no accessor for the canonical path.
    // crates/editxr-app/src/session.rs:60-64 holds only `path`,
    // `document`, and `identity`, so this line does not compile today.
    let resolved = session.resolved_path();

    assert!(
        resolved.is_absolute(),
        "the canonical path must be absolute: {resolved:?}"
    );
    assert_eq!(
        resolved,
        std::fs::canonicalize(&canonical)
            .expect("canonicalize fixture")
            .as_path(),
        "Session must report the same canonical path editxr-fs already computed"
    );
}

// EX-108-B1 RED3: the reducer refuses an open whose generation has not
// STRICTLY advanced -- `open_generation <= state.last_open_generation`
// rejects (reducer.rs:421-424), and `EditorState::default()` starts both
// high-water marks at 0.
//
// So the property worth pinning is MONOTONICITY, not a lower bound. An
// earlier draft of this test passed `1, 1, 1` in and asserted the result was
// `>= 1`, which asserts its own arguments: an implementation that echoed its
// parameters would pass it while minting the same generation on every open,
// and the reducer would refuse the second open at runtime with nothing red.
// Two opens through one sequence must produce strictly increasing values,
// and that cannot be satisfied by echoing a constant.
// traceability: untraced - EX-108-B1 RED3, nothing mints open generations until B1 does
#[test]
fn successive_opens_mint_strictly_advancing_generations() {
    let dir = ScratchDir::new("open-loaded-generations");
    let p = dir.write("doc.md", b"body\n");

    // DESIGN CORRECTION (EX-108-B1 GREEN): the committed RED test called
    // `open_loaded(&p, &mut seq)` -- a path -- twice, which would read the
    // same file from disk twice. That is two independent reads that could
    // observe different bytes and hand the reducer an `OpenLoaded` silently
    // disagreeing with the `Session` production code keeps next to it.
    // `open_loaded` instead takes an already-open `Session`, so the file is
    // read exactly once and both mints below describe that one read. The
    // shape is otherwise unchanged -- a sequence the caller advances --
    // because the property under test is that two opens differ, not any
    // particular signature.
    let (session, document) = Session::open(&p).expect("open");
    let mut seq = OpenSequence::new();
    let first = open_loaded(&session, &document, &mut seq, false);
    let second = open_loaded(&session, &document, &mut seq, false);

    assert!(
        first.document_key.open_generation >= 1,
        "the reducer rejects generation 0; the first open must already have advanced"
    );
    assert!(
        second.document_key.open_generation > first.document_key.open_generation,
        "a second open must advance past the first, or reducer.rs:421 refuses it"
    );
    assert!(
        second.path_key.path_generation > first.path_key.path_generation,
        "path_generation carries the same strict-advance rule as open_generation"
    );
    assert_eq!(
        first.document_key.editor_instance_id, second.document_key.editor_instance_id,
        "one process is one editor instance; reducer.rs:415-419 rejects a foreign one"
    );
}

// EX-108-B1: the canonical-path fix is only worth something if the code that
// builds the `PathKey` actually uses it.
// `open_reports_the_resolved_canonical_path_not_the_path_as_given` above pins
// what `Session::resolved_path` returns; nothing pinned its CONSUMER, so
// `open_loaded` could quietly go back to `session.path()` -- the exact defect
// this task found -- with every other test in the suite still green. `reduce`
// compares `PathKey.canonical_path` against the watcher's path by exact
// equality and returns with no effect on a mismatch, so that regression would
// disable external-modify detection and report nothing anywhere.
// traceability: untraced - EX-108-B1, PathKey must carry the canonical path
#[test]
fn open_loaded_binds_the_path_key_to_the_canonical_path() {
    let dir = ScratchDir::new("open-loaded-canonical");
    let canonical = dir.write("doc.md", b"body\n");
    // The same canonical-form gap `open_reports_the_resolved_canonical_path_
    // not_the_path_as_given` uses, and for the same reason; see the comment
    // there for why it is a `..` out of a real subdirectory and not the `.`
    // both tests were first written with.
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).expect("create nested dir");
    let given = nested.join("..").join("doc.md");
    assert_ne!(
        given, canonical,
        "the fixture must actually open a canonical-form gap"
    );

    let (session, document) = Session::open(&given).expect("open");
    let mut seq = OpenSequence::new();
    let loaded = open_loaded(&session, &document, &mut seq, false);
    let expected = canonical.canonicalize().expect("canonicalize fixture");

    assert_eq!(
        loaded.path_key.canonical_path, expected,
        "open_loaded must bind PathKey to the resolved path, not as given"
    );
    assert_ne!(
        loaded.path_key.canonical_path, given,
        "the as-given path would silently disable external-modify detection"
    );
}

// traceability: untraced - EX-108-B1-5, OpenLoaded must preserve read_only flag
#[test]
fn open_loaded_preserves_read_only_flag() {
    let dir = ScratchDir::new("open-loaded-readonly");
    let p = dir.write("doc.md", b"body\n");
    let (session, document) = Session::open(&p).expect("open");
    let mut seq = OpenSequence::new();
    let ro_true = open_loaded(&session, &document, &mut seq, true);
    assert!(
        ro_true.read_only,
        "open_loaded with read_only=true must set read_only on OpenLoaded"
    );
    let ro_false = open_loaded(&session, &document, &mut seq, false);
    assert!(
        !ro_false.read_only,
        "open_loaded with read_only=false must set read_only=false on OpenLoaded"
    );
}

// traceability: untraced - F-017 IPC heading anchors remain session-private across save and reopen (EX-409)
#[test]
fn saved_document_does_not_reload_ipc_heading_anchors() {
    let dir = ScratchDir::new("ipc-anchors-not-persisted");
    let path = dir.write("doc.md", b"intro\n# H\n");
    let (mut session, document) = Session::open(&path).expect("open");
    let mut seq = OpenSequence::new();
    let loaded = open_loaded(&session, &document, &mut seq, false);
    let mut state = EditorState::default();
    assert!(reduce(&mut state, AppCommand::OpenInstalled(Box::new(loaded))).is_empty());
    let reply = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("reader".into()),
            request_id: "block".into(),
            request: RpcRequest::DocumentGetBlock {
                block_id: "blk_head_1".into(),
            },
        }),
    );
    let [Effect::SendRpc { body, .. }] = reply.as_slice() else {
        panic!("one RPC reply required: {reply:?}");
    };
    assert!(body.contains("__editxr.ipc."), "{body}");
    assert_eq!(state.anchors.len(), 1);
    let snapshot = SaveSnapshot::new(state.document.rope().clone(), state.document.revision());
    session.complete_save(&snapshot).expect("save");
    assert_eq!(bytes_at(&path), b"intro\n# H\n");
    let (reopened_session, reopened_document) = Session::open(&path).expect("reopen");
    let reopened = open_loaded(&reopened_session, &reopened_document, &mut seq, false);
    assert!(
        reopened.anchors.is_empty(),
        "disk open cannot restore IPC anchors"
    );
    assert_eq!(
        std::fs::read_dir(dir.path())
            .expect("list save outputs")
            .count(),
        1
    );
}
