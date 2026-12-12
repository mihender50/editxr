//! Tests for bounded recovery diagnostic backlog without blocking checkpoint jobs (Refs #253, EWQ-01..EWQ-04).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::*;
use crate::testutil::ScratchDir;
use editxr_fs::recovery::read_recovery_envelope;

fn test_header(canonical_path: PathBuf) -> RecoveryEnvelopeHeader {
    RecoveryEnvelopeHeader {
        session_id: "ewq-253-private-session".into(),
        editor_version: "test".into(),
        schema_version: editxr_fs::CURRENT_SCHEMA_VERSION,
        canonical_path,
        buffer_revision: 1,
        saved_revision: 0,
        base_disk_len: 0,
        base_disk_modified_secs: None,
        base_disk_checksum: None,
        base_disk_sha256: None,
        payload_bytes: 0,
        payload_checksum: String::new(),
        timestamp_ms: 0,
    }
}

fn submit_until_accepted(worker: &RecoveryWorker, mut job: RecoveryJob, deadline: Duration) {
    let start = Instant::now();
    loop {
        match worker.try_submit(job) {
            Ok(()) => return,
            Err(returned) => {
                assert!(
                    start.elapsed() < deadline,
                    "timed out submitting recovery job within {deadline:?}"
                );
                job = *returned;
                std::thread::yield_now();
            }
        }
    }
}

fn finish_and_join(worker: &mut RecoveryWorker) {
    drop(worker.jobs.take());
    if let Some(handle) = worker.handle.take() {
        handle
            .join()
            .expect("recovery worker thread must join cleanly");
    }
}

fn drain_all_errors(worker: &RecoveryWorker) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(err) = worker.try_error() {
        out.push(err);
    }
    out
}

/// Build two owned fixture paths under `dir` whose `std::fs::remove_file` calls fail with
/// distinguishable OS errors (never `NotFound`).
fn two_distinct_failing_delete_paths(dir: &ScratchDir) -> ((PathBuf, String), (PathBuf, String)) {
    let reg_parent = dir.write("owned-regular-parent", b"not-a-dir");
    let enotdir_path = reg_parent.join("child.exr");
    let err_enotdir = std::fs::remove_file(&enotdir_path)
        .expect_err("remove_file below regular file must fail")
        .to_string();

    let subdir_path = dir.path().join("owned-subdir");
    std::fs::create_dir_all(&subdir_path).expect("create owned subdir");
    let err_subdir = std::fs::remove_file(&subdir_path)
        .expect_err("remove_file on directory must fail")
        .to_string();

    assert_ne!(
        err_enotdir, err_subdir,
        "fixture error kinds must be distinguishable"
    );
    ((enotdir_path, err_enotdir), (subdir_path, err_subdir))
}

// traceability: untraced - bounded recovery diagnostic transport (EX-253)
// mutant: M1 restore unbounded error mpsc transport -> retains 20 individual messages instead of 8 + 1 summary.
#[test]
fn ewq_01_failure_burst_retention_and_accounting() {
    let dir = ScratchDir::new("ewq-01-burst");
    let ((path_a, err_a), (path_b, err_b)) = two_distinct_failing_delete_paths(&dir);

    // First 8 failing jobs interleave both distinguishable error kinds with an initial sentinel
    // (`path_b`), while jobs 8..20 all use `path_a`. Retaining the last 8 instead of the first 8
    // would produce all `err_a` and fail the exact FIFO assertion.
    let first_eight_kinds = [true, false, true, true, false, true, false, true];
    let expected_first_eight: Vec<String> = first_eight_kinds
        .iter()
        .map(|use_b| if *use_b { err_b.clone() } else { err_a.clone() })
        .collect();

    let mut worker = RecoveryWorker::spawn();
    for idx in 0..20usize {
        let target = if first_eight_kinds.get(idx).copied().unwrap_or(false) {
            path_b.clone()
        } else {
            path_a.clone()
        };
        submit_until_accepted(
            &worker,
            RecoveryJob::Delete(target),
            Duration::from_secs(10),
        );
    }
    finish_and_join(&mut worker);

    let drained = drain_all_errors(&worker);
    assert_eq!(
        drained.len(),
        9,
        "20 failing jobs without polling must yield 8 individual messages plus 1 coalesced summary, got {}: {drained:?}",
        drained.len()
    );
    assert_eq!(
        &drained[..8],
        expected_first_eight.as_slice(),
        "first 8 individual failure messages must be retained in exact FIFO order"
    );
    let summary = &drained[8];
    assert!(
        summary.contains("12") && summary.contains("additional recovery errors"),
        "9th message must report 12 additional recovery errors: {summary:?}"
    );
    assert_eq!(worker.try_error(), None);
}

// traceability: untraced - bounded recovery diagnostic transport (EX-253)
// mutant: M3 discard/reset excess counts without a report, including on an empty receiver -> fails empty-queue summary assertion.
#[test]
fn ewq_02_overflow_summary_survives_empty_individual_queue() {
    let dir = ScratchDir::new("ewq-02-overflow-summary");
    let ((path_a, err_a), (path_b, err_b)) = two_distinct_failing_delete_paths(&dir);

    let mut worker = RecoveryWorker::spawn();
    let mut expected_first_eight = Vec::with_capacity(8);
    for idx in 0..15usize {
        let (target, expected_err) = if idx % 2 == 0 {
            (path_b.clone(), err_b.clone())
        } else {
            (path_a.clone(), err_a.clone())
        };
        if idx < 8 {
            expected_first_eight.push(expected_err);
        }
        submit_until_accepted(
            &worker,
            RecoveryJob::Delete(target),
            Duration::from_secs(10),
        );
    }
    finish_and_join(&mut worker);

    let mut drained_individuals = Vec::with_capacity(8);
    for step in 0..8usize {
        let msg = worker
            .try_error()
            .unwrap_or_else(|| panic!("expected retained individual message at step {step}"));
        drained_individuals.push(msg);
    }
    assert_eq!(drained_individuals, expected_first_eight);

    // All 8 retained individual messages have now been drained; the individual queue is empty,
    // and the pending excess count (15 - 8 = 7) must still be reported on the next poll.
    let summary = worker
        .try_error()
        .expect("pending excess count must remain reportable after individual queue empties");
    assert!(
        summary.contains('7') && summary.contains("additional recovery errors"),
        "expected summary reporting 7 additional recovery errors, got {summary:?}"
    );
    assert_eq!(
        worker.try_error(),
        None,
        "coalesced excess count must be cleared once reported"
    );
}

// traceability: untraced - bounded recovery diagnostic transport (EX-253)
// mutant: M2 block the full-retention path waiting for a diagnostic consumer -> child hangs before sentinel/join and fails parent deadline assertion.
#[test]
fn ewq_03_full_diagnostics_does_not_block_sentinel_or_join() {
    if let Some(child_dir) = std::env::var_os("EDITXR_EWQ03_CHILD_DIR") {
        let base = PathBuf::from(child_dir);
        let ready_file = base.join("ready.txt");
        let phase_file = base.join("phase.txt");
        let sentinel_path = base.join("sentinel.exr");
        std::fs::write(&sentinel_path, b"pending-sentinel").expect("write sentinel");

        let reg_parent = base.join("owned-regular");
        std::fs::write(&reg_parent, b"file").expect("write regular parent");
        let failing_path = reg_parent.join("child.exr");

        let mut worker = RecoveryWorker::spawn();
        std::fs::write(&phase_file, b"SPAWNED").expect("write phase");
        std::fs::write(&ready_file, b"READY").expect("write ready");

        std::fs::write(&phase_file, b"SUBMITTING_OVERFLOW_BURST").expect("write phase");
        for _ in 0..12usize {
            submit_until_accepted(
                &worker,
                RecoveryJob::Delete(failing_path.clone()),
                Duration::from_secs(5),
            );
        }

        std::fs::write(&phase_file, b"SUBMITTING_SENTINEL").expect("write phase");
        submit_until_accepted(
            &worker,
            RecoveryJob::Delete(sentinel_path.clone()),
            Duration::from_secs(5),
        );

        std::fs::write(&phase_file, b"CLOSING_AND_JOINING").expect("write phase");
        finish_and_join(&mut worker);

        assert!(
            !sentinel_path.exists(),
            "sentinel Delete job must be processed even when diagnostics are never drained"
        );
        let drained = drain_all_errors(&worker);
        assert_eq!(drained.len(), 9, "expected 8 retained errors + 1 summary");
        assert!(
            drained[8].contains('4') && drained[8].contains("additional recovery errors"),
            "expected summary for 4 excess failures, got {:?}",
            drained[8]
        );
        std::fs::write(&phase_file, b"DONE").expect("write phase");
        return;
    }

    let dir = ScratchDir::new("ewq-03-child-harness");
    let ready_file = dir.path().join("ready.txt");
    let phase_file = dir.path().join("phase.txt");
    let exe = std::env::current_exe().expect("current test executable");

    let mut child = std::process::Command::new(exe)
        .arg("--exact")
        .arg("recovery_worker::recovery_error_queue_tests::ewq_03_full_diagnostics_does_not_block_sentinel_or_join")
        .arg("--nocapture")
        .env("EDITXR_EWQ03_CHILD_DIR", dir.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn owned ewq_03 child");

    let ready_deadline = Instant::now() + Duration::from_secs(15);
    while !ready_file.exists() {
        if let Some(status) = child.try_wait().expect("try_wait before ready") {
            panic!("ewq_03 child exited before signaling readiness: {status}");
        }
        if Instant::now() >= ready_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ewq_03 child did not signal readiness within 15s");
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let work_deadline = Instant::now() + Duration::from_secs(6);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait after ready") {
            break status;
        }
        if Instant::now() >= work_deadline {
            let _ = child.kill();
            let _ = child.wait();
            let phase = std::fs::read_to_string(&phase_file).unwrap_or_else(|_| "UNKNOWN".into());
            panic!("ewq_03 owned child blocked at phase {phase:?} waiting for diagnostic consumer");
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    assert!(status.success(), "ewq_03 child failed with status {status}");
    let phase = std::fs::read_to_string(&phase_file).expect("read final phase");
    assert_eq!(phase, "DONE");
    assert!(!dir.path().join("sentinel.exr").exists());
}

// traceability: untraced - bounded recovery diagnostic transport (EX-253)
// mutant: M4 suppress errors entirely -> fails exact single-error text assertion.
#[test]
fn ewq_04_single_error_text_and_success_silence() {
    let dir = ScratchDir::new("ewq-04-single-and-silence");
    let ((failing_delete_path, expected_delete_err), _) = two_distinct_failing_delete_paths(&dir);

    let mut worker = RecoveryWorker::spawn();
    let checkpoint_path = dir.path().join("good-checkpoint.exr");
    let doc_path = dir.path().join("doc.md");
    let payload = "Single-error and success silence control\n";
    let rope = DocumentRope::from_bytes(payload.as_bytes()).expect("valid utf-8 rope");

    // 1. Successful Write and Delete (plus NotFound Delete) emit no diagnostic error.
    submit_until_accepted(
        &worker,
        RecoveryJob::Write {
            path: checkpoint_path.clone(),
            header: Box::new(test_header(doc_path.clone())),
            rope: rope.clone(),
        },
        Duration::from_secs(10),
    );
    // Submit a single failing Delete so when we join or poll after it we also know the preceding
    // Write completed in FIFO job order on the single worker thread.
    submit_until_accepted(
        &worker,
        RecoveryJob::Delete(failing_delete_path.clone()),
        Duration::from_secs(10),
    );
    // Also submit a NotFound Delete (which must succeed silently).
    submit_until_accepted(
        &worker,
        RecoveryJob::Delete(dir.path().join("nonexistent-notfound.exr")),
        Duration::from_secs(10),
    );
    finish_and_join(&mut worker);

    let record = read_recovery_envelope(&checkpoint_path).expect("checkpoint written");
    assert_eq!(record.payload, payload.as_bytes());
    assert_eq!(record.header.canonical_path, doc_path);

    let errors = drain_all_errors(&worker);
    assert_eq!(
        errors,
        vec![expected_delete_err],
        "single failure without overflow must preserve exact OS error text and successful jobs must stay silent"
    );

    // 2. try_submit returns ownership of the RecoveryJob when disconnected or unavailable.
    let returned = worker
        .try_submit(RecoveryJob::Delete(checkpoint_path.clone()))
        .expect_err("disconnected worker must return job ownership");
    assert!(matches!(*returned, RecoveryJob::Delete(ref p) if p == &checkpoint_path));

    let unavailable = RecoveryWorker::unavailable_for_test();
    assert_eq!(unavailable.try_error(), None);
    let returned_unavail = unavailable
        .try_submit(RecoveryJob::Delete(checkpoint_path.clone()))
        .expect_err("unavailable worker must return job ownership");
    assert!(matches!(*returned_unavail, RecoveryJob::Delete(ref p) if p == &checkpoint_path));
}
