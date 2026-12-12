//! Integration tests for the effect executor (editxr #108, part (ii)).
//!
//! # This RED is a missing-API red, on purpose
//!
//! `crates/editxr-app/src/effect_executor.rs` does not exist yet. This file
//! will not compile until the next commit creates it, which is a deliberate
//! exception to the usual rule that a red must be behavioural: there is no
//! behaviour to assert against yet, only an API shape that does not exist.
//! From the next commit onward every assertion here is behavioural again.
//!
//! # traceability
//!
//! No row in `spec/traceability/features.yaml` owns "an emitted `Effect` gets
//! applied". `effect.rs` and `effect_executor.rs` are never named as modules
//! anywhere in that file. The rows whose `modules:` list `reducer.rs` each own
//! one specific reducer-driven behaviour (F-010 Context Menu, F-013 External
//! File Clean Reload, F-014 Dirty File Conflict, F-016 Git/Worktree Status,
//! F-033 New/Untitled Document, F-034 Close/Quit/Dirty Exit, F-042 Read-Only
//! Mode, F-044 External Rename/Delete, F-049 Accessibility/Keyboard Parity),
//! not the generic execution contract this PR adds. F-001 (Open Document) and
//! F-002 (Save Document) are the closest in subject matter, but their
//! `modules:` list `crates/editxr-app/src/session.rs`, not `reducer.rs` or
//! `effect.rs`: their tests exercise `Session::open` / `Session::save` calling
//! `editxr-fs` directly, a different code path from the reducer's `Effect`
//! vocabulary this executor applies. So every test below is
//! `// traceability: untraced`.
//!
//! # Assumed API (the GREEN step builds exactly this)
//!
//! ```ignore
//! // crates/editxr-app/src/effect_executor.rs
//! pub struct EffectExecutor;
//!
//! #[derive(Debug)]
//! pub enum EffectOutcome {
//!     Read { path: PathBuf, bytes: Vec<u8> },
//!     Wrote { path: PathBuf },
//! }
//!
//! pub fn apply(effect: &Effect) -> Result<EffectOutcome, AppError>;
//! ```
//!
//! `AppError` (`crates/editxr-app/src/error.rs`) gains two variants the GREEN
//! step must add, since today's `AppError` has no member that fits either
//! case:
//!
//! ```ignore
//! Read(editxr_fs::FsError),       // ReadFile failures; distinct from Open,
//!                                  // which is Session-level and says "no
//!                                  // session exists" - a raw ReadFile effect
//!                                  // has no session to not-exist.
//! Unsupported(&'static str),      // an Effect variant this executor does
//!                                  // not implement; carries the variant's
//!                                  // name so the caller can log it instead
//!                                  // of the effect silently vanishing.
//! ```
//!
//! `WriteFile` failures reuse the existing `AppError::Save(FsError)` variant,
//! since the mapping from `WriteExpectation` to `editxr_fs::save::Expected`
//! and on to `editxr_fs::save::save` is exactly the save path `AppError::Save`
//! already names.
//!
//! # `WriteExpectation::Existing` is now exercised, per ADR-003
//!
//! `effect_executor.rs` today reports `AppError::Unsupported("WriteFile(Existing)")`
//! for every `Existing` expectation, and its doc comment explains why: core's
//! `DiskIdentity` and `editxr_fs::FileIdentity` are different types, and
//! `FileIdentity`'s fields are private. ADR-003 already prescribes the fix:
//!
//! > `content_sha256` is the separately measured content hash when
//! > available; existing `editxr-fs::FileIdentity` comparison remains the
//! > save conflict gate and still misses same-length/same-tick writes. The
//! > IO adapter maps to/from its private `FileIdentity` through a reviewed
//! > accessor or equivalent explicit conversion. `editxr-core` imports no
//! > `editxr-fs` type.
//!
//! Two consequences follow. First, dropping `content_sha256` in the
//! conversion is not a weakening introduced by this PR: the ADR says
//! `FileIdentity` comparison *remains* the gate and already misses
//! same-length/same-tick writes, hash or no hash. Second,
//! `docs/architecture/dependency-direction.toml` allows
//! `editxr-fs -> editxr-core` (`[crates.editxr-fs] allowed = ["editxr-core",
//! "editxr-document"]`), so the conversion belongs in `editxr-fs` and core
//! still imports no fs type.
//!
//! The two tests below call `apply` with `WriteExpectation::Existing` and
//! assert on the returned value, so they are behavioural reds: both fail
//! today because `apply_write` refuses every `Existing` expectation
//! unconditionally, not because either test cannot compile.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use editxr_app::effect_executor::{apply, EffectOutcome};
use editxr_app::AppError;
use editxr_core::effect::{Effect, WriteExpectation};
use editxr_core::state::{DiskIdentity, DocumentKey, EffectId, PathKey, SignedUnixTime};
use editxr_document::{BufferRevision, DocumentRope};
use editxr_fs::FsError;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique directory that deletes itself and everything in it on drop.
///
/// `crates/editxr-app/src/testutil.rs` has a `ScratchDir` already, but it is
/// declared `#[cfg(test)] mod testutil;` (both private and test-cfg-gated) in
/// `crates/editxr-app/src/lib.rs`, so it is unreachable from an integration
/// test under `tests/`: an external test binary links the compiled library,
/// never its private, cfg(test)-only modules. `crates/editxr-app/tests/cli_
/// tests.rs` hits the same wall and works around it with its own inline
/// `TempFixture`, built from `std::env::temp_dir()` plus pid, nanoseconds and
/// a per-process counter. This struct copies that approach.
struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-effect-executor-test-{label}-{}-{nanos}-{n}",
            process::id()
        ));
        fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Builds a `WriteFile` effect for `target`, carrying `snapshot_bytes` and
/// `expected`. The document/path/effect identities are fixture values: no
/// test here asserts anything about them, only about what the executor did
/// on disk.
fn write_effect(target: &Path, snapshot_bytes: &[u8], expected: WriteExpectation) -> Effect {
    let rope = DocumentRope::from_bytes(snapshot_bytes).expect("valid fixture bytes");
    Effect::WriteFile {
        document_key: DocumentKey {
            editor_instance_id: 1,
            open_generation: 0,
        },
        path_key: PathKey {
            canonical_path: target.to_path_buf(),
            path_generation: 0,
        },
        effect_id: EffectId {
            editor_instance_id: 1,
            open_generation: 0,
            effect_sequence: 1,
        },
        snapshot_revision: BufferRevision::from_u64(1),
        expected,
        snapshot: Box::new(rope),
    }
}

/// Builds a `DiskIdentity` that honestly describes `path` as it is on disk
/// right now, field by field from `std::fs::metadata`.
///
/// `editxr-core`'s `state.rs` has no `impl DiskIdentity` block at all (only
/// `impl SignedUnixTime`), and nowhere else in the workspace constructs a
/// `DiskIdentity` from a path or from `std::fs::Metadata` either - every
/// other call site in `crates/editxr-core/tests/*.rs` writes the struct
/// literal with fabricated tag values for reducer-level tests that never
/// touch a real file. So this is the only honest way for a test that must
/// match a real file to produce one: read the same `std::fs::Metadata`
/// fields `editxr_fs::identity::FileIdentity::from_metadata` reads, and put
/// them in `DiskIdentity`'s own (public) fields. `content_sha256` is left
/// `None` because nothing here measures it, which is not a gap this test
/// introduces: see the file-level ADR-003 quote above.
fn disk_identity_for(path: &Path) -> DiskIdentity {
    let metadata = fs::metadata(path).expect("stat the file just written");
    DiskIdentity {
        len: metadata.len(),
        modified: metadata
            .modified()
            .ok()
            .map(SignedUnixTime::from_system_time),
        unix_ids: unix_ids(&metadata),
        content_sha256: Some(
            editxr_fs::identity::file_content_fingerprint(path)
                .expect("hash the file just written"),
        ),
    }
}

// Mirrors `editxr_fs::identity::unix_ids`, which is private to that crate:
// `(device, inode)` on Unix, `None` elsewhere. Duplicated here rather than
// exposed from `editxr-fs`, since this test only needs it to build a
// `DiskIdentity`, not a `FileIdentity`.
#[allow(clippy::unnecessary_wraps)]
#[cfg(unix)]
fn unix_ids(metadata: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn unix_ids(_metadata: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

// traceability: untraced - no features.yaml row owns effect execution;
// see the file-level comment above for the rows considered and why none
// of them fit.
#[test]
fn write_file_effect_with_new_expectation_creates_the_file() {
    let dir = ScratchDir::new("write-new");
    let target = dir.join("created.md");
    let contents: &[u8] = b"created by the effect executor\n";
    let effect = write_effect(&target, contents, WriteExpectation::New);

    let outcome = apply(&effect).expect("a New write to a fresh path must succeed");

    assert!(
        matches!(outcome, EffectOutcome::Wrote { ref path, .. } if path == &target),
        "got {outcome:?}"
    );
    let on_disk = fs::read(&target).expect("read back the written file");
    assert_eq!(on_disk, contents, "written bytes must match the snapshot");
}

// traceability: untraced - no features.yaml row owns effect execution; this is
// the reducer's WriteOutcome::VerifiedWritten(DiskIdentity) contract
// (crates/editxr-core/src/reducer.rs) actually being satisfiable from this
// executor. `EffectOutcome::Wrote` carries no identity at all today, only a
// `path` field, so this does not compile until the next commit adds one - a
// missing-API red, not merely a behavioural one, the same kind the file-level
// comment above already used for this file's first commit. A test that only
// checked the field's presence would pass for the wrong reason, which is why
// this compares the reported identity against a fresh, independent `stat` of
// the file the executor actually wrote.
#[test]
fn write_file_effect_reports_the_identity_of_the_file_as_written() {
    let dir = ScratchDir::new("write-identity");
    let target = dir.join("identity.md");
    let contents: &[u8] = b"written content whose identity the effect must report\n";
    let effect = write_effect(&target, contents, WriteExpectation::New);

    let outcome = apply(&effect).expect("a New write to a fresh path must succeed");

    let EffectOutcome::Wrote { disk_identity, .. } = outcome else {
        panic!("expected EffectOutcome::Wrote, got {outcome:?}");
    };

    // The comparison, not the field's mere presence, is what this test is for.
    let stat_after = disk_identity_for(&target);
    assert_eq!(
        disk_identity, stat_after,
        "must match the file on disk after the write"
    );
}

// traceability: untraced - no features.yaml row owns effect execution;
// see the file-level comment above. This is the Save As no-clobber
// contract from #118, now enforced by an executor instead of asserted
// only at the `editxr-fs::save` layer.
#[test]
fn write_file_effect_with_new_expectation_refuses_an_existing_path() {
    let dir = ScratchDir::new("write-new-clobber");
    let target = dir.join("existing.md");
    let original: &[u8] = b"original content, must survive untouched\n";
    fs::write(&target, original).expect("seed existing file");

    let attempted: &[u8] = b"an attempted overwrite that must be refused\n";
    let effect = write_effect(&target, attempted, WriteExpectation::New);

    let err = apply(&effect).expect_err("a New write onto an existing path must refuse");

    assert!(
        matches!(err, AppError::Save(FsError::AlreadyExists { .. })),
        "got {err:?}"
    );
    let on_disk = fs::read(&target).expect("read back the untouched file");
    assert_eq!(
        on_disk, original,
        "a refused write must leave the existing file untouched"
    );
}

// traceability: untraced - no features.yaml row owns effect execution;
// see the file-level comment above.
#[test]
fn read_file_effect_returns_the_contents() {
    let dir = ScratchDir::new("read");
    let target = dir.join("to-read.md");
    let contents: &[u8] = b"contents read back through the effect executor\n";
    fs::write(&target, contents).expect("seed file to read");

    let effect = Effect::ReadFile(target.clone());

    let outcome = apply(&effect).expect("reading an existing file must succeed");

    assert!(
        matches!(
            outcome,
            EffectOutcome::Read { ref path, ref bytes }
                if path == &target && bytes.as_slice() == contents
        ),
        "got {outcome:?}"
    );
}

// traceability: untraced - no features.yaml row owns effect execution;
// see the file-level comment above. A silent no-op here is how effects
// disappear into the void that #108 was filed about, so this asserts an
// explicit refusal rather than success or a panic.
#[test]
fn an_effect_the_executor_cannot_apply_is_reported_not_silently_dropped() {
    let effect = Effect::QueryGit(PathBuf::from("unsupported-effect-probe"));

    let err = apply(&effect).expect_err(
        "an effect the executor does not implement must be reported, not silently applied",
    );

    assert!(
        matches!(err, AppError::Unsupported("QueryGit")),
        "got {err:?}"
    );
}

// traceability: F-007-EVT-01 - a CopyClipboard effect is run through the
// clipboard fallback chain and hands back the OSC 52 sequence the terminal
// is owed; it used to answer `Unsupported`. EX-253 F4e/F4f.
#[test]
fn a_copy_clipboard_effect_runs_the_chain_and_returns_the_terminal_sequence() {
    let outcome =
        apply(&Effect::CopyClipboard("ell".to_owned())).expect("the chain takes a small payload");
    // Read through Debug so this names no variant: the assertion is on what
    // the effect produced, and compiles against a tree that has no
    // `Copied` yet.
    let shown = format!("{outcome:?}");
    // "ell" in base64 is "ZWxs"; tmux wraps the same payload.
    assert!(shown.contains("52;c;ZWxs"), "{shown}");

    let too_big = "a".repeat(100_001);
    assert!(
        matches!(
            apply(&Effect::CopyClipboard(too_big)),
            Err(AppError::Unsupported(_))
        ),
        "a payload over the limit is reported, not dropped"
    );
}

// traceability: untraced - no features.yaml row owns effect execution;
// see the file-level comment above. ADR-003 says the IO adapter maps
// `DiskIdentity` to `editxr_fs::FileIdentity` through a reviewed accessor
// or equivalent explicit conversion; this asserts the `New` half of that
// promise once it exists: a write whose recorded identity still matches
// the file on disk must go through, exactly like `save_as_existence.rs`'s
// declared-expectation contract but exercised through the executor.
// Today `apply_write` refuses every `Existing` expectation unconditionally
// with `AppError::Unsupported("WriteFile(Existing)")`, so this fails on
// the `expect` below rather than compiling to nothing.
#[test]
fn write_file_effect_with_existing_expectation_writes_when_the_identity_still_matches() {
    let dir = ScratchDir::new("write-existing-match");
    let target = dir.join("existing-match.md");
    let original: &[u8] = b"original content before the matching write\n";
    fs::write(&target, original).expect("seed existing file");

    let identity = disk_identity_for(&target);
    let new_bytes: &[u8] = b"new content written because the identity still matches\n";
    let effect = write_effect(&target, new_bytes, WriteExpectation::Existing(identity));

    let outcome =
        apply(&effect).expect("a write whose Existing identity still matches must succeed");

    assert!(
        matches!(outcome, EffectOutcome::Wrote { ref path, .. } if path == &target),
        "got {outcome:?}"
    );
    let on_disk = fs::read(&target).expect("read back the written file");
    assert_eq!(on_disk, new_bytes, "written bytes must match the snapshot");
}

// traceability: untraced - no features.yaml row owns effect execution;
// see the file-level comment above. This is F-002-EVT-02's save-conflict
// gate actually gating through the executor, not merely asserted at the
// `editxr_fs::save` layer directly. `editxr_fs::save::save_inner` already
// returns `FsError::Conflict` when a recorded `FileIdentity` no longer
// matches what is on disk (`crates/editxr-fs/src/save.rs`); once ADR-003's
// conversion exists, that is the error this path must surface. Today
// `apply_write` returns `AppError::Unsupported("WriteFile(Existing)")` for
// every `Existing` expectation regardless of whether the identity still
// matches, so the exact-variant assertion below fails for the right
// reason rather than merely observing "some `Err`" that would pass today
// for the wrong reason.
#[test]
fn write_file_effect_with_existing_expectation_refuses_when_the_file_changed_underneath() {
    let dir = ScratchDir::new("write-existing-stale");
    let target = dir.join("existing-stale.md");
    let original: &[u8] = b"original content captured before the change\n";
    fs::write(&target, original).expect("seed existing file");

    let identity = disk_identity_for(&target);

    let changed: &[u8] = b"changed on disk underneath the captured identity, longer body\n";
    fs::write(&target, changed).expect("modify the file underneath the identity");

    let attempted: &[u8] = b"an attempted write that must be refused\n";
    let effect = write_effect(&target, attempted, WriteExpectation::Existing(identity));

    let err = apply(&effect).expect_err("a stale Existing identity must refuse the write");

    assert!(
        matches!(err, AppError::Save(FsError::Conflict { .. })),
        "got {err:?}"
    );
    let on_disk = fs::read(&target).expect("read back the untouched file");
    assert_eq!(
        on_disk, changed,
        "a refused write must leave the changed-underneath file untouched"
    );
}

// traceability: F-012 - bounded RenderDiagram effect executes mermaid preview off-thread
#[test]
fn render_diagram_effect_returns_bounded_mermaid_preview() {
    let _worker = editxr_app::diagram_scheduler::serial_diagram_worker_for_tests();
    let effect = Effect::RenderDiagram {
        language: "mermaid".to_string(),
        source: "graph TD\nA --> B\n".to_string(),
    };

    let outcome = apply(&effect).expect("RenderDiagram must be implemented in the app executor");

    let EffectOutcome::DiagramRendered { text } = outcome else {
        panic!("expected DiagramRendered, got {outcome:?}");
    };
    assert!(
        text.contains('┌') && text.contains("│ A │"),
        "preview text must draw the diagram nodes as boxes"
    );
    assert!(text.contains('A'), "preview must include diagram node A");
}

// traceability: F-012-UNW-01 - unsupported diagram language fails safely without shell execution
#[test]
fn render_diagram_unsupported_language_returns_diagram_failed() {
    let _worker = editxr_app::diagram_scheduler::serial_diagram_worker_for_tests();
    let effect = Effect::RenderDiagram {
        language: "plantuml".to_string(),
        source: "Alice -> Bob".to_string(),
    };

    let outcome = apply(&effect).expect("RenderDiagram must be handled by the app executor");

    let EffectOutcome::DiagramFailed { reason } = outcome else {
        panic!("expected DiagramFailed for unsupported language, got {outcome:?}");
    };
    assert!(
        reason.contains("unsupported") || reason.contains("unavailable"),
        "reason must describe safe rejection: {reason}"
    );
}

// traceability: F-012-UNW-01 - malformed diagram input fails safely in the executor
#[test]
fn render_diagram_malformed_mermaid_returns_diagram_failed() {
    let _worker = editxr_app::diagram_scheduler::serial_diagram_worker_for_tests();
    let effect = Effect::RenderDiagram {
        language: "mermaid".to_string(),
        source: "graph TD\n[[[not valid mermaid".to_string(),
    };

    let outcome = apply(&effect).expect("RenderDiagram must be handled by the app executor");

    let EffectOutcome::DiagramFailed { reason } = outcome else {
        panic!("expected DiagramFailed for rejected source, got {outcome:?}");
    };
    assert!(
        reason.contains("rejected") || reason.contains("unavailable"),
        "reason must describe bounded rejection: {reason}"
    );
}

// traceability: untraced - #253 OQ11 Save-as-copy executor witness
#[test]
fn write_copy_writes_the_snapshot_to_a_new_path_and_leaves_no_temp() {
    let dir = ScratchDir::new("write-copy");
    let target = dir.join("copy.md");
    let effect = Effect::WriteCopy {
        copy_path: target.clone(),
        snapshot: Box::new(DocumentRope::from_bytes(b"copied bytes\n").unwrap()),
    };
    let outcome = apply(&effect).expect("a copy to a new path succeeds");
    assert!(matches!(outcome, EffectOutcome::WroteCopy { .. }));
    assert_eq!(fs::read(&target).unwrap(), b"copied bytes\n");
    let names: Vec<_> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no temp file may be left behind: {names:?}");
}

// traceability: untraced - #253 OQ11 Save-as-copy never clobbers
#[test]
fn write_copy_refuses_an_existing_destination_and_keeps_its_bytes() {
    let dir = ScratchDir::new("write-copy-noclobber");
    let target = dir.join("exists.md");
    fs::write(&target, b"precious\n").unwrap();
    let effect = Effect::WriteCopy {
        copy_path: target.clone(),
        snapshot: Box::new(DocumentRope::from_bytes(b"new\n").unwrap()),
    };
    let err = apply(&effect).expect_err("an existing destination must be refused");
    assert!(matches!(err, AppError::Save(_)), "got {err:?}");
    assert_eq!(fs::read(&target).unwrap(), b"precious\n");
}
