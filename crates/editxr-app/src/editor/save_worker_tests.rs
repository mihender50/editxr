//! Tests for editxr #254, first slice: `Effect::WriteFile` runs on ADR-013's
//! dedicated file-save worker, never on the event-loop thread.
//!
//! Each test drives the real interactive `loop_step` with real key events and
//! swaps in a worker whose write is GATED: it blocks on a channel until the test
//! releases it. That makes "the event loop is not blocked by a save"
//! deterministic rather than a timing guess. The writer behind the gate is the
//! production one (`write_snapshot`, i.e. `editxr_fs::save`), so the bytes that
//! land are the real ones.

use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::tests::{create_test_app, settle_saves};
use super::*;
use crate::effect_executor::write_snapshot;
use crate::save_worker::{SaveWorker, FILE_EFFECT_CAPACITY};

/// How long the test thread waits for the app thread to report a step. A
/// step that takes this long means the event loop was blocked.
const STEP_DEADLINE: Duration = Duration::from_secs(10);

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("the fixtures are UTF-8")
}

/// One pass of the real interactive loop with `key` (or nothing) as the next
/// terminal event.
fn step(app: &mut EditorApp, key: Option<&str>) {
    let mut screen = Screen::default();
    let mut paint = |_: &Frame| Ok(());
    let mut once = Some(key.map(|k| InputEvent::Key(k.to_owned())));
    let mut next = |_: Duration| Ok(once.take().flatten());
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next).expect("one loop pass");
}

/// A worker whose write waits for one `()` on `release` per job, then runs
/// the production write.
fn gated_worker(release: mpsc::Receiver<()>) -> SaveWorker {
    let release = Mutex::new(release);
    SaveWorker::spawn_with(
        FILE_EFFECT_CAPACITY,
        Box::new(move |path, expected, snapshot| {
            let _ = release.lock().expect("gate lock").recv();
            write_snapshot(path, expected, snapshot)
        }),
    )
}

// traceability: F-015-UBI-01 - a checkpoint submitted during a held save must be rebased
#[test]
fn held_save_rebases_a_newer_dirty_checkpoint_after_completion() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (mut app, dir) = create_test_app("base\n");
    let checkpoint = dir.path().join("checkpoint.exr");
    app.recovery_record = Some(checkpoint.clone());
    app.save_worker = gated_worker(release_rx);

    step(&mut app, Some("x"));
    step(&mut app, Some("ctrl+s"));
    step(&mut app, Some("y"));
    let dirty_revision = app.editor_state.document.revision();
    let old = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    app.recovery_observed_revision = dirty_revision;
    app.recovery_first_change = Some(old);
    app.recovery_last_change = Some(old);
    app.tick_recovery();
    assert_eq!(app.recovery_submitted_revision, dirty_revision);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !checkpoint.exists() {
        assert!(
            Instant::now() < deadline,
            "first checkpoint was not written"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    release_tx.send(()).unwrap();
    settle_saves(&mut app);
    assert!(!app.editor_state.document.is_clean());
    let saved_revision = app.editor_state.document.saved_revision();
    assert_eq!(app.recovery_submitted_revision, saved_revision);
    app.recovery_first_change = Some(old);
    app.recovery_last_change = Some(old);
    app.tick_recovery();
    let deadline = Instant::now() + Duration::from_secs(2);
    let saved_bytes = std::fs::read(app.session.path()).unwrap();
    loop {
        let record = editxr_fs::read_recovery_envelope(&checkpoint).unwrap();
        if record.header.saved_revision == saved_revision.get()
            && record.header.base_disk_checksum == Some(editxr_fs::recovery::checksum(&saved_bytes))
            && record.header.base_disk_sha256 == Some(editxr_fs::recovery::sha256(&saved_bytes))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "checkpoint retained pre-save baseline"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// F-002-STA-01 and the F-002 scenario "Save while edits continue during
/// asynchronous write" (editxr #254): with the save's write held on the file
/// worker, the event loop still handles the next key within the input-stall
/// budget, the frame says the save is in progress, and nothing has reached the
/// disk. Released, the write lands the bytes SERIALIZED AT SAVE TIME (the key
/// typed meanwhile is not in the file) and the document stays dirty for it.
///
/// RED on main: the write runs inline in the key handler, so the Ctrl+S step
/// never returns while the write is held and the step deadline fails the test.
#[test]
fn a_held_save_does_not_block_the_event_loop_and_saves_the_snapshot_revision() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (report_tx, report_rx) = mpsc::channel::<String>();
    let (go_tx, go_rx) = mpsc::channel::<()>();

    let app_thread = std::thread::spawn(move || {
        let (mut app, dir) = create_test_app("Alpha\n");
        let path = app.session.path().to_path_buf();
        app.save_worker = gated_worker(release_rx);

        step(&mut app, Some("x"));
        step(&mut app, Some("ctrl+s"));
        report_tx
            .send(format!("save requested|{:?}", app.notification))
            .ok();

        step(&mut app, Some("y"));
        let disk_while_held = std::fs::read_to_string(&path).expect("file readable");
        report_tx
            .send(format!(
                "typed|{}|{}|{:?}",
                doc_text(&app).escape_debug(),
                disk_while_held.escape_debug(),
                app.notification
            ))
            .ok();

        go_rx.recv().ok();
        settle_saves(&mut app);
        let disk_after = std::fs::read_to_string(&path).expect("file readable");
        report_tx
            .send(format!(
                "settled|{}|{}|{:?}|{}",
                disk_after.escape_debug(),
                app.editor_state().document.is_clean(),
                app.notification,
                matches!(app.editor_state().last_outcome, Some(CoreOutcome::Saved(_)))
            ))
            .ok();
        drop(dir);
    });

    let first = report_rx.recv_timeout(STEP_DEADLINE);
    if let Ok(requested) = &first {
        assert!(
            requested.contains("Saving..."),
            "after Ctrl+S the frame says the save is in progress: {requested}"
        );
    }
    if first.is_err() {
        // Unblock the app thread before failing, so the test process can end.
        release_tx.send(()).ok();
        go_tx.send(()).ok();
        panic!("the event loop did not return from Ctrl+S while the save's write was held: the write ran on the UI thread");
    }
    let typed = report_rx
        .recv_timeout(STEP_DEADLINE)
        .expect("the key after Ctrl+S was handled while the write was held");
    let parts: Vec<&str> = typed.split('|').collect();
    // The structural witness of "no input stall": the app thread reported the typed key (and the
    // document, disk and frame it reports below) while the save's write was still held on the file
    // worker. A write run inline could not report before the release, so a scheduling pause of the
    // app thread cannot fail this test and a blocked event loop cannot pass it (STEP_DEADLINE).
    assert_eq!(
        parts[1], "xyAlpha\\n",
        "the key typed during the save reached the document"
    );
    assert_eq!(
        parts[2], "Alpha\\n",
        "nothing is on disk while the write is held"
    );

    release_tx.send(()).expect("release the held write");
    go_tx.send(()).expect("let the app settle");
    let settled = report_rx
        .recv_timeout(STEP_DEADLINE)
        .expect("the save completed");
    let parts: Vec<&str> = settled.split('|').collect();
    assert_eq!(
        parts[1], "xAlpha\\n",
        "the file holds the snapshot serialized at Ctrl+S, not the key typed meanwhile (F-002-STA-01)"
    );
    assert_eq!(
        parts[2], "false",
        "the document stays dirty for the key typed after the snapshot"
    );
    assert!(
        parts[3].contains("Saved successfully"),
        "the completion is reported: {}",
        parts[3]
    );
    assert_eq!(parts[4], "true", "the reducer recorded Saved");
    app_thread.join().expect("app thread");
}

/// F-034-UBI-01 with the save on the worker: the dirty-exit prompt's Save does
/// not close while its write is in flight (the loop keeps running), and closes
/// once the completion reports a clean document.
#[test]
fn the_dirty_exit_save_closes_only_after_its_write_completes() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (mut app, _dir) = create_test_app("Alpha\n");
    let path = app.session.path().to_path_buf();
    app.save_worker = gated_worker(release_rx);

    step(&mut app, Some("x"));
    step(&mut app, Some("ctrl+q"));
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    step(&mut app, Some("s"));
    for _ in 0..3 {
        step(&mut app, None);
    }
    assert!(
        !app.should_quit(),
        "the editor must not close while the save is in flight"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "Alpha\n");

    release_tx.send(()).expect("release the held write");
    let deadline = Instant::now() + STEP_DEADLINE;
    while !app.should_quit() && Instant::now() < deadline {
        step(&mut app, None);
    }
    assert_eq!(
        app.exit_phase,
        ExitPhase::ClosingClean,
        "a completed save closes"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "xAlpha\n");
}

/// F-034-UNW-01 with the save on the worker: a write that fails holds the
/// prompt rather than closing over unsaved work.
#[test]
fn a_dirty_exit_save_whose_write_fails_holds_the_prompt() {
    let (mut app, _dir) = create_test_app("Alpha\n");
    app.save_worker = SaveWorker::spawn_with(
        FILE_EFFECT_CAPACITY,
        Box::new(|_, _, _| {
            Err(crate::error::AppError::Unsupported(
                "test: the disk refused",
            ))
        }),
    );
    step(&mut app, Some("x"));
    step(&mut app, Some("ctrl+q"));
    step(&mut app, Some("s"));
    settle_saves(&mut app);
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert!(!app.should_quit());
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.starts_with("Save failed")),
        "the failure is reported: {:?}",
        app.notification
    );
}

/// F-002-UNW-01 (ADR-013 failure policy): a write that panics on the worker is
/// answered as a typed failure, the document is unchanged and still dirty, and
/// the same worker serves the next save.
#[test]
fn a_panicking_write_is_a_failed_save_and_the_worker_keeps_serving() {
    let (mut app, _dir) = create_test_app("Alpha\n");
    let path = app.session.path().to_path_buf();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    app.save_worker = SaveWorker::spawn_with(
        FILE_EFFECT_CAPACITY,
        Box::new(move |p, e, s| {
            assert!(
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 0,
                "test: the first write panics"
            );
            write_snapshot(p, e, s)
        }),
    );
    step(&mut app, Some("x"));
    step(&mut app, Some("ctrl+s"));
    settle_saves(&mut app);
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.contains("panicked")),
        "a panicking write is reported as a failed save: {:?}",
        app.notification
    );
    assert_eq!(doc_text(&app), "xAlpha\n", "the document is unchanged");
    assert!(!app.editor_state().document.is_clean(), "and still dirty");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "Alpha\n");

    step(&mut app, Some("ctrl+s"));
    settle_saves(&mut app);
    assert_eq!(app.notification.as_deref(), Some("Saved successfully"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "xAlpha\n");
}

/// F-002-UNW-01: with no worker thread, a save is refused at once with a typed
/// failure; the reducer is not left waiting and editing continues.
#[test]
fn a_save_with_no_worker_is_refused_and_editing_continues() {
    let (mut app, _dir) = create_test_app("Alpha\n");
    app.save_worker = SaveWorker::dead();
    step(&mut app, Some("x"));
    step(&mut app, Some("ctrl+s"));
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.contains("the save worker is not running")),
        "{:?}",
        app.notification
    );
    assert!(
        !app.has_pending_work(),
        "the reducer is not left waiting on the dead worker"
    );
    step(&mut app, Some("y"));
    assert_eq!(doc_text(&app), "xyAlpha\n", "editing continues");
}

// traceability: untraced - K4 Ctrl+S followed immediately by Ctrl+Q while save of latest revision is in flight closes clean once write completes without sticky UNSAVED CHANGES prompt
// mutant: open DirtyExit::Prompt on Ctrl+Q while covering user save is in flight and leave prompt stuck after VerifiedWritten reduces
#[test]
fn ctrl_s_followed_by_ctrl_q_while_save_is_in_flight_exits_clean_without_unsaved_prompt() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (mut app, _dir) = create_test_app("alpha\r\nbeta\r\n");
    let path = app.session.path().to_path_buf();
    app.save_worker = gated_worker(release_rx);

    step(&mut app, Some("!"));
    step(&mut app, Some("ctrl+s"));
    step(&mut app, Some("ctrl+q"));

    assert!(
        !app.should_quit(),
        "editor must not exit before the in-flight save completes"
    );
    assert_eq!(
        app.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::SaveExitPending),
        "Ctrl+Q behind a covering Ctrl+S must wait in SaveExitPending rather than opening a sticky prompt"
    );
    let mut frame = app.render_frame(80, 24);
    frame.compose_in_place();
    let rendered = editxr_testkit::golden::render_frame(&frame);
    assert!(
        !rendered.contains("UNSAVED CHANGES"),
        "SaveExitPending must not paint UNSAVED CHANGES over an in-flight covering save:\n{rendered}"
    );

    release_tx.send(()).expect("release held write");
    let deadline = Instant::now() + STEP_DEADLINE;
    while !app.should_quit() && Instant::now() < deadline {
        step(&mut app, None);
    }
    assert_eq!(app.exit_phase, ExitPhase::ClosingClean);
    assert!(app.should_quit());
    assert_eq!(std::fs::read(&path).unwrap(), b"!alpha\r\nbeta\r\n");
}

// traceability: untraced - K4 Ctrl+S followed by a newer unsaved edit and then Ctrl+Q must still prompt UNSAVED CHANGES
// mutant: treat any save_flight as covering even when snapshot_revision < document.revision()
#[test]
fn ctrl_s_followed_by_newer_edit_then_ctrl_q_still_prompts_unsaved_changes() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (mut app, _dir) = create_test_app("Alpha\n");
    app.save_worker = gated_worker(release_rx);

    step(&mut app, Some("x"));
    step(&mut app, Some("ctrl+s"));
    step(&mut app, Some("y"));
    step(&mut app, Some("ctrl+q"));

    assert_eq!(
        app.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::Prompt),
        "edit typed after Ctrl+S is unsaved and must prompt on Ctrl+Q"
    );
    release_tx.send(()).expect("release rev-1 write");
    settle_saves(&mut app);
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert!(!app.should_quit());
}

// traceability: untraced - K4 failing in-flight Ctrl+S followed by Ctrl+Q surfaces DirtyExit::Prompt instead of exiting over unsaved work
// mutant: close unconditionally when close_after_save finishes even if the write failed
#[test]
fn ctrl_s_followed_by_ctrl_q_reopens_unsaved_prompt_if_in_flight_save_fails() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release = Mutex::new(release_rx);
    let (mut app, _dir) = create_test_app("Alpha\n");
    app.save_worker = SaveWorker::spawn_with(
        FILE_EFFECT_CAPACITY,
        Box::new(move |_, _, _| {
            let _ = release.lock().expect("gate").recv();
            Err(crate::error::AppError::Unsupported("test: disk full"))
        }),
    );

    step(&mut app, Some("x"));
    step(&mut app, Some("ctrl+s"));
    step(&mut app, Some("ctrl+q"));
    assert_eq!(
        app.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::SaveExitPending)
    );

    release_tx.send(()).expect("release failing write");
    settle_saves(&mut app);
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert!(!app.should_quit());
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|n| n.starts_with("Save failed")),
        "failure reason must be reported: {:?}",
        app.notification
    );
}

// traceability: untraced - K4 request_quit drains an already-completed save before evaluating is_clean()
// mutant: skip drain_active_file_completions in request_quit so a save finished during input wait enters SaveExitPending instead of immediate ClosingClean
#[test]
fn request_quit_drains_already_completed_save_in_same_turn() {
    let (sent_tx, sent_rx) = mpsc::channel::<()>();
    let (mut app, _dir) = create_test_app("Alpha\n");
    app.save_worker =
        SaveWorker::spawn_notifying_sent(FILE_EFFECT_CAPACITY, Box::new(write_snapshot), sent_tx);

    app.handle_key("x");
    app.handle_key("ctrl+s");
    sent_rx
        .recv_timeout(STEP_DEADLINE)
        .expect("worker queued FileCompletion::Saved");
    assert!(
        !app.editor_state().document.is_clean(),
        "completion has not been reduced yet before Ctrl+Q arrives"
    );

    app.handle_key("ctrl+q");
    assert_eq!(app.exit_phase, ExitPhase::ClosingClean);
    assert!(app.should_quit());
}
