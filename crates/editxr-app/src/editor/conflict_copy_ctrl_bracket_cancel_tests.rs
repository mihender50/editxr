//! CBC-01..03 (`r1159-253-conflict-copy-ctrl-bracket-cancel`, issue #253):
//! While the conflict preview Save-as-copy destination overlay (`conflict_copy_dest`)
//! owns input, decoded `Ctrl+[` (`Press` and `Repeat`) cancels only
//! `conflict_copy_dest` (`None`) identically to `Esc`, while retaining the
//! unresolved `conflict_modal`, `conflict_diff_lines` / `overlay_scroll` diff
//! context, pending worker identity (`copy_pending`), document bytes, revisions,
//! undo/redo history, caret, selection, scroll offsets, clipboard, and disk file
//! without resolving the conflict or mutating disk.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{
    ConflictModal, CoreOutcome, DiskIdentity, DocumentKey, PathKey, RecoveryDiskMatch,
    RecoveryModal,
};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::{loop_step, EditorApp, Frame, Screen};
use crate::cli::OpenOptions;
use crate::config_loader::ConfigEnv;
use crate::testutil::ScratchDir;

const SEEDED_DOC: &str = "# Heading e\u{301}cole 漢字\nsecond line café 界\nthird line 🚀\n";
const SEEDED_CLIPBOARD: &str = "keep-seeded-clipboard-café-漢字";

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConflictCopySnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    overlay_scroll: usize,
    resolved_path: PathBuf,
    file_identity: Option<editxr_fs::FileIdentity>,
    disk_identity: Option<DiskIdentity>,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    clipboard: Option<String>,
    notification: Option<String>,
    last_outcome: Option<CoreOutcome>,
    history: History,
    conflict_modal: Option<ConflictModal>,
    conflict_diff_lines: Option<Vec<String>>,
    conflict_read_pending: Option<()>,
    conflict_copy_dest: Option<String>,
    copy_pending: Option<ConflictModal>,
    copy_modal_stash: Option<ConflictModal>,
    disk_bytes: Vec<u8>,
    save_in_flight: usize,
    parked_save_none: bool,
}

fn capture_snapshot(app: &EditorApp) -> ConflictCopySnapshot {
    let rev = app.editor_state.document.revision();
    let saved = app.editor_state.document.saved_revision();
    let session_path = app.session.path();
    ConflictCopySnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: !app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        overlay_scroll: app.view_offsets.overlay_scroll,
        resolved_path: app.session.resolved_path().to_path_buf(),
        file_identity: app.session.identity_opt(),
        disk_identity: app.editor_state.disk_identity,
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        last_outcome: app.editor_state.last_outcome.clone(),
        history: app.editor_state.document.history().clone(),
        conflict_modal: app.editor_state.conflict_modal.clone(),
        conflict_diff_lines: app.conflict_diff_lines.clone(),
        conflict_read_pending: app.conflict_read_pending,
        conflict_copy_dest: app.conflict_copy_dest.clone(),
        copy_pending: app.copy_pending.clone(),
        copy_modal_stash: app.copy_modal_stash.clone(),
        disk_bytes: std::fs::read(session_path).expect("fixture session file readable"),
        save_in_flight: app.save_worker.in_flight(),
        parked_save_none: app.parked_save.is_none(),
    }
}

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

fn send_via_loop_step(app: &mut EditorApp, event: &Event, viewport: (u16, u16)) -> String {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let key_name = match &decoded {
        InputEvent::Key(name) => name.clone(),
        other => panic!("expected InputEvent::Key, got {other:?}"),
    };
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        viewport,
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step must succeed");
    key_name
}

fn arm_conflict_modal(app: &mut EditorApp, with_pending_worker: bool) -> ConflictModal {
    let modal = ConflictModal {
        local_revision: app.editor_state.document.revision(),
        disk_identity: DiskIdentity {
            len: 73,
            modified: None,
            unix_ids: None,
            content_sha256: Some([0x5A; 32]),
        },
        path_key: app
            .editor_state
            .path_key
            .clone()
            .expect("test app opens a file with path_key"),
    };
    app.editor_state.conflict_modal = Some(modal.clone());
    if with_pending_worker {
        app.copy_pending = Some(ConflictModal {
            local_revision: app.editor_state.document.saved_revision(),
            disk_identity: DiskIdentity {
                len: 41,
                modified: None,
                unix_ids: None,
                content_sha256: Some([0x33; 32]),
            },
            path_key: modal.path_key.clone(),
        });
    }
    modal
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

fn seeded_conflict_copy_fixture(
    suffix: &str,
    open_key: &str,
    overlay_scroll: usize,
    with_pending_worker: bool,
) -> (EditorApp, ScratchDir, ConflictModal, Option<PathBuf>) {
    let (mut app, dir) = create_test_app(SEEDED_DOC);
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(3);
    app.scroll_offset = 1;
    app.viewport = (80, 16);
    app.clipboard.set_internal_buffer(SEEDED_CLIPBOARD);
    let _ = app.render_frame(80, 16);
    let modal = arm_conflict_modal(&mut app, with_pending_worker);
    app.view_offsets.overlay_scroll = overlay_scroll;
    app.notification = Some("standing conflict notice".to_owned());
    app.handle_key(open_key);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    let target_path = if suffix.is_empty() {
        None
    } else {
        let p = dir.path().join(suffix);
        let typed = p.to_string_lossy().into_owned();
        type_destination(&mut app, &typed);
        assert_eq!(app.conflict_copy_dest.as_deref(), Some(typed.as_str()));
        Some(p)
    };
    (app, dir, modal, target_path)
}

fn align_twin_identities(reference: &EditorApp, twin: &mut EditorApp) {
    twin.editor_state.document_key = reference.editor_state.document_key;
    twin.editor_state
        .path_key
        .clone_from(&reference.editor_state.path_key);
    twin.editor_state.disk_identity = reference.editor_state.disk_identity;
    if let (Some(r_mod), Some(t_mod)) = (
        &reference.editor_state.conflict_modal,
        &mut twin.editor_state.conflict_modal,
    ) {
        t_mod.path_key.clone_from(&r_mod.path_key);
    }
    if let (Some(r_pend), Some(t_pend)) = (&reference.copy_pending, &mut twin.copy_pending) {
        t_pend.path_key.clone_from(&r_pend.path_key);
    }
}

fn dispatch_cancel_pair(
    alias_app: &mut EditorApp,
    esc_twin: &mut EditorApp,
    kind: KeyEventKind,
    use_loop_step: bool,
    label: &str,
) {
    if use_loop_step {
        let alias_ev = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            kind,
        ));
        let esc_ev = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            kind,
        ));
        assert_eq!(
            send_via_loop_step(alias_app, &alias_ev, (80, 16)),
            "ctrl+[",
            "{label}"
        );
        assert_eq!(
            send_via_loop_step(esc_twin, &esc_ev, (80, 16)),
            "esc",
            "{label}"
        );
    } else {
        assert_eq!(
            dispatch_decoded(alias_app, KeyCode::Char('['), KeyModifiers::CONTROL, kind),
            "ctrl+[",
            "{label}"
        );
        assert_eq!(
            dispatch_decoded(esc_twin, KeyCode::Esc, KeyModifiers::NONE, kind),
            "esc",
            "{label}"
        );
    }
}

fn assert_bracket_matches_esc_twin(
    label: &str,
    suffix: &str,
    open_key: &str,
    overlay_scroll: usize,
    with_pending_worker: bool,
    kind: KeyEventKind,
    use_loop_step: bool,
) {
    let (mut alias_app, _adir, modal_before, alias_target) =
        seeded_conflict_copy_fixture(suffix, open_key, overlay_scroll, with_pending_worker);
    let (mut esc_twin, _edir, _esc_modal, _esc_target) =
        seeded_conflict_copy_fixture(suffix, open_key, overlay_scroll, with_pending_worker);
    align_twin_identities(&alias_app, &mut esc_twin);

    let before = capture_snapshot(&alias_app);
    assert!(
        before.dirty && before.conflict_modal.is_some() && before.conflict_copy_dest.is_some(),
        "{label}"
    );
    assert!(
        before.history.can_undo() && before.history.can_redo(),
        "{label}"
    );

    dispatch_cancel_pair(&mut alias_app, &mut esc_twin, kind, use_loop_step, label);

    assert!(
        alias_app.conflict_copy_dest.is_none(),
        "{label}: expected conflict_copy_dest owner transition to None (exact Esc-parity transition) after ctrl+["
    );
    assert_eq!(
        alias_app.conflict_copy_dest, esc_twin.conflict_copy_dest,
        "{label}: expected exact Esc-parity transition on conflict_copy_dest"
    );
    assert_eq!(
        alias_app.editor_state.conflict_modal.as_ref(),
        Some(&modal_before),
        "{label}: unresolved conflict_modal must remain intact"
    );
    if let Some(dest) = &alias_target {
        assert!(!dest.exists(), "{label}: cancel must not create {dest:?}");
    }

    let mut expected_after = before;
    expected_after.conflict_copy_dest = None;
    let after_alias = capture_snapshot(&alias_app);
    let mut after_esc = capture_snapshot(&esc_twin);
    after_esc
        .resolved_path
        .clone_from(&after_alias.resolved_path);
    after_esc.file_identity = after_alias.file_identity;
    assert_eq!(
        after_alias, expected_after,
        "{label}: only conflict_copy_dest may change"
    );
    assert_eq!(
        after_alias, after_esc,
        "{label}: full state after ctrl+[ must match Esc twin"
    );

    // Parent conflict modal remains active and can re-open conflict_copy_dest.
    alias_app.handle_key("s");
    assert_eq!(
        alias_app.conflict_copy_dest.as_deref(),
        Some(""),
        "{label}: parent conflict_modal must remain responsive after ctrl+["
    );
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_conflict_copy_key (M1: remove "ctrl+[" from the cancel alias arm; M3: consume "ctrl+[" without clearing conflict_copy_dest).
// traceability: untraced - CBC-01 (#253) while conflict_copy_dest owns input, decoded Ctrl+[ (Press and Repeat) clears only conflict_copy_dest to None identically to Esc while retaining the unresolved conflict_modal, overlay scroll, and pending worker ownership.
#[test]
fn cbc_01_alias_matches_escape() {
    for (label, suffix, open_key, scroll, pending, kind, use_loop) in [
        (
            "empty press direct",
            "",
            "c",
            0,
            false,
            KeyEventKind::Press,
            false,
        ),
        (
            "empty repeat direct",
            "",
            "c",
            4,
            true,
            KeyEventKind::Repeat,
            false,
        ),
        (
            "unicode press direct",
            "conflict-copy-café-漢字-🚀.md",
            "s",
            6,
            true,
            KeyEventKind::Press,
            false,
        ),
        (
            "unicode repeat direct",
            "conflict-copy-café-漢字-🚀.md",
            "s",
            3,
            false,
            KeyEventKind::Repeat,
            false,
        ),
        (
            "empty press loop",
            "",
            "c",
            5,
            true,
            KeyEventKind::Press,
            true,
        ),
        (
            "unicode repeat loop",
            "conflict-copy-café-漢字-🚀.md",
            "s",
            7,
            true,
            KeyEventKind::Repeat,
            true,
        ),
    ] {
        assert_bracket_matches_esc_twin(label, suffix, open_key, scroll, pending, kind, use_loop);
    }
}

fn enable_modal_insert(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.handle_key("i");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
}

fn assert_printable_bracket_and_edit_controls() {
    let (mut app, dir, modal_before, _) = seeded_conflict_copy_fixture("", "c", 5, true);
    let prefix = dir
        .path()
        .join("draft-café-")
        .to_string_lossy()
        .into_owned();
    type_destination(&mut app, &prefix);
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(prefix.as_str()));

    // Printable '[' (Press and Repeat) appends to conflict_copy_dest and stays owned without cancelling (kills M2).
    let mut expected = prefix.clone();
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let key = dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::NONE, kind);
        assert_eq!(key, "[");
        expected.push('[');
        assert!(
            app.conflict_copy_dest.is_some(),
            "printable '[' ({kind:?}) must keep conflict_copy_dest owned without cancelling"
        );
        assert_eq!(
            app.conflict_copy_dest.as_deref(),
            Some(expected.as_str()),
            "printable '[' ({kind:?}) must append to conflict_copy_dest"
        );
        assert_eq!(
            app.editor_state.conflict_modal.as_ref(),
            Some(&modal_before)
        );
    }

    // Backspace removes printable '[' clusters; Ctrl+U clears typed destination; Enter on empty notifies without closing.
    for _ in 0..2 {
        dispatch_decoded(
            &mut app,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
    }
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(prefix.as_str()));
    dispatch_decoded(
        &mut app,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    dispatch_decoded(
        &mut app,
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.conflict_copy_dest.as_deref(), Some(""));
    assert_eq!(
        app.notification.as_deref(),
        Some("Save copy needs a destination")
    );

    // Ctrl+[ then cancels conflict_copy_dest while preserving conflict_modal and pending worker state.
    dispatch_decoded(
        &mut app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(
        app.conflict_copy_dest.is_none(),
        "expected conflict_copy_dest owner transition to None after Ctrl+["
    );
    assert_eq!(
        app.editor_state.conflict_modal.as_ref(),
        Some(&modal_before),
        "parent conflict_modal identity and retained state must remain unresolved after Ctrl+["
    );
    assert!(
        app.copy_pending.is_some(),
        "pending worker ownership must remain intact after Ctrl+["
    );
}

fn assert_retained_state_and_diff_context() {
    for (suffix, kind) in [
        ("", KeyEventKind::Press),
        ("copy-target-café-漢字.md", KeyEventKind::Press),
        ("copy-target-café-漢字.md", KeyEventKind::Repeat),
    ] {
        let (mut app, _dir, modal_before, target_path) =
            seeded_conflict_copy_fixture(suffix, "s", 6, true);
        let (mut esc_app, _edir, _emodal, _etarget) =
            seeded_conflict_copy_fixture(suffix, "s", 6, true);
        align_twin_identities(&app, &mut esc_app);

        let before = capture_snapshot(&app);
        dispatch_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL, kind);
        dispatch_decoded(&mut esc_app, KeyCode::Esc, KeyModifiers::NONE, kind);

        assert!(app.conflict_copy_dest.is_none());
        assert_eq!(
            app.editor_state.conflict_modal.as_ref(),
            Some(&modal_before),
            "parent conflict_modal identity and metadata must remain unresolved after Ctrl+["
        );
        assert_eq!(
            app.copy_pending, before.copy_pending,
            "pending worker ownership must remain intact after Ctrl+["
        );
        if let Some(p) = &target_path {
            assert!(!p.exists(), "cancelled copy must not write {p:?}");
        }
        let mut expected_after = before;
        expected_after.conflict_copy_dest = None;
        let after = capture_snapshot(&app);
        let mut after_esc = capture_snapshot(&esc_app);
        after_esc.resolved_path.clone_from(&after.resolved_path);
        after_esc.file_identity = after.file_identity;
        assert_eq!(after, expected_after);
        assert_eq!(after, after_esc);
    }

    // Direct handle_conflict_copy_key("ctrl+[") with co-present conflict_diff_lines and nonzero overlay_scroll
    // clears only conflict_copy_dest while retaining diff lines, overlay_scroll, conflict_modal, and copy_pending.
    let (mut diff_ctx_app, _ddir, diff_modal, _) =
        seeded_conflict_copy_fixture("coexisting-diff-copy.md", "c", 9, true);
    let diff_lines = vec![
        "--- disk".to_owned(),
        "+++ local café 漢字".to_owned(),
        "@@ -1 +1 @@".to_owned(),
    ];
    diff_ctx_app.conflict_diff_lines = Some(diff_lines.clone());
    let before_diff_ctx = capture_snapshot(&diff_ctx_app);
    diff_ctx_app.handle_conflict_copy_key("ctrl+[");
    assert!(diff_ctx_app.conflict_copy_dest.is_none());
    assert_eq!(
        diff_ctx_app.editor_state.conflict_modal.as_ref(),
        Some(&diff_modal)
    );
    assert_eq!(diff_ctx_app.conflict_diff_lines, Some(diff_lines));
    assert_eq!(diff_ctx_app.view_offsets.overlay_scroll, 9);
    let mut expected_diff_ctx = before_diff_ctx;
    expected_diff_ctx.conflict_copy_dest = None;
    assert_eq!(capture_snapshot(&diff_ctx_app), expected_diff_ctx);
}

fn assert_shielding_and_closed_owner_routing() {
    // 1. Global Ctrl+Shift+Esc stop chord runs before conflict_copy_dest and leaves it open.
    let (mut stop_app, _sdir, _, _) =
        seeded_conflict_copy_fixture("stop-chord-copy.md", "c", 4, true);
    let expected_dest = stop_app.conflict_copy_dest.clone();
    stop_app.handle_key("ctrl+shift+esc");
    assert_eq!(stop_app.notification.as_deref(), Some("No agents running"));
    assert_eq!(stop_app.conflict_copy_dest, expected_dest);

    // 2. Higher-priority trust_prompt, recovery_modal, and conflict_read_pending shield conflict_copy_dest.
    let (mut trust_app, _tdir, _, _) =
        seeded_conflict_copy_fixture("trust-shield.md", "c", 2, false);
    let trust_dest = trust_app.conflict_copy_dest.clone();
    trust_app.trust_prompt = Some((
        OpenOptions {
            path: trust_app.session.resolved_path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        },
        ConfigEnv::default(),
    ));
    dispatch_decoded(
        &mut trust_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(trust_app.conflict_copy_dest, trust_dest);

    let (mut rec_app, rdir, _, _) =
        seeded_conflict_copy_fixture("recovery-shield.md", "c", 2, false);
    let rec_dest = rec_app.conflict_copy_dest.clone();
    let cp = rdir.write("rec.exr", b"cp");
    rec_app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: Path::new("/tmp/rec.md").to_path_buf(),
        recovered_revision: rec_app.editor_state.document.revision(),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: cp,
        recovered_content: "rec\n".to_owned(),
        disk_content: Some("disk\n".to_owned()),
    });
    dispatch_decoded(
        &mut rec_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(rec_app.conflict_copy_dest, rec_dest);

    let (mut pend_app, _pdir, _, _) =
        seeded_conflict_copy_fixture("pending-read-shield.md", "c", 2, false);
    let pend_dest = pend_app.conflict_copy_dest.clone();
    pend_app.conflict_read_pending = Some(());
    dispatch_decoded(
        &mut pend_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(pend_app.conflict_copy_dest, pend_dest);

    // 3. When conflict_copy_dest is None and conflict_modal is open, Ctrl+[ does not resolve the conflict;
    // existing 'k' (Keep) confirmation control still resolves ConflictChoice::Keep.
    let (mut parent_app, _pdir2, parent_modal, _) = seeded_conflict_copy_fixture("", "c", 0, false);
    parent_app.conflict_copy_dest = None;
    let parent_before = capture_snapshot(&parent_app);
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        dispatch_decoded(
            &mut parent_app,
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            kind,
        );
        assert_eq!(
            parent_app.editor_state.conflict_modal.as_ref(),
            Some(&parent_modal)
        );
        assert_eq!(capture_snapshot(&parent_app), parent_before);
    }
    dispatch_decoded(
        &mut parent_app,
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(parent_app.editor_state.conflict_modal.is_none());

    // 4. Closed conflict_modal (None): normal modal Insert -> Normal routing on Ctrl+[ stays intact.
    let (mut modal_app, _mdir) = create_test_app(SEEDED_DOC);
    enable_modal_insert(&mut modal_app);
    assert!(modal_app.editor_state.conflict_modal.is_none());
    assert!(modal_app.conflict_copy_dest.is_none());
    dispatch_decoded(
        &mut modal_app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
}

// mutant: crates/editxr-app/src/editor.rs::EditorApp::handle_conflict_copy_key (M2: treat printable "[" as the cancel alias; M4: cancel the parent conflict_modal or clear canonical document/worker state when cancelling conflict_copy_dest).
// traceability: untraced - CBC-02 and CBC-03 (#253) Ctrl+[ preserves full document, history, clipboard, disk, diff context, pending worker, and parent conflict_modal state, ignores Release, keeps printable "[" owned as destination text without cancelling, and preserves higher-priority owners, existing prompt controls, and closed-owner modal Ctrl+[ routing.
#[test]
fn cbc_02_state_and_controls() {
    // Non-vacuous History inequality control.
    let (mut hist_a, _da) = create_test_app(SEEDED_DOC);
    let (mut hist_b, _db) = create_test_app(SEEDED_DOC);
    for key in ["down", "!", "ctrl+z"] {
        hist_a.handle_key(key);
    }
    for key in ["down", "?", "ctrl+z"] {
        hist_b.handle_key(key);
    }
    assert_ne!(
        hist_a.editor_state.document.history(),
        hist_b.editor_state.document.history()
    );

    // KeyEventKind::Release decodes to None for Ctrl+[, Esc, and printable '['.
    for (code, modifiers) in [
        (KeyCode::Char('['), KeyModifiers::CONTROL),
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('['), KeyModifiers::NONE),
    ] {
        assert_eq!(decode_key(code, modifiers, KeyEventKind::Release), None);
    }

    assert_printable_bracket_and_edit_controls();
    assert_retained_state_and_diff_context();
    assert_shielding_and_closed_owner_routing();
}
