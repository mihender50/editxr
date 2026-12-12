//! Tests for `#667` (`r1171-667-blame-worker-spawn-failure-refusal`):
//! Keep the editor usable when a blame query worker cannot start (`BSF-01..03`).

use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, GutterDiffMarker, HeadBaseline,
    HeadBaselineOutcome, HeadBaselineProvider,
};
use editxr_core::state::FileGitStatus;
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::{
    blame_overlay_lines, spawn_blame_worker_thread, BlameOverlay, BlameWorkerJob, EditorApp,
};
use crate::testutil::ScratchDir;

const OID_FIXTURE: &str = "1111111111111111111111111111111111111111";
const BLAME_PALETTE_TITLE: &str = "Git: Blame Current Line";
const APPEAR_DEADLINE: Duration = Duration::from_secs(30);
const POLL_STEP: Duration = Duration::from_millis(10);

struct CountingHeadProvider {
    calls: Arc<AtomicUsize>,
    baseline: HeadBaseline,
}

impl HeadBaselineProvider for CountingHeadProvider {
    fn load_head_baseline(&self, _resolved_path: &Path) -> HeadBaselineOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        HeadBaselineOutcome::Bound(self.baseline.clone())
    }
}

struct BarrierBlameProvider {
    calls: Arc<Mutex<Vec<BlameRequest>>>,
    reply: Result<BlameTooltip, BlameUnavailable>,
    entered_tx: Mutex<Option<SyncSender<()>>>,
    release_rx: Mutex<Option<Receiver<()>>>,
}

impl BlameProvider for BarrierBlameProvider {
    fn blame_line(&self, request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        self.calls.lock().unwrap().push(request.clone());
        if let Some(tx) = self.entered_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release_rx.lock().unwrap().as_ref() {
            let _ = rx.recv_timeout(APPEAR_DEADLINE);
        }
        self.reply.clone()
    }
}

struct WorkerBarrierGuard {
    entered_rx: Option<Receiver<()>>,
    release_tx: Option<SyncSender<()>>,
    handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl WorkerBarrierGuard {
    fn new(
        entered_rx: Option<Receiver<()>>,
        release_tx: Option<SyncSender<()>>,
        handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
    ) -> Self {
        Self {
            entered_rx,
            release_tx,
            handles,
        }
    }

    fn wait_entered(&mut self, label: &str) {
        if let Some(rx) = self.entered_rx.take() {
            rx.recv_timeout(APPEAR_DEADLINE)
                .unwrap_or_else(|e| panic!("{label}: worker did not enter provider in time: {e}"));
        }
    }

    fn release_and_join(&mut self) {
        if let Some(tx) = self.release_tx.take() {
            let _ = tx.send(());
        }
        let mut guard = self.handles.lock().unwrap();
        for handle in guard.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for WorkerBarrierGuard {
    fn drop(&mut self) {
        self.release_and_join();
    }
}

fn tooltip_for(line: usize, summary: &str) -> BlameTooltip {
    BlameTooltip {
        line_number: line,
        commit_hash: OID_FIXTURE.to_owned(),
        author: "Alice 漢字".to_owned(),
        author_mail: Some("alice@example.com".to_owned()),
        timestamp: 1_700_000_000,
        summary: summary.to_owned(),
    }
}

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded InputEvent::Key for {code:?}/{kind:?}, got {other:?}"),
    }
}

fn invoke_palette_blame_via_decoded_keys(app: &mut EditorApp) {
    let ctrl_p = decode_key(
        KeyCode::Char('p'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    app.handle_key(&ctrl_p);
    assert!(app.command_palette.is_open());
    app.command_palette.set_query(BLAME_PALETTE_TITLE);
    let cmds = app.command_palette.filtered_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].id, "git.blame_line");
    let enter = decode_key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&enter);
    assert!(!app.command_palette.is_open());
}

fn panic_payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

#[allow(clippy::type_complexity)]
fn make_barrier_provider(
    reply: Result<BlameTooltip, BlameUnavailable>,
    gated: bool,
) -> (
    Arc<BarrierBlameProvider>,
    Arc<Mutex<Vec<BlameRequest>>>,
    Option<Receiver<()>>,
    Option<SyncSender<()>>,
) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (entered_tx, entered_rx) = if gated {
        let (tx, rx) = mpsc::sync_channel(1);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let (release_tx, release_rx) = if gated {
        let (tx, rx) = mpsc::sync_channel(1);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let provider = Arc::new(BarrierBlameProvider {
        calls: Arc::clone(&calls),
        reply,
        entered_tx: Mutex::new(entered_tx),
        release_rx: Mutex::new(release_rx),
    });
    (provider, calls, entered_rx, release_tx)
}

fn setup_bound_app(text: &str) -> (EditorApp, ScratchDir, Arc<AtomicUsize>) {
    let (mut app, dir) = create_test_app(text);
    let resolved = app.session.resolved_path().to_path_buf();
    let head_calls = Arc::new(AtomicUsize::new(0));
    let baseline = HeadBaseline {
        resolved_path: resolved,
        relative_path: "test.md".to_owned(),
        head_oid: OID_FIXTURE.to_owned(),
        content: text.to_owned(),
    };
    app.set_head_baseline_provider(Box::new(CountingHeadProvider {
        calls: Arc::clone(&head_calls),
        baseline,
    }));
    app.bind_git_baseline();
    head_calls.store(0, Ordering::SeqCst);
    (app, dir, head_calls)
}

fn settle_blame_within(app: &mut EditorApp, label: &str) {
    let deadline = Instant::now() + APPEAR_DEADLINE;
    while Instant::now() < deadline {
        app.poll_git_blame();
        if !app.is_git_blame_pending() {
            return;
        }
        std::thread::sleep(POLL_STEP);
    }
    panic!("{label}: blame query did not settle within {APPEAR_DEADLINE:?}");
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    history: History,
    clipboard: Option<String>,
    doc_viewport: (usize, usize),
    overlay_open: bool,
    overlay_lines: Option<Vec<String>>,
    overlay_scroll: usize,
    has_baseline: bool,
    file_status: FileGitStatus,
    markers: Vec<GutterDiffMarker>,
}

impl EditorSnapshot {
    fn capture(app: &EditorApp) -> Self {
        Self {
            bytes: app.document_bytes(),
            revision: app.editor_state.document.revision(),
            saved_revision: app.editor_state.document.saved_revision(),
            clean: app.editor_state.document.is_clean(),
            caret: (app.cursor_row, app.cursor_col),
            selection: (app.selection_anchor_row, app.selection_anchor_col),
            history: app.editor_state.document.history().clone(),
            clipboard: app.clipboard.internal_buffer().map(str::to_owned),
            doc_viewport: (app.scroll_offset, app.view_offsets.hscroll),
            overlay_open: app.is_git_blame_overlay_open(),
            overlay_lines: app.git_blame_overlay_lines().map(<[String]>::to_vec),
            overlay_scroll: app.view_offsets.overlay_scroll,
            has_baseline: app.has_bound_git_baseline(),
            file_status: app.git_file_status(),
            markers: app.git_diff_markers().to_vec(),
        }
    }
}

fn assert_stale_and_modal_arrival_controls() {
    for variant in ["stale-cursor", "modal-blocker", "disconnected-worker"] {
        let (mut app, _dir, head_calls) = setup_bound_app("alpha 漢字\nbeta 🚀\ngamma\n");
        app.cursor_row = 0;
        if variant == "disconnected-worker" {
            let (provider, blame_calls, _, _) =
                make_barrier_provider(Ok(tooltip_for(1, "ok")), false);
            app.set_blame_provider(provider);
            app.set_blame_worker_spawner(Arc::new(|_job: BlameWorkerJob| Ok(())));
            app.request_git_blame_line();
            assert!(app.is_git_blame_pending());
            assert_eq!(app.notification.as_deref(), Some("Blame requested"));
            app.poll_git_blame();
            assert!(!app.is_git_blame_pending());
            assert!(!app.is_git_blame_overlay_open());
            assert_eq!(
                app.notification.as_deref(),
                Some("Blame unavailable: Git query failed"),
                "disconnected worker channel must report Git query failed"
            );
            assert!(blame_calls.lock().unwrap().is_empty());
            assert_eq!(head_calls.load(Ordering::SeqCst), 0);
            continue;
        }

        let (provider, blame_calls, entered_rx, release_tx) =
            make_barrier_provider(Ok(tooltip_for(1, "control summary")), true);
        app.set_blame_provider(provider);
        let handles = Arc::new(Mutex::new(Vec::new()));
        let handles_cl = Arc::clone(&handles);
        app.set_blame_worker_spawner(Arc::new(move |job: BlameWorkerJob| {
            let h = std::thread::Builder::new()
                .name("test-blame-control".into())
                .spawn(job)?;
            handles_cl.lock().unwrap().push(h);
            Ok(())
        }));
        let mut guard = WorkerBarrierGuard::new(entered_rx, release_tx, handles);

        app.request_git_blame_line();
        assert!(app.is_git_blame_pending());
        guard.wait_entered(variant);

        if variant == "stale-cursor" {
            let down = decode_key(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Press);
            app.handle_key(&down);
        } else {
            app.open_command_palette();
            assert!(app.command_palette.is_open());
        }

        guard.release_and_join();
        settle_blame_within(&mut app, variant);
        assert!(
            !app.is_git_blame_overlay_open(),
            "{variant} must not open overlay"
        );
        assert_eq!(blame_calls.lock().unwrap().len(), 1);
        assert_eq!(head_calls.load(Ordering::SeqCst), 0);
        if variant == "stale-cursor" {
            assert_eq!(app.notification.as_deref(), Some("Stale blame discarded"));
        } else {
            assert!(app.command_palette.is_open());
            assert_eq!(
                app.notification.as_deref(),
                Some("Blame result discarded: another dialog is open")
            );
        }
    }
}

// mutant: M1 unwrap/expect the injected spawn Result or M2 install a pending receiver even on spawn failure in `EditorApp::request_git_blame_line_with`
// traceability: untraced - BSF-01 (#667) injected blame worker spawn io::Error reports "Blame unavailable: could not start query" without panic, pending receiver, or provider invocation
#[test]
fn bsf_01_injected_spawn_error_is_a_named_refusal() {
    let text = "alpha 漢字\nbeta 🚀\ngamma\n";
    let (mut app, _dir, head_calls) = setup_bound_app(text);
    let (provider, blame_calls, _, _) =
        make_barrier_provider(Ok(tooltip_for(1, "unreachable")), false);
    app.set_blame_provider(provider);

    let spawn_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_cl = Arc::clone(&spawn_attempts);
    app.set_blame_worker_spawner(Arc::new(move |_job: BlameWorkerJob| {
        attempts_cl.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "simulated OS thread creation failure",
        ))
    }));

    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();

    // 1. Exercise real Command Palette UI route via decoded keys with failing spawner.
    let palette_outcome = catch_unwind(AssertUnwindSafe(|| {
        invoke_palette_blame_via_decoded_keys(&mut app);
    }));
    if let Err(payload) = palette_outcome {
        let msg = panic_payload_text(&*payload);
        panic!("BSF-01: blame worker spawn failure must not panic (panicked with: {msg})");
    }

    assert_eq!(
        spawn_attempts.load(Ordering::SeqCst),
        1,
        "BSF-01: palette blame action must invoke spawner once"
    );
    assert!(
        !app.is_git_blame_pending(),
        "BSF-01: failed worker spawn must not install a pending blame receiver"
    );
    assert!(!app.is_git_blame_overlay_open());
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: could not start query"),
        "BSF-01: failed worker spawn must report exact refusal notification"
    );
    assert!(
        blame_calls.lock().unwrap().is_empty(),
        "BSF-01: failed worker spawn must not invoke BlameProvider"
    );
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);

    // 2. Also verify direct request_git_blame_line_with continuation with Another io::ErrorKind.
    let direct_attempts = AtomicUsize::new(0);
    let direct_outcome = catch_unwind(AssertUnwindSafe(|| {
        app.request_git_blame_line_with(|_job| {
            direct_attempts.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("os thread limit"))
        });
    }));
    if let Err(payload) = direct_outcome {
        let msg = panic_payload_text(&*payload);
        panic!("BSF-01: direct request_git_blame_line_with spawn error must not panic: {msg}");
    }
    assert_eq!(direct_attempts.load(Ordering::SeqCst), 1);
    assert!(!app.is_git_blame_pending());
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: could not start query")
    );
    assert!(blame_calls.lock().unwrap().is_empty());

    // Polling after refusal does not overwrite the refusal notice with a disconnected-channel error.
    app.poll_git_blame();
    assert!(!app.is_git_blame_pending());
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: could not start query")
    );
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);

    // Narrow and standard terminal renders stay responsive after refusal.
    for width in [1u16, 2, 3, 24, 80] {
        let frame = app.render_frame(width, 6);
        assert_eq!(frame.composed().width(), width);
    }
}

fn seed_prior_blame_card_and_state(app: &mut EditorApp) -> Vec<String> {
    // Perform an edit + undo so buffer bytes match HEAD (admitted for blame) while revision is dirty and redo history exists.
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(app.git_file_status(), FileGitStatus::Clean);
    assert!(app.editor_state.document.history().can_redo());

    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(3);
    app.scroll_offset = 1;
    app.view_offsets.hscroll = 2;
    app.clipboard.set_internal_buffer("seeded-bsf-02-clipboard");

    // Seed an existing completed blame overlay with nonzero scroll offset.
    app.viewport = (80, 5);
    let context = app.current_blame_context().expect("bound blame context");
    let prior_lines = blame_overlay_lines(&tooltip_for(2, "prior completed blame card"));
    app.git_view.blame_overlay = Some(BlameOverlay {
        context,
        lines: prior_lines.clone(),
    });
    app.view_offsets.overlay_scroll = 2;
    prior_lines
}

// mutant: M3 retry the spawn automatically or clear the previous blame overlay on worker spawn failure in `EditorApp::request_git_blame_line_with`
// traceability: untraced - BSF-02 (#667) failed blame worker spawn preserves existing blame overlay/scroll and document/history/clipboard/baseline state with no automatic retry, and permits a later explicit retry
#[test]
fn bsf_02_failure_preserves_state_and_explicit_retry() {
    let text = "alpha 漢字\nbeta 🚀\ngamma\ndelta\n";
    let (mut app, _dir, head_calls) = setup_bound_app(text);
    let prior_lines = seed_prior_blame_card_and_state(&mut app);

    let before = EditorSnapshot::capture(&app);
    let (provider, blame_calls, entered_rx, release_tx) =
        make_barrier_provider(Ok(tooltip_for(2, "retried blame summary")), true);
    app.set_blame_provider(provider);

    let spawn_calls = Arc::new(AtomicUsize::new(0));
    let spawn_calls_cl = Arc::clone(&spawn_calls);
    let should_fail = Arc::new(Mutex::new(true));
    let should_fail_cl = Arc::clone(&should_fail);
    let handles = Arc::new(Mutex::new(Vec::new()));
    let handles_cl = Arc::clone(&handles);
    app.set_blame_worker_spawner(Arc::new(move |job: BlameWorkerJob| {
        spawn_calls_cl.fetch_add(1, Ordering::SeqCst);
        if *should_fail_cl.lock().unwrap() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "first attempt fails",
            ));
        }
        let h = std::thread::Builder::new()
            .name("test-blame-retry".into())
            .spawn(job)?;
        handles_cl.lock().unwrap().push(h);
        Ok(())
    }));
    let mut guard = WorkerBarrierGuard::new(entered_rx, release_tx, handles);

    // 1. First invocation fails worker creation.
    let first_outcome = catch_unwind(AssertUnwindSafe(|| {
        app.request_git_blame_line();
    }));
    if let Err(payload) = first_outcome {
        let msg = panic_payload_text(&*payload);
        panic!("BSF-02: failed worker spawn must not panic: {msg}");
    }

    assert_eq!(
        spawn_calls.load(Ordering::SeqCst),
        1,
        "BSF-02: failed worker spawn must not retry automatically"
    );
    assert!(
        !app.is_git_blame_pending(),
        "BSF-02: failed worker spawn must leave no pending query"
    );
    assert!(
        app.is_git_blame_overlay_open(),
        "BSF-02: failed worker spawn must preserve the previous blame overlay"
    );
    assert_eq!(
        app.view_offsets.overlay_scroll, 2,
        "BSF-02: failed worker spawn must preserve the previous overlay scroll offset"
    );
    assert_eq!(
        app.git_blame_overlay_lines(),
        Some(prior_lines.as_slice()),
        "BSF-02: failed worker spawn must preserve the previous blame overlay lines"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: could not start query")
    );
    assert_eq!(EditorSnapshot::capture(&app), before);
    assert!(blame_calls.lock().unwrap().is_empty());
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);

    // Polling does not trigger any spontaneous retry or clear the prior overlay.
    app.poll_git_blame();
    assert_eq!(spawn_calls.load(Ordering::SeqCst), 1);
    assert_eq!(EditorSnapshot::capture(&app), before);

    // 2. Dismiss the preserved prior overlay with decoded Esc, then explicitly retry with succeeding spawner.
    let esc = decode_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&esc);
    assert!(!app.is_git_blame_overlay_open());
    *should_fail.lock().unwrap() = false;
    invoke_palette_blame_via_decoded_keys(&mut app);
    assert_eq!(spawn_calls.load(Ordering::SeqCst), 2);
    assert!(app.is_git_blame_pending());
    assert_eq!(app.notification.as_deref(), Some("Blame requested"));

    guard.wait_entered("bsf_02_explicit_retry");
    guard.release_and_join();
    settle_blame_within(&mut app, "bsf_02_explicit_retry");

    assert!(!app.is_git_blame_pending());
    assert!(app.is_git_blame_overlay_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(app.notification, None);
    let shown = app
        .git_blame_overlay_lines()
        .expect("retried blame overlay open")
        .join("\n");
    assert!(shown.contains("Summary: retried blame summary"), "{shown}");
    let recorded = blame_calls.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].line, 2);
    assert_eq!(recorded[0].head_oid, OID_FIXTURE);
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
}

// mutant: M4 remove the already-pending `blame_pending.is_some()` admission guard in `EditorApp::request_git_blame_line_with`
// traceability: untraced - BSF-03 (#667) successful worker spawn installs one pending query, refuses a second invocation without calling spawner or provider again, and preserves stale-context/disconnect/modal-blocker arrival controls
#[test]
fn bsf_03_success_pending_and_stale_controls() {
    let text = "alpha 漢字\nbeta 🚀\ngamma\n";
    let (mut app, _dir, head_calls) = setup_bound_app(text);
    app.cursor_row = 0;

    let (provider, blame_calls, entered_rx, release_tx) =
        make_barrier_provider(Ok(tooltip_for(1, "first query summary")), true);
    app.set_blame_provider(provider);

    let spawn_calls = Arc::new(AtomicUsize::new(0));
    let spawn_calls_cl = Arc::clone(&spawn_calls);
    app.set_blame_worker_spawner(Arc::new(move |job: BlameWorkerJob| {
        spawn_calls_cl.fetch_add(1, Ordering::SeqCst);
        spawn_blame_worker_thread(job)
    }));
    let mut guard =
        WorkerBarrierGuard::new(entered_rx, release_tx, Arc::new(Mutex::new(Vec::new())));

    // 1. First invocation starts the worker and installs pending state.
    invoke_palette_blame_via_decoded_keys(&mut app);
    assert_eq!(spawn_calls.load(Ordering::SeqCst), 1);
    assert!(app.is_git_blame_pending());
    assert_eq!(app.notification.as_deref(), Some("Blame requested"));
    guard.wait_entered("bsf_03_first_pending");

    // 2. Second invocation while pending refuses as "Blame already running" without calling spawner or provider again.
    invoke_palette_blame_via_decoded_keys(&mut app);
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame already running"),
        "BSF-03: second invocation while pending must report Blame already running"
    );
    assert_eq!(
        spawn_calls.load(Ordering::SeqCst),
        1,
        "BSF-03: second invocation while pending must not invoke spawner again"
    );
    assert_eq!(
        blame_calls.lock().unwrap().len(),
        1,
        "BSF-03: second invocation while pending must not invoke BlameProvider again"
    );

    // Release first query and verify its result arrives normally.
    guard.release_and_join();
    settle_blame_within(&mut app, "bsf_03_first_settle");
    assert!(!app.is_git_blame_pending());
    assert!(app.is_git_blame_overlay_open());
    let text_shown = app
        .git_blame_overlay_lines()
        .expect("blame overlay open")
        .join("\n");
    assert!(
        text_shown.contains("Summary: first query summary"),
        "{text_shown}"
    );
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);

    // 3. Stale-context, higher-modal, and disconnected-worker controls remain intact.
    assert_stale_and_modal_arrival_controls();
}
