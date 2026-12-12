//! R1195-851-IDB-01..03: Decoded Ctrl+[ (Press and Repeat, with Release
//! ignored) dismisses armed and unarmed `Phase::Disposition` to `Phase::Idle`
//! identically to Esc without calling `publish_image`, submitting work,
//! creating/removing any asset, or mutating dirty Unicode document state,
//! revision, saved revision, full history, caret, selection, scroll, clipboard,
//! existing asset bytes, or tabs/path/session state; while preserving printable
//! `[`, guarded unarmed `s`, explicit armed `s` Save-only publication,
//! higher-priority owners, Global Stop (`ctrl+shift+esc`), and `Phase::Idle`
//! `Ctrl+[` modal routing.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::DocumentKey;
use editxr_imagegen::{ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::super::Screen;
use super::*;

const LOAD_SAFE_TIMEOUT: Duration = Duration::from_secs(30);

struct BlockingRecordingProvider {
    calls: Arc<AtomicUsize>,
    entered: Option<mpsc::Sender<()>>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

fn stub_generated_image() -> GeneratedImage {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend_from_slice(&1_u32.to_be_bytes());
    bytes.extend_from_slice(&1_u32.to_be_bytes());
    let info = editxr_imagegen::image_check::inspect(&bytes).expect("valid stub PNG");
    GeneratedImage {
        bytes,
        info,
        model_version: None,
    }
}

impl ImageProvider for BlockingRecordingProvider {
    fn generate(
        &self,
        _request: &editxr_imagegen::ImageRequest,
        _cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(entered) = &self.entered {
            entered.send(()).expect("signal provider entry");
        }
        if let Some(wait) = self.release.lock().expect("lock provider release").take() {
            wait.recv_timeout(LOAD_SAFE_TIMEOUT)
                .expect("provider release within load-safe timeout");
        }
        Ok(stub_generated_image())
    }
}

fn stub_app(
    initial: &str,
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let (mut app, dir) = create_test_app(initial);
    let calls = Arc::new(AtomicUsize::new(0));
    let lookups = Arc::new(AtomicUsize::new(0));
    let lookup_count = Arc::clone(&lookups);
    app.image_generation.worker = EditorImageWorker::recording_stub(
        Arc::new(BlockingRecordingProvider {
            calls: Arc::clone(&calls),
            entered: None,
            release: Mutex::new(None),
        }),
        Arc::new(move || {
            lookup_count.fetch_add(1, Ordering::SeqCst);
            Ok(StubCredential::Ready)
        }),
    );
    (app, dir, calls, lookups)
}

fn stub_blocking_app(
    initial: &str,
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
) {
    let (mut app, dir) = create_test_app(initial);
    let calls = Arc::new(AtomicUsize::new(0));
    let lookups = Arc::new(AtomicUsize::new(0));
    let lookup_count = Arc::clone(&lookups);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    app.image_generation.worker = EditorImageWorker::recording_stub(
        Arc::new(BlockingRecordingProvider {
            calls: Arc::clone(&calls),
            entered: Some(entered_tx),
            release: Mutex::new(Some(release_rx)),
        }),
        Arc::new(move || {
            lookup_count.fetch_add(1, Ordering::SeqCst);
            Ok(StubCredential::Ready)
        }),
    );
    (app, dir, calls, lookups, entered_rx, release_tx)
}

fn decoded_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded key event, got {other:?}"),
    }
}

fn decoded_ctrl_bracket(kind: KeyEventKind) -> String {
    let key = decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+[", "Ctrl+[ must decode to canonical ctrl+[");
    key
}

fn decoded_esc() -> String {
    let key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "esc", "Esc must decode to canonical esc");
    key
}

fn decoded_printable(ch: char, kind: KeyEventKind) -> String {
    let key = decoded_key(KeyCode::Char(ch), KeyModifiers::NONE, kind);
    assert_eq!(key, ch.to_string());
    key
}

fn png_count(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .expect("read scratch dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "png"))
        .count()
}

fn directory_files(dir: &Path) -> Vec<(OsString, Vec<u8>)> {
    let mut entries: Vec<(OsString, Vec<u8>)> = std::fs::read_dir(dir)
        .expect("read scratch dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            let name = entry.file_name();
            let bytes = std::fs::read(entry.path()).expect("read file bytes");
            (name, bytes)
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

fn poll_until(app: &mut EditorApp, done: impl Fn(&EditorApp) -> bool) {
    let deadline = Instant::now() + LOAD_SAFE_TIMEOUT;
    while !done(app) {
        assert!(
            Instant::now() < deadline,
            "image state did not settle within load-safe timeout: {:?}",
            app.notification
        );
        app.poll_image_generation();
        std::thread::yield_now();
    }
}

fn drain_if_pending(app: &mut EditorApp) {
    let deadline = Instant::now() + LOAD_SAFE_TIMEOUT;
    while app.image_generation.pending() {
        assert!(
            Instant::now() < deadline,
            "pending image flight did not settle: {:?}",
            app.notification
        );
        app.poll_image_generation();
        std::thread::yield_now();
    }
}

fn paint_and_arm(app: &mut EditorApp) {
    let mut screen = Screen::default();
    super::super::paint_admitted_frame(app, &mut screen, (80, 24), true, &mut |_| Ok(()))
        .expect("paint admitted frame");
    app.image_generation.arm();
}

/// Drives the full editor command palette -> Generate image -> prompt ->
/// admitted consent -> blocked recording stub -> intervening document edit ->
/// stub completion -> `Phase::Disposition` flow.
fn drive_palette_generate_to_stale_disposition(
    app: &mut EditorApp,
    entered_rx: &mpsc::Receiver<()>,
    release_tx: &mpsc::Sender<()>,
    arm_disposition: bool,
) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    let enter = decoded_key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&enter);
    assert!(
        matches!(app.image_generation.phase, Phase::Prompt(_)),
        "command palette must open Phase::Prompt"
    );

    for key in ["c", "a", "t"] {
        let k = decoded_printable(key.chars().next().unwrap(), KeyEventKind::Press);
        app.handle_key(&k);
    }
    app.handle_key(&enter);
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "Enter on non-empty prompt must open Phase::Consent"
    );

    paint_and_arm(app);
    let tab = decoded_key(KeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&tab);
    app.handle_key(&enter);

    poll_until(app, |a| {
        matches!(
            &a.image_generation.phase,
            Phase::Flight(Flight {
                stage: Stage::Generate,
                ..
            })
        )
    });
    entered_rx
        .recv_timeout(LOAD_SAFE_TIMEOUT)
        .expect("recording provider must enter generate");

    // Intervening document edits + one Undo make the captured target revision stale
    // while leaving the document dirty with both undo and redo history entries.
    let edit_a = decoded_printable('!', KeyEventKind::Press);
    let edit_b = decoded_printable('?', KeyEventKind::Press);
    app.handle_key(&edit_a);
    app.handle_key(&edit_b);
    app.apply_history(HistoryIntent::Undo);
    release_tx.send(()).expect("release recording provider");

    poll_until(app, |a| {
        matches!(
            a.image_generation.phase,
            Phase::Disposition { armed: false, .. }
        )
    });
    if arm_disposition {
        paint_and_arm(app);
        assert!(
            matches!(
                app.image_generation.phase,
                Phase::Disposition { armed: true, .. }
            ),
            "admitted frame + arm must arm Phase::Disposition"
        );
    }
}

fn enter_disposition(app: &mut EditorApp, armed: bool) {
    let capture = app
        .generation_capture("retained asset")
        .expect("capture for disposition fixture");
    app.image_generation.phase = Phase::Disposition {
        image: stub_generated_image(),
        capture,
        armed,
    };
    assert!(app.image_generation.modal());
}

#[derive(Debug, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    clipboard_internal: Option<String>,
    pending_graphics: Vec<u8>,
    notification: Option<String>,
    modal_open: bool,
    pending_flight: bool,
    open_generation: Option<u64>,
    path_generation: Option<u64>,
    tabs_parked_len: usize,
    tabs_active: usize,
    tabs_open_prompt: Option<String>,
    tabs_generation: u64,
    tabs_closed: Vec<PathBuf>,
    modal_mode: Mode,
}

#[derive(Debug, PartialEq, Eq)]
struct IdentitySnapshot {
    document_key: Option<DocumentKey>,
    path_key: Option<(PathBuf, u64)>,
    path_detached: bool,
    session_path: PathBuf,
    session_resolved_path: PathBuf,
    readonly: bool,
    tabs_parked_len: usize,
    tabs_active: usize,
    tabs_open_prompt: Option<String>,
    tabs_generation: u64,
    tabs_closed: Vec<PathBuf>,
}

fn snapshot(app: &EditorApp) -> EditorSnapshot {
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        dirty: !app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        clipboard_internal: app.clipboard.internal_buffer().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
        notification: app.notification.clone(),
        modal_open: app.image_generation.modal(),
        pending_flight: app.image_generation.pending(),
        open_generation: app.editor_state.document_key.map(|k| k.open_generation),
        path_generation: app
            .editor_state
            .path_key
            .as_ref()
            .map(|k| k.path_generation),
        tabs_parked_len: app.tabs.parked.len(),
        tabs_active: app.tabs.active,
        tabs_open_prompt: app.tabs.open_prompt.clone(),
        tabs_generation: app.tabs.generation,
        tabs_closed: app.tabs.closed.clone(),
        modal_mode: app.modal_editing.mode,
    }
}

fn identity_snapshot(app: &EditorApp) -> IdentitySnapshot {
    IdentitySnapshot {
        document_key: app.editor_state.document_key,
        path_key: app
            .editor_state
            .path_key
            .as_ref()
            .map(|k| (k.canonical_path.clone(), k.path_generation)),
        path_detached: app.editor_state.path_detached,
        session_path: app.session.path().to_path_buf(),
        session_resolved_path: app.session.resolved_path().to_path_buf(),
        readonly: app.readonly,
        tabs_parked_len: app.tabs.parked.len(),
        tabs_active: app.tabs.active,
        tabs_open_prompt: app.tabs.open_prompt.clone(),
        tabs_generation: app.tabs.generation,
        tabs_closed: app.tabs.closed.clone(),
    }
}

// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::try_image_generation_key (M1 omitting "ctrl+[" from the Phase::Disposition early-return dismissal arm fails the Phase::Idle assertion).
// traceability: untraced - R1195-851-IDB-01 (#851) decoded Ctrl+[ (Press and Repeat) dismisses armed and unarmed Phase::Disposition reached via the real palette Generate -> consent -> stale-target completion flow to Phase::Idle identically to Esc without calling publish_image, submitting new work, or writing any asset.
#[test]
fn idb_01_stale_editor_flow_and_armed_unarmed_dismissal() {
    // 1. Principal witness: palette Generate -> admitted consent -> blocked recording stub ->
    // intervening edit -> stub release -> Phase::Disposition (unarmed and armed) -> Ctrl+[ vs Esc twin.
    for (armed, kind) in [
        (false, KeyEventKind::Press),
        (true, KeyEventKind::Press),
        (false, KeyEventKind::Repeat),
        (true, KeyEventKind::Repeat),
    ] {
        let (mut app, dir, calls, lookups, entered_rx, release_tx) =
            stub_blocking_app("café 界\nβeta 🚀\n");
        let (mut esc_app, esc_dir, esc_calls, esc_lookups, esc_entered_rx, esc_release_tx) =
            stub_blocking_app("café 界\nβeta 🚀\n");

        drive_palette_generate_to_stale_disposition(&mut app, &entered_rx, &release_tx, armed);
        drive_palette_generate_to_stale_disposition(
            &mut esc_app,
            &esc_entered_rx,
            &esc_release_tx,
            armed,
        );

        assert_eq!(png_count(dir.path()), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        let identity_before = identity_snapshot(&app);
        let esc_identity_before = identity_snapshot(&esc_app);

        let ctrl_bracket = decoded_ctrl_bracket(kind);
        let esc = decoded_esc();
        app.handle_key(&ctrl_bracket);
        esc_app.handle_key(&esc);

        assert!(
            matches!(app.image_generation.phase, Phase::Idle),
            "Ctrl+[ ({kind:?}, armed={armed}) on stale-target Phase::Disposition must dismiss to Phase::Idle"
        );
        assert!(!app.image_generation.modal());
        assert!(!app.image_generation.pending());
        assert!(!app.image_generation.worker.occupied());
        assert_eq!(png_count(dir.path()), 0);
        assert_eq!(png_count(esc_dir.path()), 0);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "dismissal must not submit additional provider calls"
        );
        assert_eq!(
            lookups.load(Ordering::SeqCst),
            1,
            "dismissal must not trigger additional credential lookups"
        );
        assert_eq!(esc_calls.load(Ordering::SeqCst), 1);
        assert_eq!(esc_lookups.load(Ordering::SeqCst), 1);
        assert_eq!(identity_snapshot(&app), identity_before);
        assert_eq!(identity_snapshot(&esc_app), esc_identity_before);
        assert_eq!(
            snapshot(&app),
            snapshot(&esc_app),
            "Ctrl+[ ({kind:?}, armed={armed}) disposition dismissal must match Esc twin"
        );
        assert_eq!(
            app.editor_state.document.history(),
            esc_app.editor_state.document.history()
        );
    }

    // 2. Narrow and resized terminal geometries (1..=3 and 80x24) with wide CJK/emoji text.
    for (width, height, armed, kind) in [
        (80_u16, 24_u16, false, KeyEventKind::Press),
        (24_u16, 6_u16, true, KeyEventKind::Repeat),
        (3_u16, 3_u16, true, KeyEventKind::Press),
        (2_u16, 2_u16, false, KeyEventKind::Repeat),
        (1_u16, 1_u16, true, KeyEventKind::Press),
    ] {
        let (mut app, dir, calls, lookups) = stub_app("界🚀café\n");
        let _ = app.render_frame(width, height);
        enter_disposition(&mut app, armed);
        let _ = app.render_frame(width, height);
        let ctrl_bracket = decoded_ctrl_bracket(kind);
        app.handle_key(&ctrl_bracket);
        assert!(
            matches!(app.image_generation.phase, Phase::Idle),
            "Ctrl+[ at {width}x{height} (armed={armed}, {kind:?}) must dismiss Phase::Disposition to Phase::Idle"
        );
        assert_eq!(png_count(dir.path()), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
    }
}

// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::try_image_generation_key (M2 routing "ctrl+[" in Phase::Disposition to publish_image / armed "s" publication fails the zero-publication and directory file-set assertions).
// traceability: untraced - R1195-851-IDB-02 (#851) dismissing Phase::Disposition via Ctrl+[ preserves dirty Unicode document bytes, revision, saved revision, full editxr_document::History, caret, selection, scroll, clipboard, existing asset bytes, and tabs/path/session state without publishing, resuming stale insertion, or replaying consent.
#[test]
fn idb_02_no_publication_or_insert_and_full_snapshot() {
    for (armed, kind) in [
        (false, KeyEventKind::Press),
        (true, KeyEventKind::Press),
        (false, KeyEventKind::Repeat),
        (true, KeyEventKind::Repeat),
    ] {
        let (mut app, dir, calls, lookups, entered_rx, release_tx) =
            stub_blocking_app("café 界\nβeta 🚀\nγamma 👩‍💻\n");
        let existing_asset = dir.path().join("existing-sentinel.png");
        let existing_bytes = b"\x89PNG\r\n\x1a\nexisting-asset-sentinel-bytes".to_vec();
        std::fs::write(&existing_asset, &existing_bytes).expect("seed existing asset");

        let _ = app.render_frame(80, 24);
        drive_palette_generate_to_stale_disposition(&mut app, &entered_rx, &release_tx, armed);

        assert!(!app.editor_state.document.is_clean());
        assert!(app.editor_state.document.history().can_undo());
        assert!(app.editor_state.document.history().can_redo());

        app.cursor_row = 1;
        app.cursor_col = 2;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(4);
        app.scroll_offset = 1;
        app.clipboard
            .set_internal_buffer("sentinel-clipboard-界-🚀");

        let files_before = directory_files(dir.path());
        assert_eq!(
            png_count(dir.path()),
            1,
            "only the pre-existing sentinel PNG may exist before Ctrl+[ dismissal"
        );
        let history_before = app.editor_state.document.history().clone();
        let identity_before = identity_snapshot(&app);
        let mut expected_snapshot = snapshot(&app);
        expected_snapshot.modal_open = false;

        let ctrl_bracket = decoded_ctrl_bracket(kind);
        app.handle_key(&ctrl_bracket);
        drain_if_pending(&mut app);

        assert_eq!(
            png_count(dir.path()),
            1,
            "Ctrl+[ ({kind:?}, armed={armed}) must produce zero new published PNG files"
        );
        assert_eq!(
            directory_files(dir.path()),
            files_before,
            "Ctrl+[ ({kind:?}, armed={armed}) must preserve the exact directory file set and existing asset bytes"
        );
        assert_eq!(
            std::fs::read(&existing_asset).expect("read existing asset"),
            existing_bytes,
            "existing asset bytes must remain untouched"
        );
        assert!(
            matches!(app.image_generation.phase, Phase::Idle),
            "Ctrl+[ ({kind:?}, armed={armed}) must dismiss Phase::Disposition to Phase::Idle"
        );
        assert!(!app.image_generation.modal());
        assert!(!app.image_generation.pending());
        assert!(!app.image_generation.worker.occupied());

        // Polling after dismissal must not resume insertion into the stale target or replay consent.
        app.poll_image_generation();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "Ctrl+[ dismissal must not replay provider generation"
        );
        assert_eq!(
            lookups.load(Ordering::SeqCst),
            1,
            "Ctrl+[ dismissal must not replay credential lookup"
        );
        assert_eq!(identity_snapshot(&app), identity_before);
        assert_eq!(snapshot(&app), expected_snapshot);
        assert_eq!(app.editor_state.document.history(), &history_before);
    }
}

fn assert_unarmed_save_guarded_and_armed_save_publishes() {
    // Gherkin Scenario 2: unarmed disposition rejects printable '[' and unarmed 's' without writing any file,
    // then dismisses on Ctrl+[ without publication.
    let (mut guard_app, guard_dir, guard_calls, guard_lookups) = stub_app("café 界\n");
    let _ = guard_app.render_frame(80, 24);
    enter_disposition(&mut guard_app, false);
    let guard_files_before = directory_files(guard_dir.path());

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let bracket = decoded_printable('[', kind);
        guard_app.handle_key(&bracket);
        drain_if_pending(&mut guard_app);
        assert_eq!(
            png_count(guard_dir.path()),
            0,
            "printable '[' ({kind:?}) on unarmed disposition must write zero PNG files"
        );
        assert!(
            matches!(
                guard_app.image_generation.phase,
                Phase::Disposition { armed: false, .. }
            ),
            "printable '[' ({kind:?}) must leave unarmed Phase::Disposition pending"
        );

        let save_key = decoded_printable('s', kind);
        guard_app.handle_key(&save_key);
        drain_if_pending(&mut guard_app);
        assert_eq!(
            png_count(guard_dir.path()),
            0,
            "unarmed 's' ({kind:?}) must remain guarded with zero published PNG files"
        );
        assert_eq!(
            directory_files(guard_dir.path()),
            guard_files_before,
            "unarmed 's' ({kind:?}) must not write any file"
        );
        assert!(
            matches!(
                guard_app.image_generation.phase,
                Phase::Disposition { armed: false, .. }
            ),
            "unarmed 's' ({kind:?}) must keep unarmed Phase::Disposition pending"
        );
    }

    let ctrl_bracket = decoded_ctrl_bracket(KeyEventKind::Press);
    guard_app.handle_key(&ctrl_bracket);
    drain_if_pending(&mut guard_app);
    assert_eq!(png_count(guard_dir.path()), 0);
    assert!(
        matches!(guard_app.image_generation.phase, Phase::Idle),
        "Ctrl+[ after guarded unarmed '[' and 's' must dismiss Phase::Disposition without publication"
    );
    assert_eq!(guard_calls.load(Ordering::SeqCst), 0);
    assert_eq!(guard_lookups.load(Ordering::SeqCst), 0);

    // Armed 's' retains explicit Save-only publication without inserting into the stale document.
    enter_disposition(&mut guard_app, false);
    paint_and_arm(&mut guard_app);
    assert!(matches!(
        guard_app.image_generation.phase,
        Phase::Disposition { armed: true, .. }
    ));
    let doc_before_save = guard_app.document_bytes();
    let save_key = decoded_printable('s', KeyEventKind::Press);
    guard_app.handle_key(&save_key);
    poll_until(&mut guard_app, |a| {
        matches!(a.image_generation.phase, Phase::Idle)
    });
    assert_eq!(
        png_count(guard_dir.path()),
        1,
        "armed 's' must publish 1 PNG"
    );
    assert_eq!(
        guard_app.document_bytes(),
        doc_before_save,
        "armed 's' Save-only publication must not insert into a stale target"
    );
    assert!(guard_app
        .notification
        .as_deref()
        .is_some_and(|n| n.starts_with("Asset saved without insertion:")));
}

fn assert_higher_owners_global_stop_and_idle_modal_route(
    app: &mut EditorApp,
    dir: &Path,
    calls: &AtomicUsize,
    lookups: &AtomicUsize,
) {
    let ctrl_bracket = decoded_ctrl_bracket(KeyEventKind::Press);

    // Higher-priority owners and Global Stop (ctrl+shift+esc) retain precedence and shield Phase::Disposition.
    enter_disposition(app, true);
    let global_stop = decoded_key(
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(global_stop, "ctrl+shift+esc");
    app.handle_key(&global_stop);
    assert_eq!(app.notification.as_deref(), Some("No agents running"));
    assert!(
        matches!(
            app.image_generation.phase,
            Phase::Disposition { armed: true, .. }
        ),
        "Global Stop (ctrl+shift+esc) must retain precedence without dismissing or publishing Phase::Disposition"
    );
    assert_eq!(png_count(dir), 0);

    // Higher-priority Save-As owner consumes Ctrl+[ while shielding Phase::Disposition.
    app.save_as_destination = Some("shielded.md".to_owned());
    app.handle_key(&ctrl_bracket);
    assert_eq!(
        app.save_as_destination, None,
        "higher-priority Save-As prompt must consume Ctrl+["
    );
    assert!(
        matches!(
            app.image_generation.phase,
            Phase::Disposition { armed: true, .. }
        ),
        "Save-As higher owner must shield Phase::Disposition from Ctrl+["
    );
    assert_eq!(png_count(dir), 0);

    // Higher-priority recovery_diagnostic also shields Phase::Disposition from try_image_generation_key.
    app.recovery_diagnostic = Some("recovery notice".to_owned());
    assert!(
        !app.try_image_generation_key(&ctrl_bracket),
        "recovery_diagnostic must prevent try_image_generation_key from consuming Ctrl+["
    );
    assert!(
        matches!(
            app.image_generation.phase,
            Phase::Disposition { armed: true, .. }
        ),
        "recovery_diagnostic must keep Phase::Disposition shielded"
    );
    app.recovery_diagnostic = None;

    // Once higher owners are cleared, Ctrl+[ dismisses Phase::Disposition.
    app.handle_key(&ctrl_bracket);
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(png_count(dir), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // Phase::Idle Ctrl+[ retains existing modal Insert -> Normal routing.
    if !app.raw_view {
        let ctrl_r = decoded_key(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        app.handle_key(&ctrl_r);
    }
    app.open_command_palette();
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    let enter = decoded_key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&enter);
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    let insert_key = decoded_printable('i', KeyEventKind::Press);
    app.handle_key(&insert_key);
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    assert!(!app.try_image_generation_key(&ctrl_bracket));
    app.handle_key(&ctrl_bracket);
    assert_eq!(
        app.modal_editing.mode,
        Mode::Normal,
        "Phase::Idle Ctrl+[ must transition modal editing from Insert to Normal"
    );
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(png_count(dir), 0);
}

// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::try_image_generation_key (M3 dismissing on printable "[" fails the disposition-retained assertion; M4 bypassing `armed` on "s" fails the unarmed-no-publication assertion).
// traceability: untraced - R1195-851-IDB-03 (#851) KeyEventKind::Release and printable "[" do not dismiss Phase::Disposition, unarmed "s" remains guarded without publishing while armed "s" retains explicit Save-only publication, higher-priority input owners and Global Stop (ctrl+shift+esc) retain precedence, and Phase::Idle Ctrl+[ retains modal Insert-to-Normal routing.
#[test]
fn idb_03_printable_release_save_only_and_owner_controls() {
    // 1. Release events for Ctrl+[ and printable '[' decode to None and never dismiss Phase::Disposition.
    for mods in [KeyModifiers::CONTROL, KeyModifiers::NONE] {
        assert_eq!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('['),
                mods,
                KeyEventKind::Release,
            ))),
            None,
            "KeyCode::Char('[') Release (mods={mods:?}) must be ignored by decode_event"
        );
    }

    // 2. Printable '[' (Press and Repeat) keeps unarmed and armed Phase::Disposition pending with zero publication.
    let (mut app, dir, calls, lookups) = stub_app("alpha 界\nbeta 🚀\n");
    let _ = app.render_frame(80, 24);
    for armed in [false, true] {
        enter_disposition(&mut app, armed);
        let before = snapshot(&app);
        let history_before = app.editor_state.document.history().clone();
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let bracket = decoded_printable('[', kind);
            app.handle_key(&bracket);
            drain_if_pending(&mut app);
            assert!(
                matches!(
                    app.image_generation.phase,
                    Phase::Disposition { armed: a, .. } if a == armed
                ),
                "printable '[' ({kind:?}, armed={armed}) must retain Phase::Disposition"
            );
            assert_eq!(png_count(dir.path()), 0);
            assert_eq!(snapshot(&app), before);
            assert_eq!(app.editor_state.document.history(), &history_before);
        }
    }

    assert_unarmed_save_guarded_and_armed_save_publishes();
    assert_higher_owners_global_stop_and_idle_modal_route(&mut app, dir.path(), &calls, &lookups);
}
