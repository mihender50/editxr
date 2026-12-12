//! R1115-253-CHBS-01..04: Decoded Ctrl+H (Press and Repeat) in Edit Link aliases
//! existing Backspace on active Label/Target while Release yields None, printable
//! `'h'`/`'H'` appends text, closed prompt and higher-priority owners remain
//! shielded, and document/history/selection/tabs/clipboard/disk bytes stay untouched.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::DocumentKey;
use editxr_document::BufferRevision;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::*;

#[derive(Debug, PartialEq, Eq)]
struct LinkEditPromptSnapshot {
    label: String,
    target: String,
    field: LinkEditField,
    invalid: Option<&'static str>,
    notification: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct EditorSideEffectSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    undo_len: usize,
    redo_len: usize,
    clipboard: Option<String>,
    active_tab: usize,
    parked_tabs: usize,
    tab_generation: u64,
    prompt_doc_key: Option<DocumentKey>,
    prompt_revision: BufferRevision,
    captured_text: String,
    captured_target: String,
}

fn prompt_snapshot(app: &EditorApp) -> LinkEditPromptSnapshot {
    let prompt = app
        .link_edit_prompt
        .as_ref()
        .expect("link edit prompt open");
    LinkEditPromptSnapshot {
        label: prompt.label.clone(),
        target: prompt.target.clone(),
        field: prompt.field,
        invalid: prompt.invalid,
        notification: app.notification.clone(),
    }
}

fn side_effect_snapshot(app: &EditorApp) -> EditorSideEffectSnapshot {
    let hist = app.editor_state.document.history();
    let rev = app.editor_state.document.revision();
    let saved = app.editor_state.document.saved_revision();
    let prompt = app
        .link_edit_prompt
        .as_ref()
        .expect("link edit prompt open");
    EditorSideEffectSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        undo_len: hist.applied().len(),
        redo_len: hist.redoable().len(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        active_tab: app.tabs.active,
        parked_tabs: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        prompt_doc_key: prompt.document_key,
        prompt_revision: prompt.revision,
        captured_text: prompt.link.text.clone(),
        captured_target: prompt.link.target.clone(),
    }
}

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected InputEvent for {code:?} {modifiers:?} {kind:?}: {other:?}"),
    }
}

fn decoded_ctrl_h(kind: KeyEventKind) -> String {
    let key = decode_key(KeyCode::Char('h'), KeyModifiers::CONTROL, kind)
        .unwrap_or_else(|| panic!("expected key for Ctrl+H ({kind:?})"));
    assert_eq!(key, "ctrl+h");
    key
}

fn decoded_backspace(kind: KeyEventKind) -> String {
    let key = decode_key(KeyCode::Backspace, KeyModifiers::NONE, kind)
        .unwrap_or_else(|| panic!("expected key for Backspace ({kind:?})"));
    assert_eq!(key, "backspace");
    key
}

fn type_keys(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        let key = if ch == ' ' {
            "space".to_owned()
        } else {
            ch.to_string()
        };
        app.handle_key(&key);
    }
}

fn open_link_edit(app: &mut EditorApp, caret: usize) {
    app.cursor_row = 0;
    app.cursor_col = caret;
    app.open_command_palette();
    type_keys(app, "Edit Existing Link");
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|c| c.id.as_str()),
        Some("link.edit")
    );
    app.handle_key("enter");
    assert!(app.link_edit_prompt.is_some());
}

// mutant: M1 remove only ctrl+h alias in EditorApp::handle_link_edit_key (key == "backspace")
// traceability: untraced - R1115-253-CHBS-01 (#253) decoded Ctrl+H Press and Repeat match Backspace across Label/Target and invalid-delimiter recovery with independent ASCII deletion assertions, while Release yields None.
#[test]
fn r1115_253_chbs_01_decoded_alias_matches_backspace() {
    assert_eq!(
        decode_key(
            KeyCode::Char('h'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None,
        "terminal Release for Ctrl+H must decode to None"
    );

    let doc = "See [abcd](https://ex.org/xy)\n";
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let ctrl_h = decoded_ctrl_h(kind);
        let backspace = decoded_backspace(kind);

        let (mut ch_app, _ch_dir) = create_test_app(doc);
        let (mut bs_app, _bs_dir) = create_test_app(doc);
        open_link_edit(&mut ch_app, 6);
        open_link_edit(&mut bs_app, 6);

        // 1. Active Label: independent expected ASCII deletion + twin parity.
        ch_app.handle_key(&ctrl_h);
        bs_app.handle_key(&backspace);
        {
            let p = ch_app
                .link_edit_prompt
                .as_ref()
                .expect("prompt remains open");
            assert_eq!(p.field, LinkEditField::Label);
            assert_eq!(
                p.label, "abc",
                "Ctrl+H ({kind:?}) must remove trailing 'd' from Label"
            );
            assert_eq!(
                p.target, "https://ex.org/xy",
                "inactive Target must stay intact"
            );
        }
        assert_eq!(
            prompt_snapshot(&ch_app),
            prompt_snapshot(&bs_app),
            "Label Ctrl+H ({kind:?}) must match Backspace twin"
        );

        // 2. Active Target after Tab: independent ASCII deletion + invalid-state cleanup parity.
        ch_app.handle_key("tab");
        bs_app.handle_key("tab");
        ch_app.handle_key(&ctrl_h);
        bs_app.handle_key(&backspace);
        {
            let p = ch_app
                .link_edit_prompt
                .as_ref()
                .expect("prompt remains open");
            assert_eq!(p.field, LinkEditField::Target);
            assert_eq!(
                p.target, "https://ex.org/x",
                "Ctrl+H ({kind:?}) must remove trailing 'y' from Target"
            );
            assert_eq!(p.label, "abc", "inactive Label must stay intact");
        }
        assert_eq!(
            prompt_snapshot(&ch_app),
            prompt_snapshot(&bs_app),
            "Target Ctrl+H ({kind:?}) must match Backspace twin"
        );

        // 3. Invalid-delimiter recovery: delimiter rejection sets prompt.invalid, Ctrl+H clears invalid like Backspace.
        ch_app.handle_key(")");
        bs_app.handle_key(")");
        assert_eq!(
            ch_app.link_edit_prompt.as_ref().unwrap().invalid,
            Some("invalid target")
        );
        ch_app.handle_key(&ctrl_h);
        bs_app.handle_key(&backspace);
        assert_eq!(
            ch_app.link_edit_prompt.as_ref().unwrap().invalid,
            None,
            "Ctrl+H must clear prompt.invalid like Backspace"
        );
        assert_eq!(
            ch_app.link_edit_prompt.as_ref().unwrap().target,
            "https://ex.org/"
        );
        assert_eq!(prompt_snapshot(&ch_app), prompt_snapshot(&bs_app));
    }
}

// mutant: M2 map ctrl+h to enter in EditorApp::handle_link_edit_key (confirms/closes prompt and mutates document)
// traceability: untraced - R1115-253-CHBS-02 R1115-253-CHBS-04 (#253) Ctrl+H preserves combining/ZWJ/CJK/multibyte/empty Backspace boundaries across Label and Target while keeping prompt open and leaving document, history, caret, selection, clipboard, tabs, and private disk bytes unchanged.
#[test]
fn r1115_253_chbs_02_boundaries_and_preservation() {
    let doc = "Top [a\u{754c}\u{1f44d}\u{1f3fd}e\u{301}](https://ex.org/\u{1f469}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466})\n";
    let (mut ch_app, ch_dir) = create_test_app(doc);
    let (mut bs_app, _bs_dir) = create_test_app(doc);

    let file_path = ch_dir.path().join("note.md");
    let disk_seed = b"private fixture bytes\n";
    std::fs::write(&file_path, disk_seed).expect("write fixture file");

    // Seed dirty edits, undo + redo entries, and seeded clipboard before opening Link Edit.
    for app in [&mut ch_app, &mut bs_app] {
        app.cursor_row = 0;
        app.cursor_col = doc.trim_end_matches('\n').len();
        app.handle_key("!");
        app.handle_key("?");
        app.apply_history(HistoryIntent::Undo);
        app.clipboard.set_internal_buffer("seeded-link-clipboard");
        open_link_edit(app, 6);
    }

    let side_before = side_effect_snapshot(&ch_app);
    assert!(side_before.dirty);
    assert!(side_before.undo_len >= 1);
    assert!(side_before.redo_len >= 1);

    let ctrl_h = decoded_ctrl_h(KeyEventKind::Press);
    let backspace = decoded_backspace(KeyEventKind::Repeat);

    // Walk Label: combining cluster -> emoji+skin-tone modifier -> CJK -> ASCII -> empty -> extra empty no-op.
    let initial_clusters = 4;
    let steps = ["a\u{754c}\u{1f44d}\u{1f3fd}", "a\u{754c}", "a", "", ""];
    assert_eq!(steps.len(), initial_clusters + 1);
    for expected in steps {
        ch_app.handle_key(&ctrl_h);
        bs_app.handle_key(&backspace);
        assert!(ch_app.link_edit_prompt.is_some());
        assert_eq!(ch_app.link_edit_prompt.as_ref().unwrap().label, expected);
        assert_eq!(prompt_snapshot(&ch_app), prompt_snapshot(&bs_app));
        assert_eq!(side_effect_snapshot(&ch_app), side_before);
    }

    // Switch to Target and verify ZWJ cluster deletion preserves inactive empty Label and all side-effect state.
    ch_app.handle_key("tab");
    bs_app.handle_key("tab");
    ch_app.handle_key(&ctrl_h);
    bs_app.handle_key(&backspace);
    {
        let p = ch_app
            .link_edit_prompt
            .as_ref()
            .expect("prompt remains open");
        assert_eq!(p.field, LinkEditField::Target);
        assert_eq!(p.target, "https://ex.org/");
        assert_eq!(p.label, "");
    }
    assert_eq!(prompt_snapshot(&ch_app), prompt_snapshot(&bs_app));
    assert_eq!(side_effect_snapshot(&ch_app), side_before);
    assert_eq!(
        std::fs::read(&file_path).expect("read fixture file"),
        disk_seed
    );
}

// mutant: M3 map printable h to backspace in EditorApp::handle_link_edit_key
// traceability: untraced - R1115-253-CHBS-03 (#253) printable 'h'/'H' appends text when Edit Link owns input, closed prompt returns false from try_link_edit_key("ctrl+h"), and CommandPalette/DirtyExit shield open Link Edit from Ctrl+H.
#[test]
fn r1115_253_chbs_03_closed_and_shielded_routes() {
    let ctrl_h = decoded_ctrl_h(KeyEventKind::Press);

    // 1. Printable 'h' (Press and Repeat) and 'H' append characters rather than deleting.
    let (mut type_app, _type_dir) = create_test_app("See [ab](https://ex.org/t)\n");
    open_link_edit(&mut type_app, 6);
    for (kind, expected) in [(KeyEventKind::Press, "abh"), (KeyEventKind::Repeat, "abhh")] {
        let plain_h = decode_key(KeyCode::Char('h'), KeyModifiers::NONE, kind).unwrap();
        assert_eq!(plain_h, "h");
        type_app.handle_key(&plain_h);
        assert_eq!(
            type_app.link_edit_prompt.as_ref().unwrap().label,
            expected,
            "printable 'h' ({kind:?}) must append rather than backspace"
        );
    }
    let upper_h = decode_key(KeyCode::Char('H'), KeyModifiers::SHIFT, KeyEventKind::Press).unwrap();
    type_app.handle_key(&upper_h);
    assert_eq!(type_app.link_edit_prompt.as_ref().unwrap().label, "abhhH");

    // 2. Closed prompt: try_link_edit_key("ctrl+h") returns false, full-route Ctrl+H leaves prompt closed & buffer untouched.
    let (mut closed_app, _closed_dir) = create_test_app("hello");
    closed_app.cursor_row = 0;
    closed_app.cursor_col = 5;
    assert!(closed_app.link_edit_prompt.is_none());
    assert!(!closed_app.try_link_edit_key(&ctrl_h));
    closed_app.handle_key(&ctrl_h);
    assert!(closed_app.link_edit_prompt.is_none());
    assert_eq!(closed_app.document_bytes(), b"hello");

    // 3. Higher-priority owner (CommandPalette) shields open Link Edit prompt from Ctrl+H.
    let (mut pal_app, _pal_dir) = create_test_app("See [xy](https://ex.org/t)\n");
    open_link_edit(&mut pal_app, 6);
    pal_app.open_command_palette();
    pal_app.command_palette.set_query("ab");
    let snap_pal = prompt_snapshot(&pal_app);
    pal_app.handle_key(&ctrl_h);
    assert!(pal_app.command_palette.is_open());
    assert_eq!(
        prompt_snapshot(&pal_app),
        snap_pal,
        "CommandPalette must shield underlying Link Edit prompt from Ctrl+H"
    );

    // 4. Higher-priority owner (DirtyExit) shields open Link Edit prompt from Ctrl+H.
    let (mut exit_app, _exit_dir) = create_test_app("See [xy](https://ex.org/t)\n");
    open_link_edit(&mut exit_app, 6);
    let snap_exit = prompt_snapshot(&exit_app);
    exit_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    exit_app.handle_key(&ctrl_h);
    assert_eq!(exit_app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert_eq!(
        prompt_snapshot(&exit_app),
        snap_exit,
        "DirtyExit must shield underlying Link Edit prompt from Ctrl+H"
    );
}
