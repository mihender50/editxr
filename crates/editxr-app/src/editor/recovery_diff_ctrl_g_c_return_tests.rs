//! RDR-01..03 (`r1108-253-recovery-diff-ctrl-g-c-return`): decoded `Ctrl+G` and `Ctrl+C`
//! in `RecoveryView::Diff` return to `RecoveryView::Prompt` identically to `Esc`.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::{PathKey, RecoveryDiskMatch, RecoveryModal};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{EditorApp, RecoveryView};
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;
use crate::testutil::ScratchDir;

const SEEDED_DOC: &str = "Alpha e\u{301}cole 漢字\nsecond line\nthird line\n";
const SEEDED_CLIPBOARD: &str = "keep-seeded-clipboard";
const CHECKPOINT_BYTES: &[u8] = b"checkpoint-marker-r1108-v1";

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?}: {other:?}"),
    }
}

fn dispatch_decoded(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let key = decode_key(code, modifiers, kind)
        .unwrap_or_else(|| panic!("expected key for {code:?} {modifiers:?} {kind:?}"));
    app.handle_key(&key);
    key
}

fn open_same_path_app(path: &Path) -> EditorApp {
    let (session, doc) = crate::session::Session::open(path).unwrap();
    let opts = OpenOptions {
        path: path.to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new(session, &doc, &opts)
}

#[derive(Debug, PartialEq, Eq)]
struct ModalSnapshot {
    canonical_path: PathBuf,
    recovered_revision: BufferRevision,
    disk_status: RecoveryDiskMatch,
    record_path: PathBuf,
    recovered_content: String,
    disk_content: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct RecoverySnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    resolved_path: PathBuf,
    path_key: Option<PathKey>,
    clipboard: Option<String>,
    notification: Option<String>,
    history: History,
    modal: Option<ModalSnapshot>,
    diff_lines: Vec<String>,
    checkpoint_bytes: Option<Vec<u8>>,
    save_in_flight: usize,
    parked_save_none: bool,
}

fn capture_snapshot(app: &EditorApp, checkpoint_path: &Path) -> RecoverySnapshot {
    let modal = app
        .editor_state
        .recovery_modal
        .as_ref()
        .map(|m| ModalSnapshot {
            canonical_path: m.canonical_path.clone(),
            recovered_revision: m.recovered_revision,
            disk_status: m.disk_status,
            record_path: m.record_path.clone(),
            recovered_content: m.recovered_content.clone(),
            disk_content: m.disk_content.clone(),
        });
    RecoverySnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        clean: app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        resolved_path: app.session.resolved_path().to_path_buf(),
        path_key: app.editor_state.path_key.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        history: app.editor_state.document.history().clone(),
        modal,
        diff_lines: app.recovery_diff_lines.clone(),
        checkpoint_bytes: std::fs::read(checkpoint_path).ok(),
        save_in_flight: app.save_worker.in_flight(),
        parked_save_none: app.parked_save.is_none(),
    }
}

fn install_seeded_recovery_modal(
    app: &mut EditorApp,
    dir: &ScratchDir,
    identical_tiny: bool,
) -> PathBuf {
    let checkpoint_path = dir.write("recovery-checkpoint.exr", CHECKPOINT_BYTES);
    let (disk_lines, rec_lines) = if identical_tiny {
        ("same line\n".to_owned(), "same line\n".to_owned())
    } else {
        (
            "disk line e\u{301}cole\n".repeat(30),
            "recovered line 漢字\n".repeat(30),
        )
    };
    app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: app.session.resolved_path().to_path_buf(),
        recovered_revision: app.editor_state.document.revision(),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: checkpoint_path.clone(),
        recovered_content: rec_lines,
        disk_content: Some(disk_lines),
    });
    app.recovery_view = RecoveryView::Prompt;
    app.view_offsets.overlay_scroll = 0;
    checkpoint_path
}

fn seeded_recovery_diff_fixture(
    viewport: (u16, u16),
    identical_tiny: bool,
) -> (EditorApp, ScratchDir, PathBuf) {
    let (mut app, dir) = create_test_app(SEEDED_DOC);
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.apply_history(HistoryIntent::Undo);
    app.cursor_row = 1;
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;
    app.viewport = viewport;
    app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let checkpoint_path = install_seeded_recovery_modal(&mut app, &dir, identical_tiny);
    let view_key = dispatch_decoded(
        &mut app,
        KeyCode::Char('v'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(view_key, "v");
    assert!(app.recovery_view == RecoveryView::Diff);
    assert!(!app.recovery_diff_lines.is_empty());
    app.notification = Some("standing recovery notice".to_owned());
    (app, dir, checkpoint_path)
}

fn assert_alias_matches_esc_twin(
    label: &str,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected_key: &str,
    viewport: (u16, u16),
    identical_tiny: bool,
) {
    let (mut app, _dir, cp_path) = seeded_recovery_diff_fixture(viewport, identical_tiny);
    let (mut esc_twin, _tdir, twin_cp_path) =
        seeded_recovery_diff_fixture(viewport, identical_tiny);

    if !identical_tiny {
        dispatch_decoded(
            &mut app,
            KeyCode::PageDown,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        dispatch_decoded(
            &mut app,
            KeyCode::Down,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        dispatch_decoded(
            &mut esc_twin,
            KeyCode::PageDown,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        dispatch_decoded(
            &mut esc_twin,
            KeyCode::Down,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        assert_eq!(app.view_offsets.overlay_scroll, 8, "{label}");
        assert_eq!(esc_twin.view_offsets.overlay_scroll, 8, "{label}");
    }

    let before = capture_snapshot(&app, &cp_path);
    assert!(!before.clean && before.modal.is_some(), "{label}");
    assert!(
        before.history.can_undo() && before.history.can_redo(),
        "{label}"
    );
    assert_eq!(
        before.checkpoint_bytes.as_deref(),
        Some(CHECKPOINT_BYTES),
        "{label}"
    );

    let decoded = dispatch_decoded(&mut app, code, modifiers, kind);
    assert_eq!(decoded, expected_key, "{label}");
    dispatch_decoded(
        &mut esc_twin,
        KeyCode::Esc,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );

    assert!(
        app.recovery_view == RecoveryView::Prompt,
        "{label}: expected RecoveryView::Prompt after alias"
    );
    assert!(esc_twin.recovery_view == RecoveryView::Prompt, "{label}");
    assert_eq!(app.view_offsets.overlay_scroll, 0, "{label}");
    assert_eq!(
        app.view_offsets.overlay_scroll, esc_twin.view_offsets.overlay_scroll,
        "{label}"
    );
    assert_eq!(capture_snapshot(&app, &cp_path), before, "{label}");
    assert_eq!(
        std::fs::read(&twin_cp_path).ok().as_deref(),
        Some(CHECKPOINT_BYTES),
        "{label}"
    );
    assert_eq!(app.notification, esc_twin.notification, "{label}");
    assert_eq!(app.document_bytes(), esc_twin.document_bytes(), "{label}");
    assert_eq!(
        app.clipboard.internal_buffer(),
        esc_twin.clipboard.internal_buffer(),
        "{label}"
    );
    assert!(app.recovery_worker.try_error().is_none(), "{label}");

    // Returned modal stays functional: pressing `v` re-enters RecoveryView::Diff.
    dispatch_decoded(
        &mut app,
        KeyCode::Char('v'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(app.recovery_view == RecoveryView::Diff, "{label}");
}

// mutant: M1 omit "ctrl+g" or "ctrl+c" from the RecoveryView::Diff return guard; M2 dispatch RecoveryChoice::Recover or Discard instead of returning to RecoveryView::Prompt.
// traceability: untraced - RDR-01 & RDR-02 (r1108-253-recovery-diff-ctrl-g-c-return, #253) Decoded Ctrl+G and Ctrl+C (Press and Repeat) in RecoveryView::Diff return to RecoveryView::Prompt and zero overlay_scroll identically to Esc while retaining modal identity, checkpoint bytes, document, clipboard, and undo/redo history; Release yields None.
#[test]
fn rdr_01_alias_matches_existing_action() {
    assert_eq!(
        decode_key(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None
    );
    assert_eq!(
        decode_key(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None
    );
    assert_eq!(
        decode_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Release),
        None
    );

    // Non-vacuous History equality control: equal (undo, redo) lengths with distinct edits differ.
    let (_probe_app, probe_dir) = create_test_app(SEEDED_DOC);
    let probe_path = probe_dir.write("hist-probe.md", SEEDED_DOC.as_bytes());
    let mut hist_a = open_same_path_app(&probe_path);
    let mut hist_b = open_same_path_app(&probe_path);
    hist_b.editor_state.document_key = hist_a.editor_state.document_key;
    for k in ["down", "!", "ctrl+z"] {
        hist_a.handle_key(k);
    }
    for k in ["down", "?", "ctrl+z"] {
        hist_b.handle_key(k);
    }
    assert_ne!(
        hist_a.editor_state.document.history(),
        hist_b.editor_state.document.history()
    );

    for (label, code, kind, expected) in [
        (
            "ctrl+g press",
            KeyCode::Char('g'),
            KeyEventKind::Press,
            "ctrl+g",
        ),
        (
            "ctrl+g repeat",
            KeyCode::Char('g'),
            KeyEventKind::Repeat,
            "ctrl+g",
        ),
        (
            "ctrl+c press",
            KeyCode::Char('c'),
            KeyEventKind::Press,
            "ctrl+c",
        ),
        (
            "ctrl+c repeat",
            KeyCode::Char('c'),
            KeyEventKind::Repeat,
            "ctrl+c",
        ),
    ] {
        assert_alias_matches_esc_twin(
            label,
            code,
            KeyModifiers::CONTROL,
            kind,
            expected,
            (80, 10),
            false,
        );
    }

    // Tiny/identical diff surface matches Esc twin identically.
    assert_alias_matches_esc_twin(
        "tiny ctrl+g",
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
        (80, 2),
        true,
    );
    assert_alias_matches_esc_twin(
        "tiny ctrl+c",
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
        (80, 2),
        true,
    );
}

fn assert_trust_prompt_shields_recovery_diff(code: KeyCode, expected_key: &str) {
    let (mut app, _dir, cp_path) = seeded_recovery_diff_fixture((80, 10), false);
    dispatch_decoded(
        &mut app,
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    dispatch_decoded(
        &mut app,
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.view_offsets.overlay_scroll, 8);
    app.trust_prompt = Some((
        OpenOptions {
            path: app.session.resolved_path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        },
        ConfigEnv::default(),
    ));
    assert!(app.trust_prompt_active());

    let decoded = dispatch_decoded(&mut app, code, KeyModifiers::CONTROL, KeyEventKind::Press);
    assert_eq!(decoded, expected_key);
    assert!(app.recovery_view == RecoveryView::Diff);
    assert_eq!(app.view_offsets.overlay_scroll, 8);
    assert!(app.editor_state.recovery_modal.is_some());
    assert_eq!(
        std::fs::read(&cp_path).ok().as_deref(),
        Some(CHECKPOINT_BYTES)
    );
}

fn assert_absent_modal_normal_routes_preserved() {
    // Absent recovery_modal: Ctrl+C copies active selection into clipboard (kills M3).
    let (mut copy_app, _copy_dir) = create_test_app("Alpha beta\nsecond\n");
    copy_app.clipboard.set_internal_buffer("old-clipboard");
    copy_app.selection_anchor_row = Some(0);
    copy_app.selection_anchor_col = Some(0);
    copy_app.cursor_row = 0;
    copy_app.cursor_col = 5;
    assert!(copy_app.editor_state.recovery_modal.is_none());
    let copy_key = dispatch_decoded(
        &mut copy_app,
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(copy_key, "ctrl+c");
    assert_eq!(copy_app.clipboard.internal_buffer(), Some("Alpha"));

    // Absent recovery_modal: Ctrl+G executes normal insert_image_at route (kills M3).
    let (mut img_app, _image_dir) = create_test_app("Alpha beta\nsecond\n");
    let rev_before = img_app.editor_state.document.revision();
    let row_before = img_app.cursor_row;
    let img_key = dispatch_decoded(
        &mut img_app,
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(img_key, "ctrl+g");
    assert_ne!(img_app.editor_state.document.revision(), rev_before);
    assert_eq!(img_app.cursor_row, row_before + 1);
    let doc_text = String::from_utf8(img_app.document_bytes()).unwrap();
    assert!(doc_text.contains("!["));
}

// mutant: M3 move the Ctrl+G/Ctrl+C return guard outside recovery_modal.is_some() or RecoveryView::Diff.
// traceability: untraced - RDR-02 & RDR-03 (r1108-253-recovery-diff-ctrl-g-c-return, #253) Prompt view no-op, absent-modal normal Ctrl+C/Ctrl+G routes, global/trust shielding, printable g/c non-return, page/arrow scroll, and existing r/d choices remain intact.
#[test]
fn rdr_02_controls_preserve_state_and_routing() {
    // 1. RecoveryView::Prompt: Ctrl+G and Ctrl+C retain Prompt no-op and do not zero overlay_scroll.
    let (mut prompt_app, prompt_dir) = create_test_app(SEEDED_DOC);
    prompt_app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let prompt_cp = install_seeded_recovery_modal(&mut prompt_app, &prompt_dir, false);
    prompt_app.view_offsets.overlay_scroll = 3;
    let prompt_snap = capture_snapshot(&prompt_app, &prompt_cp);
    for (code, kind) in [
        (KeyCode::Char('g'), KeyEventKind::Press),
        (KeyCode::Char('g'), KeyEventKind::Repeat),
        (KeyCode::Char('c'), KeyEventKind::Press),
        (KeyCode::Char('c'), KeyEventKind::Repeat),
    ] {
        dispatch_decoded(&mut prompt_app, code, KeyModifiers::CONTROL, kind);
        assert!(prompt_app.recovery_view == RecoveryView::Prompt);
        assert_eq!(prompt_app.view_offsets.overlay_scroll, 3);
        assert_eq!(capture_snapshot(&prompt_app, &prompt_cp), prompt_snap);
    }

    // 2. Absent recovery_modal: ordinary Ctrl+C copy and Ctrl+G image-insert routes remain intact.
    assert_absent_modal_normal_routes_preserved();

    // 3. Higher-priority owners (global stop chord and trust prompt) shield RecoveryView::Diff.
    let (mut stop_app, _stop_dir, stop_cp) = seeded_recovery_diff_fixture((80, 10), false);
    dispatch_decoded(
        &mut stop_app,
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(stop_app.view_offsets.overlay_scroll, 7);
    stop_app.handle_key("ctrl+shift+esc");
    assert_eq!(stop_app.notification.as_deref(), Some("No agents running"));
    assert!(stop_app.recovery_view == RecoveryView::Diff);
    assert_eq!(stop_app.view_offsets.overlay_scroll, 7);
    assert_eq!(
        std::fs::read(&stop_cp).ok().as_deref(),
        Some(CHECKPOINT_BYTES)
    );

    assert_trust_prompt_shields_recovery_diff(KeyCode::Char('g'), "ctrl+g");
    assert_trust_prompt_shields_recovery_diff(KeyCode::Char('c'), "ctrl+c");

    // 4. Ordinary printable 'g'/'c' and existing page/arrow scroll controls stay intact in Diff.
    let (mut ctrl_app, _ctrl_dir, ctrl_cp) = seeded_recovery_diff_fixture((80, 10), false);
    dispatch_decoded(
        &mut ctrl_app,
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    dispatch_decoded(
        &mut ctrl_app,
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(ctrl_app.view_offsets.overlay_scroll, 8);
    let diff_snap = capture_snapshot(&ctrl_app, &ctrl_cp);
    for (ch, kind) in [
        ('g', KeyEventKind::Press),
        ('g', KeyEventKind::Repeat),
        ('c', KeyEventKind::Press),
        ('c', KeyEventKind::Repeat),
    ] {
        dispatch_decoded(&mut ctrl_app, KeyCode::Char(ch), KeyModifiers::NONE, kind);
        assert!(ctrl_app.recovery_view == RecoveryView::Diff);
        assert_eq!(ctrl_app.view_offsets.overlay_scroll, 8);
        assert_eq!(capture_snapshot(&ctrl_app, &ctrl_cp), diff_snap);
    }
    dispatch_decoded(
        &mut ctrl_app,
        KeyCode::Up,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(ctrl_app.view_offsets.overlay_scroll, 7);
    dispatch_decoded(
        &mut ctrl_app,
        KeyCode::PageUp,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(ctrl_app.view_offsets.overlay_scroll, 0);

    // 5. Existing 'r' (Recover) and 'd' (Discard) choices remain intact.
    let (mut rec_app, recover_dir) = create_test_app("disk baseline\n");
    let _recover_cp = install_seeded_recovery_modal(&mut rec_app, &recover_dir, false);
    dispatch_decoded(
        &mut rec_app,
        KeyCode::Char('r'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(rec_app.editor_state.recovery_modal.is_none());
    assert!(String::from_utf8(rec_app.document_bytes())
        .unwrap()
        .starts_with("recovered line 漢字"));

    let (mut disc_app, discard_dir) = create_test_app("disk baseline\n");
    let _discard_cp = install_seeded_recovery_modal(&mut disc_app, &discard_dir, false);
    dispatch_decoded(
        &mut disc_app,
        KeyCode::Char('d'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(disc_app.editor_state.recovery_modal.is_none());
    assert_eq!(disc_app.document_bytes(), b"disk baseline\n");
}
