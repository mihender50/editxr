//! `R1105-471-IPCE-01..03`: `Ctrl+Home` and `Ctrl+End` in the Generate Image prompt move `prompt_caret` to the start and end edges like `Home` and `End`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_imagegen::provider::MAX_PROMPT_CHARS;
use editxr_imagegen::{ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::{paint_admitted_frame, Screen};
use super::*;

struct RecordingProvider {
    calls: Arc<AtomicUsize>,
}

impl ImageProvider for RecordingProvider {
    fn generate(
        &self,
        _request: &editxr_imagegen::ImageRequest,
        _cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        let info = editxr_imagegen::image_check::inspect(&bytes).expect("valid stub PNG");
        Ok(GeneratedImage {
            bytes,
            info,
            model_version: None,
        })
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
        other => panic!(
            "expected decoded InputEvent::Key for {code:?}/{modifiers:?}/{kind:?}, got {other:?}"
        ),
    }
}

fn open_prompt(app: &mut EditorApp) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    app.handle_key("enter");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open empty"
    );
    assert_eq!(app.image_generation.prompt_caret, None);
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

fn assert_prompt_state(app: &EditorApp, expected_prompt: &str, expected_caret: Option<usize>) {
    match &app.image_generation.phase {
        Phase::Prompt(actual) => {
            assert_eq!(
                actual, expected_prompt,
                "Generate Image prompt text mismatch"
            );
            assert_eq!(
                app.image_generation.prompt_caret, expected_caret,
                "Generate Image prompt_caret mismatch"
            );
        }
        Phase::Idle => panic!("expected Phase::Prompt, found Phase::Idle"),
        Phase::Consent { .. } => panic!("expected Phase::Prompt, found Phase::Consent"),
        Phase::Flight(_) => panic!("expected Phase::Prompt, found Phase::Flight"),
        Phase::Fallback { .. } => panic!("expected Phase::Prompt, found Phase::Fallback"),
        Phase::Disposition { .. } => panic!("expected Phase::Prompt, found Phase::Disposition"),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CanonicalSnapshot {
    bytes: Vec<u8>,
    revision: editxr_document::BufferRevision,
    saved_revision: editxr_document::BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    selection_range: Option<(usize, usize)>,
    scroll: usize,
    path_key: Option<PathKey>,
    document_key: Option<DocumentKey>,
    session_path: Option<PathBuf>,
    resolved_path: PathBuf,
    path_detached: bool,
    clipboard: Option<String>,
    history: editxr_document::History,
}

fn snapshot_canonical(app: &EditorApp) -> CanonicalSnapshot {
    CanonicalSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        dirty: app.editor_state.document.revision() != app.editor_state.document.saved_revision(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        selection_range: app.selection_range(),
        scroll: app.scroll_offset,
        path_key: app.editor_state.path_key.clone(),
        document_key: app.editor_state.document_key,
        session_path: app.session.path_opt().map(Path::to_path_buf),
        resolved_path: app.session.resolved_path().to_path_buf(),
        path_detached: app.editor_state.path_detached,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
    }
}

fn count_png_assets(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
        .count()
}

fn seed_dirty_history_selection_and_clipboard(target: &mut EditorApp) {
    target.handle_key("x");
    target.handle_key("y");
    target.handle_key("ctrl+z");
    target.handle_key("down");
    target.handle_key("right");
    target.handle_key("shift+right");
    target
        .clipboard
        .set_internal_buffer("seeded-ipce-clipboard".to_owned());
}

fn assert_limit_notice_parity(app: &mut EditorApp, ctrl_home_press: &str, ctrl_end_press: &str) {
    let full = "界".repeat(MAX_PROMPT_CHARS);
    app.image_generation.phase = Phase::Prompt(full.clone());
    app.image_generation.prompt_caret = None;
    app.handle_key("z");
    assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));

    app.handle_key(ctrl_home_press);
    assert_prompt_state(app, &full, Some(0));
    assert_eq!(
        app.notification.as_deref(),
        Some(PROMPT_LIMIT_NOTICE),
        "Ctrl+Home at MAX_PROMPT_CHARS must preserve PROMPT_LIMIT_NOTICE like Home"
    );

    app.handle_key(ctrl_end_press);
    assert_prompt_state(app, &full, None);
    assert_eq!(
        app.notification.as_deref(),
        Some(PROMPT_LIMIT_NOTICE),
        "Ctrl+End at MAX_PROMPT_CHARS must preserve PROMPT_LIMIT_NOTICE like End"
    );

    app.image_generation.phase = Phase::Prompt("short".to_owned());
    app.image_generation.prompt_caret = None;
    app.notification = Some(PROMPT_LIMIT_NOTICE.to_owned());
    app.handle_key(ctrl_home_press);
    assert_prompt_state(app, "short", Some(0));
    assert!(
        app.notification.is_none(),
        "carried PROMPT_LIMIT_NOTICE below MAX_PROMPT_CHARS retires on Ctrl+Home like Home"
    );

    app.notification = Some("Unrelated notice".to_owned());
    app.handle_key(ctrl_end_press);
    assert_prompt_state(app, "short", None);
    assert_eq!(
        app.notification.as_deref(),
        Some("Unrelated notice"),
        "unrelated notification must be preserved on Ctrl+End"
    );
    app.notification = None;
}

// mutant: M1 omit "ctrl+home" | "ctrl+end" from EditorApp::generation_prompt_key; M2 swap "ctrl+home" and "ctrl+end" or route them to wrong edge/action in EditorApp::generation_prompt_key.
// traceability: untraced - R1105-471-IPCE-01, R1105-471-IPCE-02, R1105-471-IPCE-03 (#471) decoded Ctrl+Home and Ctrl+End (Press and Repeat) move prompt_caret to start (Some(0) on non-empty, None on empty) and end (None) identically to Home and End while preserving prompt bytes, Phase::Prompt, limit notice parity, and canonical editor/provider state; post-v1 roadmap slice outside features.yaml.
#[test]
fn ipce_01_alias_matches_existing_action() {
    let ctrl_home_press = decoded_key(KeyCode::Home, KeyModifiers::CONTROL, KeyEventKind::Press);
    let ctrl_home_repeat = decoded_key(KeyCode::Home, KeyModifiers::CONTROL, KeyEventKind::Repeat);
    let ctrl_end_press = decoded_key(KeyCode::End, KeyModifiers::CONTROL, KeyEventKind::Press);
    let ctrl_end_repeat = decoded_key(KeyCode::End, KeyModifiers::CONTROL, KeyEventKind::Repeat);
    let home_press = decoded_key(KeyCode::Home, KeyModifiers::NONE, KeyEventKind::Press);
    let end_press = decoded_key(KeyCode::End, KeyModifiers::NONE, KeyEventKind::Press);

    assert_eq!(ctrl_home_press, "ctrl+home");
    assert_eq!(ctrl_home_repeat, "ctrl+home");
    assert_eq!(ctrl_end_press, "ctrl+end");
    assert_eq!(ctrl_end_repeat, "ctrl+end");
    assert_eq!(home_press, "home");
    assert_eq!(end_press, "end");
    for code in [KeyCode::Home, KeyCode::End] {
        assert!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                code,
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            )))
            .is_none(),
            "KeyEventKind::Release for Ctrl+{code:?} must decode to None"
        );
    }

    let (mut app, dir, calls, lookups) = stub_app("alpha line\nbeta line\n");
    let (mut ref_app, _ref_dir, _ref_calls, _ref_lookups) = stub_app("alpha line\nbeta line\n");
    for target in [&mut app, &mut ref_app] {
        seed_dirty_history_selection_and_clipboard(target);
    }
    let before = snapshot_canonical(&app);
    assert!(before.dirty && before.selection_range.is_some());
    assert!(!before.history.applied().is_empty() && !before.history.redoable().is_empty());

    let seeded_prompt = "cafe\u{0301} 👨\u{200d}👩\u{200d}👧\u{200d}👦 界!";
    let expected_mid_caret = "cafe\u{0301} ".len();
    for target in [&mut app, &mut ref_app] {
        open_prompt(target);
        type_text(target, seeded_prompt);
        assert_prompt_state(target, seeded_prompt, None);
        for _ in 0..4 {
            target.handle_key("left");
        }
        assert_prompt_state(target, seeded_prompt, Some(expected_mid_caret));
    }

    app.handle_key(&ctrl_home_press);
    ref_app.handle_key(&home_press);
    assert_prompt_state(&app, seeded_prompt, Some(0));
    assert_eq!(
        app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );
    app.handle_key(&ctrl_home_repeat);
    assert_prompt_state(&app, seeded_prompt, Some(0));

    type_text(&mut app, "^");
    type_text(&mut ref_app, "^");
    let after_start_insert = format!("^{seeded_prompt}");
    assert_prompt_state(&app, &after_start_insert, Some(1));
    assert_prompt_state(&ref_app, &after_start_insert, Some(1));

    app.handle_key(&ctrl_end_press);
    ref_app.handle_key(&end_press);
    assert_prompt_state(&app, &after_start_insert, None);
    assert_eq!(
        app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );
    app.handle_key(&ctrl_end_repeat);
    assert_prompt_state(&app, &after_start_insert, None);

    type_text(&mut app, "$");
    type_text(&mut ref_app, "$");
    let after_end_insert = format!("{after_start_insert}$");
    assert_prompt_state(&app, &after_end_insert, None);
    assert_prompt_state(&ref_app, &after_end_insert, None);

    app.handle_key(&ctrl_home_repeat);
    assert_prompt_state(&app, &after_end_insert, Some(0));
    app.handle_key(&ctrl_end_repeat);
    assert_prompt_state(&app, &after_end_insert, None);

    app.handle_key("ctrl+u");
    ref_app.handle_key("ctrl+u");
    assert_prompt_state(&app, "", None);
    app.handle_key(&ctrl_home_press);
    ref_app.handle_key(&home_press);
    assert_prompt_state(&app, "", None);
    assert_eq!(
        app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );
    app.handle_key(&ctrl_end_press);
    ref_app.handle_key(&end_press);
    assert_prompt_state(&app, "", None);
    assert_eq!(
        app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );

    assert_limit_notice_parity(&mut app, &ctrl_home_press, &ctrl_end_press);

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(count_png_assets(dir.path()), 0);
    assert_eq!(snapshot_canonical(&app), before);
}

fn assert_higher_priority_owners_shield(app: &mut EditorApp, ctrl_home: &str, ctrl_end: &str) {
    app.find_query = Some("alpha".to_owned());
    assert!(!app.try_image_generation_key(ctrl_home));
    assert!(!app.try_image_generation_key(ctrl_end));
    app.handle_key(ctrl_home);
    app.handle_key(ctrl_end);
    assert_prompt_state(app, "cat", Some(2));
    app.find_query = None;

    app.save_as_destination = Some("copy.md".to_owned());
    assert!(!app.try_image_generation_key(ctrl_home));
    assert!(!app.try_image_generation_key(ctrl_end));
    app.handle_key(ctrl_home);
    app.handle_key(ctrl_end);
    assert_prompt_state(app, "cat", Some(2));
    app.save_as_destination = None;

    app.exit_phase = super::super::ExitPhase::DirtyExit(editxr_core::state::DirtyExit::Prompt);
    assert!(!app.try_image_generation_key(ctrl_home));
    assert!(!app.try_image_generation_key(ctrl_end));
    app.handle_key(ctrl_home);
    app.handle_key(ctrl_end);
    assert_prompt_state(app, "cat", Some(2));
    app.exit_phase = super::super::ExitPhase::Editing;

    app.recovery_diagnostic = Some("recovery diagnostic".to_owned());
    assert!(!app.try_image_generation_key(ctrl_home));
    assert!(!app.try_image_generation_key(ctrl_end));
    app.handle_key(ctrl_home);
    assert!(app.recovery_diagnostic.is_none());
    assert_prompt_state(app, "cat", Some(2));
    app.recovery_diagnostic = Some("recovery diagnostic".to_owned());
    app.handle_key(ctrl_end);
    assert!(app.recovery_diagnostic.is_none());
    assert_prompt_state(app, "cat", Some(2));
}

fn assert_consent_and_disposition_controls(app: &mut EditorApp, ctrl_home: &str, ctrl_end: &str) {
    app.handle_key("enter");
    assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
    app.image_generation.prompt_caret = Some(2);
    app.handle_key(ctrl_end);
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "unarmed Phase::Consent must remain pending on Ctrl+End"
    );
    assert_eq!(app.image_generation.prompt_caret, Some(2));

    let mut screen = Screen::default();
    paint_admitted_frame(app, &mut screen, (80, 0), true, &mut |_| Ok(())).unwrap();
    app.image_generation.arm();
    app.handle_key(ctrl_end);
    let unarmed_lines = app.image_generation.lines(80).expect("consent lines");
    assert!(
        unarmed_lines.iter().any(|l| l.contains("[ Deny ]")),
        "unpresented consent at tiny viewport must keep Deny focused on Ctrl+End"
    );

    paint_admitted_frame(app, &mut screen, (80, 24), true, &mut |_| Ok(())).unwrap();
    app.image_generation.arm();
    app.handle_key(ctrl_end);
    let allow_lines = app.image_generation.lines(80).expect("consent lines");
    assert!(
        allow_lines.iter().any(|l| l.contains("[ Allow ]")),
        "armed Phase::Consent must focus Allow on Ctrl+End"
    );
    app.handle_key(ctrl_home);
    let deny_lines = app.image_generation.lines(80).expect("consent lines");
    assert!(
        deny_lines.iter().any(|l| l.contains("[ Deny ]")),
        "armed Phase::Consent must focus Deny on Ctrl+Home"
    );
    assert_eq!(app.image_generation.prompt_caret, Some(2));

    let Phase::Consent { capture, .. } =
        std::mem::replace(&mut app.image_generation.phase, Phase::Idle)
    else {
        panic!("expected Phase::Consent");
    };
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&1_u32.to_be_bytes());
    png.extend_from_slice(&1_u32.to_be_bytes());
    let info = editxr_imagegen::image_check::inspect(&png).expect("valid stub PNG");
    app.image_generation.phase = Phase::Disposition {
        image: GeneratedImage {
            bytes: png,
            info,
            model_version: None,
        },
        capture,
        armed: true,
    };
    app.handle_key(ctrl_home);
    app.handle_key(ctrl_end);
    assert!(
        matches!(
            app.image_generation.phase,
            Phase::Disposition { armed: true, .. }
        ),
        "Phase::Disposition must ignore Ctrl+Home and Ctrl+End without publishing or dismissing"
    );
    assert_eq!(app.image_generation.prompt_caret, Some(2));
    app.handle_key("esc");
    assert!(matches!(app.image_generation.phase, Phase::Idle));
}

// mutant: M3 move "ctrl+home" | "ctrl+end" handling outside its Phase::Prompt and image_generation_at_front() owner/visibility guard in EditorApp::try_image_generation_key.
// traceability: untraced - R1105-471-IPCE-02, R1105-471-IPCE-03 (#471) when Phase::Prompt does not own input or a higher-priority owner shields it, Ctrl+Home and Ctrl+End preserve existing routing and guards without mutating hidden prompt state or granting authority; post-v1 roadmap slice outside features.yaml.
#[test]
fn ipce_02_controls_preserve_state_and_routing() {
    let ctrl_home = decoded_key(KeyCode::Home, KeyModifiers::CONTROL, KeyEventKind::Press);
    let ctrl_end = decoded_key(KeyCode::End, KeyModifiers::CONTROL, KeyEventKind::Press);

    let (mut app, dir, calls, lookups) = stub_app("alpha\nbeta\n");
    app.clipboard
        .set_internal_buffer("preserved-clipboard".to_owned());
    let before = snapshot_canonical(&app);

    open_prompt(&mut app);
    type_text(&mut app, "cat");
    app.handle_key("left");
    assert_prompt_state(&app, "cat", Some(2));

    assert_higher_priority_owners_shield(&mut app, &ctrl_home, &ctrl_end);

    app.handle_key("home");
    assert_prompt_state(&app, "cat", Some(0));
    app.handle_key("right");
    assert_prompt_state(&app, "cat", Some(1));
    app.handle_key("end");
    assert_prompt_state(&app, "cat", None);
    app.handle_key("s");
    assert_prompt_state(&app, "cats", None);

    assert_consent_and_disposition_controls(&mut app, &ctrl_home, &ctrl_end);

    app.image_generation.prompt_caret = Some(3);
    assert!(!app.try_image_generation_key(&ctrl_home));
    assert!(!app.try_image_generation_key(&ctrl_end));
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(app.image_generation.prompt_caret, Some(3));

    app.handle_key(&ctrl_end);
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(app.image_generation.prompt_caret, Some(3));
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));

    app.handle_key(&ctrl_home);
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(app.image_generation.prompt_caret, Some(3));
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(count_png_assets(dir.path()), 0);
    assert_eq!(snapshot_canonical(&app), before);
}
