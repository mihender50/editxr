//! R1073-471-IPGC: Ctrl+G cancels the Generate Image prompt like Esc without submission.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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

fn decoded_esc() -> String {
    let key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "esc", "Esc must decode to canonical esc");
    key
}

fn open_prompt_via_palette(app: &mut EditorApp) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    app.handle_key("enter");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open empty via command palette"
    );
    app.notification = None;
}

fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    notification: Option<String>,
    modal_open: bool,
    prompt_caret: Option<usize>,
    flush_input: bool,
}

fn snapshot(app: &EditorApp) -> EditorSnapshot {
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        notification: app.notification.clone(),
        modal_open: app.image_generation.modal(),
        prompt_caret: app.image_generation.prompt_caret,
        flush_input: app.flush_input_before_read,
    }
}

// traceability: untraced - R1073-471-IPGC-01 (#471) decoded Ctrl+G cancels visible Generate Image prompt like Esc across empty, populated, and mid-prompt-caret states.
// mutant: ignore Ctrl+G in EditorApp::generation_prompt_key or route Ctrl+G to Enter/consent instead of Esc cancellation.
#[test]
fn r1073_471_ipgc_01_ctrl_g_cancels_prompt_and_clears_caret_like_esc() {
    let cases: [(&str, usize, KeyEventKind); 3] = [
        ("", 0, KeyEventKind::Press),
        ("make a blue bird", 0, KeyEventKind::Press),
        ("cafe\u{301} 界 bird", 5, KeyEventKind::Repeat),
    ];

    for (prompt_text, left_steps, kind) in cases {
        let (mut ctrl_g_app, _dir_g, calls_g, lookups_g) = stub_app("alpha\nbeta\ngamma\n");
        let (mut esc_app, _dir_e, calls_e, lookups_e) = stub_app("alpha\nbeta\ngamma\n");

        open_prompt_via_palette(&mut ctrl_g_app);
        open_prompt_via_palette(&mut esc_app);
        type_text(&mut ctrl_g_app, prompt_text);
        type_text(&mut esc_app, prompt_text);
        for _ in 0..left_steps {
            ctrl_g_app.handle_key("left");
            esc_app.handle_key("left");
        }
        if left_steps > 0 {
            assert!(
                ctrl_g_app.image_generation.prompt_caret.is_some(),
                "mid-prompt caret must be active before Ctrl+G cancellation"
            );
            assert_eq!(
                ctrl_g_app.image_generation.prompt_caret,
                esc_app.image_generation.prompt_caret
            );
        }

        let ctrl_g = decoded_ctrl_g(kind);
        let esc = decoded_esc();
        ctrl_g_app.route_key(&ctrl_g);
        esc_app.route_key(&esc);

        assert!(
            matches!(ctrl_g_app.image_generation.phase, Phase::Idle),
            "Ctrl+G must leave Phase::Prompt and return to Phase::Idle (case {prompt_text:?})"
        );
        assert_eq!(
            ctrl_g_app.image_generation.prompt_caret, None,
            "Ctrl+G must clear prompt-only caret state (case {prompt_text:?})"
        );
        assert_eq!(
            snapshot(&ctrl_g_app),
            snapshot(&esc_app),
            "Ctrl+G cancellation state must match Esc (case {prompt_text:?})"
        );
        assert_eq!(calls_g.load(Ordering::SeqCst), 0);
        assert_eq!(lookups_g.load(Ordering::SeqCst), 0);
        assert_eq!(calls_e.load(Ordering::SeqCst), 0);
        assert_eq!(lookups_e.load(Ordering::SeqCst), 0);
        assert!(!ctrl_g_app.image_generation.worker.occupied());

        // Reopening after Ctrl+G cancellation starts with an empty prompt and cleared caret.
        open_prompt_via_palette(&mut ctrl_g_app);
        assert_eq!(ctrl_g_app.image_generation.prompt_caret, None);
        ctrl_g_app.route_key(&esc);
    }
}

// traceability: untraced - R1073-471-IPGC-02 (#471) Ctrl+G cancellation never submits, opens consent, looks up credentials, starts a worker/provider, or alters document/caret/selection/history.
// mutant: route Ctrl+G in EditorApp::generation_prompt_key to Enter/consent or ignore Ctrl+G so the prompt stays open.
#[test]
fn r1073_471_ipgc_02_ctrl_g_cancel_never_submits_or_mutates_document() {
    let (mut app, _dir, calls, lookups) = stub_app("first line\nsecond line\nthird line\n");
    // Build non-trivial document edit, undo/redo history, caret, and selection state.
    app.handle_key("x");
    app.handle_key("y");
    app.apply_history(HistoryIntent::Undo);
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("shift+right");
    app.notification = None;

    let before = snapshot(&app);
    assert!(before.undo_depth > 0, "expected active undo history");
    assert!(before.redo_depth > 0, "expected active redo history");
    assert!(
        before.selection.0.is_some() && before.selection.1.is_some(),
        "expected active selection before opening prompt"
    );

    open_prompt_via_palette(&mut app);
    type_text(&mut app, "sunset over alpine mountains");
    for _ in 0..4 {
        app.handle_key("left");
    }
    assert!(app.image_generation.prompt_caret.is_some());

    let ctrl_g = decoded_ctrl_g(KeyEventKind::Press);
    app.route_key(&ctrl_g);

    assert!(
        matches!(app.image_generation.phase, Phase::Idle),
        "Ctrl+G must cancel directly to Phase::Idle without entering Phase::Consent or staying in Phase::Prompt"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "provider must not be called"
    );
    assert_eq!(
        lookups.load(Ordering::SeqCst),
        0,
        "credentials must not be looked up"
    );
    assert!(
        !app.image_generation.worker.occupied(),
        "worker must not start"
    );
    assert_eq!(
        snapshot(&app),
        before,
        "Ctrl+G cancellation must preserve document bytes, revision, caret, selection, history, and notices"
    );
}

// traceability: untraced - R1073-471-IPGC-03 (#471) Ctrl+G preserves the closed-prompt Insert Image route, other overlays, and non-Prompt image-generation phases.
// mutant: consume Ctrl+G in EditorApp::try_image_generation_key outside Phase::Prompt.
#[test]
fn r1073_471_ipgc_03_ctrl_g_preserves_other_owners_and_closed_prompt_route() {
    // 1. Closed prompt (Phase::Idle): try_image_generation_key does not consume Ctrl+G,
    //    and handle_key routes decoded Ctrl+G through the prior Insert Image path (matching Ctrl+Shift+I).
    let (mut ctrl_g_app, _dir_g, calls_g, lookups_g) = stub_app("alpha\nbeta\ngamma\n");
    let (mut ctrl_shift_i_app, _dir_i, _, _) = stub_app("alpha\nbeta\ngamma\n");
    let _ = ctrl_g_app.render_frame(80, 24);
    let _ = ctrl_shift_i_app.render_frame(80, 24);
    ctrl_g_app.cursor_row = 1;
    ctrl_shift_i_app.cursor_row = 1;

    let ctrl_g = decoded_ctrl_g(KeyEventKind::Press);
    assert!(
        !ctrl_g_app.try_image_generation_key(&ctrl_g),
        "closed Generate Image phase must not consume Ctrl+G"
    );
    ctrl_g_app.handle_key(&ctrl_g);
    ctrl_shift_i_app.handle_key("ctrl+shift+i");

    assert!(matches!(ctrl_g_app.image_generation.phase, Phase::Idle));
    assert_eq!(
        ctrl_g_app.document_bytes(),
        ctrl_shift_i_app.document_bytes(),
        "closed-prompt Ctrl+G must preserve the prior Insert Image route"
    );
    assert_eq!(
        ctrl_g_app.editor_state.document.revision(),
        ctrl_shift_i_app.editor_state.document.revision()
    );
    assert_eq!(
        (ctrl_g_app.cursor_row, ctrl_g_app.cursor_col),
        (ctrl_shift_i_app.cursor_row, ctrl_shift_i_app.cursor_col)
    );
    assert_eq!(ctrl_g_app.notification, ctrl_shift_i_app.notification);
    assert_eq!(calls_g.load(Ordering::SeqCst), 0);
    assert_eq!(lookups_g.load(Ordering::SeqCst), 0);

    // 2. Command Palette owns input: Ctrl+G stays with the palette and does not open or cancel image generation.
    let (mut palette_app, _dir_p, calls_p, lookups_p) = stub_app("alpha\nbeta\n");
    palette_app.open_command_palette();
    palette_app.command_palette.set_query("Generate");
    let palette_before = snapshot(&palette_app);

    palette_app.handle_key(&ctrl_g);

    assert!(
        !palette_app.command_palette.is_open(),
        "Command Palette cancels on Ctrl+G without opening image generation (r1074-253-palette-ctrl-g-cancel)"
    );
    assert_eq!(palette_app.command_palette.query(), "");
    assert!(matches!(palette_app.image_generation.phase, Phase::Idle));
    assert_eq!(
        snapshot(&palette_app),
        EditorSnapshot {
            notification: None,
            ..palette_before
        }
    );
    assert_eq!(calls_p.load(Ordering::SeqCst), 0);
    assert_eq!(lookups_p.load(Ordering::SeqCst), 0);

    // 3. Another non-Prompt image-generation phase (Phase::Disposition): Ctrl+G leaves it intact.
    let (mut disp_app, _dir_d, calls_d, lookups_d) = stub_app("alpha\nbeta\n");
    let capture = disp_app
        .generation_capture("retained asset")
        .expect("capture for disposition fixture");
    disp_app.image_generation.phase = Phase::Disposition {
        image: stub_generated_image(),
        capture,
        armed: true,
    };
    let disp_before = snapshot(&disp_app);

    disp_app.route_key(&ctrl_g);

    assert!(
        matches!(disp_app.image_generation.phase, Phase::Idle),
        "Ctrl+G dismisses Phase::Disposition without saving (r1084-471-image-disposition-ctrl-g-c-dismiss)"
    );
    assert_eq!(
        snapshot(&disp_app),
        EditorSnapshot {
            modal_open: false,
            ..disp_before
        }
    );
    assert_eq!(calls_d.load(Ordering::SeqCst), 0);
    assert_eq!(lookups_d.load(Ordering::SeqCst), 0);
}
