//! R1194-851-IPB-01..03: Decoded Ctrl+[ (Press and Repeat, with Release ignored)
//! cancels the visible editor Generate Image prompt (`Phase::Prompt`) to
//! `Phase::Idle` and clears `prompt_caret` identically to `Esc` without opening
//! consent, looking up credentials, calling a provider, publishing an asset, or
//! mutating dirty Unicode document state, full undo/redo history, caret,
//! selection, scroll, clipboard, tabs/path/session identity, or modal mode.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::DirtyExit;
use editxr_document::History;
use editxr_imagegen::provider::MAX_PROMPT_CHARS;
use editxr_imagegen::{ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::super::ExitPhase;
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
    app.image_generation
        .set_worker_for_test(EditorImageWorker::recording_stub(
            Arc::new(RecordingProvider {
                calls: Arc::clone(&calls),
            }),
            Arc::new(move || {
                lookup_count.fetch_add(1, Ordering::SeqCst);
                Ok(StubCredential::Ready)
            }),
        ));
    (app, dir, calls, lookups)
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected decoded key {expected:?} for {event:?}");
    };
    assert_eq!(key, expected);
    key
}

fn decoded_ctrl_bracket(kind: KeyEventKind) -> String {
    decoded_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[")
}

fn decoded_esc() -> String {
    decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc")
}

fn open_prompt_via_palette(app: &mut EditorApp) {
    let prev_viewport = app.viewport;
    if prev_viewport.0 < 80 || prev_viewport.1 < 24 {
        let _ = app.render_frame(80, 24);
    }
    app.open_command_palette();
    assert!(
        app.command_palette.is_open(),
        "Command Palette must open before selecting Generate image"
    );
    app.command_palette.set_query("Generate image");
    app.handle_key("enter");
    assert!(
        !app.command_palette.is_open(),
        "Command Palette must close when launching Generate image"
    );
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open empty via Command Palette"
    );
    assert_eq!(app.image_generation.prompt_caret, None);
    app.notification = None;
    if prev_viewport != app.viewport {
        let _ = app.render_frame(prev_viewport.0, prev_viewport.1);
    }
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

fn has_png_assets(dir: &crate::testutil::ScratchDir) -> bool {
    std::fs::read_dir(dir.path())
        .expect("read scratch dir")
        .filter_map(Result::ok)
        .any(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IdentitySnapshot {
    parked_tabs_len: usize,
    active_tab: usize,
    tab_generation: u64,
    canonical_path: Option<PathBuf>,
    open_generation: Option<u64>,
    session_path: PathBuf,
    path_detached: bool,
    modal_mode: Mode,
    exit_phase: ExitPhase,
    readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnerSnapshot {
    modal_open: bool,
    pending: bool,
    prompt_caret: Option<usize>,
    flush_input: bool,
    overlay_lines_80: Option<Vec<String>>,
    overlay_lines_1: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    history: History,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    clipboard_internal: Option<String>,
    pending_graphics: Vec<u8>,
    notification: Option<String>,
    identity: IdentitySnapshot,
    owner: OwnerSnapshot,
}

fn snapshot(app: &EditorApp) -> EditorSnapshot {
    let target = app.source_target();
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        dirty: !app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        clipboard_internal: app.clipboard.internal_buffer().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
        notification: app.notification.clone(),
        identity: IdentitySnapshot {
            parked_tabs_len: app.tabs.parked.len(),
            active_tab: app.tabs.active,
            tab_generation: app.tabs.generation,
            canonical_path: app
                .editor_state
                .path_key
                .as_ref()
                .map(|key| key.canonical_path.clone()),
            open_generation: target.map(|t| t.document_key.open_generation),
            session_path: app.session.path().to_path_buf(),
            path_detached: app.editor_state.path_detached,
            modal_mode: app.modal_editing.mode,
            exit_phase: app.exit_phase,
            readonly: app.readonly,
        },
        owner: OwnerSnapshot {
            modal_open: app.image_generation.modal(),
            pending: app.image_generation.pending(),
            prompt_caret: app.image_generation.prompt_caret,
            flush_input: app.flush_input_before_read,
            overlay_lines_80: app.image_generation.lines(80),
            overlay_lines_1: app.image_generation.lines(1),
        },
    }
}

fn seed_dirty_unicode_state(app: &mut EditorApp) {
    app.handle_key("界");
    app.handle_key("🦀");
    app.apply_history(HistoryIntent::Undo);
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("shift+right");
    app.scroll_offset = 1;
    app.clipboard.set_internal_buffer("sentinel-界-clipboard");
    app.pending_graphics.clear();
    app.notification = None;
}

struct CancelCase<'a> {
    prompt_text: &'a str,
    left_steps: usize,
    kind: KeyEventKind,
    viewport: (u16, u16),
    trigger_limit_notice: bool,
}

fn seed_prompt_for_case(app: &mut EditorApp, case: &CancelCase<'_>) {
    open_prompt_via_palette(app);
    if case.prompt_text.chars().count() == MAX_PROMPT_CHARS {
        let prefix: String = case
            .prompt_text
            .chars()
            .take(MAX_PROMPT_CHARS - 1)
            .collect();
        app.image_generation.phase = Phase::Prompt(prefix);
        app.handle_key("界");
    } else {
        type_text(app, case.prompt_text);
    }
    if case.trigger_limit_notice {
        app.handle_key("z");
        assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));
    }
    for _ in 0..case.left_steps {
        app.handle_key("left");
    }
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p == case.prompt_text),
        "positive setup: prompt text must match before cancel"
    );
    if case.left_steps > 0 {
        assert!(
            app.image_generation.prompt_caret.is_some(),
            "positive setup: mid-prompt caret must be active before cancel"
        );
    }
}

fn assert_cancel_case(case: &CancelCase<'_>) {
    let (width, height) = case.viewport;
    let initial = "alpha 界\ncafe\u{301} 🦀 beta\ngamma\n";
    let (mut bracket_app, dir_b, calls_b, lookups_b) = stub_app(initial);
    let (mut esc_app, dir_e, calls_e, lookups_e) = stub_app(initial);
    seed_dirty_unicode_state(&mut bracket_app);
    seed_dirty_unicode_state(&mut esc_app);

    let _ = bracket_app.render_frame(width, height);
    let _ = esc_app.render_frame(width, height);
    let bracket_before = snapshot(&bracket_app);
    let esc_before = snapshot(&esc_app);
    seed_prompt_for_case(&mut bracket_app, case);
    seed_prompt_for_case(&mut esc_app, case);
    assert_eq!(
        bracket_app.image_generation.prompt_caret,
        esc_app.image_generation.prompt_caret
    );
    let _ = bracket_app.render_frame(width, height);
    let _ = esc_app.render_frame(width, height);

    let ctrl_bracket = decoded_ctrl_bracket(case.kind);
    let esc = decoded_esc();
    bracket_app.handle_key(&ctrl_bracket);
    esc_app.handle_key(&esc);

    assert!(
        matches!(bracket_app.image_generation.phase, Phase::Idle),
        "Ctrl+[ ({:?}, {width}x{height}) must cancel Phase::Prompt to Phase::Idle",
        case.kind
    );
    assert_eq!(
        bracket_app.image_generation.prompt_caret, None,
        "Ctrl+[ ({:?}, {width}x{height}) must clear prompt_caret",
        case.kind
    );
    let bracket_after = snapshot(&bracket_app);
    let mut esc_after = snapshot(&esc_app);
    assert_eq!(
        bracket_after.identity.canonical_path,
        bracket_before.identity.canonical_path
    );
    assert_eq!(
        bracket_after.identity.session_path,
        bracket_before.identity.session_path
    );
    assert_eq!(
        esc_after.identity.canonical_path,
        esc_before.identity.canonical_path
    );
    assert_eq!(
        esc_after.identity.session_path,
        esc_before.identity.session_path
    );
    esc_after.identity.canonical_path = bracket_after.identity.canonical_path.clone();
    esc_after.identity.session_path = bracket_after.identity.session_path.clone();
    assert_eq!(
        bracket_after, esc_after,
        "Ctrl+[ ({:?}, {width}x{height}) post-cancel snapshot must match Esc twin",
        case.kind
    );
    assert_eq!(calls_b.load(Ordering::SeqCst), 0);
    assert_eq!(lookups_b.load(Ordering::SeqCst), 0);
    assert_eq!(calls_e.load(Ordering::SeqCst), 0);
    assert_eq!(lookups_e.load(Ordering::SeqCst), 0);
    assert!(!bracket_app.image_generation.worker.occupied());
    assert!(!has_png_assets(&dir_b));
    assert!(!has_png_assets(&dir_e));

    open_prompt_via_palette(&mut bracket_app);
    assert_eq!(bracket_app.image_generation.prompt_caret, None);
    bracket_app.handle_key(&esc);
    assert!(matches!(bracket_app.image_generation.phase, Phase::Idle));
}

// traceability: untraced - R1194-851-IPB-01 (#851) decoded Ctrl+[ (Press and Repeat) cancels the visible Generate Image prompt opened via Command Palette to Phase::Idle and clears prompt_caret identically to Esc across empty, ASCII, Unicode mid-caret, and maximum-length prompts at 80x24 and 1x1 viewports.
// mutant: M1 crates/editxr-app/src/editor/image_generation.rs::EditorApp::generation_prompt_key (omit "ctrl+[" from the cancel arm so Ctrl+[ leaves Phase::Prompt open).
#[test]
fn ipb_01_palette_prompt_decoded_cancel_like_esc() {
    let max_prompt = "界".repeat(MAX_PROMPT_CHARS);
    let cases = [
        CancelCase {
            prompt_text: "",
            left_steps: 0,
            kind: KeyEventKind::Press,
            viewport: (80, 24),
            trigger_limit_notice: false,
        },
        CancelCase {
            prompt_text: "make a blue bird",
            left_steps: 4,
            kind: KeyEventKind::Press,
            viewport: (80, 24),
            trigger_limit_notice: false,
        },
        CancelCase {
            prompt_text: "cafe\u{301} 界 🦀 bird",
            left_steps: 5,
            kind: KeyEventKind::Repeat,
            viewport: (1, 1),
            trigger_limit_notice: false,
        },
        CancelCase {
            prompt_text: &max_prompt,
            left_steps: 3,
            kind: KeyEventKind::Press,
            viewport: (80, 24),
            trigger_limit_notice: true,
        },
        CancelCase {
            prompt_text: &max_prompt,
            left_steps: 1,
            kind: KeyEventKind::Repeat,
            viewport: (1, 1),
            trigger_limit_notice: true,
        },
    ];

    for case in &cases {
        assert_cancel_case(case);
    }
}

// traceability: untraced - R1194-851-IPB-02 (#851) Ctrl+[ cancellation never opens Phase::Consent, looks up credentials, calls a provider, writes an asset, or mutates canonical document bytes, revisions, full undo/redo history, caret/selection, scroll, clipboard, tabs/path/session identity, or modal editing mode.
// mutant: M2 crates/editxr-app/src/editor/image_generation.rs::EditorApp::generation_prompt_key (route "ctrl+[" into the Enter/Phase::Consent branch instead of cancelling to Phase::Idle).
#[test]
fn ipb_02_no_consent_or_side_effect_and_full_snapshot() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut app, dir, calls, lookups) =
            stub_app("first 界 line\ncafe\u{301} 🦀 second\nthird line\n");
        if !app.raw_view {
            app.handle_key("ctrl+r");
        }
        app.open_command_palette();
        app.command_palette
            .set_query("Edit: Toggle modal editing subset");
        app.handle_key("enter");
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        app.handle_key("i");
        assert_eq!(app.modal_editing.mode, Mode::Insert);

        seed_dirty_unicode_state(&mut app);
        let _ = app.render_frame(80, 24);
        let before = snapshot(&app);
        assert!(before.dirty, "positive setup: document must be dirty");
        assert!(
            !before.history.applied().is_empty(),
            "positive setup: undo history must be non-empty"
        );
        assert!(
            !before.history.redoable().is_empty(),
            "positive setup: redo history must be non-empty"
        );
        assert!(
            before.selection.0.is_some() && before.selection.1.is_some(),
            "positive setup: selection must be active"
        );
        assert_eq!(
            before.clipboard_internal.as_deref(),
            Some("sentinel-界-clipboard")
        );
        assert_eq!(before.identity.modal_mode, Mode::Insert);
        assert!(!before.owner.modal_open);
        assert_eq!(before.owner.prompt_caret, None);

        open_prompt_via_palette(&mut app);
        type_text(&mut app, "sunset 界 over 🦀 alpine mountains");
        for _ in 0..7 {
            app.handle_key("left");
        }
        let open_owner = snapshot(&app).owner;
        assert!(
            open_owner.modal_open,
            "positive setup: prompt modal must be open"
        );
        assert!(
            open_owner.prompt_caret.is_some(),
            "positive setup: prompt caret must be mid-string"
        );

        let ctrl_bracket = decoded_ctrl_bracket(kind);
        app.handle_key(&ctrl_bracket);

        assert!(
            !matches!(app.image_generation.phase, Phase::Consent { .. }),
            "Ctrl+[ ({kind:?}) must never open Phase::Consent"
        );
        assert!(
            matches!(app.image_generation.phase, Phase::Idle),
            "Ctrl+[ ({kind:?}) must cancel directly to Phase::Idle"
        );
        assert_eq!(app.image_generation.prompt_caret, None);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "provider must not be called on Ctrl+[ cancel"
        );
        assert_eq!(
            lookups.load(Ordering::SeqCst),
            0,
            "credentials must not be looked up on Ctrl+[ cancel"
        );
        assert!(
            !app.image_generation.worker.occupied(),
            "worker must not be occupied on Ctrl+[ cancel"
        );
        assert!(
            !has_png_assets(&dir),
            "no PNG asset may be written on Ctrl+[ cancel"
        );
        assert_eq!(
            snapshot(&app),
            before,
            "Ctrl+[ ({kind:?}) cancel must restore full pre-prompt snapshot without side effects"
        );
    }
}

fn assert_release_and_printable_bracket_under_limit() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "Ctrl+[ Release must decode to None"
    );
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None,
        "printable '[' Release must decode to None"
    );

    let (mut app, dir, calls, lookups) = stub_app("alpha 界\nbeta\n");
    seed_dirty_unicode_state(&mut app);
    let before_doc = app.document_bytes();
    let before_rev = app.editor_state.document.revision().get();

    open_prompt_via_palette(&mut app);
    type_text(&mut app, "ab界de");
    app.handle_key("left");
    app.handle_key("left");
    assert_eq!(app.image_generation.prompt_caret, Some(5));

    let bracket_press = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "[",
    );
    app.handle_key(&bracket_press);
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "ab界[de"),
        "printable '[' Press must insert at the prompt caret without cancelling"
    );
    assert_eq!(app.image_generation.prompt_caret, Some(6));

    let bracket_repeat = decoded_key(
        KeyCode::Char('['),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "[",
    );
    app.handle_key(&bracket_repeat);
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "ab界[[de"),
        "printable '[' Repeat must insert at the prompt caret without cancelling"
    );
    assert_eq!(app.image_generation.prompt_caret, Some(7));
    assert_eq!(app.document_bytes(), before_doc);
    assert_eq!(app.editor_state.document.revision().get(), before_rev);

    // Boundary: MAX_PROMPT_CHARS - 1 accepts '[' to reach MAX_PROMPT_CHARS without notice;
    // MAX_PROMPT_CHARS rejects '[' with PROMPT_LIMIT_NOTICE while staying in Phase::Prompt.
    app.image_generation.phase = Phase::Prompt("界".repeat(MAX_PROMPT_CHARS - 1));
    app.image_generation.prompt_caret = None;
    app.handle_key(&bracket_press);
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.chars().count() == MAX_PROMPT_CHARS && p.ends_with('[')),
        "printable '[' at MAX_PROMPT_CHARS - 1 must be accepted without cancelling"
    );
    assert_eq!(app.notification, None);

    app.handle_key(&bracket_press);
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.chars().count() == MAX_PROMPT_CHARS && p.ends_with('[')),
        "printable '[' at MAX_PROMPT_CHARS must keep the full prompt open"
    );
    assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!has_png_assets(&dir));
}

fn assert_existing_prompt_keys_and_global_stop() {
    let (mut app, _dir, calls, lookups) = stub_app("alpha\nbeta\n");
    open_prompt_via_palette(&mut app);
    type_text(&mut app, "alpha beta");
    app.handle_key("home");
    assert_eq!(app.image_generation.prompt_caret, Some(0));
    app.handle_key("delete");
    assert!(matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "lpha beta"));
    app.handle_key("end");
    assert_eq!(app.image_generation.prompt_caret, None);
    app.handle_key("ctrl+w");
    assert!(matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "lpha "));
    app.handle_key("backspace");
    assert!(matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "lpha"));
    app.handle_key("left");
    app.handle_key("ctrl+k");
    assert!(matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "lph"));

    // Global Stop chord runs before prompt handling without submitting or calling provider.
    app.handle_key("ctrl+shift+esc");
    assert_eq!(app.notification.as_deref(), Some("No agents running"));
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "lph"),
        "Global Stop must not submit or corrupt open Generate prompt"
    );

    app.handle_key("ctrl+u");
    assert!(matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()));
    type_text(&mut app, "cat");
    app.handle_key("enter");
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "Enter on non-empty prompt must still transition to Phase::Consent"
    );
    assert_eq!(app.image_generation.prompt_caret, None);
    assert!(app.flush_input_before_read);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
}

fn assert_shielded_and_closed_prompt_routes() {
    // 1. Shielded prompt: higher-priority DirtyExit owner shields Phase::Prompt and prompt_caret.
    let (mut shield_app, _s_dir, s_calls, s_lookups) = stub_app("alpha\nbeta\n");
    open_prompt_via_palette(&mut shield_app);
    type_text(&mut shield_app, "shielded prompt");
    shield_app.handle_key("left");
    shield_app.handle_key("left");
    let expected_caret = shield_app.image_generation.prompt_caret;
    assert!(expected_caret.is_some());

    shield_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let ctrl_bracket = decoded_ctrl_bracket(KeyEventKind::Press);
    shield_app.handle_key(&ctrl_bracket);
    assert_eq!(shield_app.exit_phase, ExitPhase::Editing);
    assert!(
        matches!(&shield_app.image_generation.phase, Phase::Prompt(p) if p == "shielded prompt"),
        "higher-priority owner must shield active Generate prompt from Ctrl+["
    );
    assert_eq!(shield_app.image_generation.prompt_caret, expected_caret);

    shield_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    shield_app.handle_key("c");
    assert_eq!(shield_app.exit_phase, ExitPhase::Editing);
    assert!(
        matches!(&shield_app.image_generation.phase, Phase::Prompt(p) if p == "shielded prompt")
    );
    shield_app.handle_key(&ctrl_bracket);
    assert!(matches!(shield_app.image_generation.phase, Phase::Idle));
    assert_eq!(shield_app.image_generation.prompt_caret, None);
    assert_eq!(s_calls.load(Ordering::SeqCst), 0);
    assert_eq!(s_lookups.load(Ordering::SeqCst), 0);

    // 2. Closed prompt (Phase::Idle): try_image_generation_key returns false and modal Insert -> Normal works.
    let (mut modal_app, _m_dir, m_calls, m_lookups) = stub_app("alpha\nbeta\n");
    if !modal_app.raw_view {
        modal_app.handle_key("ctrl+r");
    }
    modal_app.open_command_palette();
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal_app.handle_key("enter");
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    modal_app.handle_key("i");
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    modal_app.selection_anchor_row = Some(0);
    modal_app.selection_anchor_col = Some(2);

    assert!(
        !modal_app.try_image_generation_key(&ctrl_bracket),
        "Phase::Idle must not consume Ctrl+["
    );
    modal_app.handle_key(&ctrl_bracket);
    assert_eq!(
        modal_app.modal_editing.mode,
        Mode::Normal,
        "closed-prompt Ctrl+[ must reach modal editing and transition Insert to Normal"
    );
    assert_eq!(
        (
            modal_app.selection_anchor_row,
            modal_app.selection_anchor_col
        ),
        (None, None)
    );
    assert!(matches!(modal_app.image_generation.phase, Phase::Idle));
    assert_eq!(m_calls.load(Ordering::SeqCst), 0);
    assert_eq!(m_lookups.load(Ordering::SeqCst), 0);
}

// traceability: untraced - R1194-851-IPB-03 (#851) Release remains no input, printable '[' inserts at the prompt caret under MAX_PROMPT_CHARS, existing Enter/clear/delete/navigation and Global Stop remain intact, higher-priority owners shield Phase::Prompt, and closed Phase::Idle preserves modal Insert-to-Normal Ctrl+[ routing.
// mutant: M3 crates/editxr-app/src/editor/image_generation.rs::EditorApp::generation_prompt_key (map printable "[" to cancel) and M4 crates/editxr-app/src/editor/image_generation.rs::EditorApp::try_image_generation_key (consume "ctrl+[" while Phase::Idle).
#[test]
fn ipb_03_printable_release_shielded_and_closed_routes() {
    assert_release_and_printable_bracket_under_limit();
    assert_existing_prompt_keys_and_global_stop();
    assert_shielded_and_closed_prompt_routes();
}
