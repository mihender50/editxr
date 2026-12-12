//! R1113-253-CHBS-01..04 (`r1113-253-export-prompt-ctrl-h-backspace`, issue #253):
//! While the Export destination prompt owns input, decoded `Ctrl+H` (`"ctrl+h"`,
//! `Press` and `Repeat`) aliases the existing `Backspace` route inside
//! `EditorApp::handle_export_key` across ASCII, empty, and Unicode destinations
//! while keeping printable `'h'`, `Release`, closed-prompt, and higher-priority
//! owner routing unchanged and preserving document, clipboard, history, and disk state.
#![allow(clippy::too_many_lines, clippy::similar_names)]

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::export::ExportFormat;
use editxr_core::state::{DirtyExit, ExitPhase};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportPromptSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    resolved_path: Option<PathBuf>,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    clipboard: Option<String>,
    history: editxr_document::History,
    notification: Option<String>,
    export_prompt: Option<(ExportFormat, String)>,
    prompt_lines: Vec<String>,
    worker_busy: bool,
    has_receipt: bool,
}

fn snapshot(app: &EditorApp) -> ExportPromptSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    ExportPromptSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        resolved_path: app.session.resolved_path_opt().map(Path::to_path_buf),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        export_prompt: app.export_prompt.clone(),
        prompt_lines: app.export_prompt_lines(),
        worker_busy: app.export_worker.is_busy(),
        has_receipt: app.last_export_receipt.is_some(),
    }
}

fn type_destination(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
    }
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(key)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for {expected}");
    };
    assert_eq!(key, expected);
    key
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_export_key (M1: omit `else if key == "ctrl+h" { "backspace" }` so Ctrl+H is ignored instead of deleting one trailing character like Backspace).
// traceability: untraced - R1113-253-CHBS-01 (#253) while the Export destination prompt owns input, decoded Ctrl+H (Press and Repeat) produces the same prompt buffer, overlay lines, and notification state as Backspace and removes one trailing ASCII character.
#[test]
fn r1113_253_chbs_01_decoded_alias_matches_backspace() {
    for (code, modifiers) in [
        (KeyCode::Char('h'), KeyModifiers::CONTROL),
        (KeyCode::Backspace, KeyModifiers::NONE),
    ] {
        assert_eq!(
            decode_event(&Event::Key(KeyEvent::new_with_kind(
                code,
                modifiers,
                KeyEventKind::Release,
            ))),
            None
        );
    }

    let doc = "# Export Title\n\nBody with café 界 text.\n";
    let ctrl_h_press = decoded_key(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+h",
    );
    let ctrl_h_repeat = decoded_key(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
        "ctrl+h",
    );
    let bs_press = decoded_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "backspace",
    );
    let bs_repeat = decoded_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "backspace",
    );

    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        let (mut ch_app, _ch_dir) = create_test_app(doc);
        let (mut bs_app, _bs_dir) = create_test_app(doc);

        for app in [&mut ch_app, &mut bs_app] {
            app.cursor_row = 2;
            app.cursor_col = 3;
            app.clipboard.set_internal_buffer("seeded-clip");
            app.open_export_prompt(format);
            type_destination(app, "report-v12");
            assert_eq!(app.export_prompt, Some((format, "report-v12".to_string())));
        }
        let shared_path = ch_app.session.resolved_path().to_path_buf();

        // 1. Decoded Ctrl+H Press removes one trailing ASCII character ("report-v12" -> "report-v1") matching Backspace Press.
        ch_app.handle_key(&ctrl_h_press);
        bs_app.handle_key(&bs_press);
        assert_eq!(
            ch_app.export_prompt,
            Some((format, "report-v1".to_string())),
            "decoded Ctrl+H Press must remove one trailing ASCII character in Export prompt ({format:?})"
        );
        let mut ch_snap = snapshot(&ch_app);
        let mut bs_snap = snapshot(&bs_app);
        bs_snap.resolved_path = Some(shared_path.clone());
        ch_snap.resolved_path = Some(shared_path.clone());
        assert_eq!(ch_snap, bs_snap);

        // 2. Decoded Ctrl+H Repeat removes the next trailing ASCII character ("report-v1" -> "report-v") matching Backspace Repeat.
        ch_app.handle_key(&ctrl_h_repeat);
        bs_app.handle_key(&bs_repeat);
        assert_eq!(
            ch_app.export_prompt,
            Some((format, "report-v".to_string())),
            "decoded Ctrl+H Repeat must remove one trailing ASCII character in Export prompt ({format:?})"
        );
        let mut ch_snap2 = snapshot(&ch_app);
        let mut bs_snap2 = snapshot(&bs_app);
        bs_snap2.resolved_path = Some(shared_path.clone());
        ch_snap2.resolved_path = Some(shared_path);
        assert_eq!(ch_snap2, bs_snap2);
    }
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_export_key (M2: map "ctrl+h" to "enter" or confirm/cancel the prompt instead of editing via "backspace", or mutate document/clipboard/history/disk state).
// traceability: untraced - R1113-253-CHBS-02 and R1113-253-CHBS-04 (#253) across empty and combining/ZWJ/CJK/multibyte destinations, Ctrl+H preserves exact Backspace semantics without confirming, closing, starting an export, or mutating document, clipboard, history, or disk state.
#[test]
fn r1113_253_chbs_02_boundaries_and_preservation() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app("alpha\n");
    let (mut hist_b, _db) = create_test_app("alpha\n");
    for key in ["x", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["x", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(snapshot(&hist_a).history, snapshot(&hist_b).history);

    let (mut ch_app, ch_dir) = create_test_app("# Heading café\nmiddle 界 line\nthird line\n");
    let (mut bs_app, _bs_dir) = create_test_app("# Heading café\nmiddle 界 line\nthird line\n");

    for app in [&mut ch_app, &mut bs_app] {
        app.handle_key("down");
        app.handle_key("!");
        app.handle_key("?");
        app.handle_key("ctrl+z");
        app.cursor_row = 1;
        app.cursor_col = 4;
        app.selection_anchor_row = Some(1);
        app.selection_anchor_col = Some(7);
        app.scroll_offset = 1;
        app.clipboard.set_internal_buffer("keep-seeded-clipboard");
        app.notification = None;
    }

    let doc_path = ch_app.session.resolved_path().to_path_buf();
    let disk_before = std::fs::read(&doc_path).unwrap();
    let base_snap = snapshot(&ch_app);
    assert!(base_snap.dirty);
    assert!(base_snap.history.can_undo());
    assert!(base_snap.history.can_redo());

    let ctrl_h_press = decoded_key(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+h",
    );
    let ctrl_h_repeat = decoded_key(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
        "ctrl+h",
    );
    let bs_press = decoded_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "backspace",
    );
    let bs_repeat = decoded_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "backspace",
    );

    // 1. Empty buffer boundary: Ctrl+H Press and Repeat keep the prompt open at "" without "Export needs a destination" or "Export cancelled".
    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        ch_app.open_export_prompt(format);
        bs_app.open_export_prompt(format);
        let open_notice = ch_app.notification.clone();

        for (ch_k, bs_k) in [(&ctrl_h_press, &bs_press), (&ctrl_h_repeat, &bs_repeat)] {
            ch_app.handle_key(ch_k);
            bs_app.handle_key(bs_k);
            assert_eq!(
                ch_app.export_prompt,
                Some((format, String::new())),
                "Ctrl+H on empty Export prompt must keep prompt open at empty string"
            );
            assert_eq!(ch_app.export_prompt, bs_app.export_prompt);
            assert_eq!(ch_app.notification, open_notice);
            assert_eq!(ch_app.notification, bs_app.notification);
            assert!(!ch_app.export_worker.is_busy());
            assert!(ch_app.last_export_receipt.is_none());
        }
    }

    // 2. Combining, ZWJ, CJK, and multibyte destination under private ScratchDir:
    // repeated Ctrl+H matches Backspace step-by-step down to empty without starting an export or mutating state (kills M2).
    let unicode_dest = ch_dir.path().join("café-e\u{0301}-界-👩‍💻.pdf");
    let unicode_str = unicode_dest.to_str().expect("UTF-8 scratch path");
    ch_app.open_export_prompt(ExportFormat::Pdf);
    bs_app.open_export_prompt(ExportFormat::Pdf);
    type_destination(&mut ch_app, unicode_str);
    type_destination(&mut bs_app, unicode_str);
    assert_eq!(
        ch_app.export_prompt,
        Some((ExportFormat::Pdf, unicode_str.to_string()))
    );

    let total_steps = unicode_str.chars().count() + 2;
    for step in 0..total_steps {
        let (ch_k, bs_k) = if step % 2 == 0 {
            (&ctrl_h_press, &bs_press)
        } else {
            (&ctrl_h_repeat, &bs_repeat)
        };
        ch_app.handle_key(ch_k);
        bs_app.handle_key(bs_k);

        assert!(
            ch_app.export_prompt.is_some(),
            "Ctrl+H at step {step} must keep Export prompt open (never confirm or cancel)"
        );
        assert_eq!(
            ch_app.export_prompt, bs_app.export_prompt,
            "Ctrl+H at step {step} must match Backspace buffer exactly"
        );
        assert_eq!(ch_app.export_prompt_lines(), bs_app.export_prompt_lines());
        assert_eq!(ch_app.notification, bs_app.notification);
        assert!(!ch_app.export_worker.is_busy());
        assert!(ch_app.last_export_receipt.is_none());
        assert!(
            !unicode_dest.exists(),
            "Ctrl+H must never write export destination {unicode_dest:?}"
        );
    }

    assert_eq!(
        ch_app.export_prompt,
        Some((ExportFormat::Pdf, String::new()))
    );
    let after = snapshot(&ch_app);
    assert_eq!(after.bytes, base_snap.bytes);
    assert_eq!(after.revision, base_snap.revision);
    assert_eq!(after.saved_revision, base_snap.saved_revision);
    assert_eq!(after.dirty, base_snap.dirty);
    assert_eq!(after.resolved_path, base_snap.resolved_path);
    assert_eq!(after.caret, base_snap.caret);
    assert_eq!(after.byte_offset, base_snap.byte_offset);
    assert_eq!(after.selection, base_snap.selection);
    assert_eq!(after.scroll, base_snap.scroll);
    assert_eq!(after.clipboard, base_snap.clipboard);
    assert_eq!(after.history, base_snap.history);
    assert_eq!(std::fs::read(&doc_path).unwrap(), disk_before);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_export_key (M3: map printable "h" to "backspace" instead of only "ctrl+h", or claim "ctrl+h" when Export prompt is closed or shielded by a higher-priority owner).
// traceability: untraced - R1113-253-CHBS-03 (#253) printable h appends to the Export destination, Ctrl+H Release is ignored, closed-prompt Ctrl+H leaves Export closed, and higher-priority CommandPalette and DirtyExit shield an open Export prompt.
#[test]
fn r1113_253_chbs_03_closed_and_shielded_routes() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );

    let ctrl_h = decoded_key(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+h",
    );

    // 1. Printable 'h' (Press and Repeat) appends 'h' to the Export destination rather than deleting (kills M3).
    for format in [ExportFormat::Pdf, ExportFormat::Docx] {
        let (mut app, _dir) = create_test_app("sample\n");
        app.open_export_prompt(format);
        type_destination(&mut app, "out/pat");
        assert_eq!(app.export_prompt, Some((format, "out/pat".to_string())));

        let plain_h_press = decoded_key(
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
            "h",
        );
        let plain_h_repeat = decoded_key(
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
            "h",
        );

        app.handle_key(&plain_h_press);
        assert_eq!(
            app.export_prompt,
            Some((format, "out/path".to_string())),
            "printable h Press must append 'h' to Export destination"
        );
        app.handle_key(&plain_h_repeat);
        assert_eq!(
            app.export_prompt,
            Some((format, "out/pathh".to_string())),
            "printable h Repeat must append 'h' to Export destination"
        );
        app.handle_key(&ctrl_h);
        assert_eq!(
            app.export_prompt,
            Some((format, "out/path".to_string())),
            "Ctrl+H must remove the trailing 'h' just typed"
        );
    }

    // 2. Closed Export prompt: try_export_key("ctrl+h") returns false and handle_key("ctrl+h") preserves closed state.
    let (mut closed_app, _closed_dir) = create_test_app("alpha\nbeta\n");
    closed_app.handle_key("!");
    closed_app.clipboard.set_internal_buffer("closed-clip");
    let closed_before = snapshot(&closed_app);
    assert!(closed_app.export_prompt.is_none());
    assert!(
        !closed_app.try_export_key(&ctrl_h),
        "closed Export prompt must return false on ctrl+h"
    );
    closed_app.handle_key(&ctrl_h);
    assert!(closed_app.export_prompt.is_none());
    assert_eq!(snapshot(&closed_app), closed_before);

    // 3. Higher-priority owner CommandPalette shields an open Export prompt from Ctrl+H.
    let (mut pal_app, _pal_dir) = create_test_app("alpha\nbeta\n");
    pal_app.open_export_prompt(ExportFormat::Pdf);
    type_destination(&mut pal_app, "out/keep.pdf");
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("Export");
    pal_app.handle_key(&ctrl_h);
    assert!(pal_app.command_palette.is_open());
    assert_eq!(
        pal_app.export_prompt,
        Some((ExportFormat::Pdf, "out/keep.pdf".to_string())),
        "CommandPalette must shield open Export prompt from Ctrl+H"
    );

    // 4. Higher-priority owner DirtyExit shields an open Export prompt from Ctrl+H.
    let (mut exit_app, _exit_dir) = create_test_app("alpha\nbeta\n");
    exit_app.handle_key("x");
    exit_app.open_export_prompt(ExportFormat::Docx);
    type_destination(&mut exit_app, "out/keep.docx");
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    exit_app.handle_key(&ctrl_h);
    assert_eq!(
        exit_app.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::Prompt),
        "DirtyExit prompt must remain active on Ctrl+H"
    );
    assert_eq!(
        exit_app.export_prompt,
        Some((ExportFormat::Docx, "out/keep.docx".to_string())),
        "DirtyExit must shield open Export prompt from Ctrl+H"
    );
}
