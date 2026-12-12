//! CAG-01..03 (#253): While a Codex App Server approval prompt is pending
//! (`codex_app_server_approval_pending()`), decoded `Ctrl+G` (Press and Repeat)
//! rejects the pending approval with `"user-reject"` identically to `n`, `N`,
//! `esc`, and `ctrl+c`, clearing `codex_app_server_pending_approval()` and
//! leaving the session terminal-rejected (`reason == "approval-rejected"`)
//! without granting capability, authorizing or applying any App Server mutation,
//! opening Insert Image, or mutating document bytes, revision, dirty state,
//! caret, selection, scroll, undo/redo history, or workspace trust; while
//! preserving printable `"g"` as a non-rejecting consumed key, `y`/`Y` accept
//! controls, higher-priority owner (`trust_prompt`, `recovery_modal`,
//! `ExitPhase::DirtyExit`) shielding, Global Stop (`ctrl+shift+esc`), and
//! post-dismissal `Ctrl+G` Insert Image routing.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DirtyExit, ExitPhase, RecoveryDiskMatch, RecoveryModal};
use editxr_core::WorkspaceTrust;
use editxr_document::{BufferRevision, History};
use editxr_ipc::{ApprovalRequest, ProtocolError};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{EditorApp, RecoveryView};
use crate::cli::OpenOptions;
use crate::ipc_host::IpcHost;
use crate::session::Session;
use crate::testutil::ScratchDir;

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

fn next_test_seq() -> usize {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

struct StubDirGuard(PathBuf);

impl Drop for StubDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct AppWithCodexStub {
    app: EditorApp,
    _scratch: ScratchDir,
    _stub_dir: StubDirGuard,
}

impl Drop for AppWithCodexStub {
    fn drop(&mut self) {
        if let Some(ipc) = self.app.ipc.as_mut() {
            ipc.shutdown();
        }
    }
}

fn write_fake_app_server_stub(label: &str, body: &str) -> (StubDirGuard, PathBuf) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = crate::test_tmp::temp_dir().join(format!(
        "editxr-r1136-{label}-{}-{}-{nanos}",
        std::process::id(),
        next_test_seq()
    ));
    std::fs::create_dir_all(&dir).expect("create fake app-server stub dir");
    let stub = dir.join("fake-codex-app-server");
    stub_writer::write_executable_stub(&stub, format!("#!/bin/sh\n{body}"))
        .expect("write fake app-server stub");
    (StubDirGuard(dir), stub)
}

const APP_SERVER_STUB_SPAWN_ATTEMPTS: usize = 8;

fn stub_spawn_error(stub: &Path, detail: &str) -> ProtocolError {
    ProtocolError::new(
        editxr_ipc::ErrorCode::Application(editxr_ipc::ApplicationErrorCode::CapabilityDenied),
        format!("cannot spawn Codex App Server {}: {detail}", stub.display()),
    )
}

// CI observed ETXTBSY on this test stub; its filesystem cause is not proven.
// Bound only the test harness retries. Production spawn and connect timeouts stay unchanged.
fn connect_test_app_server_with(
    stub: &Path,
    mut connect: impl FnMut() -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    let busy_error = stub_spawn_error(stub, "Text file busy (os error 26)");
    for attempt in 1..=APP_SERVER_STUB_SPAWN_ATTEMPTS {
        match connect() {
            Ok(()) => return Ok(()),
            Err(err) if err == busy_error => {
                if attempt == APP_SERVER_STUB_SPAWN_ATTEMPTS {
                    return Err(ProtocolError::new(
                        err.code,
                        format!(
                            "fake-app-server ETXTBSY harness bound exhausted after {attempt} attempts: {}",
                            err.message
                        ),
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("nonzero test-stub attempt bound")
}

fn wait_for_pending_approval(app: &mut EditorApp) -> ApprovalRequest {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let ipc = app.ipc.as_mut().expect("ipc host attached");
        let _ = ipc.take_batch();
        if let Some(pending) = ipc.codex_app_server_pending_approval().cloned() {
            return pending;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("Codex App Server pending approval did not arrive within 2s");
}

fn drain_until_codex_disconnected(app: &mut EditorApp) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        app.drain_ipc_requests();
        if app
            .ipc
            .as_ref()
            .expect("ipc host attached")
            .codex_app_server_disconnected()
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("Codex App Server disconnect barrier did not complete within 2s");
}

fn connect_pending_approval_stub(
    app: &mut EditorApp,
    label: &str,
    enable_writes: bool,
    post_decision_events: &str,
) -> StubDirGuard {
    let script = format!(
        "printf '%s\\n' '{{\"event\":\"thread.started\",\"thread_id\":\"th-r1136\"}}'\n\
         printf '%s\\n' '{{\"event\":\"approval.requested\",\"thread_id\":\"th-r1136\",\"request_id\":\"req-r1136\",\"category\":\"filesystem\",\"intent\":\"patch\"}}'\n\
         IFS= read -r _\n\
         {post_decision_events}\
         sleep 2\n"
    );
    let (guard, stub) = write_fake_app_server_stub(label, &script);
    attach_codex_host(app, &stub, enable_writes);
    let pending = wait_for_pending_approval(app);
    assert_eq!(pending.request_id, "req-r1136");
    assert!(app.codex_app_server_approval_pending());
    guard
}

fn attach_codex_host_with(
    app: &mut EditorApp,
    stub: &Path,
    enable_writes: bool,
    mut connect: impl FnMut(&mut IpcHost) -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    let (_sink, inbox) = mpsc::sync_channel(1);
    let mut host = IpcHost::new(None, inbox);
    if enable_writes {
        host.set_write_grant_for_test();
    }
    connect_test_app_server_with(stub, || connect(&mut host))?;
    app.attach_ipc(host);
    Ok(())
}

fn attach_codex_host(app: &mut EditorApp, stub: &Path, enable_writes: bool) {
    attach_codex_host_with(app, stub, enable_writes, |host| {
        host.connect_codex_app_server(stub, &[], false)
    })
    .expect("connect fake Codex App Server");
}

fn create_app_with_pending_approval(
    initial: &str,
    label: &str,
    seed_dirty: bool,
    enable_writes: bool,
    post_decision_events: &str,
) -> AppWithCodexStub {
    let (mut app, scratch) = create_test_app(initial);
    if seed_dirty {
        seed_dirty_unicode_state(&mut app);
    }
    let stub_dir =
        connect_pending_approval_stub(&mut app, label, enable_writes, post_decision_events);
    AppWithCodexStub {
        app,
        _scratch: scratch,
        _stub_dir: stub_dir,
    }
}

fn create_trust_prompt_app_with_pending_approval(label: &str) -> AppWithCodexStub {
    let scratch = ScratchDir::new("trust-prompt-codex-approval");
    std::fs::create_dir_all(scratch.path().join(".editxr")).expect("create .editxr");
    scratch.write(".editxr/config.toml", b"tab_width = 7\n");
    let path = scratch.write("test.md", "safe café 漢字\nsecond line\n".as_bytes());
    let (session, document) = Session::open(&path).expect("open session");
    let options = OpenOptions {
        path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut app = EditorApp::new_with_startup_inputs(session, &document, &options, None, None);
    if let Some((_, env)) = app.trust_prompt.as_mut() {
        *env = crate::config_loader::ConfigEnv::default();
    }
    assert!(
        app.trust_prompt_active(),
        "precondition: startup trust prompt must be active"
    );
    let stub_dir = connect_pending_approval_stub(&mut app, label, false, "");
    AppWithCodexStub {
        app,
        _scratch: scratch,
        _stub_dir: stub_dir,
    }
}

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!(
            "expected decode_event to produce InputEvent::Key({expected:?}) for {code:?} {modifiers:?} {kind:?}"
        );
    };
    assert_eq!(name, expected);
    name
}

fn seed_dirty_unicode_state(app: &mut EditorApp) {
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(
        app.editor_state.document.history().can_undo(),
        "precondition: undo stack must be non-empty"
    );
    assert!(
        app.editor_state.document.history().can_redo(),
        "precondition: redo stack must be non-empty"
    );
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision(),
        "precondition: buffer must be dirty"
    );
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    let _ = app.render_frame(80, 24);
}

#[derive(Debug, PartialEq, Eq)]
struct ApprovalSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    history: History,
    notification: Option<String>,
    link_trust: WorkspaceTrust,
    tab_width: u8,
    modals_open: (bool, bool),
    approval_pending: bool,
    mutations_applied: u32,
    writes_enabled: bool,
    serve_refuse_reason: Option<&'static str>,
}

fn snapshot(app: &mut EditorApp) -> ApprovalSnapshot {
    let revision = app.editor_state.document.revision().get();
    let saved_revision = app.editor_state.document.saved_revision().get();
    let approval_pending = app.codex_app_server_approval_pending();
    let (mutations_applied, writes_enabled, serve_refuse_reason) = {
        let ipc = app.ipc.as_mut().expect("ipc host attached");
        let applied = ipc.codex_app_server_mutations_applied();
        let writes = ipc.writes_enabled();
        let refuse = ipc
            .serve_codex_app_server_request("mutate")
            .err()
            .map(|r| r.reason);
        (applied, writes, refuse)
    };
    ApprovalSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        dirty: revision != saved_revision,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        link_trust: app.link_trust,
        tab_width: app.config.active().tab_width,
        modals_open: (app.command_palette.is_open(), app.image_generation.modal()),
        approval_pending,
        mutations_applied,
        writes_enabled,
        serve_refuse_reason,
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_codex_app_server_approval_key (M1 removing "ctrl+g" from the reject arm leaves the approval pending and fails dismissal/Denied assertions).
// traceability: untraced - CAG-01 (#253) decoded Ctrl+G (Press and Repeat) rejects a pending Codex App Server approval identically to n, N, esc, and ctrl+c while Release decodes to None.
#[test]
fn cag_01_alias_matches_existing_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+G"
    );

    let key_n = decoded_key(
        KeyCode::Char('n'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "n",
    );
    let key_upper_n = decoded_key(
        KeyCode::Char('N'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "N",
    );
    let key_esc = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let key_ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    let initial = "# Heading café e\u{301} 漢字 🚀\nsecond line\n";

    for (kind, label) in [
        (KeyEventKind::Press, "cag01-press"),
        (KeyEventKind::Repeat, "cag01-repeat"),
    ] {
        let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");

        let mut primary = create_app_with_pending_approval(initial, label, true, false, "");
        let before = snapshot(&mut primary.app);
        assert!(before.approval_pending);
        assert_eq!(before.serve_refuse_reason, Some("approval-pending"));
        let overlay_before = primary.app.render_codex_app_server_approval_lines(80);
        assert!(
            !overlay_before.is_empty(),
            "precondition: approval overlay lines must render while approval is pending"
        );

        primary.app.handle_key(&ctrl_g);

        assert!(
            !primary.app.codex_app_server_approval_pending(),
            "decoded ctrl+g ({kind:?}) must clear the pending Codex App Server approval"
        );
        assert!(
            primary
                .app
                .render_codex_app_server_approval_lines(80)
                .is_empty(),
            "decoded ctrl+g ({kind:?}) must clear approval overlay lines"
        );
        let primary_after = snapshot(&mut primary.app);
        assert_eq!(
            primary_after.serve_refuse_reason,
            Some("approval-rejected"),
            "decoded ctrl+g ({kind:?}) must transition the Codex App Server session to terminal approval-rejected"
        );
        assert_eq!(primary_after.mutations_applied, 0);
        assert_eq!(primary_after.modals_open, (false, false));
        assert!(
            !String::from_utf8_lossy(&primary_after.bytes).contains("![image]("),
            "decoded ctrl+g ({kind:?}) while approval owns input must not trigger Insert Image"
        );

        for (oracle_label, oracle_key) in [
            ("n", key_n.as_str()),
            ("N", key_upper_n.as_str()),
            ("esc", key_esc.as_str()),
            ("ctrl+c", key_ctrl_c.as_str()),
        ] {
            let mut twin = create_app_with_pending_approval(
                initial,
                &format!("{label}-{oracle_label}"),
                true,
                false,
                "",
            );
            twin.app.handle_key(oracle_key);
            let twin_after = snapshot(&mut twin.app);
            assert_eq!(
                primary_after, twin_after,
                "decoded ctrl+g ({kind:?}) post-dismissal state must match {oracle_label} cancel oracle"
            );
        }
    }
}

fn assert_post_decision_mutation_refused(
    initial: &str,
    label: &str,
    ctrl_g: &str,
    kind: KeyEventKind,
) {
    let post_decision_mutation_and_disconnect = "printf '%s\\n' '{\"event\":\"mutation.apply\",\"thread_id\":\"th-r1136\",\"expected_revision\":\"1\",\"text\":\"AGENT_INJECTED!\"}'\n\
         printf '%s\\n' '{\"event\":\"disconnected\",\"thread_id\":\"th-r1136\",\"reason\":\"done\"}'\n";
    let mut mut_guard = create_app_with_pending_approval(
        initial,
        &format!("{label}-mut-guard"),
        true,
        true,
        post_decision_mutation_and_disconnect,
    );
    let bytes_before = mut_guard.app.document_bytes();
    let rev_before = mut_guard.app.editor_state.document.revision().get();
    mut_guard.app.handle_key(ctrl_g);
    drain_until_codex_disconnected(&mut mut_guard.app);
    assert_eq!(
        mut_guard
            .app
            .ipc
            .as_ref()
            .expect("ipc")
            .codex_app_server_mutations_applied(),
        0,
        "post-decision mutation.apply after Ctrl+G ({kind:?}) rejection must be refused"
    );
    assert_eq!(mut_guard.app.document_bytes(), bytes_before);
    assert_eq!(
        mut_guard.app.editor_state.document.revision().get(),
        rev_before
    );
}

// mutant: crates/editxr-app/src/editor.rs::try_codex_app_server_approval_key (M2 routing "ctrl+g" to accept_codex_app_server_approval or M1 omitting "ctrl+g" fails explicit denial, no-mutation, and state-preservation assertions).
// traceability: untraced - CAG-02 (#253) rejecting a pending Codex App Server approval via Ctrl+G neither authorizes nor applies queued mutations and preserves dirty Unicode buffer, caret, selection, scroll, history, and restricted trust.
#[test]
fn cag_02_no_grant_and_state_parity() {
    let initial = "alpha café e\u{301} 漢字\nbeta 🚀 line\n";

    for (kind, label) in [
        (KeyEventKind::Press, "cag02-press"),
        (KeyEventKind::Repeat, "cag02-repeat"),
    ] {
        let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
        let mut harness = create_app_with_pending_approval(initial, label, true, true, "");

        let before = snapshot(&mut harness.app);
        assert!(before.approval_pending && before.dirty && before.writes_enabled);
        assert_eq!(before.link_trust, WorkspaceTrust::Restricted);
        assert_eq!(before.mutations_applied, 0);
        assert_eq!(before.serve_refuse_reason, Some("approval-pending"));

        harness.app.handle_key(&ctrl_g);
        harness.app.drain_ipc_requests();

        let after = snapshot(&mut harness.app);
        assert!(
            !after.approval_pending,
            "Ctrl+G ({kind:?}) must dismiss the pending approval"
        );
        assert_eq!(
            after.serve_refuse_reason,
            Some("approval-rejected"),
            "Ctrl+G ({kind:?}) must record terminal approval-rejected even when write grant is enabled"
        );
        assert_eq!(
            after.mutations_applied, 0,
            "Ctrl+G ({kind:?}) must never authorize or apply a Codex App Server mutation"
        );
        assert_eq!(after.bytes, before.bytes);
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.saved_revision, before.saved_revision);
        assert!(after.dirty);
        assert_eq!(after.caret, before.caret);
        assert_eq!(after.byte_offset, before.byte_offset);
        assert_eq!(after.selection, before.selection);
        assert_eq!(after.doc_scroll, before.doc_scroll);
        assert_eq!(after.hscroll, before.hscroll);
        assert_eq!(after.history, before.history);
        assert_eq!(after.notification, before.notification);
        assert_eq!(after.link_trust, WorkspaceTrust::Restricted);
        assert_eq!(after.tab_width, before.tab_width);
        assert_eq!(after.modals_open, (false, false));

        let auth_err = harness
            .app
            .ipc
            .as_mut()
            .expect("ipc host attached")
            .authorize_codex_app_server_mutation(after.revision, after.revision, "x")
            .expect_err("rejected session must refuse mutation authorization");
        assert_eq!(auth_err.reason, "unapproved");
        assert!(
            auth_err
                .detail
                .contains("thread status Failed is not approved/running"),
            "unexpected authorize_codex_app_server_mutation detail after rejection: {}",
            auth_err.detail
        );

        let mut esc_twin =
            create_app_with_pending_approval(initial, &format!("{label}-esc"), true, true, "");
        esc_twin.app.handle_key("esc");
        esc_twin.app.drain_ipc_requests();
        assert_eq!(after, snapshot(&mut esc_twin.app));

        harness.app.handle_key("ctrl+z");
        esc_twin.app.handle_key("ctrl+z");
        assert_eq!(harness.app.document_bytes(), esc_twin.app.document_bytes());
        harness.app.handle_key("ctrl+y");
        esc_twin.app.handle_key("ctrl+y");
        assert_eq!(harness.app.document_bytes(), esc_twin.app.document_bytes());

        assert_post_decision_mutation_refused(initial, label, &ctrl_g, kind);
    }
}

fn assert_higher_priority_owner_precedence(initial: &str, ctrl_g: &str) {
    let mut trust_harness = create_trust_prompt_app_with_pending_approval("cag03-trust-shield");
    let _ = trust_harness.app.render_frame(80, 24);
    assert!(trust_harness.app.trust_prompt_active());
    assert!(trust_harness.app.codex_app_server_approval_pending());

    trust_harness.app.handle_key(ctrl_g);
    assert!(!trust_harness.app.trust_prompt_active());
    assert_eq!(
        trust_harness.app.notification.as_deref(),
        Some("Workspace remains Restricted")
    );
    assert!(
        trust_harness.app.codex_app_server_approval_pending(),
        "higher-priority startup trust prompt must shield pending Codex approval on first Ctrl+G"
    );

    trust_harness.app.handle_key(ctrl_g);
    assert!(!trust_harness.app.codex_app_server_approval_pending());
    assert_eq!(
        trust_harness
            .app
            .ipc
            .as_mut()
            .expect("ipc")
            .serve_codex_app_server_request("mutate")
            .expect_err("rejected")
            .reason,
        "approval-rejected"
    );

    let mut rec_harness =
        create_app_with_pending_approval(initial, "cag03-recovery-shield", false, false, "");
    rec_harness.app.editor_state.recovery_modal = Some(RecoveryModal {
        canonical_path: PathBuf::from("/tmp/rec.md"),
        recovered_revision: BufferRevision::from_u64(2),
        disk_status: RecoveryDiskMatch::DiskUnchanged,
        record_path: PathBuf::from("/tmp/rec.wal"),
        recovered_content: "recovered\n".to_owned(),
        disk_content: Some("orig\n".to_owned()),
    });
    rec_harness.app.recovery_view = RecoveryView::Diff;
    rec_harness.app.handle_key(ctrl_g);
    assert!(rec_harness.app.recovery_view == RecoveryView::Prompt);
    assert!(
        rec_harness.app.codex_app_server_approval_pending(),
        "higher-priority recovery modal must shield pending Codex approval on Ctrl+G"
    );

    let mut dirty_harness =
        create_app_with_pending_approval(initial, "cag03-dirty-shield", false, false, "");
    dirty_harness.app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    dirty_harness.app.handle_key(ctrl_g);
    assert_eq!(dirty_harness.app.exit_phase, ExitPhase::Editing);
    assert!(
        dirty_harness.app.codex_app_server_approval_pending(),
        "higher-priority DirtyExit::Prompt must shield pending Codex approval on first Ctrl+G"
    );
    dirty_harness.app.handle_key(ctrl_g);
    assert!(!dirty_harness.app.codex_app_server_approval_pending());
    assert_eq!(
        dirty_harness
            .app
            .ipc
            .as_mut()
            .expect("ipc")
            .serve_codex_app_server_request("mutate")
            .expect_err("rejected")
            .reason,
        "approval-rejected"
    );
}

fn assert_global_stop_and_post_dismissal_route(initial: &str, ctrl_g: &str) {
    let mut stop_harness =
        create_app_with_pending_approval(initial, "cag03-global-stop", false, true, "");
    let ctrl_shift_esc = decoded_key(
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "ctrl+shift+esc",
    );
    stop_harness.app.handle_key(&ctrl_shift_esc);
    assert_eq!(
        stop_harness.app.notification.as_deref(),
        Some("Agent writes stopped")
    );
    assert!(!stop_harness.app.codex_app_server_approval_pending());
    let stop_ipc = stop_harness.app.ipc.as_mut().expect("ipc");
    assert!(!stop_ipc.writes_enabled());
    assert_eq!(
        stop_ipc
            .accept_codex_app_server_approval()
            .expect_err("accept after Global Stop must refuse")
            .reason,
        "agent-mutations-stopped"
    );

    let mut post_dismiss =
        create_app_with_pending_approval("hello\n", "cag03-post-dismiss", false, false, "");
    let (mut insert_image_ref, _ref_dir) = create_test_app("hello\n");
    post_dismiss.app.handle_key(ctrl_g);
    assert!(!post_dismiss.app.codex_app_server_approval_pending());
    assert_eq!(post_dismiss.app.document_bytes(), b"hello\n");

    post_dismiss.app.handle_key(ctrl_g);
    insert_image_ref.handle_key("ctrl+shift+i");
    assert_eq!(
        post_dismiss.app.document_bytes(),
        insert_image_ref.document_bytes(),
        "second Ctrl+G after approval dismissal must route to ordinary Insert Image"
    );
    assert!(
        String::from_utf8_lossy(&post_dismiss.app.document_bytes()).contains("![image]("),
        "post-dismissal Ctrl+G must insert markdown image template"
    );
}

// mutant: crates/editxr-app/src/editor.rs::try_codex_app_server_approval_key (M3 adding printable "g" to the reject arm or breaking y/Y accept, higher-priority owner shielding, Global Stop, or post-dismissal Ctrl+G routing fails this test).
// traceability: untraced - CAG-03 (#253) printable g remains a non-rejecting consumed no-op, y/Y accept controls and n/N/esc/ctrl+c reject controls remain intact, higher-priority owners shield pending approval, Global Stop fail-closes, and post-dismissal Ctrl+G routes to Insert Image.
#[test]
fn cag_03_controls_and_owner_precedence() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for printable g"
    );

    let plain_g_press = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "g",
    );
    let plain_g_repeat = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "g",
    );
    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    let initial = "first line café 漢字\nsecond line 🚀\n";

    let mut g_harness = create_app_with_pending_approval(initial, "cag03-plain-g", true, true, "");
    let before_g = snapshot(&mut g_harness.app);
    assert!(before_g.approval_pending);

    g_harness.app.handle_key(&plain_g_press);
    g_harness.app.handle_key(&plain_g_repeat);
    let after_g = snapshot(&mut g_harness.app);
    assert!(
        after_g.approval_pending,
        "printable g (Press and Repeat) must not dismiss a pending Codex App Server approval"
    );
    assert_eq!(after_g, before_g);

    let mut y_denied =
        create_app_with_pending_approval(initial, "cag03-y-denied", false, false, "");
    y_denied.app.handle_key("y");
    assert!(
        y_denied.app.codex_app_server_approval_pending(),
        "y must not accept when agent writes are disabled"
    );
    assert_eq!(
        y_denied
            .app
            .ipc
            .as_mut()
            .expect("ipc")
            .serve_codex_app_server_request("probe")
            .expect_err("still pending when writes disabled")
            .reason,
        "approval-pending"
    );

    for (accept_key, label) in [("y", "cag03-y-accept"), ("Y", "cag03-upper-y-accept")] {
        let mut y_ok = create_app_with_pending_approval(initial, label, false, true, "");
        y_ok.app.handle_key(accept_key);
        assert!(
            !y_ok.app.codex_app_server_approval_pending(),
            "{accept_key} with write grant must accept and clear pending approval"
        );
        y_ok.app
            .ipc
            .as_mut()
            .expect("ipc")
            .serve_codex_app_server_request("probe")
            .expect("accepted approval must authorize serve_codex_app_server_request");
    }

    assert_higher_priority_owner_precedence(initial, &ctrl_g);
    assert_global_stop_and_post_dismissal_route(initial, &ctrl_g);
}

fn assert_attach_codex_host_exhaustion_and_distinct_errors() {
    let (mut exhausted_app, _exhausted_scratch) = create_test_app("exhausted\n");
    let owned_stub = Path::new("/owned-fixture/fake-codex-app-server");
    let mut exhausted_attempts = 0;
    let error = attach_codex_host_with(&mut exhausted_app, owned_stub, true, |_host| {
        exhausted_attempts += 1;
        assert!(
            exhausted_attempts <= APP_SERVER_STUB_SPAWN_ATTEMPTS,
            "retry loop exceeded finite harness bound"
        );
        Err(stub_spawn_error(owned_stub, "Text file busy (os error 26)"))
    })
    .expect_err("repeated ETXTBSY must fail");
    assert_eq!(exhausted_attempts, APP_SERVER_STUB_SPAWN_ATTEMPTS);
    assert!(
        error
            .message
            .contains("fake-app-server ETXTBSY harness bound exhausted after 8 attempts"),
        "named bound diagnostic: {error:?}"
    );
    assert!(
        error.message.contains(&owned_stub.display().to_string()),
        "exhausted error must preserve owned stub path: {error:?}"
    );
    assert!(
        exhausted_app.ipc.is_none(),
        "exhausted connect must not attach an unconnected IpcHost"
    );

    let mut errors = vec![
        stub_spawn_error(owned_stub, "Permission denied (os error 13)"),
        stub_spawn_error(owned_stub, "No such file or directory (os error 2)"),
        stub_spawn_error(owned_stub, "Text file busy (os error 260)"),
        stub_spawn_error(
            Path::new("/other/fake-codex-app-server"),
            "Text file busy (os error 26)",
        ),
        ProtocolError::new(
            editxr_ipc::ErrorCode::JsonRpc(editxr_ipc::JsonRpcErrorCode::InternalError),
            stub_spawn_error(owned_stub, "Text file busy (os error 26)").message,
        ),
    ];
    errors.push(
        stub_spawn_error(owned_stub, "Text file busy (os error 26)")
            .with_data(editxr_ipc::JsonValue::Bool(true)),
    );
    for expected in errors {
        let (mut distinct_app, _distinct_scratch) = create_test_app("distinct\n");
        let mut distinct_attempts = 0;
        let actual = attach_codex_host_with(&mut distinct_app, owned_stub, false, |_host| {
            distinct_attempts += 1;
            assert_eq!(
                distinct_attempts, 1,
                "non-ETXTBSY error entered retry path: {expected:?}"
            );
            Err(expected.clone())
        })
        .expect_err("distinct spawn error");
        assert_eq!(actual, expected);
        assert_eq!(distinct_attempts, 1);
        assert!(
            distinct_app.ipc.is_none(),
            "failed connect must not attach an unconnected IpcHost"
        );
    }
}

// mutant: crates/editxr-app/src/editor/codex_approval_ctrl_g_reject_tests.rs::connect_test_app_server_with (M4 removing the ETXTBSY retry loop, M5 retrying distinct non-ETXTBSY errors, M6 omitting the named exhaustion diagnostic, or M1 removing "ctrl+g" from try_codex_app_server_approval_key fails this test).
// traceability: untraced - CAG-01/02/03 & FETXT1-01..04 (#253) attach_codex_host bounded exact-ETXTBSY retry recovers at the finite attempt boundary onto a real connected stub and rejects pending approval on Ctrl+G, fails with a named diagnostic when exhausted without attaching IpcHost, and surfaces distinct or lookalike spawn errors without retry; no filesystem root-cause claim.
#[test]
fn cag_04_attach_codex_host_etxtbsy_controls() {
    let script = "printf '%s\\n' '{\"event\":\"thread.started\",\"thread_id\":\"th-r1136\"}'\n\
         printf '%s\\n' '{\"event\":\"approval.requested\",\"thread_id\":\"th-r1136\",\"request_id\":\"req-r1136\",\"category\":\"filesystem\",\"intent\":\"patch\"}'\n\
         IFS= read -r _\n\
         sleep 2\n";
    let (guard, stub) = write_fake_app_server_stub("cag04-etxtbsy-recovers", script);
    let stub_dir_path = guard.0.clone();
    assert!(stub_dir_path.is_dir());

    let (mut app, _scratch) = create_test_app("alpha café 漢字\n");
    let mut attempts = 0;
    let result = attach_codex_host_with(&mut app, &stub, true, |host| {
        attempts += 1;
        if attempts < APP_SERVER_STUB_SPAWN_ATTEMPTS {
            Err(stub_spawn_error(&stub, "Text file busy (os error 26)"))
        } else {
            host.connect_codex_app_server(&stub, &[], false)
        }
    });
    assert!(
        result.is_ok(),
        "controlled ETXTBSY must recover at finite attempt boundary: {result:?}"
    );
    assert_eq!(attempts, APP_SERVER_STUB_SPAWN_ATTEMPTS);
    assert!(
        app.ipc
            .as_ref()
            .expect("ipc host attached after real connect")
            .writes_enabled(),
        "attach_codex_host_with must preserve enable_writes grant on real connect"
    );

    let pending = wait_for_pending_approval(&mut app);
    assert_eq!(pending.request_id, "req-r1136");
    assert!(app.codex_app_server_approval_pending());

    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    app.handle_key(&ctrl_g);
    assert!(
        !app.codex_app_server_approval_pending(),
        "decoded ctrl+g after ETXTBSY recovery must clear pending approval"
    );
    assert_eq!(
        app.ipc
            .as_mut()
            .expect("ipc host attached")
            .serve_codex_app_server_request("mutate")
            .expect_err("rejected")
            .reason,
        "approval-rejected"
    );
    if let Some(ipc) = app.ipc.as_mut() {
        ipc.shutdown();
    }
    drop(guard);
    assert!(
        !stub_dir_path.exists(),
        "StubDirGuard must remove temporary stub directory on drop"
    );

    assert_attach_codex_host_exhaustion_and_distinct_errors();
}
