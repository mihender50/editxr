//! R1084-471-IGDD-01..03: Decoded Ctrl+G and Ctrl+C dismiss `Phase::Disposition`
//! to `Phase::Idle` like Esc without publishing an asset or mutating document,
//! selection, clipboard, or history state, while preserving armed 's'
//! publication, printable 'g'/'c' holding disposition, higher-priority owner
//! shielding, and `Phase::Idle` Ctrl+G/Ctrl+C editor routes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_imagegen::{ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::*;

struct RecordingProvider {
    calls: Arc<AtomicUsize>,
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

impl ImageProvider for RecordingProvider {
    fn generate(
        &self,
        _request: &editxr_imagegen::ImageRequest,
        _cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        Arc::new(RecordingProvider {
            calls: Arc::clone(&calls),
        }),
        Arc::new(move || {
            lookup_count.fetch_add(1, Ordering::SeqCst);
            Ok(StubCredential::Ready)
        }),
    );
    (app, dir, calls, lookups)
}

fn decoded_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded key event, got {other:?}"),
    }
}

fn decoded_ctrl_g(kind: KeyEventKind) -> String {
    let key = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+g", "Ctrl+G must decode to canonical ctrl+g");
    key
}

fn decoded_ctrl_c(kind: KeyEventKind) -> String {
    let key = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+c", "Ctrl+C must decode to canonical ctrl+c");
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
    }
}

// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::try_image_generation_key (omitting "ctrl+g" | "ctrl+c" from the Phase::Disposition dismiss check or invoking publish_image on "ctrl+g"/"ctrl+c" fails this test).
// traceability: untraced - R1084-471-IGDD-01 (#471) decoded Ctrl+G and Ctrl+C (Press and Repeat, with Release ignored) dismiss Phase::Disposition (armed: false and armed: true) to Phase::Idle identically to Esc without invoking publish_image or writing any asset file.
#[test]
fn r1084_471_igdd_01_decoded_ctrl_g_and_ctrl_c_dismiss_unarmed_and_armed_disposition_like_esc_without_publishing(
) {
    for ch in ['g', 'c'] {
        assert_eq!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(ch),
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            ))),
            None,
            "Ctrl+{ch} Release must be ignored by terminal event decoding"
        );
    }

    for armed in [false, true] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            for key in [decoded_ctrl_g(kind), decoded_ctrl_c(kind)] {
                let (mut app, dir, calls, lookups) = stub_app("alpha\nbeta\ngamma\n");
                let (mut esc_app, esc_dir, esc_calls, esc_lookups) =
                    stub_app("alpha\nbeta\ngamma\n");
                let _ = app.render_frame(80, 24);
                let _ = esc_app.render_frame(80, 24);

                enter_disposition(&mut app, armed);
                enter_disposition(&mut esc_app, armed);

                let esc = decoded_esc();
                app.handle_key(&key);
                esc_app.handle_key(&esc);

                assert!(
                    matches!(app.image_generation.phase, Phase::Idle),
                    "{key} ({kind:?}, armed={armed}) must dismiss Phase::Disposition to Phase::Idle"
                );
                assert!(!app.image_generation.modal());
                assert!(!app.image_generation.pending());
                assert!(!app.image_generation.worker.occupied());
                assert_eq!(png_count(dir.path()), 0);
                assert_eq!(png_count(esc_dir.path()), 0);
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                assert_eq!(lookups.load(Ordering::SeqCst), 0);
                assert_eq!(esc_calls.load(Ordering::SeqCst), 0);
                assert_eq!(esc_lookups.load(Ordering::SeqCst), 0);
                assert_eq!(
                    snapshot(&app),
                    snapshot(&esc_app),
                    "{key} ({kind:?}, armed={armed}) disposition dismissal must match Esc twin"
                );
            }
        }
    }
}

// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::try_image_generation_key (invoking publish_image on "ctrl+g" or "ctrl+c" in Phase::Disposition or breaking armed "s" publication fails this test).
// traceability: untraced - R1084-471-IGDD-02 (#471) dismissing Phase::Disposition via Ctrl+G or Ctrl+C preserves dirty Unicode document bytes, revision, saved revision, dirty flag, caret, selection, clipboard, and full editxr_document::History, and still permits saving via "s" when armed is true.
#[test]
fn r1084_471_igdd_02_ctrl_g_and_ctrl_c_dismiss_preserve_dirty_unicode_document_clipboard_history_and_armed_s_still_publishes(
) {
    for (armed, key) in [
        (false, decoded_ctrl_g(KeyEventKind::Press)),
        (true, decoded_ctrl_g(KeyEventKind::Repeat)),
        (false, decoded_ctrl_c(KeyEventKind::Press)),
        (true, decoded_ctrl_c(KeyEventKind::Repeat)),
    ] {
        let (mut app, dir, calls, lookups) = stub_app("café 界\nβeta 🚀\n");
        let _ = app.render_frame(80, 24);
        app.handle_key("!");
        app.handle_key("?");
        app.apply_history(HistoryIntent::Undo);
        assert!(!app.editor_state.document.is_clean());
        assert!(app.editor_state.document.history().can_undo());
        assert!(app.editor_state.document.history().can_redo());
        app.cursor_row = 0;
        app.cursor_col = 2;
        app.selection_anchor_row = Some(1);
        app.selection_anchor_col = Some(4);
        app.clipboard.set_internal_buffer("sentinel-clipboard-界");

        let history_before = app.editor_state.document.history().clone();
        let state_before = snapshot(&app);

        enter_disposition(&mut app, armed);
        app.handle_key(&key);

        assert!(matches!(app.image_generation.phase, Phase::Idle));
        assert!(!app.image_generation.pending());
        assert!(!app.image_generation.worker.occupied());
        assert_eq!(png_count(dir.path()), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot(&app), state_before);
        assert_eq!(app.editor_state.document.history(), &history_before);
    }

    // Armed "s" in Phase::Disposition still publishes the asset to the target directory.
    let (mut save_app, save_dir, calls, lookups) = stub_app("café 界\n");
    let _ = save_app.render_frame(80, 24);
    enter_disposition(&mut save_app, false);
    save_app.handle_key("s");
    assert!(
        matches!(
            save_app.image_generation.phase,
            Phase::Disposition { armed: false, .. }
        ),
        "unarmed 's' must not publish"
    );
    assert_eq!(png_count(save_dir.path()), 0);

    enter_disposition(&mut save_app, true);
    save_app.handle_key("s");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(save_app.image_generation.phase, Phase::Idle) {
        assert!(
            Instant::now() < deadline,
            "armed 's' publication did not settle: {:?}",
            save_app.notification
        );
        save_app.poll_image_generation();
        std::thread::yield_now();
    }
    assert_eq!(png_count(save_dir.path()), 1, "armed 's' must save 1 PNG");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
}

// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::try_image_generation_key (dismissing Phase::Disposition on printable "g" or "c" fails this test).
// traceability: untraced - R1084-471-IGDD-03 (#471) ordinary printable "g" and "c" keep Phase::Disposition open without publishing, higher-priority input owners shield Phase::Disposition, and Phase::Idle Ctrl+G and Ctrl+C preserve normal editor Insert Image and selection copy behavior.
#[test]
fn r1084_471_igdd_03_printable_g_and_c_keep_disposition_open_higher_owner_shields_and_idle_ctrl_g_ctrl_c_routes_work(
) {
    let (mut app, dir, calls, lookups) = stub_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);

    for armed in [false, true] {
        enter_disposition(&mut app, armed);
        let before = snapshot(&app);
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            for ch in ['g', 'c'] {
                let key = decoded_printable(ch, kind);
                app.handle_key(&key);
                assert!(
                    matches!(
                        app.image_generation.phase,
                        Phase::Disposition {
                            armed: a,
                            ..
                        } if a == armed
                    ),
                    "printable {ch:?} ({kind:?}, armed={armed}) must keep Phase::Disposition open"
                );
                assert_eq!(snapshot(&app), before);
                assert_eq!(png_count(dir.path()), 0);
            }
        }
    }

    // Higher-priority input owners (recovery_diagnostic in try_priority_modal_key) shield Phase::Disposition.
    enter_disposition(&mut app, true);
    app.recovery_diagnostic = Some("recovery notice".to_owned());
    let ctrl_c = decoded_ctrl_c(KeyEventKind::Press);
    app.handle_key(&ctrl_c);
    assert_eq!(app.recovery_diagnostic, None);
    assert!(
        matches!(
            app.image_generation.phase,
            Phase::Disposition { armed: true, .. }
        ),
        "recovery_diagnostic must shield Phase::Disposition from Ctrl+C"
    );

    app.recovery_diagnostic = Some("recovery notice".to_owned());
    let ctrl_g = decoded_ctrl_g(KeyEventKind::Press);
    app.handle_key(&ctrl_g);
    assert_eq!(app.recovery_diagnostic, None);
    assert!(
        matches!(
            app.image_generation.phase,
            Phase::Disposition { armed: true, .. }
        ),
        "recovery_diagnostic must shield Phase::Disposition from Ctrl+G"
    );

    // Once higher-priority owners are dismissed, Ctrl+G dismisses Phase::Disposition.
    app.handle_key(&ctrl_g);
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(png_count(dir.path()), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // Phase::Idle: Ctrl+C copies active selection to clipboard, and Ctrl+G inserts an image reference.
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(5);
    app.clipboard.set_internal_buffer("old-clip");
    app.handle_key(&ctrl_c);
    assert_eq!(app.clipboard.internal_buffer(), Some("alpha"));

    app.clear_selection();
    app.handle_key(&ctrl_g);
    let text = String::from_utf8(app.document_bytes()).expect("UTF-8");
    assert!(
        text.contains("![image]("),
        "Phase::Idle Ctrl+G must run editor Insert Image route, got: {text:?}"
    );
}
