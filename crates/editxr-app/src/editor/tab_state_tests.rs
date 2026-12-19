//! R935 #659 behavioral controls for the post-v1 tab driver.
use super::tab_state::MAX_TABS;
use super::tests::{create_test_app, settle_saves};
use super::*;
use std::path::Path;

fn open_from_palette(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(path).unwrap(),
        "validated File Open must activate the chosen document"
    );
}

fn source(app: &EditorApp) -> String {
    String::from_utf8(app.editor_state.document.rope().to_bytes()).unwrap()
}

// traceability: untraced - R935-TABS-01/02 post-v1 #659, outside the v1 feature manifest.
#[test]
fn r935_tabs_open_preserves_the_first_document_and_history() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Beta\n");
    app.handle_key("x");
    let first_revision = app.editor_state.document.revision();
    open_from_palette(&mut app, &second);
    assert_eq!(source(&app), "Beta\n");
    app.handle_key("y");
    app.handle_key("ctrl+page-up");
    assert_eq!(app.session.resolved_path(), first);
    assert_eq!(source(&app), "xAlpha\n");
    assert_eq!(app.editor_state.document.revision(), first_revision);
    app.handle_key("ctrl+z");
    assert_eq!(source(&app), "Alpha\n");
    app.handle_key("ctrl+y");
    assert_eq!(source(&app), "xAlpha\n");
    app.handle_key("ctrl+page-down");
    assert_eq!(source(&app), "yBeta\n");
    assert!(!app.editor_state.document.is_clean());
}

// traceability: untraced - R935-TABS-04 post-v1 #659, an actual gated asynchronous save.
#[test]
fn r935_tabs_save_completion_after_switch_keeps_active_dirty() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Beta\n");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(move |path, expected, snapshot| {
            started_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .expect("release the gated origin save");
            crate::effect_executor::write_snapshot(path, expected, snapshot)
        }),
    );
    app.handle_key("x");
    let snapshot_revision = app.editor_state.document.revision();
    app.handle_key("ctrl+s");
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    open_from_palette(&mut app, &second);
    app.handle_key("y");
    release_tx.send(()).unwrap();
    // The real event loop, rather than a test-only completion router, drains
    // background file work while another tab owns the keyboard and body.
    let mut screen = Screen::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app
        .tabs
        .parked
        .iter()
        .any(|tab| !tab.editor_state.document.is_clean())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "parked save completion was not reduced"
        );
        loop_step(
            &mut app,
            &mut screen,
            (80, 24),
            &mut |_| Ok(()),
            &mut |_| {
                std::thread::yield_now();
                Ok(None)
            },
        )
        .unwrap();
    }
    assert_eq!(source(&app), "yBeta\n");
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(std::fs::read(&second).unwrap(), b"Beta\n");
    app.handle_key("ctrl+page-up");
    assert_eq!(app.session.resolved_path(), first);
    settle_saves(&mut app);
    assert_eq!(app.editor_state.disk_revision, Some(snapshot_revision));
    assert!(app.editor_state.document.is_clean());
    assert_eq!(std::fs::read(&first).unwrap(), b"xAlpha\n");
}

// traceability: untraced - R935-TABS-02/03 post-v1 #659, canonical dedup preserves unsaved state.
#[test]
fn r935_tabs_duplicate_path_keeps_dirty_bytes_caret_selection_and_scroll() {
    let (mut app, dir) = create_test_app("Alpha\nBeta\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Other\n");
    app.handle_key("x");
    open_from_palette(&mut app, &second);
    app.handle_key("ctrl+page-up");
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    let revision = app.editor_state.document.revision();
    app.handle_key("ctrl+page-down");
    let alias = first
        .parent()
        .unwrap()
        .join(".")
        .join(first.file_name().unwrap());
    open_from_palette(&mut app, &alias);
    assert_eq!(
        app.tabs.parked.len(),
        1,
        "canonical reopen must not add a tab"
    );
    assert_eq!(source(&app), "xAlpha\nBeta\n");
    assert_eq!(app.editor_state.document.revision(), revision);
    assert!(!app.editor_state.document.is_clean());
    assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(1))
    );
    assert_eq!(app.scroll_offset, 1);
}

// traceability: untraced - R935-TABS-01/03 post-v1 #659, bounded open and failed-path refusal.
#[test]
fn r935_tabs_limit_and_failed_open_leave_existing_documents_intact() {
    const TAB_LIMIT: usize = 8;
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    for i in 1..TAB_LIMIT {
        let path = dir.write(&format!("tab{i}.md"), format!("Tab {i}\n").as_bytes());
        open_from_palette(&mut app, &path);
        assert_eq!(app.tabs.parked.len() + 1, i + 1);
    }
    let active = app.session.resolved_path().to_path_buf();
    let extra = dir.write("overflow.md", b"Extra\n");
    // Exercise the same validated prompt route; refusal must preserve its active tab.
    for path in [&extra, &dir.path().join("missing.md")] {
        app.handle_key("ctrl+p");
        app.command_palette.set_query("open document");
        app.handle_key("enter");
        for ch in path.to_str().unwrap().chars() {
            app.handle_key(&ch.to_string());
        }
        app.handle_key("enter");
        assert_eq!(app.session.resolved_path(), active);
        assert_eq!(app.tabs.parked.len(), TAB_LIMIT - 1);
        assert_eq!(source(&app), "Tab 7\n");
    }
    open_from_palette(&mut app, &first);
    assert_eq!(source(&app), "First\n");
    assert_eq!(
        app.tabs.parked.len(),
        TAB_LIMIT - 1,
        "reopen works even at the cap"
    );
}

// traceability: untraced - R935-TABS-05/06 post-v1 #659, cancel/discard use the existing exit machine.
#[test]
fn r935_tabs_dirty_close_cancel_and_confirmed_discard_keep_other_tab() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    app.handle_key("x");
    app.handle_key("ctrl+w");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.handle_key("c");
    assert_eq!(app.exit_phase, ExitPhase::Editing);
    assert_eq!(source(&app), "xSecond\n");
    assert_eq!(app.tabs.parked.len(), 1);
    app.handle_key("ctrl+w");
    app.handle_key("d");
    assert_eq!(
        source(&app),
        "xSecond\n",
        "discard still requires confirmation"
    );
    app.handle_key("y");
    assert_eq!(app.session.resolved_path(), first);
    assert_eq!(source(&app), "First\n");
    assert_eq!(app.tabs.parked.len(), 0);
    assert!(!app.should_quit());
    assert_eq!(std::fs::read(&second).unwrap(), b"Second\n");
    app.handle_key("ctrl+q");
    assert!(
        app.should_quit(),
        "last clean tab preserves single-document quit"
    );
}

// traceability: untraced - R935-TABS-05 post-v1 #659, whole-app quit cannot omit an inactive dirty tab.
#[test]
fn r935_tabs_global_quit_finds_dirty_inactive_tab_and_cancel_keeps_it() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    app.handle_key("x");
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    app.handle_key("ctrl+q");
    assert_eq!(app.session.resolved_path(), first);
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.handle_key("esc");
    assert_eq!(source(&app), "xFirst\n");
    assert_eq!(app.tabs.parked.len(), 1);
    assert!(!app.should_quit());
}

// traceability: untraced - R935-TABS-04/05 post-v1 #659, a failed write cannot close or clean its origin.
#[test]
fn r935_tabs_failed_close_save_keeps_dirty_origin_open() {
    let (mut app, dir) = create_test_app("First\n");
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(|_, _, _| {
            Err(crate::error::AppError::Unsupported(
                "synthetic save refusal",
            ))
        }),
    );
    app.handle_key("x");
    app.handle_key("ctrl+w");
    app.handle_key("s");
    settle_saves(&mut app);
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    assert!(!app.should_quit());
    assert_eq!(app.tabs.parked.len(), 1);
    assert_eq!(source(&app), "xSecond\n");
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(std::fs::read(&second).unwrap(), b"Second\n");
    app.handle_key("c");
    app.handle_key("ctrl+page-up");
    assert_eq!(source(&app), "First\n");
    app.handle_key("ctrl+page-down");
    assert_eq!(source(&app), "xSecond\n");
}

// traceability: untraced - R935-TABS-04 post-v1 #659, later edits do not inherit an earlier snapshot's clean mark.
#[test]
fn r935_tabs_delayed_snapshot_does_not_clean_later_origin_revision() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Second\n");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(move |path, expected, snapshot| {
            started_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            crate::effect_executor::write_snapshot(path, expected, snapshot)
        }),
    );
    app.handle_key("x");
    let saved_revision = app.editor_state.document.revision();
    app.handle_key("ctrl+s");
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    app.handle_key("y");
    let later_revision = app.editor_state.document.revision();
    open_from_palette(&mut app, &second);
    release_tx.send(()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        app.drain_file_completions();
        if app.tabs.parked[0].editor_state.disk_revision == Some(saved_revision) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "origin snapshot was not acknowledged"
        );
        std::thread::yield_now();
    }
    assert_eq!(source(&app), "Second\n");
    assert!(app.editor_state.document.is_clean());
    app.handle_key("ctrl+page-up");
    assert_eq!(source(&app), "xyFirst\n");
    assert_eq!(app.editor_state.document.revision(), later_revision);
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(std::fs::read(&first).unwrap(), b"xFirst\n");
}

#[cfg(unix)]
// traceability: untraced - R935-TABS-03/06 post-v1 #659, symlink dedup and the one root IPC inbox survive switching.
#[test]
fn r935_tabs_symlink_reopen_and_ipc_stay_with_active_document() {
    use editxr_core::command::{RpcRequest, ServiceRead};
    let (mut app, dir) = create_test_app("# First\n");
    let first = app.session.resolved_path().to_path_buf();
    let alias = dir.path().join("alias.md");
    std::os::unix::fs::symlink(&first, &alias).unwrap();
    let (sink, inbox) = std::sync::mpsc::sync_channel(1);
    app.attach_ipc(crate::ipc_host::IpcHost::new(None, inbox));
    let second = dir.write("second.md", "# 一\nbody\n## Two\n".as_bytes());
    open_from_palette(&mut app, &second);
    assert!(
        app.ipc.is_some(),
        "the application keeps its one IPC listener"
    );
    let (reply, answer) = std::sync::mpsc::sync_channel(1);
    sink.try_send(editxr_ipc::IpcRequest {
        client_id: editxr_document::ClientId("tabs".into()),
        request_id: "659".into(),
        reply,
        request: RpcRequest::ServiceRead {
            operation: ServiceRead::JumpHeading("Two".into()),
            workspace_id: None,
            expected_revision: None,
        },
    })
    .unwrap();
    app.drain_ipc_requests();
    let body = answer.try_recv().unwrap();
    assert!(!body.contains("\"error\""), "{body}");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    for width in [1, 2, 3, 24, 80] {
        let frame = app.render_frame(width, 8);
        assert_eq!(frame.width(), width);
        assert_eq!(source(&app), "# 一\nbody\n## Two\n");
    }
    open_from_palette(&mut app, &alias);
    assert_eq!(app.session.resolved_path(), first);
    assert_eq!(app.tabs.parked.len(), 1);
    assert!(app.ipc.is_some());
    app.handle_key("ctrl+page-down");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    assert!(app.ipc.is_some());
}

// traceability: untraced - R935-TABS-05/07 post-v1 #659, Open prompt and dirty-close input outrank tab shortcuts.
#[test]
fn r935_tabs_modal_keys_do_not_switch_or_edit_documents() {
    let (mut app, dir) = create_test_app("First\n");
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    app.handle_key("x");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    app.handle_key("ctrl+page-up");
    assert_eq!(source(&app), "xSecond\n");
    assert!(app.tabs.open_prompt.is_some());
    app.handle_key("esc");
    app.handle_key("ctrl+w");
    app.handle_key("ctrl+page-up");
    assert_eq!(source(&app), "xSecond\n");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.handle_key("c");
    assert_eq!(source(&app), "xSecond\n");
}

// traceability: untraced - R935-TABS-07 post-v1 #659, path input is byte-bounded without splitting Unicode.
#[test]
fn r935_tabs_open_prompt_bounds_path_bytes_and_cancel_retains_source() {
    let (mut app, _dir) = create_test_app("First\n");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for _ in 0..2048 {
        app.handle_key("é");
    }
    assert_eq!(app.tabs.open_prompt.as_ref().unwrap().len(), 4096);
    app.handle_key("x");
    assert_eq!(app.tabs.open_prompt.as_ref().unwrap().len(), 4096);
    app.handle_key("é");
    assert_eq!(app.tabs.open_prompt.as_ref().unwrap().len(), 4096);
    app.handle_key("backspace");
    assert_eq!(app.tabs.open_prompt.as_ref().unwrap().len(), 4094);
    app.handle_key("x");
    assert_eq!(app.tabs.open_prompt.as_ref().unwrap().len(), 4095);
    app.handle_key("esc");
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(source(&app), "First\n");
    assert_eq!(app.tabs.parked.len(), 0);
}

// traceability: untraced - R935-TABS-04/05 post-v1 #659, successful dirty-close save completes before removing its owner.
#[test]
fn r935_tabs_dirty_close_save_writes_origin_then_returns_to_other_tab() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    app.handle_key("x");
    app.handle_key("ctrl+w");
    app.handle_key("s");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !app.tabs.parked.is_empty() {
        app.drain_file_completions();
        assert!(
            std::time::Instant::now() < deadline,
            "close save did not complete"
        );
        std::thread::yield_now();
    }
    assert_eq!(app.session.resolved_path(), first);
    assert_eq!(source(&app), "First\n");
    assert!(!app.should_quit());
    assert_eq!(std::fs::read(&second).unwrap(), b"xSecond\n");
}

fn one_tab(app: &EditorApp) -> String {
    format!(
        "{:?}|{:?}|{:?}|{}|{:?}|{:?}|{}",
        app.session.resolved_path(),
        source(app),
        app.editor_state.document.revision(),
        app.editor_state.document.is_clean(),
        app.editor_state.disk_revision,
        (app.cursor_row, app.cursor_col),
        app.scroll_offset,
    )
}

/// Active tab first, then parked tabs in order, plus the active index.
fn all_tabs(app: &EditorApp) -> (Vec<String>, usize) {
    let mut tabs = vec![one_tab(app)];
    tabs.extend(app.tabs.parked.iter().map(one_tab));
    (tabs, app.tabs.active)
}

fn fill_to_limit(app: &mut EditorApp, dir: &crate::testutil::ScratchDir, count: usize) {
    for i in app.tabs.parked.len() + 1..count {
        let path = dir.write(&format!("cap{i}.md"), format!("Cap {i}\n").as_bytes());
        open_from_palette(app, &path);
        app.handle_key("z");
    }
}

fn confirm_path(app: &mut EditorApp, path: &Path) {
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

fn choose_open(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
}

// traceability: untraced - R935-TABALLOC-01/02/05 post-v1 #659, refusal at the limit changes no tab state.
#[test]
fn r935_tab_alloc_ninth_distinct_open_is_refused_with_no_state_change() {
    let (mut app, dir) = create_test_app("First\n");
    fill_to_limit(&mut app, &dir, MAX_TABS);
    assert_eq!(app.tabs.parked.len() + 1, MAX_TABS);
    let extra = dir.write("overflow.md", b"Extra\n");
    let before = all_tabs(&app);
    choose_open(&mut app);
    confirm_path(&mut app, &extra);
    assert_eq!(
        all_tabs(&app),
        before,
        "refusal must leave every tab as it was"
    );
    assert!(app.tabs.open_prompt.is_none());
    let notice = app.notification.clone().unwrap_or_default();
    assert!(
        notice.contains(&MAX_TABS.to_string()) && notice.contains("refused"),
        "refusal names the limit: {notice}"
    );
    assert_eq!(std::fs::read(&extra).unwrap(), b"Extra\n");
}

// traceability: untraced - R935-TABALLOC-01/02 post-v1 #659, the limit is exactly the named constant.
#[test]
fn r935_tab_alloc_limit_boundary_admits_last_tab_and_refuses_next() {
    let (mut app, dir) = create_test_app("First\n");
    fill_to_limit(&mut app, &dir, MAX_TABS - 1);
    assert_eq!(app.tabs.parked.len() + 1, MAX_TABS - 1);
    let last = dir.write("last.md", b"Last\n");
    open_from_palette(&mut app, &last);
    assert_eq!(
        app.tabs.parked.len() + 1,
        MAX_TABS,
        "tab number MAX is admitted"
    );
    let next = dir.write("next.md", b"Next\n");
    choose_open(&mut app);
    confirm_path(&mut app, &next);
    assert_eq!(
        app.tabs.parked.len() + 1,
        MAX_TABS,
        "tab number MAX+1 is refused"
    );
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(&last).unwrap()
    );
}

// traceability: untraced - R935-TABALLOC-02 post-v1 #659, capacity is checked before any file is read.
#[test]
fn r935_tab_alloc_refusal_precedes_reading_a_non_editable_path() {
    let (mut app, dir) = create_test_app("First\n");
    fill_to_limit(&mut app, &dir, MAX_TABS - 1);
    let not_a_document = dir.path().join("subdir");
    std::fs::create_dir(&not_a_document).unwrap();
    choose_open(&mut app);
    confirm_path(&mut app, &not_a_document);
    let below = app.notification.clone().unwrap_or_default();
    assert!(
        below.contains("not an editable document"),
        "below the limit: {below}"
    );
    assert_eq!(app.tabs.parked.len() + 1, MAX_TABS - 1);
    let last = dir.write("last.md", b"Last\n");
    open_from_palette(&mut app, &last);
    choose_open(&mut app);
    confirm_path(&mut app, &not_a_document);
    let at_limit = app.notification.clone().unwrap_or_default();
    assert!(at_limit.contains("refused"), "at the limit: {at_limit}");
    assert!(!at_limit.contains("not an editable document"));
}

// traceability: untraced - R935-TABALLOC-03 post-v1 #659, an open path costs no capacity at the limit.
#[test]
fn r935_tab_alloc_reopen_at_limit_activates_dirty_tab_directly_and_by_symlink() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    app.handle_key("x");
    fill_to_limit(&mut app, &dir, MAX_TABS);
    for _ in 0..MAX_TABS {
        if app.session.resolved_path() == first {
            break;
        }
        app.handle_key("ctrl+page-up");
    }
    let dirty_first = one_tab(&app);
    app.handle_key("ctrl+page-down");
    assert_ne!(app.session.resolved_path(), first);
    open_from_palette(&mut app, &first);
    assert_eq!(one_tab(&app), dirty_first);
    assert_eq!(app.tabs.parked.len() + 1, MAX_TABS);
    app.handle_key("ctrl+page-down");
    let link = dir.path().join("link.md");
    std::os::unix::fs::symlink(&first, &link).unwrap();
    open_from_palette(&mut app, &link);
    assert_eq!(one_tab(&app), dirty_first);
    assert_eq!(app.tabs.parked.len() + 1, MAX_TABS);
}

// traceability: untraced - R935-TABALLOC-04 post-v1 #659, the prompt reports the limit up front and only there.
#[test]
fn r935_tab_alloc_prompt_notice_appears_only_at_the_limit() {
    let (mut app, dir) = create_test_app("First\n");
    fill_to_limit(&mut app, &dir, MAX_TABS - 1);
    app.notification = None;
    choose_open(&mut app);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some(""));
    assert!(
        !app.notification
            .as_deref()
            .unwrap_or("")
            .contains("open path"),
        "no capacity notice below the limit: {:?}",
        app.notification
    );
    app.handle_key("esc");
    let last = dir.write("last.md", b"Last\n");
    open_from_palette(&mut app, &last);
    app.notification = None;
    choose_open(&mut app);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some(""));
    let notice = app.notification.clone().unwrap_or_default();
    assert!(
        notice.contains(&MAX_TABS.to_string()) && notice.contains("open path"),
        "capacity notice at the limit: {notice}"
    );
}

// traceability: untraced - R935-TABALLOC-05 post-v1 #659, a refusal evicts nothing and room returns after a close.
#[test]
fn r935_tab_alloc_refusal_evicts_nothing_and_close_frees_one_slot() {
    let (mut app, dir) = create_test_app("First\n");
    fill_to_limit(&mut app, &dir, MAX_TABS);
    let extra = dir.write("overflow.md", b"Extra\n");
    let before = all_tabs(&app);
    choose_open(&mut app);
    confirm_path(&mut app, &extra);
    assert_eq!(all_tabs(&app), before);
    app.handle_key("ctrl+w");
    app.handle_key("d");
    app.handle_key("y");
    assert_eq!(
        app.tabs.parked.len() + 1,
        MAX_TABS - 1,
        "close frees one slot"
    );
    open_from_palette(&mut app, &extra);
    assert_eq!(app.tabs.parked.len() + 1, MAX_TABS);
}

fn key_of(app: &EditorApp) -> editxr_core::state::DocumentKey {
    app.editor_state.document_key.unwrap()
}

fn path_gen_of(app: &EditorApp) -> u64 {
    app.editor_state.path_key.as_ref().unwrap().path_generation
}

/// Active tab first, then parked tabs: (path, document key, path generation).
fn lifetimes(app: &EditorApp) -> Vec<(std::path::PathBuf, editxr_core::state::DocumentKey, u64)> {
    std::iter::once(app)
        .chain(app.tabs.parked.iter())
        .map(|tab| {
            (
                tab.session.resolved_path().to_path_buf(),
                key_of(tab),
                path_gen_of(tab),
            )
        })
        .collect()
}

fn close_active_clean_tab(app: &mut EditorApp) {
    let before = app.tabs.parked.len();
    app.handle_key("ctrl+w");
    app.drain_file_completions();
    assert_eq!(app.tabs.parked.len() + 1, before, "clean tab closes");
}

/// Gives the receiving tab an in-flight save so only the key check can refuse
/// the foreign completion built from the returned effect id.
fn arm_save_flight(app: &mut EditorApp) -> editxr_core::state::EffectId {
    let effect_id = editxr_core::state::EffectId {
        editor_instance_id: key_of(app).editor_instance_id,
        open_generation: key_of(app).open_generation,
        effect_sequence: 1,
    };
    app.editor_state.save_flight = Some(editxr_core::state::SaveFlight {
        document_key: key_of(app),
        path_key: app.editor_state.path_key.clone().unwrap(),
        effect_id,
        snapshot_revision: app.editor_state.document.revision(),
    });
    effect_id
}

fn stale_save_completion(
    key: editxr_core::state::DocumentKey,
    path_key: editxr_core::state::PathKey,
    revision: editxr_document::BufferRevision,
    identity: editxr_core::state::DiskIdentity,
    effect_id: editxr_core::state::EffectId,
) -> crate::save_worker::SaveCompletion {
    crate::save_worker::SaveCompletion {
        document_key: key,
        path_key,
        effect_id,
        snapshot_revision: revision,
        outcome: editxr_core::command::WriteOutcome::VerifiedWritten(identity),
        conflict_identity: None,
        snapshot_checksum: None,
        snapshot_sha256: None,
        credit: None,
    }
}

// traceability: untraced - R935-TABLIFE-01 post-v1 #659, tabs draw their keys from one strictly advancing sequence.
#[test]
fn r935_tab_life_tabs_share_one_instance_and_strictly_advancing_generations() {
    let (mut app, dir) = create_test_app("First\n");
    let single = lifetimes(&app);
    assert_eq!(single.len(), 1);
    for name in ["b.md", "c.md"] {
        let path = dir.write(name, b"x\n");
        open_from_palette(&mut app, &path);
    }
    let mut all = lifetimes(&app);
    assert_eq!(all.len(), 3);
    all.sort_by_key(|(_, key, _)| key.open_generation);
    let (_, first_key, _) = all[0];
    assert_eq!(
        all[0].0, single[0].0,
        "the launch document keeps the oldest lifetime"
    );
    for window in all.windows(2) {
        assert_eq!(window[1].1.editor_instance_id, first_key.editor_instance_id);
        assert!(
            window[1].1.open_generation > window[0].1.open_generation,
            "open generations must strictly advance: {all:?}"
        );
        assert!(
            window[1].2 > window[0].2,
            "path generations must strictly advance: {all:?}"
        );
    }
}

// traceability: untraced - R935-TABLIFE-02 post-v1 #659, a closed tab's lifetime is never reused by the same path or slot.
#[test]
fn r935_tab_life_closed_tab_key_is_never_reused_by_reopen_or_new_path() {
    let (mut app, dir) = create_test_app("First\n");
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    let retired = key_of(&app);
    let retired_gen = path_gen_of(&app);
    close_active_clean_tab(&mut app);
    open_from_palette(&mut app, &second);
    assert_ne!(key_of(&app), retired);
    assert!(key_of(&app).open_generation > retired.open_generation);
    assert!(path_gen_of(&app) > retired_gen);
    let retired_again = key_of(&app);
    close_active_clean_tab(&mut app);
    let third = dir.write("third.md", b"Third\n");
    open_from_palette(&mut app, &third);
    assert!(key_of(&app).open_generation > retired_again.open_generation);
}

// traceability: untraced - R935-TABLIFE-03 post-v1 #659, a retired lifetime's save result changes nothing.
#[test]
fn r935_tab_life_retired_save_result_cannot_touch_the_replacement_tab() {
    let (mut app, dir) = create_test_app("First\n");
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    let retired = key_of(&app);
    let retired_path = app.editor_state.path_key.clone().unwrap();
    close_active_clean_tab(&mut app);
    open_from_palette(&mut app, &second);
    app.handle_key("x");
    let identity = app.editor_state.disk_identity.unwrap();
    let effect_id = arm_save_flight(&mut app);
    let snapshot = (one_tab(&app), app.editor_state.disk_identity);
    let revision = app.editor_state.document.revision();
    let bytes = std::fs::read(&second).unwrap();
    app.apply_save_completion(stale_save_completion(
        retired,
        retired_path,
        revision,
        identity,
        effect_id,
    ));
    assert_eq!((one_tab(&app), app.editor_state.disk_identity), snapshot);
    assert!(
        !app.editor_state.document.is_clean(),
        "stale result must not clean the tab"
    );
    assert_eq!(std::fs::read(&second).unwrap(), bytes);
}

// traceability: untraced - R935-TABLIFE-03 post-v1 #659, another live tab's result is not applied to the active tab.
#[test]
fn r935_tab_life_other_live_tab_result_is_rejected_by_the_active_tab() {
    let (mut app, dir) = create_test_app("First\n");
    app.handle_key("x");
    let first_key = key_of(&app);
    let first_path_key = app.editor_state.path_key.clone().unwrap();
    let first_revision = app.editor_state.document.revision();
    let first_identity = app.editor_state.disk_identity.unwrap();
    let second = dir.write("second.md", b"Second\n");
    open_from_palette(&mut app, &second);
    app.handle_key("y");
    let effect_id = arm_save_flight(&mut app);
    let before = one_tab(&app);
    app.apply_save_completion(stale_save_completion(
        first_key,
        first_path_key,
        first_revision,
        first_identity,
        effect_id,
    ));
    assert_eq!(one_tab(&app), before);
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("ctrl+page-up");
    assert!(
        !app.editor_state.document.is_clean(),
        "origin tab is still dirty until its own completion"
    );
}

// traceability: untraced - R935-TABLIFE-04 post-v1 #659, an exhausted key sequence refuses the open without changing tabs.
#[test]
fn r935_tab_life_exhausted_sequence_refuses_open_and_changes_no_tab() {
    let (mut app, dir) = create_test_app("First\n");
    app.handle_key("x");
    app.tabs.lifetimes.exhaust_for_test();
    let extra = dir.write("extra.md", b"Extra\n");
    let before = all_tabs(&app);
    choose_open(&mut app);
    confirm_path(&mut app, &extra);
    assert_eq!(all_tabs(&app), before);
    let notice = app.notification.clone().unwrap_or_default();
    assert!(
        notice.contains("identity") && notice.contains("refused"),
        "{notice}"
    );
}

// traceability: untraced - R935-TABLIFE-05 post-v1 #659, a single document keeps its launch key and Save As generation rules.
#[test]
fn r935_tab_life_single_document_keeps_launch_key_and_open_paths() {
    let (mut app, dir) = create_test_app("First\n");
    let launch = key_of(&app);
    assert_eq!(launch.open_generation, 1);
    assert_eq!(path_gen_of(&app), 1);
    let own = app.session.resolved_path().to_path_buf();
    open_from_palette(&mut app, &own);
    assert_eq!(key_of(&app), launch);
    assert_eq!(app.tabs.parked.len(), 0);
    let _ = dir;
}

// --- R935-TABS2 (#674): bounded switcher and adjacent reorder ---------------------------------

fn run_palette(app: &mut EditorApp, query: &str) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query(query);
    app.handle_key("enter");
}

fn order(app: &EditorApp) -> Vec<std::path::PathBuf> {
    (0..=app.tabs.parked.len())
        .map(|i| app.tab_at(i).unwrap().session.resolved_path().to_path_buf())
        .collect()
}

/// Every tab's observable document state, in model order.
type Snap = Vec<(String, String, bool, (usize, usize), Option<usize>, usize)>;

fn snapshot(app: &EditorApp) -> Snap {
    (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            (
                source(tab),
                format!("{:?}", tab.editor_state.document.revision()),
                tab.editor_state.document.is_clean(),
                (tab.cursor_row, tab.cursor_col),
                tab.selection_anchor_row,
                tab.scroll_offset,
            )
        })
        .collect()
}

/// Three tabs [A, B, C] with C active and a distinct dirty edit in each.
fn three_tabs() -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Vec<std::path::PathBuf>,
) {
    let (mut app, dir) = create_test_app("Alpha\n");
    let a = app.session.resolved_path().to_path_buf();
    let b = dir.write("b.md", b"Beta\n");
    let c = dir.write("c.md", b"Gamma\n");
    app.handle_key("a");
    open_from_palette(&mut app, &b);
    app.handle_key("b");
    open_from_palette(&mut app, &c);
    app.handle_key("c");
    let paths = vec![
        a,
        std::fs::canonicalize(&b).unwrap(),
        std::fs::canonicalize(&c).unwrap(),
    ];
    (app, dir, paths)
}

fn private_tab(path: &Path) -> EditorApp {
    let (session, document) = Session::open(path).unwrap();
    let options = OpenOptions {
        path: path.to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new_with_startup_inputs(session, &document, &options, None, None)
}

// traceability: untraced - R935-TABS2-01/02 post-v1 #674, palette to picker to slice-1 activation.
#[test]
fn r935_tabs2_palette_switch_activates_existing_tab_and_keeps_every_state() {
    let (mut app, _dir, paths) = three_tabs();
    let before = snapshot(&app);
    run_palette(&mut app, "switch tab");
    assert!(
        app.tabs.switcher.is_some(),
        "picker must open from the palette"
    );
    assert_eq!(snapshot(&app), before, "opening the picker changes no tab");
    assert_eq!(
        app.tabs.switcher.as_ref().unwrap().selected(),
        2,
        "highlights the active tab"
    );
    app.handle_key("up");
    app.handle_key("up");
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.session.resolved_path(), paths[0]);
    assert_eq!(source(&app), "aAlpha\n");
    assert_eq!(order(&app), paths, "activation does not reorder");
    assert_eq!(snapshot(&app), before);
    // Escape leaves the active identity unchanged.
    run_palette(&mut app, "switch tab");
    app.handle_key("down");
    app.handle_key("esc");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.session.resolved_path(), paths[0]);
    assert_eq!(snapshot(&app), before);
}

// traceability: untraced - R1067-659-TSJK-01/02 backlog-only extension to #674, outside the v1 feature manifest.
#[test]
fn r1067_659_tsjk_01_02_j_and_k_step_tab_switcher_with_wrap() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("ctrl+page-up");
    app.handle_key("ctrl+page-up");
    assert_eq!(app.session.resolved_path(), paths[0]);
    let before = snapshot(&app);
    app.open_tab_switcher();
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);

    for (key, expected) in [("k", 2), ("j", 0), ("j", 1), ("j", 2)] {
        app.handle_key(key);
        let switcher = app.tabs.switcher.as_ref().expect("picker stays open");
        assert_eq!(switcher.selected(), expected, "key {key}");
        assert_eq!(
            app.session.resolved_path(),
            paths[0],
            "key {key} does not activate"
        );
        assert_eq!(snapshot(&app), before, "key {key} preserves document state");
    }
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.session.resolved_path(), paths[2]);
    assert_eq!(order(&app), paths);
}

// traceability: untraced - R1067-659-TSJK-03 backlog-only extension to #674, outside the v1 feature manifest.
#[test]
fn r1067_659_tsjk_03_j_and_k_preserve_document_and_pass_through_when_closed() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    app.handle_key("ctrl+page-up");
    assert_eq!(app.session.resolved_path(), first);
    let before = snapshot(&app);
    app.open_tab_switcher();
    for (key, expected_index) in [("j", 1), ("k", 0)] {
        app.handle_key(key);
        let switcher = app.tabs.switcher.as_ref().expect("picker stays open");
        assert_eq!(switcher.selected(), expected_index, "key {key}");
        assert_eq!(
            app.session.resolved_path(),
            first,
            "key {key} does not activate"
        );
        assert_eq!(snapshot(&app), before, "key {key} preserves document state");
    }
    app.handle_key("esc");
    assert!(app.tabs.switcher.is_none());
    assert!(!app.try_tab_switcher_key("j"));
    assert!(!app.try_tab_switcher_key("k"));
    app.handle_key("j");
    assert_eq!(source(&app), "jAlpha\n");
    assert_eq!(app.session.resolved_path(), first);
    app.handle_key("k");
    assert_eq!(source(&app), "jkAlpha\n");
    assert_eq!(app.session.resolved_path(), first);
    assert_ne!(snapshot(&app), before);
}

// traceability: untraced - R935-TABS2-03/07 post-v1 #674, adjacent reorder keeps ownership.
#[test]
fn r935_tabs2_move_left_and_right_swap_one_position_without_wrap_or_undo() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("ctrl+page-up");
    assert_eq!(app.session.resolved_path(), paths[1]);
    let before = snapshot(&app);
    run_palette(&mut app, "move tab left");
    assert_eq!(
        order(&app),
        vec![paths[1].clone(), paths[0].clone(), paths[2].clone()]
    );
    assert_eq!(
        app.session.resolved_path(),
        paths[1],
        "active lifetime is retained"
    );
    assert_eq!(source(&app), "bBeta\n");
    // At the first position the command is a no-op that adds no undo entry.
    let order_first = order(&app);
    let revision = app.editor_state.document.revision();
    run_palette(&mut app, "move tab left");
    assert_eq!(order(&app), order_first);
    assert_eq!(app.editor_state.document.revision(), revision);
    app.handle_key("ctrl+z");
    assert_eq!(source(&app), "Beta\n", "only the user's own edit is undone");
    app.handle_key("ctrl+y");
    run_palette(&mut app, "move tab right");
    run_palette(&mut app, "move tab right");
    assert_eq!(
        order(&app),
        vec![paths[0].clone(), paths[2].clone(), paths[1].clone()]
    );
    run_palette(&mut app, "move tab right");
    assert_eq!(
        order(&app),
        vec![paths[0].clone(), paths[2].clone(), paths[1].clone()]
    );
    let keep = |snap: Snap| -> Snap {
        let mut rows: Snap = snap.into_iter().filter(|r| !r.0.contains("Beta")).collect();
        rows.sort();
        rows
    };
    assert_eq!(
        keep(snapshot(&app)),
        keep(before),
        "reorder moves no other tab's state"
    );
}

// traceability: untraced - R935-TABS2-03 post-v1 #674, a pending save follows its own document.
#[test]
fn r935_tabs2_reorder_while_save_pending_attributes_completion_to_its_tab() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("ctrl+page-up");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(move |path, expected, snapshot| {
            started_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .expect("release the gated save");
            crate::effect_executor::write_snapshot(path, expected, snapshot)
        }),
    );
    app.handle_key("ctrl+s");
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    run_palette(&mut app, "move tab left");
    assert_eq!(app.session.resolved_path(), paths[1]);
    release_tx.send(()).unwrap();
    let mut screen = Screen::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !app.editor_state.document.is_clean() {
        assert!(
            std::time::Instant::now() < deadline,
            "save completion lost after reorder"
        );
        loop_step(
            &mut app,
            &mut screen,
            (80, 24),
            &mut |_| Ok(()),
            &mut |_| {
                std::thread::yield_now();
                Ok(None)
            },
        )
        .unwrap();
    }
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"bBeta\n");
    assert_eq!(
        std::fs::read(&paths[2]).unwrap(),
        b"Gamma\n",
        "other tabs are not written"
    );
    assert!(app
        .tabs
        .parked
        .iter()
        .all(|t| !t.editor_state.document.is_clean()));
}

// traceability: untraced - R935-TABS2-04 post-v1 #674, a stale picker never retargets.
#[test]
fn r935_tabs2_stale_picker_refuses_replacement_reorder_and_save_as() {
    for case in [
        "close_reopen_same_path",
        "reorder",
        "save_as",
        "open",
        "same_index_other_tab",
    ] {
        let (mut app, _dir, paths) = three_tabs();
        run_palette(&mut app, "switch tab");
        app.handle_key("up");
        app.handle_key("up");
        let active = app.session.resolved_path().to_path_buf();
        match case {
            "close_reopen_same_path" => {
                let closed = app.tabs.parked.remove(0);
                drop(closed);
                app.tabs.parked.insert(0, private_tab(&paths[0]));
            }
            "reorder" => {
                app.tabs.active = 1;
                app.tabs.generation += 1;
            }
            "save_as" => {
                let key = app.tabs.parked[0].editor_state.path_key.as_mut().unwrap();
                key.path_generation += 1;
            }
            "open" => app.tabs.generation += 1,
            _ => app.tabs.parked.swap(0, 1),
        }
        let snap = snapshot(&app);
        let current = app.session.resolved_path().to_path_buf();
        app.handle_key("enter");
        assert!(
            app.tabs.switcher.is_none(),
            "{case}: stale picker dismissed"
        );
        assert_eq!(
            app.session.resolved_path(),
            current,
            "{case}: nothing activated"
        );
        let _ = active;
        assert_eq!(snapshot(&app), snap, "{case}: no tab state changed");
        assert!(
            app.notification
                .as_deref()
                .unwrap()
                .contains("tabs changed"),
            "{case}: bounded stale notice"
        );
    }
}

// traceability: untraced - R935-TABS2-05/07 post-v1 #674, overlay input priority.
#[test]
fn r935_tabs2_picker_swallows_mutations_and_dispatches_reserved_keys_once() {
    let (mut app, _dir, _paths) = three_tabs();
    run_palette(&mut app, "switch tab");
    let snap = snapshot(&app);
    for key in [
        "z",
        "backspace",
        "delete",
        "ctrl+z",
        "ctrl+y",
        "enter-not",
        "ctrl+w",
        "ctrl+page-up",
    ] {
        app.handle_key(key);
        if key == "enter-not" {
            continue;
        }
        assert!(
            app.tabs.switcher.is_some(),
            "{key} must not close the picker"
        );
    }
    app.handle_multi_cursor_paste("PASTED");
    assert_eq!(snapshot(&app), snap);
    assert_eq!(
        format!("{:?}", app.editor_state.document.revision()),
        snap[2].1
    );
    // Palette-open: dismisses the picker and opens the palette exactly once.
    app.handle_key("ctrl+p");
    assert!(app.tabs.switcher.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    // Save: dismisses and reaches the ordinary save guard once.
    run_palette(&mut app, "switch tab");
    let revision = app.editor_state.document.revision();
    app.handle_key("ctrl+s");
    assert!(app.tabs.switcher.is_none());
    settle_saves(&mut app);
    assert!(
        app.editor_state.document.is_clean(),
        "save reached its original route"
    );
    assert_eq!(app.editor_state.document.revision(), revision);
    // Quit: dismisses and reaches the dirty-close prompt (still authoritative).
    app.handle_key("x");
    run_palette(&mut app, "switch tab");
    app.handle_key("ctrl+q");
    assert!(app.tabs.switcher.is_none());
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.handle_key("c");
}

// traceability: untraced - R935-TABS2-05 post-v1 #674, boundaries dismiss without replay.
#[test]
fn r935_tabs2_mouse_history_and_context_loss_dismiss_the_picker() {
    let (mut app, _dir, _paths) = three_tabs();
    run_palette(&mut app, "switch tab");
    app.handle_mouse(&MouseInput::CursorPosition { row: 0, col: 0 });
    assert!(app.tabs.switcher.is_none());
    run_palette(&mut app, "switch tab");
    app.apply_history(HistoryIntent::Undo);
    assert!(app.tabs.switcher.is_none());
    run_palette(&mut app, "switch tab");
    app.tabs.parked[0].tabs.switcher = None;
    app.editor_state.document_key = None;
    app.drain_file_completions();
    assert!(app.tabs.switcher.is_none(), "lost active context dismisses");
}

// traceability: untraced - R935-TABS2-06 post-v1 #674, bounds at 0/1/16/17 entries.
#[test]
fn r935_tabs2_entry_count_bounds_refuse_without_partial_list_or_model_change() {
    let (mut app, dir) = create_test_app("Alpha\n");
    run_palette(&mut app, "switch tab");
    assert!(
        app.tabs.switcher.is_none(),
        "one tab: the disabled command is denied"
    );
    assert!(
        app.command_palette.is_open(),
        "denied command keeps the palette open"
    );
    assert!(app.command_palette.execute_selected().is_err());
    app.handle_key("esc");
    app.open_tab_switcher();
    assert!(app.tabs.switcher.is_none());
    assert!(app.notification.as_deref().unwrap().contains("unavailable"));
    for n in 2..=17usize {
        let path = dir.write(&format!("t{n}.md"), format!("T{n}\n").as_bytes());
        app.tabs.parked.insert(0, private_tab(&path));
        app.tabs.active += 1;
        let before = snapshot(&app);
        app.open_tab_switcher();
        if n <= 16 {
            let picker = app.tabs.switcher.as_ref().expect("up to 16 entries");
            assert_eq!(picker.labels().len(), n);
        } else {
            assert!(
                app.tabs.switcher.is_none(),
                "17 tabs: refused, no partial list"
            );
            assert!(app.notification.as_deref().unwrap().contains("too many"));
            assert_eq!(snapshot(&app), before);
        }
    }
    // Ordinary slice-1 tab navigation remains available over 16 tabs.
    let active = app.tabs.active;
    app.handle_key("ctrl+page-up");
    assert_eq!(app.tabs.active, active - 1);
}

// traceability: untraced - R935-TABS2-06 post-v1 #674, label ceilings never split a grapheme.
#[test]
fn r935_tabs2_labels_are_sanitized_and_bounded_at_every_ceiling() {
    use super::tab_state::bounded_label as label;
    let name = |n: usize| format!("{}.md", "a".repeat(n.saturating_sub(3)));
    let p64 = std::path::PathBuf::from(format!("/x/{}", name(64)));
    assert_eq!(
        label(Some(&p64), 0),
        name(64),
        "exactly 64 graphemes is whole"
    );
    let p65 = std::path::PathBuf::from(format!("/x/{}", name(65)));
    let clipped = label(Some(&p65), 0);
    assert_eq!(clipped.chars().count(), 64);
    assert!(clipped.ends_with('\u{2026}'));
    // 4,096 bytes of multi-byte graphemes fit whole; 4,097 clip on a grapheme boundary.
    let wide = "\u{e9}".repeat(32);
    assert_eq!(label(Some(Path::new(&wide)), 0), wide);
    let emoji = std::path::PathBuf::from("\u{1f600}".repeat(64));
    let whole = label(Some(&emoji), 0);
    assert_eq!(whole.chars().count(), 64);
    let emoji65 = std::path::PathBuf::from("\u{1f600}".repeat(65));
    let cut = label(Some(&emoji65), 0);
    assert_eq!(cut.chars().count(), 64);
    assert!(cut.len() <= 4096);
    // One grapheme beyond the byte ceiling becomes a placeholder, never a split.
    let giant = format!("e{}", "\u{301}".repeat(2100));
    let placeholder = label(Some(Path::new(&giant)), 0);
    assert_eq!(
        placeholder, "\u{fffd}\u{2026}",
        "oversized grapheme: placeholder, then clipped"
    );
    let giant_exact = format!("e{}", "\u{301}".repeat(2048));
    assert_eq!(giant_exact.len(), 4097);
    assert_eq!(label(Some(Path::new(&giant_exact)), 0), "\u{fffd}");
    let giant_edge = format!("e{}", "\u{301}".repeat(2047));
    assert!(giant_edge.len() <= 4096);
    assert_eq!(label(Some(Path::new(&giant_edge)), 0), giant_edge);
    // Controls and bidi overrides are replaced; the label is a single safe line.
    let hostile = std::path::PathBuf::from("/d/na\u{1b}[31m\nme\u{202e}.md");
    let safe = label(Some(&hostile), 0);
    assert!(
        !safe.chars().any(|c| c.is_control() || c == '\u{202e}'),
        "{safe:?}"
    );
    // Duplicates get a bounded parent suffix.
    assert_eq!(label(Some(Path::new("/p/q/n.md")), 1), "n.md (q)");
    assert_eq!(label(Some(Path::new("/p/q/n.md")), 2), "n.md (p/q)");
    assert_eq!(label(None, 0), "[untitled]");
}

// mutant: TABINV-01 drop the zero-width, separator, word-joiner, BOM and tag arms from is_unsafe_char (crates/editxr-app/src/editor/tab_state.rs); TABINV-02 add U+200C or U+200D to is_unsafe_char.
// traceability: untraced - TABINV-01/02 post-v1 #1350, invisible characters in a file name never reach a tab label and the joiners stay.
#[test]
fn tabinv_invisible_characters_are_replaced_and_joiners_stay_in_tab_labels() {
    use super::tab_state::bounded_label as label;
    // Zero-width space, line and paragraph separator, word joiner, BOM, tag character.
    for invisible in [
        '\u{200B}',
        '\u{2028}',
        '\u{2029}',
        '\u{2060}',
        '\u{FEFF}',
        '\u{E0041}',
    ] {
        let path = std::path::PathBuf::from(format!("/d/na{invisible}me.md"));
        let shown = label(Some(&path), 0);
        assert!(
            !shown.contains(invisible),
            "U+{:04X} must not reach the label: {shown:?}",
            u32::from(invisible)
        );
        assert!(
            shown.contains('\u{FFFD}'),
            "U+{:04X} must show U+FFFD: {shown:?}",
            u32::from(invisible)
        );
    }
    // The ends of each range are covered too: U+2064 closes the word-joiner block and
    // U+E0000 and U+E007F bound the tag block; U+205F and U+E0080 lie outside them.
    for (edge, replaced) in [
        ('\u{2064}', true),
        ('\u{E0000}', true),
        ('\u{E007F}', true),
        ('\u{205F}', false),
        ('\u{E0080}', false),
    ] {
        let shown = label(
            Some(&std::path::PathBuf::from(format!("/d/a{edge}b.md"))),
            0,
        );
        assert_eq!(
            shown.contains('\u{FFFD}'),
            replaced,
            "U+{:04X}: {shown:?}",
            u32::from(edge)
        );
    }
    // The two joiners belong to valid emoji and script sequences and stay whole.
    for joiner in ['\u{200C}', '\u{200D}'] {
        let path = std::path::PathBuf::from(format!("/d/a{joiner}b.md"));
        let shown = label(Some(&path), 0);
        assert!(
            shown.contains(joiner),
            "U+{:04X}: {shown:?}",
            u32::from(joiner)
        );
        assert!(!shown.contains('\u{FFFD}'), "{shown:?}");
    }
}

// traceability: untraced - TSGP-01/02 post-v1 #674, synthetic oversized path components.
#[test]
fn tsgp_oversized_cluster_and_boundary_labels_remain_whole() {
    use super::tab_state::bounded_label as label;

    let exact = format!("\u{e9}{}", "\u{301}".repeat(2047));
    let over = format!("e{}", "\u{301}".repeat(2048));
    assert_eq!(exact.len(), 4096);
    assert_eq!(over.len(), 4097);
    assert_eq!(label(Some(Path::new(&exact)), 0), exact);
    assert_eq!(label(Some(Path::new(&over)), 0), "\u{fffd}");
    assert_eq!(
        label(Some(Path::new(&format!("abcdefgh{exact}"))), 0),
        "abcdefgh\u{2026}"
    );
    assert_eq!(
        label(Some(Path::new(&format!("abcdefgh{over}"))), 0),
        "abcdefgh\u{fffd}\u{2026}"
    );

    let controls = "\r\n".repeat(64);
    let sanitized = label(Some(Path::new(&controls)), 0);
    assert!(!sanitized.chars().any(char::is_control));
    assert!(
        editxr_core::markdown_projection::display_clusters(&sanitized).count() <= 64,
        "sanitizing a CRLF cluster must not exceed the grapheme limit"
    );

    for prefix in ["abcdefgh", "x\u{1b}yz", "\u{4e16}abcdef"] {
        let giant = format!("{prefix}e{}", "\u{301}".repeat(100_000));
        let safe_prefix = prefix.replace('\u{1b}', "\u{fffd}");
        let actual = label(Some(Path::new(&giant)), 0);
        assert_eq!(actual, format!("{safe_prefix}\u{fffd}\u{2026}"));
        assert!(actual.len() <= 4096);
        assert!(editxr_core::markdown_projection::display_clusters(&actual).count() <= 64);
        assert!(!actual.chars().any(char::is_control));
    }

    for count in [64, 65] {
        let input = "a".repeat(count);
        let actual = label(Some(Path::new(&input)), 0);
        let expected = if count == 64 {
            input
        } else {
            format!("{}\u{2026}", "a".repeat(63))
        };
        assert_eq!(actual, expected);
    }
}

// traceability: untraced - TSGP-01/02 post-v1 #674, adjacent oversized synthetic graphemes.
#[test]
fn tsgp_adjacent_oversized_clusters_never_show_a_cut_prefix() {
    let input = format!("a{}b{}", "\u{301}".repeat(3000), "\u{301}".repeat(3000));
    let label = super::tab_state::bounded_label(Some(Path::new(&input)), 0);
    assert_eq!(label, "\u{fffd}\u{2026}");
}

// traceability: untraced - TSGP-03 post-v1 #674, placeholder picker refuses stale tab identity.
#[test]
fn tsgp_placeholder_picker_preserves_order_and_refuses_replaced_tab() {
    let (mut app, _dir, paths) = three_tabs();
    let giant = format!("abcdefghe{}", "\u{301}".repeat(3000));
    let identity = app.tabs.parked[0].editor_state.disk_identity.unwrap();
    app.tabs.parked[0]
        .session
        .retarget_save_as(Path::new(&giant), &identity);
    app.open_tab_switcher();
    let labels = app.tabs.switcher.as_ref().unwrap().labels();
    assert_eq!(labels, vec!["abcdefgh\u{fffd}\u{2026}", "b.md", "c.md"]);
    for width in [1u16, 2, 3] {
        for line in app.tab_switcher_lines(usize::from(width)) {
            assert!(editxr_core::markdown_projection::text_columns(&line) <= usize::from(width));
            assert!(!line.chars().any(char::is_control));
        }
        let _ = app.render_frame(width, 3);
    }
    app.handle_key("home");
    app.tabs.parked[0] = private_tab(&paths[0]);
    let before = snapshot(&app);
    let active = app.editor_state.document_key;
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.editor_state.document_key, active);
    assert_eq!(snapshot(&app), before);
    assert!(app
        .notification
        .as_deref()
        .unwrap()
        .contains("tabs changed"));
}

// traceability: untraced - R935-TABS2-06 post-v1 #674, duplicate basenames and narrow rendering.
#[test]
fn r935_tabs2_duplicate_labels_and_narrow_widths_stay_inside_the_box() {
    let (mut app, dir) = create_test_app("Alpha\n");
    std::fs::create_dir(dir.path().join("one")).unwrap();
    std::fs::create_dir(dir.path().join("two")).unwrap();
    let a = dir.write("one/same.md", b"One\n");
    let b = dir.write("two/same.md", "T\u{e9}\u{4e16}\n".as_bytes());
    open_from_palette(&mut app, &a);
    open_from_palette(&mut app, &b);
    app.handle_key("w");
    run_palette(&mut app, "switch tab");
    let labels = app.tabs.switcher.as_ref().unwrap().labels();
    assert_eq!(labels[1], "same.md (one)");
    assert_eq!(labels[2], "same.md (two)");
    assert_eq!(labels[0], "test.md");
    for width in [0usize, 1, 2, 3, 40] {
        for line in app.tab_switcher_lines(width) {
            assert!(
                editxr_core::markdown_projection::text_columns(&line) <= width,
                "width {width}: {line:?}"
            );
        }
    }
    assert!(app.tab_switcher_lines(40)[3].starts_with("> @ *same.md (two)"));
    for (w, h) in [(1u16, 1u16), (2, 3), (3, 24), (80, 24), (10, 4)] {
        let _ = app.render_frame(w, h);
    }
}

// mutant: limit distinguishing ancestors to two in open_tab_switcher.
// traceability: untraced - TSDP-01/03 post-v1 #674, deep duplicate basenames through the palette.
#[test]
fn tsdp_674_deep_suffixes_distinguish_and_preserve_tabs() {
    let (mut app, dir) = create_test_app("original\n");
    for ancestor in ["alpha", "beta"] {
        std::fs::create_dir_all(dir.path().join(ancestor).join("near/closer")).unwrap();
        let path = dir.write(
            &format!("{ancestor}/near/closer/same.md"),
            ancestor.as_bytes(),
        );
        open_from_palette(&mut app, &path);
    }
    let before = snapshot(&app);
    let paths = order(&app);
    run_palette(&mut app, "switch tab");
    let labels = app.tabs.switcher.as_ref().unwrap().labels();
    assert_ne!(labels[1], labels[2], "deep ancestors must distinguish");
    assert!(labels[1].contains("alpha"));
    assert!(labels[2].contains("beta"));
    app.handle_key("up");
    assert_eq!(snapshot(&app), before);
    app.handle_key("enter");
    assert_eq!(app.session.resolved_path(), paths[1]);
    assert_eq!(snapshot(&app), before);
    assert_eq!(order(&app), paths);
}

// mutant: omit collision disambiguation; mutant: skip switcher_is_current on confirmation.
// traceability: untraced - TSDP-02/03 post-v1 #674, bounded collisions and stale identity.
#[test]
fn tsdp_674_collisions_are_bounded_deterministic_and_never_identity() {
    let (mut app, dir) = create_test_app("original\n");
    let prefix = format!("{}{}", "界".repeat(62), "\u{202e}");
    for index in 0..13 {
        let path = dir.write(
            &format!("{prefix}{index}.md"),
            format!("doc {index}\n").as_bytes(),
        );
        app.tabs.parked.push(private_tab(&path));
    }
    for name in ["unsafe\u{202e}.md", "unsafe\u{200f}.md"] {
        let path = dir.write(name, b"unsafe\n");
        app.tabs.parked.push(private_tab(&path));
    }
    let before = snapshot(&app);
    let paths = order(&app);
    run_palette(&mut app, "switch tab");
    let labels: Vec<String> = app
        .tabs
        .switcher
        .as_ref()
        .unwrap()
        .labels()
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(labels.len(), 16);
    let unique: std::collections::HashSet<_> = labels.iter().collect();
    assert_eq!(unique.len(), labels.len(), "clipped labels must differ");
    for label in &labels {
        assert!(label.len() <= 4096);
        assert!(editxr_core::markdown_projection::display_clusters(label).count() <= 64);
        assert!(!label.chars().any(|c| c.is_control() || c == '\u{202e}'));
    }
    for width in [1usize, 2, 3, 80] {
        for line in app.tab_switcher_lines(width) {
            assert!(editxr_core::markdown_projection::text_columns(&line) <= width);
        }
        let _ = app.render_frame(u16::try_from(width).unwrap(), 24);
    }
    app.handle_key("esc");
    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().labels(), labels);
    app.handle_key("down");
    assert_eq!(snapshot(&app), before);
    let replacement = private_tab(&paths[1]);
    assert_ne!(
        replacement.editor_state.document_key,
        app.tabs.parked[0].editor_state.document_key
    );
    let displaced = std::mem::replace(&mut app.tabs.parked[0], replacement);
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.session.resolved_path(), paths[0]);
    assert_eq!(snapshot(&app), before);
    assert_eq!(order(&app), paths);
    assert_eq!(source(&displaced), "doc 0\n");
    assert!(app
        .notification
        .as_deref()
        .unwrap()
        .contains("tabs changed"));
}

// --- R935-TABS3 (#659): close other tabs, all-or-nothing and prompt-free ------------------------

/// `n` clean tabs [t0..t(n-1)] opened in order with `active` made the active one.
fn clean_tabs(
    n: usize,
    active: usize,
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Vec<std::path::PathBuf>,
) {
    let (mut app, dir) = create_test_app("Alpha\n");
    let mut paths = vec![app.session.resolved_path().to_path_buf()];
    for i in 1..n {
        let p = dir.write(&format!("t{i}.md"), format!("Doc{i}\n").as_bytes());
        open_from_palette(&mut app, &p);
        paths.push(std::fs::canonicalize(&p).unwrap());
    }
    goto(&mut app, active);
    assert_eq!(app.tabs.active, active);
    assert_eq!(order(&app), paths);
    (app, dir, paths)
}

/// Activates model tab `index` with the ordinary chords.
fn goto(app: &mut EditorApp, index: usize) {
    while app.tabs.active != index {
        app.handle_key(if app.tabs.active < index {
            "ctrl+page-down"
        } else {
            "ctrl+page-up"
        });
    }
}

/// Types one character into model tab `index`, then returns to `back`.
fn dirty_tab(app: &mut EditorApp, index: usize, back: usize) {
    goto(app, index);
    app.handle_key("x");
    goto(app, back);
}

fn disk(paths: &[std::path::PathBuf]) -> Vec<Vec<u8>> {
    paths.iter().map(|p| std::fs::read(p).unwrap()).collect()
}

fn parked_mut(app: &mut EditorApp, model_index: usize) -> &mut EditorApp {
    let i = if model_index < app.tabs.active {
        model_index
    } else {
        model_index - 1
    };
    &mut app.tabs.parked[i]
}

fn used_projection(app: &EditorApp) -> usize {
    app.runtime_budget
        .used(editxr_core::runtime_budget::BudgetPool::ProjectionCache)
}

// traceability: untraced - R935-TABS3-01 post-v1 #659, real palette route to clean teardown.
#[test]
fn close_other_tabs_closes_all_parked_when_clean_and_keeps_active() {
    let (mut app, _dir, paths) = clean_tabs(4, 1);
    // The active tab may be dirty: only parked tabs are checked.
    app.handle_key("x");
    app.handle_key("right");
    let key = app.editor_state.document_key;
    let active_snap = snapshot(&app).remove(1);
    let generation = app.tabs.generation;
    let on_disk = disk(&paths);
    run_palette(&mut app, "close other");
    assert_eq!(app.tabs.parked.len(), 0, "every other tab closed");
    assert_eq!(app.tabs.active, 0);
    assert_eq!(app.editor_state.document_key, key, "same document identity");
    assert_eq!(app.session.resolved_path(), paths[1]);
    assert_eq!(snapshot(&app), vec![active_snap]);
    assert_eq!(app.tabs.generation, generation + 1, "bumped once");
    assert_eq!(app.notification.as_deref(), Some("Closed 3 other tabs"));
    assert_eq!(disk(&paths), on_disk, "no document file touched");
    assert!(app.tabs.switcher.is_none());
    // R935-TABS3-06: chords behave as with a single document.
    app.handle_key("ctrl+page-down");
    assert_eq!(app.tabs.active, 0);
    assert_eq!(app.session.resolved_path(), paths[1]);
}

// traceability: untraced - R935-TABS3-02 post-v1 #659, one dirty parked tab blocks everything.
#[test]
fn close_other_tabs_refuses_all_when_one_parked_tab_is_dirty() {
    for (count, active) in [(2usize, 0usize), (3, 1), (8, 3), (8, 7)] {
        for blocker in (0..count).filter(|&p| p != active) {
            let (mut app, _dir, paths) = clean_tabs(count, active);
            dirty_tab(&mut app, blocker, active);
            assert_eq!(app.tabs.active, active);
            let before = snapshot(&app);
            let key = app.editor_state.document_key;
            let generation = app.tabs.generation;
            let on_disk = disk(&paths);
            run_palette(&mut app, "close other");
            assert_eq!(app.tabs.parked.len(), count - 1, "nothing closed");
            assert_eq!(order(&app), paths);
            assert_eq!(app.tabs.active, active);
            assert_eq!(app.editor_state.document_key, key);
            assert_eq!(snapshot(&app), before);
            assert_eq!(app.tabs.generation, generation);
            assert_eq!(disk(&paths), on_disk);
            let notice = app.notification.clone().unwrap();
            assert_eq!(
                notice,
                format!("Close Other Tabs refused: tab {} unsaved", blocker + 1)
            );
            assert!(notice.len() <= 120);
        }
    }
}

// traceability: untraced - R935-TABS3-02 post-v1 #659, saving conflict and prompt classes.
#[test]
fn close_other_tabs_refuses_saving_conflict_and_prompt_tabs_with_reason() {
    type Poke = fn(&mut EditorApp);
    let cases: [(&str, Poke); 7] = [
        ("saving", |t| t.editor_state.pending_save = true),
        ("conflict", |t| t.conflict_read_pending = Some(())),
        ("conflict", |t| {
            t.editor_state.pending_reload_identity = Some(editxr_core::state::DiskIdentity {
                len: 0,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            });
        }),
        ("conflict", |t| {
            t.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
                local_revision: t.editor_state.document.revision(),
                disk_identity: editxr_core::state::DiskIdentity {
                    len: 0,
                    modified: None,
                    unix_ids: None,
                    content_sha256: None,
                },
                path_key: t.editor_state.path_key.clone().unwrap(),
            });
        }),
        ("prompt", |t| t.save_as_destination = Some(String::new())),
        ("prompt", |t| {
            t.export_prompt = Some((editxr_core::export::ExportFormat::Pdf, String::new()));
        }),
        ("prompt", |t| {
            t.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
        }),
    ];
    for (reason, poke) in cases {
        // First, middle and last parked position of four tabs, active in the middle.
        for blocker in [0usize, 2, 3] {
            let (mut app, _dir, paths) = clean_tabs(4, 1);
            poke(parked_mut(&mut app, blocker));
            let before = snapshot(&app);
            let on_disk = disk(&paths);
            let generation = app.tabs.generation;
            run_palette(&mut app, "close other");
            assert_eq!(app.tabs.parked.len(), 3, "{reason}: nothing closed");
            assert_eq!(order(&app), paths);
            assert_eq!(app.tabs.active, 1);
            assert_eq!(snapshot(&app), before);
            assert_eq!(app.tabs.generation, generation);
            assert_eq!(disk(&paths), on_disk);
            assert_eq!(
                app.notification.as_deref(),
                Some(format!("Close Other Tabs refused: tab {} {reason}", blocker + 1).as_str())
            );
        }
    }
    // The first blocker wins when several tabs block.
    let (mut app, _dir, _paths) = clean_tabs(4, 3);
    parked_mut(&mut app, 2).save_as_destination = Some(String::new());
    parked_mut(&mut app, 1).editor_state.pending_save = true;
    run_palette(&mut app, "close other");
    assert_eq!(
        app.notification.as_deref(),
        Some("Close Other Tabs refused: tab 2 saving")
    );
}

// traceability: untraced - R935-TABS3-02 post-v1 #659, a real delayed save blocks, then lands.
#[test]
fn close_other_tabs_refuses_while_a_parked_save_is_in_flight_then_succeeds() {
    let (mut app, _dir, paths) = clean_tabs(3, 0);
    app.handle_key("x");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(move |path, expected, snapshot| {
            started_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .expect("release the gated save");
            crate::effect_executor::write_snapshot(path, expected, snapshot)
        }),
    );
    app.handle_key("ctrl+s");
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    app.handle_key("ctrl+page-down");
    assert_eq!(app.tabs.active, 1);
    let before = snapshot(&app);
    run_palette(&mut app, "close other");
    assert_eq!(app.tabs.parked.len(), 2, "nothing closed");
    assert_eq!(
        app.notification.as_deref(),
        Some("Close Other Tabs refused: tab 1 saving")
    );
    assert_eq!(snapshot(&app), before);
    release_tx.send(()).unwrap();
    let mut screen = Screen::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !app.tabs.parked[0].editor_state.document.is_clean() {
        assert!(std::time::Instant::now() < deadline, "save never landed");
        loop_step(
            &mut app,
            &mut screen,
            (80, 24),
            &mut |_| Ok(()),
            &mut |_| {
                std::thread::yield_now();
                Ok(None)
            },
        )
        .unwrap();
    }
    assert_eq!(
        std::fs::read(&paths[0]).unwrap(),
        b"xAlpha\n",
        "own tab written"
    );
    run_palette(&mut app, "close other");
    assert_eq!(app.tabs.parked.len(), 0, "closes once the save completed");
    assert_eq!(app.session.resolved_path(), paths[1]);
}

// traceability: untraced - R935-TABS3-03 post-v1 #659, single tab disables the command.
#[test]
fn close_other_tabs_disabled_for_single_tab() {
    let (mut app, _dir) = create_test_app("Alpha\n");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("close other");
    let rows = app.command_palette.filtered_commands();
    let row = rows
        .iter()
        .find(|c| c.id == "file.close_other_tabs")
        .expect("entry is listed");
    assert!(!row.is_enabled);
    assert_eq!(row.disabled_reason.as_deref(), Some("No other tabs"));
    assert_eq!(row.title, "File: Close Other Tabs");
    assert!(row.keybinding.is_none());
    let before = snapshot(&app);
    app.handle_key("enter");
    assert_eq!(app.tabs.parked.len(), 0);
    assert_eq!(snapshot(&app), before);
    assert_eq!(app.tabs.generation, 0, "a refused run changes nothing");
    app.close_other_tabs();
    assert_eq!(app.tabs.generation, 0, "a direct no-op run changes nothing");
    assert_eq!(app.notification.as_deref(), Some("No other tabs"));
}

// traceability: untraced - R935-TABS3-04 post-v1 #659, same teardown as a single clean close.
#[test]
fn close_other_tabs_teardown_matches_single_clean_close_and_leaves_disk_untouched() {
    let build = || {
        let (mut app, dir, paths) = clean_tabs(4, 3);
        // Give every tab a retained projection cache charge to observe its release.
        for i in 0..4 {
            goto(&mut app, i);
            let _ = app.projection_mut();
        }
        goto(&mut app, 3);
        (app, dir, paths)
    };
    let (mut one_by_one, _d1, paths) = build();
    assert!(used_projection(&one_by_one) > 0);
    goto(&mut one_by_one, 0);
    for left in [2usize, 1, 0] {
        one_by_one.handle_key("ctrl+w");
        assert_eq!(one_by_one.tabs.parked.len(), left, "single clean close");
    }
    assert_eq!(one_by_one.session.resolved_path(), paths[3]);
    let (mut all_at_once, _d2, _paths2) = build();
    let before = used_projection(&all_at_once);
    let on_disk = disk(&paths);
    run_palette(&mut all_at_once, "close other");
    assert_eq!(all_at_once.tabs.parked.len(), 0);
    assert!(
        used_projection(&all_at_once) < before,
        "parked drivers released their retained charges"
    );
    assert_eq!(
        used_projection(&all_at_once),
        used_projection(&one_by_one),
        "same release as single clean closes"
    );
    assert_eq!(disk(&paths), on_disk);
}

// traceability: untraced - R935-TABS3-05 post-v1 #659, every denial preserves each tab exactly.
#[test]
fn close_other_tabs_denied_paths_preserve_every_tab_state() {
    let (mut app, dir, paths) = three_tabs();
    // Distinct selection, cursor and history per tab, then a single-tab-style quit is untouched.
    let before = snapshot(&app);
    let on_disk = disk(&paths);
    let tmp_before = std::fs::read_dir(dir.path()).unwrap().count();
    run_palette(&mut app, "close other");
    assert_eq!(snapshot(&app), before);
    assert_eq!(order(&app), paths);
    assert_eq!(disk(&paths), on_disk);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        tmp_before,
        "no file created or removed"
    );
    // A refused command leaves dirty-close behaviour intact: Ctrl+W still prompts.
    app.handle_key("ctrl+w");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    assert_eq!(app.tabs.parked.len(), 2);
    // While the dirty-close prompt owns input the palette cannot open, so nothing runs.
    app.handle_key("ctrl+p");
    assert!(!app.command_palette.is_open());
    // Direct call under a non-Editing exit phase also refuses with no state change.
    let snap = snapshot(&app);
    app.close_other_tabs();
    assert_eq!(app.tabs.parked.len(), 2);
    assert_eq!(snapshot(&app), snap);
}

// traceability: untraced - R935-TABS3-06 post-v1 #659, the eight-tab cap holds after a close.
#[test]
fn close_other_tabs_then_open_respects_eight_tab_cap() {
    let (mut app, dir, _paths) = clean_tabs(8, 4);
    run_palette(&mut app, "close other");
    assert_eq!(app.tabs.parked.len(), 0);
    for i in 0..7 {
        let p = dir.write(&format!("again{i}.md"), b"More\n");
        open_from_palette(&mut app, &p);
    }
    assert_eq!(app.tabs.parked.len(), 7, "eight tabs again");
    let extra = dir.write("again_extra.md", b"Nope\n");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in extra.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(app.tabs.parked.len(), 7);
    assert_eq!(
        app.notification.as_deref(),
        Some("Open refused: 8 tabs are already open")
    );
}

// traceability: untraced - R935-TABS3-03 post-v1 #659, enabled state of the catalogue entry.
#[test]
fn palette_golden_includes_file_close_other_tabs_entry() {
    let (mut app, _dir, _paths) = clean_tabs(2, 1);
    app.handle_key("ctrl+p");
    app.command_palette.set_query("close other");
    let rows = app.command_palette.filtered_commands();
    let row = rows
        .iter()
        .find(|c| c.id == "file.close_other_tabs")
        .unwrap();
    assert!(row.is_enabled, "enabled with a second tab");
    // The disabled single-tab rendering is pinned by app_state_palette_80x24.golden.
    let golden = include_str!("../../../../tests/goldens/app_state_palette_80x24.golden");
    assert!(golden.contains("File: Close Other Tabs (disabled: No other tabs)"));
}

// ---- R935-REOPEN (#674): reopen the last closed tab, in memory ----

fn closed(app: &EditorApp) -> Vec<std::path::PathBuf> {
    app.tabs.closed.clone()
}

/// Opens each fresh file in turn and closes it again with Ctrl+W, returning the canonical paths.
fn open_and_close(
    app: &mut EditorApp,
    dir: &crate::testutil::ScratchDir,
    names: &[&str],
) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for name in names {
        let p = dir.write(name, format!("body of {name}\n").as_bytes());
        open_from_palette(app, &p);
        out.push(std::fs::canonicalize(&p).unwrap());
        app.handle_key("ctrl+w");
    }
    out
}

// traceability: untraced - R935-REOPEN-01 (#674)
// mutant: do not record on close
#[test]
fn closing_a_file_tab_records_its_path_in_closed_history() {
    let (mut app, _dir, paths) = clean_tabs(3, 2);
    assert!(closed(&app).is_empty());
    app.handle_key("ctrl+w");
    assert_eq!(closed(&app), vec![paths[2].clone()]);
    assert_eq!(app.tabs.parked.len(), 1);
}

// traceability: untraced - R935-REOPEN-01 (#674)
// mutant: grow the stack past 8, or drop the newest instead of the oldest
#[test]
fn closed_history_is_bounded_to_eight_dropping_the_oldest() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let names: Vec<String> = (0..9).map(|i| format!("n{i}.md")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let paths = open_and_close(&mut app, &dir, &refs);
    assert_eq!(closed(&app), paths[1..].to_vec());
    assert_eq!(closed(&app).len(), 8);
}

// traceability: untraced - R935-REOPEN-01 (#674)
// mutant: skip the duplicate check
#[test]
fn closed_history_moves_a_repeated_path_to_the_top_without_duplicating() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let paths = open_and_close(&mut app, &dir, &["x.md", "y.md"]);
    open_from_palette(&mut app, &paths[0]);
    app.handle_key("ctrl+w");
    assert_eq!(closed(&app), vec![paths[1].clone(), paths[0].clone()]);
}

// traceability: untraced - R935-REOPEN-02 (#674)
// mutant: pop the entry before the open, or restore content
#[test]
fn reopen_closed_tab_opens_newest_path_and_pops_after_accepted_open() {
    let (mut app, _dir, paths) = clean_tabs(2, 1);
    app.handle_key("ctrl+w");
    assert_eq!(closed(&app), vec![paths[1].clone()]);
    run_palette(&mut app, "reopen closed");
    assert_eq!(app.session.resolved_path(), paths[1]);
    assert_eq!(app.tabs.parked.len(), 1);
    assert!(closed(&app).is_empty());
    assert_eq!(source(&app).as_bytes(), std::fs::read(&paths[1]).unwrap());
    assert!(app.editor_state.document.is_clean());
}

// traceability: untraced - R935-REOPEN-02 (#674)
#[test]
fn reopen_closed_tab_replays_most_recent_first() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let paths = open_and_close(&mut app, &dir, &["a.md", "b.md", "c.md"]);
    for want in [&paths[2], &paths[1], &paths[0]] {
        run_palette(&mut app, "reopen closed");
        assert_eq!(app.session.resolved_path(), want.as_path());
    }
    assert!(closed(&app).is_empty());
    assert_eq!(app.tabs.parked.len(), 3);
}

// traceability: untraced - R935-REOPEN-03 (#674)
#[test]
fn reopen_closed_tab_with_empty_history_is_noop_with_notice() {
    let (mut app, _dir, _paths) = clean_tabs(2, 0);
    let before = snapshot(&app);
    let generation = app.tabs.generation;
    run_palette(&mut app, "reopen closed");
    assert_eq!(app.notification.as_deref(), Some("No closed tab to reopen"));
    assert_eq!(snapshot(&app), before);
    assert_eq!(app.tabs.generation, generation);
}

// traceability: untraced - R935-REOPEN-03 (#674)
// mutant: pop the entry before the open is accepted
#[test]
fn reopen_closed_tab_refused_at_tab_limit_keeps_entry() {
    let (mut app, dir, paths) = clean_tabs(8, 7);
    app.handle_key("ctrl+w");
    let extra = dir.write("extra.md", b"Extra\n");
    open_from_palette(&mut app, &extra);
    assert_eq!(app.tabs.parked.len(), 7);
    run_palette(&mut app, "reopen closed");
    assert_eq!(
        app.notification.as_deref(),
        Some("Open refused: 8 tabs are already open")
    );
    assert_eq!(closed(&app), vec![paths[7].clone()]);
    assert_eq!(app.tabs.parked.len(), 7);
}

// traceability: untraced - R935-REOPEN-03 (#674): duplicate-open dedup is inherited
// mutant: pop on any open call even when no tab was added
#[test]
fn reopen_closed_tab_of_an_already_open_path_activates_it_and_keeps_entry() {
    let (mut app, _dir, paths) = clean_tabs(2, 1);
    app.handle_key("ctrl+w");
    open_from_palette(&mut app, &paths[1]);
    goto(&mut app, 0);
    assert_eq!(closed(&app), vec![paths[1].clone()]);
    run_palette(&mut app, "reopen closed");
    assert_eq!(app.tabs.parked.len(), 1, "no second tab for one path");
    assert_eq!(closed(&app), vec![paths[1].clone()], "refused: entry stays");
}

// traceability: untraced - R935-REOPEN-03 (#674)
#[test]
fn reopen_closed_tab_of_deleted_file_keeps_entry_and_shows_read_failure() {
    let (mut app, _dir, paths) = clean_tabs(2, 1);
    app.handle_key("ctrl+w");
    std::fs::remove_file(&paths[1]).unwrap();
    run_palette(&mut app, "reopen closed");
    assert_eq!(
        app.notification.as_deref(),
        Some("Open failed: file is unavailable")
    );
    assert_eq!(closed(&app), vec![paths[1].clone()]);
    assert_eq!(app.tabs.parked.len(), 0);
}

// traceability: untraced - R935-REOPEN-04 (#674)
// mutant: record untitled tabs, or record on quit-all
#[test]
fn closed_history_ignores_untitled_tabs_and_quit_all() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let opts = OpenOptions {
        path: dir.path().join("unused.md"),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let mut untitled = EditorApp::new(Session::untitled(), &DocumentState::default(), &opts);
    let file = dir.write("f.md", b"F\n");
    open_from_palette(&mut untitled, &file);
    goto(&mut untitled, 0);
    assert!(untitled.session.resolved_path_opt().is_none());
    untitled.handle_key("ctrl+w");
    assert!(closed(&untitled).is_empty(), "untitled records nothing");
    run_palette(&mut untitled, "reopen closed");
    assert_eq!(
        untitled.notification.as_deref(),
        Some("No closed tab to reopen")
    );
    // Quit-all: three clean tabs, Ctrl+Q closes the parked ones too.
    let b = dir.write("b.md", b"B\n");
    let c = dir.write("c.md", b"C\n");
    open_from_palette(&mut app, &b);
    open_from_palette(&mut app, &c);
    app.handle_key("ctrl+q");
    assert!(closed(&app).is_empty(), "quit-all records nothing");
}

// traceability: untraced - R935-REOPEN-04 (#674)
// mutant: restore the discarded text or the old cursor
#[test]
fn reopen_restores_no_cursor_selection_or_unsaved_text() {
    let (mut app, _dir, paths) = clean_tabs(2, 1);
    app.handle_key("x");
    app.handle_key("ctrl+w");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.handle_key("d");
    app.handle_key("y");
    assert_eq!(app.tabs.parked.len(), 0, "discarded tab closed");
    assert_eq!(closed(&app), vec![paths[1].clone()]);
    let on_disk = std::fs::read(&paths[1]).unwrap();
    assert_eq!(on_disk, b"Doc1\n", "discard wrote nothing");
    run_palette(&mut app, "reopen closed");
    assert_eq!(source(&app).as_bytes(), on_disk);
    assert!(app.editor_state.document.is_clean());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(std::fs::read(&paths[1]).unwrap(), on_disk);
}

// traceability: untraced - R935-REOPEN-04 (#674): the canonical form is stored
// mutant: store the typed (symlink) path
#[cfg(unix)]
#[test]
fn closed_history_stores_the_canonical_form_of_a_symlinked_path() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let real = dir.write("real.md", b"Real\n");
    let link = dir.path().join("link.md");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    open_from_palette(&mut app, &link);
    app.handle_key("ctrl+w");
    assert_eq!(closed(&app), vec![std::fs::canonicalize(&real).unwrap()]);
}

// traceability: untraced - R935-REOPEN-06 (#674)
// mutant: run the command while a dialog owns input
#[test]
fn reopen_closed_tab_is_unavailable_in_conflict_palette() {
    let (mut app, _dir, paths) = clean_tabs(2, 1);
    app.handle_key("ctrl+w");
    // The conflict palette carries no File commands at all.
    let mut conflict = editxr_core::command_palette::CommandPalette::new();
    conflict.open(editxr_core::command_palette::PaletteContext {
        in_conflict_modal: true,
        ..Default::default()
    });
    conflict.set_query("reopen");
    assert!(conflict.filtered_commands().is_empty());
    // A dialog that owns input keeps the direct call from running.
    app.tabs.open_prompt = Some(String::new());
    app.reopen_closed_tab();
    assert_eq!(app.tabs.parked.len(), 0);
    assert_eq!(closed(&app), vec![paths[1].clone()]);
    app.tabs.open_prompt = None;
    app.reopen_closed_tab();
    assert_eq!(app.tabs.parked.len(), 1);
}

// AUDIT: launch configuration must follow every tab.
// traceability: untraced - AUD-TABS-01/02 audit follow-up to #659, outside the v1 feature manifest.
#[test]
fn audit_tabs_new_tab_inherits_config() {
    let (mut app, dir) = create_test_app("Alpha\n");
    app.config.set_keybinding("ctrl+k", "file.save").unwrap();
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    assert_eq!(
        app.config
            .active()
            .keybindings
            .get("ctrl+k")
            .map(String::as_str),
        Some("file.save"),
        "custom keybinding configured at launch is lost in the new tab"
    );
}

// AUDIT: the launch workspace-trust decision must follow every tab.
// traceability: untraced - AUD-TABS-01/02 audit follow-up to #659, outside the v1 feature manifest.
#[test]
fn audit_tabs_new_tab_inherits_link_trust() {
    let (mut app, dir) = create_test_app("Alpha\n");
    app.link_trust = editxr_core::WorkspaceTrust::Trusted;
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    assert_eq!(
        app.link_trust,
        editxr_core::WorkspaceTrust::Trusted,
        "workspace trust chosen at launch is lost in the new tab"
    );
}

// AUDIT: two canonical paths to one inode must not open as two tabs.
// traceability: untraced - AUD-TABS-01/02 audit follow-up to #659, outside the v1 feature manifest.
#[test]
fn audit_tabs_hard_link_opens_one_tab() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let first = app.session.resolved_path().to_path_buf();
    let link = dir.path().join("hard.md");
    std::fs::hard_link(&first, &link).unwrap();
    app.handle_key("x");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in link.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.tabs.parked.len(),
        0,
        "hard link opened a second buffer of the same file"
    );
    assert_eq!(
        app.session.resolved_path(),
        first,
        "the existing tab stays active"
    );
}

// AUDIT: case-variant path of the same file on a case-insensitive volume.
// traceability: untraced - AUD-TABS-01/02 audit follow-up to #659, outside the v1 feature manifest.
#[test]
fn audit_tabs_case_variant_opens_one_tab() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let upper = dir.path().join("TEST.md");
    if !upper.exists() {
        return;
    }
    app.handle_key("x");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in upper.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.tabs.parked.len(),
        0,
        "case variant opened a duplicate tab"
    );
}

// AUDIT: switching tabs keeps the trust decision and the configuration, parked included.
// traceability: untraced - AUD-TABS-01/02 audit follow-up to #659, outside the v1 feature manifest.
#[test]
fn audit_tabs_switching_keeps_config_and_trust() {
    let (mut app, dir) = create_test_app("Alpha\n");
    app.config.set_keybinding("ctrl+k", "file.save").unwrap();
    app.link_trust = editxr_core::WorkspaceTrust::Trusted;
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    app.handle_key("ctrl+pageup");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(dir.path().join("test.md")).unwrap()
    );
    assert_eq!(app.link_trust, editxr_core::WorkspaceTrust::Trusted);
    assert_eq!(
        app.config
            .active()
            .keybindings
            .get("ctrl+k")
            .map(String::as_str),
        Some("file.save")
    );
    // A change made in one tab reaches the parked tab on the next switch.
    app.config.set_keybinding("ctrl+j", "file.save").unwrap();
    app.link_trust = editxr_core::WorkspaceTrust::Restricted;
    app.handle_key("ctrl+pagedown");
    assert_eq!(app.link_trust, editxr_core::WorkspaceTrust::Restricted);
    assert_eq!(
        app.config
            .active()
            .keybindings
            .get("ctrl+j")
            .map(String::as_str),
        Some("file.save")
    );
    assert_eq!(
        app.tabs.parked[0].link_trust,
        editxr_core::WorkspaceTrust::Restricted
    );
    assert_eq!(
        app.tabs.parked[0]
            .config
            .active()
            .keybindings
            .get("ctrl+j")
            .map(String::as_str),
        Some("file.save"),
        "a parked tab must carry the app configuration for autosave"
    );
}

// AUDIT: the launch LSP refusal setup follows a newly opened tab.
// traceability: untraced - AUD-TABS-01/02 audit follow-up to #659, outside the v1 feature manifest.
#[test]
fn audit_tabs_new_tab_inherits_lsp_setup() {
    let (mut app, dir) = create_test_app("Alpha\n");
    app.open_lsp = Some((Vec::new(), vec!["lsp refused for audit".to_string()]));
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    assert_eq!(app.open_lsp.as_ref().map(|l| l.1.len()), Some(1));
    assert_eq!(
        app.lsp_client.last_status(),
        Some("lsp refused for audit"),
        "launch LSP configuration was not applied to the new tab"
    );
    assert_eq!(app.tabs.parked[0].open_lsp, app.open_lsp);
}

// ---- PV-TABVIS (#659): persistent bounded document tabs in the status row ----

// mutant: drop-effective-modal-tag - forward only aux_tags to status_line_with_tabs.
// traceability: untraced - PVTM-01 (#659) retains modal state beside existing multi-tab entries
#[test]
fn pvtm_01_modal_tag_with_two_tabs() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    app.handle_key("ctrl+r");
    run_palette(&mut app, "Toggle modal editing subset");
    app.handle_key("esc");
    app.notification = None;
    for soft_wrap in [false, true] {
        app.soft_wrap = soft_wrap;
        let row = status_row_text(&mut app, 120, 8);
        assert!(row.contains("1:test.md <2:second.md>"), "{row}");
        assert!(row.contains("Normal"), "{row}");
        app.handle_key("i");
        assert!(status_row_text(&mut app, 120, 8).contains("Insert"));
        app.handle_key("esc");
    }
}

// mutant: drop-effective-modal-tag - loses Normal at the 48-column compact-tab boundary.
// traceability: untraced - PVTM-02/03 (#659) keeps narrow modal/error priority and grapheme bounds
#[test]
fn pvtm_02_narrow_error_priority_matches_single_tab() {
    let (mut app, dir) = create_test_app("Alpha\n");
    app.handle_key("ctrl+r");
    run_palette(&mut app, "Toggle modal editing subset");
    app.handle_key("esc");
    let err = "Cannot save: denied";
    app.notification = Some(err.into());
    let widths = [0, 1, 2, 3, 24, 48, 80, 120];
    let single: Vec<_> = widths.iter().map(|&w| app.status_line(w)).collect();
    let second = dir.write("界e\u{301}👩\u{200d}💻.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    app.handle_key("ctrl+page-up");
    app.notification = Some(err.into());
    for soft_wrap in [false, true] {
        app.soft_wrap = soft_wrap;
        for (&width, baseline) in widths.iter().zip(&single) {
            let (line, severity, message) = app.status_line(width);
            assert_eq!((severity, message.as_deref()), (baseline.1, Some(err)));
            assert!(text_columns(&line) <= usize::from(width), "{width}: {line}");
            assert_eq!(
                line.contains("Normal"),
                baseline.0.contains("Normal"),
                "{width}: {line}"
            );
            if width < 80 {
                assert_eq!(line, baseline.0);
            }
        }
    }
    app.notification = None;
    assert!(status_row_text(&mut app, 48, 8).contains("Normal"));
}

fn frame_row_text(frame: &Frame, row: u16) -> String {
    (0..frame.width())
        .filter_map(|col| frame.cell(CellPosition { row, col }))
        .filter(|cell| cell.width > 0)
        .map(|cell| cell.glyph.as_str())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn status_row_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    frame_row_text(&app.render_frame(width, height), height.saturating_sub(1))
}

// traceability: untraced - PV-TABVIS-01, PV-TABVIS-03 (#659) persistent tabs in model order and live state updates
#[test]
fn pv_tabvis_01_03_two_tabs_persist_in_frame_and_reflect_live_state_transitions() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    app.notification = None;
    assert!(status_row_text(&mut app, 100, 24).contains("1:test.md <2:second.md>"));
    app.handle_key("ctrl+page-up");
    app.handle_key("x");
    assert!(status_row_text(&mut app, 100, 24).contains("<1:*test.md> 2:second.md"));
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    app.notification = None;
    assert!(status_row_text(&mut app, 100, 24).contains("<1:test.md> 2:second.md"));
    let renamed = dir.write("renamed.md", b"xAlpha\n");
    let id = editxr_fs::FileIdentity::from_metadata(&std::fs::metadata(&renamed).unwrap())
        .to_disk_identity();
    app.session.retarget_save_as(&renamed, &id);
    assert!(status_row_text(&mut app, 100, 24).contains("<1:renamed.md> 2:second.md"));
    app.handle_key("ctrl+w");
    app.notification = None;
    let row_single = status_row_text(&mut app, 100, 24);
    assert!(!row_single.contains("<1:") && !row_single.contains("2:second.md"));
}

// traceability: untraced - PV-TABVIS-03, PV-TABVIS-05 (#659) reorder and delayed save update presentation without changing ownership
#[test]
fn pv_tabvis_03_05_reorder_and_delayed_save_update_tabs_without_changing_ownership() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let second = dir.write("second.md", b"Beta line\n");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let timeout = Duration::from_secs(5);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(move |path, expected, snapshot| {
            started_tx.send(()).unwrap();
            let _ = release_rx.lock().unwrap().recv_timeout(timeout);
            crate::effect_executor::write_snapshot(path, expected, snapshot)
        }),
    );
    app.handle_key("x");
    app.handle_key("ctrl+s");
    started_rx.recv_timeout(timeout).unwrap();
    open_from_palette(&mut app, &second);
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    run_palette(&mut app, "move tab left");
    app.notification = None;
    let before = snapshot(&app);
    assert!(status_row_text(&mut app, 100, 24).contains("<1:second.md> 2:*test.md"));
    release_tx.send(()).unwrap();
    let mut screen = Screen::default();
    let deadline = std::time::Instant::now() + timeout;
    while !app.tabs.parked[0].editor_state.document.is_clean() {
        assert!(std::time::Instant::now() < deadline);
        let mut poll = |_: Duration| {
            std::thread::yield_now();
            Ok(None)
        };
        loop_step(&mut app, &mut screen, (100, 24), &mut |_| Ok(()), &mut poll).unwrap();
    }
    app.notification = None;
    assert!(status_row_text(&mut app, 100, 24).contains("<1:second.md> 2:test.md"));
    let after = snapshot(&app);
    assert_eq!(after[0], before[0]);
    assert_eq!(
        (&after[1].0, &after[1].1, after[1].2, after[1].3, after[1].4),
        (&before[1].0, &before[1].1, true, before[1].3, before[1].4)
    );
}

// traceability: untraced - PV-TABVIS-02, PV-TABVIS-04 (#659) compact overflow, exact-fit/one-short, tiny widths 0..3, and error priority
#[test]
fn pv_tabvis_02_04_compact_overflow_hostile_labels_tiny_widths_and_error_priority() {
    let (mut app, dir) = create_test_app("Alpha\n");
    std::fs::create_dir(dir.path().join("one")).unwrap();
    std::fs::create_dir(dir.path().join("two")).unwrap();
    let files = [
        ("one/same.md", &b"One\n"[..]),
        ("two/same.md", b"Two\n"),
        ("界e\u{301}.md", b"Wide\n"),
    ];
    for (name, body) in files {
        let path = dir.write(name, body);
        open_from_palette(&mut app, &path);
    }
    app.handle_key("!");
    app.notification = None;
    let full = "1:test.md 2:same.md (one) 3:same.md (two) <4:*界e\u{301}.md>";
    assert!(status_row_text(&mut app, 140, 8).contains(full));
    let exact_width = u16::try_from(text_columns(full) + 27).unwrap();
    assert!(status_row_text(&mut app, exact_width, 8).contains(full));
    let short = status_row_text(&mut app, exact_width - 1, 8);
    assert!(!short.contains("1:test.md") && short.contains("4/4") && short.contains('\u{2026}'));
    for width in [0u16, 1, 2, 3, 6, 12, 20, 36, 48] {
        let (line, _, _) = app.status_line(width);
        assert!(text_columns(&line) <= usize::from(width));
        assert!(!line.chars().any(|c| c.is_control() || c == '\u{202e}'));
        let rendered = status_row_text(&mut app, width, 6);
        let ok = if width >= 1 {
            rendered.contains('\u{2026}') && !rendered.contains("1:test.md")
        } else {
            rendered.is_empty()
        };
        assert!(ok);
    }
    let id = app.session.identity_opt().unwrap().to_disk_identity();
    let bad = std::path::Path::new("/tmp/na\u{1b}[31m\nme\u{202e}.md");
    app.tabs.parked[0].session.retarget_save_as(bad, &id);
    let hostile = status_row_text(&mut app, 140, 6);
    assert!(!hostile.chars().any(|c| c.is_control() || c == '\u{202e}'));
    let err = "Cannot save: denied";
    app.notification = Some(err.into());
    for width in [0u16, 1, 2, 3, 24, 48, 52, 80, 140] {
        app.soft_wrap = false;
        let (lu, su, mu) = app.status_line(width);
        let ru = status_row_text(&mut app, width, 6);
        app.soft_wrap = true;
        let (lw, sw, mw) = app.status_line(width);
        let rw = status_row_text(&mut app, width, 6);
        assert_eq!(
            (su, mu.as_deref()),
            (Some(NotificationSeverity::Error), Some(err))
        );
        assert_eq!((&lu, su, mu, &ru), (&lw, sw, mw, &rw));
        assert!(text_columns(&lu) <= usize::from(width) && (width < 48 || ru.contains(err)));
    }
}

// traceability: untraced - PV-TABVIS-04, PV-TABVIS-05 (#659) single-document frame identity and unchanged body coordinates
#[test]
fn pv_tabvis_04_05_single_document_and_multi_tab_body_geometry_unchanged() {
    let doc = "# Heading\nalpha beta gamma delta epsilon\nthird line\n";
    let (mut single, _dir1) = create_test_app(doc);
    let (mut multi, dir2) = create_test_app(doc);
    for app in [&mut single, &mut multi] {
        app.line_numbers.toggle();
        app.cursor_row = 1;
        app.cursor_col = 6;
    }
    let second = dir2.write("second.md", b"Other\n");
    open_from_palette(&mut multi, &second);
    multi.handle_key("ctrl+page-up");
    multi.notification = None;
    multi.cursor_row = 1;
    multi.cursor_col = 6;
    for soft_wrap in [false, true] {
        single.soft_wrap = soft_wrap;
        multi.soft_wrap = soft_wrap;
        for (w, h) in [(80u16, 10u16), (32, 10)] {
            let (fs, fm) = (single.render_frame(w, h), multi.render_frame(w, h));
            assert_eq!(
                (fs.cursor(), fs.line_numbers()),
                (fm.cursor(), fm.line_numbers())
            );
            let (ps, pm) = (
                single.source_to_visual_point(1, 6, w, h),
                multi.source_to_visual_point(1, 6, w, h),
            );
            assert_eq!(ps, pm);
            for row in 0..h - 1 {
                for col in 0..w {
                    let pos = CellPosition { row, col };
                    assert_eq!(fs.cell(pos), fm.cell(pos));
                }
            }
            let (s_row, m_row) = (frame_row_text(&fs, h - 1), frame_row_text(&fm, h - 1));
            assert!(!s_row.contains("<1:test.md>"));
            let ok = if w >= 80 {
                m_row.contains("<1:test.md> 2:second.md")
            } else {
                m_row.contains("1/2") && m_row.contains('\u{2026}')
            };
            assert!(ok);
        }
    }
}

// ---- PV-TABNUM (#659): direct Alt+1 through Alt+9 activation using existing document ownership ----

fn active_and_path(app: &EditorApp) -> (usize, &Path) {
    (app.tabs.active, app.session.resolved_path())
}

fn verify_nine_positions(app: &mut EditorApp, dir: &crate::testutil::ScratchDir) {
    fill_to_limit(app, dir, MAX_TABS);
    let eight_order = order(app);
    for pos in 1..=MAX_TABS {
        app.handle_key(&format!("alt+{pos}"));
        assert_eq!(
            active_and_path(app),
            (pos - 1, eight_order[pos - 1].as_path())
        );
    }
    let ninth_canon = std::fs::canonicalize(dir.write("ninth.md", b"Ninth\n")).unwrap();
    app.tabs.parked.push(private_tab(&ninth_canon));
    let nine_order = order(app);
    assert_eq!(nine_order.len(), 9);
    for pos in (1..=9).rev() {
        app.handle_key(&format!("alt+{pos}"));
        assert_eq!(
            active_and_path(app),
            (pos - 1, nine_order[pos - 1].as_path())
        );
    }
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (mapping Alt+1..9 by DocumentKey::open_generation or 1-based offset without -1 fails model-order and post-reorder assertions).
// traceability: untraced - PV-TABNUM-01, PV-TABNUM-03 (#659) direct Alt+1..9 activation in model order with independent document state and pending save attribution
#[test]
fn pv_tabnum_01_03_direct_activation_follows_model_order_and_retains_document_state() {
    let (mut app, dir, paths) = three_tabs();
    (app.cursor_row, app.cursor_col, app.scroll_offset) = (0, 4, 2);
    (app.selection_anchor_row, app.selection_anchor_col) = (Some(0), Some(1));

    let gen_before = app.tabs.generation;
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    assert_eq!(app.tabs.generation, gen_before + 1);
    assert_eq!(source(&app), "aAlpha\n");
    app.handle_key("ctrl+z");
    assert_eq!(source(&app), "Alpha\n");
    app.handle_key("ctrl+y");
    assert_eq!(source(&app), "aAlpha\n");
    (app.cursor_col, app.scroll_offset) = (2, 1);
    (app.selection_anchor_row, app.selection_anchor_col) = (Some(0), Some(1));

    app.handle_key("alt+3");
    assert_eq!(active_and_path(&app), (2, paths[2].as_path()));
    assert_eq!(source(&app), "cGamma\n");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.scroll_offset),
        (0, 4, 2)
    );
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(1))
    );

    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    assert_eq!(source(&app), "bBeta\n");
    app.cursor_col = 3;
    (app.selection_anchor_row, app.selection_anchor_col) = (Some(0), Some(2));

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let timeout = Duration::from_secs(5);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(move |path, expected, snapshot| {
            started_tx.send(()).unwrap();
            let _ = release_rx.lock().unwrap().recv_timeout(timeout);
            crate::effect_executor::write_snapshot(path, expected, snapshot)
        }),
    );
    app.handle_key("ctrl+s");
    started_rx.recv_timeout(timeout).unwrap();

    run_palette(&mut app, "move tab left");
    assert_eq!(
        order(&app),
        vec![paths[1].clone(), paths[0].clone(), paths[2].clone()]
    );

    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[0].as_path()));
    assert_eq!(source(&app), "aAlpha\n");
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.scroll_offset),
        (0, 2, 1)
    );
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(1))
    );

    release_tx.send(()).unwrap();
    let mut screen = Screen::default();
    let deadline = std::time::Instant::now() + timeout;
    while !app.tab_at(0).unwrap().editor_state.document.is_clean() {
        assert!(std::time::Instant::now() < deadline);
        let mut poll = |_: Duration| {
            std::thread::yield_now();
            Ok(None)
        };
        loop_step(&mut app, &mut screen, (80, 24), &mut |_| Ok(()), &mut poll).unwrap();
    }
    assert!(!app.editor_state.document.is_clean());
    assert!(!app.tab_at(2).unwrap().editor_state.document.is_clean());
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"bBeta\n");
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"Alpha\n");

    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, paths[1].as_path()));
    assert!(app.editor_state.document.is_clean());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(2))
    );

    verify_nine_positions(&mut app, &dir);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (clamping or wrapping out-of-range target index or claiming Alt+0 fails inertness assertions).
// traceability: untraced - PV-TABNUM-02 (#659) active position and out-of-range Alt+N perform no state exchange, generation bump or document edit; R1068 gives Alt+0 its own last-tab behavior
#[test]
fn pv_tabnum_02_active_and_out_of_range_alt_digits_perform_no_document_or_tab_operation() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let first = app.session.resolved_path().to_path_buf();
    let second = dir.write("second.md", b"Beta\n");
    open_from_palette(&mut app, &second);
    let second_canon = std::fs::canonicalize(&second).unwrap();
    app.handle_key("b");

    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, first.as_path()));
    app.handle_key("a");
    app.cursor_col = 2;
    (app.selection_anchor_row, app.selection_anchor_col) = (Some(0), Some(1));
    app.notification = None;

    let before_snap = snapshot(&app);
    let before_order = order(&app);
    let before_gen = app.tabs.generation;
    let before_disk = disk(&before_order);

    for chord in [
        "alt+1", "alt+3", "alt+4", "alt+5", "alt+6", "alt+7", "alt+8", "alt+9",
    ] {
        assert!(app.try_tab_chord(chord));
        app.handle_key(chord);
        assert_eq!(active_and_path(&app), (0, first.as_path()));
        assert_eq!(
            (app.tabs.generation, &app.notification),
            (before_gen, &None)
        );
        assert_eq!(order(&app), before_order);
        assert_eq!(snapshot(&app), before_snap);
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (Some(0), Some(1))
        );
        assert_eq!(disk(&before_order), before_disk);
    }

    for unclaimed in ["alt+a", "ctrl+1"] {
        assert!(!app.try_tab_chord(unclaimed));
    }
    app.handle_key("alt+0");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(app.tabs.generation, before_gen + 1);
    assert_eq!(source(&app), "bBeta\n");
    assert_eq!(
        snapshot(&app)[0],
        before_snap[0],
        "the parked first tab keeps its unsaved edit and selection"
    );
    assert_eq!(
        disk(&before_order),
        before_disk,
        "switching tabs does not write either document"
    );

    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(app.tabs.generation, before_gen + 1);
    app.notification = None;
    app.handle_key("alt+2");
    assert_eq!(
        (app.tabs.generation, app.notification),
        (before_gen + 1, None)
    );
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (evaluating Alt+1..9 before modal_owns_input switches tabs while a modal or dirty-close prompt owns input).
// traceability: untraced - PV-TABNUM-04 (#659) modal and dirty-close prompt precedence plus preserved prev/next/close and single-document behavior
#[test]
fn pv_tabnum_04_modal_precedence_and_existing_prev_next_close_single_doc_retained() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();

    let single_gen = app.tabs.generation;
    for chord in ["alt+1", "alt+2", "alt+9", "alt+0"] {
        app.handle_key(chord);
        assert_eq!(
            (app.tabs.active, app.tabs.parked.len(), app.tabs.generation),
            (0, 0, single_gen)
        );
        assert_eq!(source(&app), "First\n");
    }

    let second = dir.write("second.md", b"Second\n");
    let second_canon = std::fs::canonicalize(&second).unwrap();
    open_from_palette(&mut app, &second);
    app.handle_key("x");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    let gen_before = app.tabs.generation;

    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(
        (app.tabs.generation, app.try_tab_chord("alt+1")),
        (gen_before, false)
    );
    app.handle_key("esc");

    choose_open(&mut app);
    assert!(app.tabs.open_prompt.is_some());
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(
        (app.tabs.generation, app.try_tab_chord("alt+1")),
        (gen_before, false)
    );
    app.handle_key("esc");

    run_palette(&mut app, "switch tab");
    assert!(app.tabs.switcher.is_some());
    app.handle_key("alt+1");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(
        (app.tabs.generation, app.try_tab_chord("alt+1")),
        (gen_before, false)
    );
    app.handle_key("esc");

    app.save_as_destination = Some(String::new());
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(
        (app.tabs.generation, app.try_tab_chord("alt+1")),
        (gen_before, false)
    );
    app.save_as_destination = None;

    app.handle_key("ctrl+w");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.handle_key("alt+1");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(
        (app.tabs.generation, app.try_tab_chord("alt+1")),
        (gen_before, false)
    );
    assert_eq!(source(&app), "xSecond\n");
    app.handle_key("c");
    assert_eq!(app.exit_phase, ExitPhase::Editing);

    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, first.as_path()));
    app.handle_key("ctrl+page-down");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    app.handle_key("ctrl+page-up");
    assert_eq!(active_and_path(&app), (0, first.as_path()));
    app.handle_key("ctrl+w");
    app.drain_file_completions();
    assert_eq!(
        (app.tabs.parked.len(), app.session.resolved_path()),
        (0, second_canon.as_path())
    );
    assert_eq!(source(&app), "xSecond\n");
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_chord (omitting the config.active().keybindings.contains_key(key) guard in the alt+1..alt+9 arm silently shadows a user custom keybinding such as alt+1=file.save).
// traceability: untraced - PV-TABNUM-04 (#659) custom keybinding on Alt+1..Alt+9 takes precedence while unbound Alt+1..Alt+9 switches tabs
#[test]
fn pv_tabnum_04_custom_keybinding_precedence_and_unbound_alt_digit_switches_tab() {
    let (mut app, dir) = create_test_app("First\n");
    let first = app.session.resolved_path().to_path_buf();
    app.config.set_keybinding("alt+1", "file.save").unwrap();

    app.handle_key("z");
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("alt+1");
    settle_saves(&mut app);
    assert!(
        app.editor_state.document.is_clean(),
        "custom keybinding alt+1=file.save must not be shadowed by try_tab_chord"
    );
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "zFirst\n");
    assert!(!app.try_tab_chord("alt+1"));

    let second = dir.write("second.md", b"Second\n");
    let second_canon = std::fs::canonicalize(&second).unwrap();
    open_from_palette(&mut app, &second);
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));

    app.handle_key("y");
    assert!(!app.editor_state.document.is_clean());
    let gen_before_bound = app.tabs.generation;
    app.handle_key("alt+1");
    settle_saves(&mut app);
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(app.tabs.generation, gen_before_bound);
    assert!(app.editor_state.document.is_clean());
    assert_eq!(std::fs::read_to_string(&second_canon).unwrap(), "ySecond\n");

    app.config.set_keybinding("alt+9", "palette.open").unwrap();
    assert!(!app.try_tab_chord("alt+9"));
    app.handle_key("alt+9");
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    app.handle_key("ctrl+page-up");
    assert_eq!(active_and_path(&app), (0, first.as_path()));
    let gen_before_unbound = app.tabs.generation;
    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, second_canon.as_path()));
    assert_eq!(app.tabs.generation, gen_before_unbound + 1);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (setting switcher.selected = 1 on "home" or switcher.selected = 0 on "end" fails r1055_659_tswh_01_02_home_and_end_move_tab_switcher_selection_to_first_and_last_entry).
// traceability: untraced - R1055-659-TSWH-01/02 (#659) Home and End in the open Tab Switcher move the selected entry to index 0 and len - 1 while keeping the Tab Switcher open
#[test]
fn r1055_659_tswh_01_02_home_and_end_move_tab_switcher_selection_to_first_and_last_entry() {
    let (mut app, dir, mut paths) = three_tabs();
    let d = dir.write("d.md", b"Delta\n");
    open_from_palette(&mut app, &d);
    paths.push(std::fs::canonicalize(&d).unwrap());
    assert_eq!(order(&app).len(), 4);

    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));

    run_palette(&mut app, "switch tab");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    assert_eq!(app.tab_switcher_selected(), 2);

    app.handle_key("end");
    assert!(
        app.tabs.switcher.is_some(),
        "End must keep the Tab Switcher open"
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 3);
    assert_eq!(app.tab_switcher_selected(), 4);
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));

    app.handle_key("end");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 3);

    app.handle_key("home");
    assert!(
        app.tabs.switcher.is_some(),
        "Home must keep the Tab Switcher open"
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    assert_eq!(app.tab_switcher_selected(), 1);
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));

    app.handle_key("home");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (closing the Tab Switcher on "home" or "end" instead of keeping it open for "enter" fails r1055_659_tswh_03_enter_after_end_or_home_activates_chosen_tab).
// traceability: untraced - R1055-659-TSWH-03 (#659) Enter after End or Home in the Tab Switcher activates the chosen tab and closes the Tab Switcher
#[test]
fn r1055_659_tswh_03_enter_after_end_or_home_activates_chosen_tab() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    let before = snapshot(&app);

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);

    app.handle_key("end");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);

    app.handle_key("enter");
    assert!(
        app.tabs.switcher.is_none(),
        "Enter after End must close the Tab Switcher"
    );
    assert_eq!(active_and_path(&app), (2, paths[2].as_path()));
    assert_eq!(source(&app), "cGamma\n");
    assert_eq!(snapshot(&app), before);

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);

    app.handle_key("home");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);

    app.handle_key("enter");
    assert!(
        app.tabs.switcher.is_none(),
        "Enter after Home must close the Tab Switcher"
    );
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    assert_eq!(source(&app), "aAlpha\n");
    assert_eq!(snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (mutating cursor_col or activating a tab on "home" or "end" before "enter" fails r1055_659_tswh_04_document_state_and_caret_untouched_while_jumping_in_picker).
// traceability: untraced - R1055-659-TSWH-04 (#659) Home and End in the Tab Switcher preserve every tab's document bytes, caret position, selection, revision, and undo history
#[test]
fn r1055_659_tswh_04_document_state_and_caret_untouched_while_jumping_in_picker() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));

    app.cursor_row = 0;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);

    let snap_before = snapshot(&app);
    let rev_before = app.editor_state.document.revision();
    let sel_before = app.selection_range();
    let gen_before = app.tabs.generation;

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);

    app.handle_key("home");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    assert_eq!(snapshot(&app), snap_before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(app.selection_range(), sel_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);

    app.handle_key("end");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    assert_eq!(snapshot(&app), snap_before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(app.selection_range(), sel_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);

    app.handle_key("esc");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    assert_eq!(snapshot(&app), snap_before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(app.selection_range(), sel_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(app.tabs.generation, gen_before);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (matching "tab" without the wraparound modulo, or leaving "tab" ignored, fails r1058_659_tstc_01_tab_cycles_forward_with_wraparound_and_keeps_the_picker_open).
// traceability: untraced - R1058-659-TSTC-01 (#659) Tab in the open Tab Switcher advances the highlighted entry with wraparound and keeps the Tab Switcher open
#[test]
fn r1058_659_tstc_01_tab_cycles_forward_with_wraparound_and_keeps_the_picker_open() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);

    for want in [1usize, 2, 0, 1] {
        app.handle_key("tab");
        assert!(
            app.tabs.switcher.is_some(),
            "Tab must keep the Tab Switcher open"
        );
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), want);
        assert_eq!(app.tab_switcher_selected(), want + 1);
        assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    }
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (moving "shift+tab" forward instead of backward, or closing the picker on it, fails r1058_659_tstc_02_03_shift_tab_cycles_backward_and_enter_activates_the_highlighted_tab).
// traceability: untraced - R1058-659-TSTC-02 R1058-659-TSTC-03 (#659) Shift+Tab moves the highlighted entry backward with wraparound and Enter activates it
#[test]
fn r1058_659_tstc_02_03_shift_tab_cycles_backward_and_enter_activates_the_highlighted_tab() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);

    app.handle_key("shift+tab");
    assert!(
        app.tabs.switcher.is_some(),
        "Shift+Tab must keep the Tab Switcher open"
    );
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));

    app.handle_key("shift+tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    app.handle_key("tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);

    app.handle_key("enter");
    assert!(
        app.tabs.switcher.is_none(),
        "Enter after cycling must close the Tab Switcher"
    );
    assert_eq!(active_and_path(&app), (2, paths[2].as_path()));
    assert_eq!(source(&app), "cGamma\n");
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (activating a tab or editing the document on "tab" or "shift+tab" before "enter" fails r1058_659_tstc_04_cycling_leaves_every_document_caret_and_revision_untouched).
// traceability: untraced - R1058-659-TSTC-04 (#659) Tab and Shift+Tab in the open Tab Switcher change no tab's bytes, caret, selection, revision or active tab
#[test]
fn r1058_659_tstc_04_cycling_leaves_every_document_caret_and_revision_untouched() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    app.cursor_row = 0;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);

    let snap_before = snapshot(&app);
    let rev_before = app.editor_state.document.revision();
    let sel_before = app.selection_range();
    let gen_before = app.tabs.generation;

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);

    for key in ["tab", "tab", "shift+tab", "shift+tab", "shift+tab"] {
        app.handle_key(key);
        assert!(app.tabs.switcher.is_some());
        assert_eq!(snapshot(&app), snap_before);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
        assert_eq!(app.selection_range(), sel_before);
        assert_eq!(app.editor_state.document.revision(), rev_before);
        assert_eq!(app.tabs.generation, gen_before);
        assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    }

    app.handle_key("esc");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    assert_eq!(snapshot(&app), snap_before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(app.selection_range(), sel_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (consuming "tab" or "shift+tab" while the Tab Switcher is closed fails r1058_659_tstc_05_closed_switcher_leaves_tab_and_shift_tab_to_the_editor).
// traceability: untraced - R1058-659-TSTC-04 (#659) with the Tab Switcher closed, Tab and Shift+Tab still reach the ordinary editor key handlers
#[test]
fn r1058_659_tstc_05_closed_switcher_leaves_tab_and_shift_tab_to_the_editor() {
    let (mut app, _dir, _paths) = three_tabs();
    assert!(app.tabs.switcher.is_none());
    assert!(!app.try_tab_switcher_key("tab"));
    assert!(!app.try_tab_switcher_key("shift+tab"));
    assert!(app.tabs.switcher.is_none());
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (using zero-based `switcher.selected = d`, closing the picker on a digit, or activating the tab on a digit fails r1059_659_tsdg_01_04_digit_highlights_one_based_entry_keeps_picker_open_and_preserves_tabs).
// traceability: untraced - R1059-659-TSDG-01 R1059-659-TSDG-04 (#659) digits 1..9 in the open Switch Tab picker highlight entry d (one-based) without closing the picker, changing the active tab, or editing any document
#[test]
fn r1059_659_tsdg_01_04_digit_highlights_one_based_entry_keeps_picker_open_and_preserves_tabs() {
    // Scenario: a digit highlights that entry [R1059-659-TSDG-01 R1059-659-TSDG-04]
    let (mut app, _dir, paths) = clean_tabs(5, 0);
    let before = snapshot(&app);
    let gen_before = app.tabs.generation;

    run_palette(&mut app, "switch tab");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tab_switcher_selected(), 1);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);

    app.handle_key("4");
    assert!(app.tabs.switcher.is_some(), "picker must stay open");
    assert_eq!(app.tab_switcher_selected(), 4);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 3);
    assert!(app.tab_switcher_lines(40)[4].starts_with("> "));
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    assert_eq!(snapshot(&app), before);
    assert_eq!(app.tabs.generation, gen_before);

    for (digit, want_one_based) in [("1", 1usize), ("2", 2), ("3", 3), ("5", 5)] {
        app.handle_key(digit);
        assert!(app.tabs.switcher.is_some(), "{digit}");
        assert_eq!(app.tab_switcher_selected(), want_one_based, "{digit}");
        assert_eq!(
            app.tabs.switcher.as_ref().unwrap().selected(),
            want_one_based - 1,
            "{digit}"
        );
        assert!(
            app.tab_switcher_lines(40)[want_one_based].starts_with("> "),
            "{digit}"
        );
        assert_eq!(active_and_path(&app), (0, paths[0].as_path()), "{digit}");
        assert_eq!(snapshot(&app), before, "{digit}");
        assert_eq!(app.tabs.generation, gen_before, "{digit}");
    }
}

// mutant: omit the zero-last arm or the `d <= len` upper-bound check in try_tab_switcher_key.
// traceability: untraced - R1059-659-TSDG-02 (#659) a digit above the number of entries in the open Switch Tab picker leaves the highlight and open state unchanged
#[test]
fn r1059_659_tsdg_02_digit_above_entry_count_and_zero_last_keep_picker_open() {
    // Scenario: a digit above the entry count changes nothing [R1059-659-TSDG-02]
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    let before = snapshot(&app);

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tab_switcher_selected(), 2);

    // Selecting entry 3 (`d == len`) and then entry 2 (`d == len - 1`) succeeds.
    app.handle_key("3");
    assert_eq!(app.tab_switcher_selected(), 3);
    app.handle_key("2");
    assert_eq!(app.tab_switcher_selected(), 2);

    // Digits above the entry count (`len + 1 = 4`, `7`, `9`) keep entry 2 highlighted.
    for key in ["4", "7", "9"] {
        app.handle_key(key);
        assert!(app.tabs.switcher.is_some(), "{key}");
        assert_eq!(app.tab_switcher_selected(), 2, "{key}");
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1, "{key}");
        assert!(app.tab_switcher_lines(40)[2].starts_with("> "), "{key}");
        assert_eq!(active_and_path(&app), (1, paths[1].as_path()), "{key}");
        assert_eq!(snapshot(&app), before, "{key}");
    }
    // R1238-674-ZERO-01: zero now highlights the last entry without activation.
    app.handle_key("0");
    assert_eq!(app.tab_switcher_selected(), 3);
    assert!(app.tabs.switcher.is_some());
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    assert_eq!(snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (closing the picker on the digit key instead of waiting for Enter fails r1059_659_tsdg_03_enter_after_digit_activates_chosen_tab_and_closes_picker).
// traceability: untraced - R1059-659-TSDG-03 (#659) pressing Enter after a digit in the Switch Tab picker activates the highlighted tab and closes the picker
#[test]
fn r1059_659_tsdg_03_enter_after_digit_activates_chosen_tab_and_closes_picker() {
    // Scenario: Enter after a digit activates the chosen tab [R1059-659-TSDG-03]
    let (mut app, _dir, paths) = clean_tabs(5, 0);
    let before = snapshot(&app);

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tab_switcher_selected(), 1);

    app.handle_key("3");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tab_switcher_selected(), 3);
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));

    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(active_and_path(&app), (2, paths[2].as_path()));
    assert_eq!(source(&app), "Doc2\n");
    assert_eq!(snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (consuming digit keys when self.tabs.switcher is None fails r1059_659_tsdg_05_digits_type_into_active_document_when_picker_is_closed).
// traceability: untraced - R1059-659-TSDG-05 (#659) while the Switch Tab picker is closed, digit keys type normally into the active document
#[test]
fn r1059_659_tsdg_05_digits_type_into_active_document_when_picker_is_closed() {
    // Scenario: digits type normally when the picker is closed [R1059-659-TSDG-05]
    let (mut app, _dir, paths) = clean_tabs(2, 0);
    run_palette(&mut app, "switch tab");
    app.handle_key("2");
    assert_eq!(app.tab_switcher_selected(), 2);
    app.handle_key("esc");
    assert!(app.tabs.switcher.is_none());

    app.handle_key("5");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    assert_eq!(source(&app), "5Alpha\n");
}

// traceability: untraced - R1057-PCU-01 R1057-PCU-02 R1057-PCU-03 Open Document prompt clears typed text on ctrl+u and stays open without opening or writing a file; no protected manifest row changed.
// mutant: prompt_step_for_key returns SaveAsStep::Ignore for "ctrl+u" instead of SaveAsStep::Edit(String::new()).
#[test]
fn open_document_prompt_ctrl_u_clears_typed_path_and_stays_open() {
    let (mut app, _dir) = create_test_app("First\n");
    let initial_path = app.session.resolved_path().to_path_buf();
    let rev_before = app.editor_state.document.revision();

    choose_open(&mut app);
    for ch in "notes/draft.md".chars() {
        app.handle_key(&ch.to_string());
    }
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("notes/draft.md"));

    // Ctrl+U clears the typed path and keeps the Open Document prompt open.
    app.handle_key("ctrl+u");
    assert_eq!(app.tabs.open_prompt.as_deref(), Some(""));
    assert_eq!(app.session.resolved_path(), initial_path);
    assert_eq!(source(&app), "First\n");
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(app.tabs.parked.len(), 0);

    // Ctrl+U on already-empty text keeps the prompt open with empty text.
    app.handle_key("ctrl+u");
    assert_eq!(app.tabs.open_prompt.as_deref(), Some(""));

    app.handle_key("esc");
    assert!(app.tabs.open_prompt.is_none());
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (swapping Page Up and Page Down, handling only the hyphenated spelling, wrapping Page Down to 0 from the last entry, or closing the picker on Page Up/Page Down fails r1065_659_tspg_01_02_page_keys_select_first_and_last_entry_in_both_spellings).
// traceability: untraced - R1065-659-TSPG-01 R1065-659-TSPG-02 (#659) Page Up ("page-up" or "pageup") and Page Down ("page-down" or "pagedown") in the open Switch Tab picker clamp the selected entry to index 0 and len - 1 while keeping the picker open
#[test]
fn r1065_659_tspg_01_02_page_keys_select_first_and_last_entry_in_both_spellings() {
    let (mut app, dir, mut paths) = three_tabs();
    let d = dir.write("d.md", b"Delta\n");
    open_from_palette(&mut app, &d);
    paths.push(std::fs::canonicalize(&d).unwrap());
    assert_eq!(order(&app).len(), 4);

    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));

    run_palette(&mut app, "switch tab");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);
    assert_eq!(app.tab_switcher_selected(), 2);

    for (key, want) in [
        ("page-down", 3usize),
        ("page-down", 3),
        ("page-up", 0),
        ("page-up", 0),
        ("pagedown", 3),
        ("pageup", 0),
    ] {
        app.handle_key(key);
        assert!(
            app.tabs.switcher.is_some(),
            "{key} must keep the Switch Tab picker open"
        );
        assert_eq!(
            app.tabs.switcher.as_ref().unwrap().selected(),
            want,
            "{key} selected entry index"
        );
        assert_eq!(app.tab_switcher_selected(), want + 1, "{key} 1-based index");
        assert!(
            app.tab_switcher_lines(40)[want + 1].starts_with("> "),
            "{key} rendered marker"
        );
        assert_eq!(active_and_path(&app), (1, paths[1].as_path()), "{key}");
    }
}

// mutant: crates/editxr-app/src/editor/tab_state.rs::try_tab_switcher_key (closing the Switch Tab picker on Page Down/Page Up instead of waiting for Enter, or mutating caret/document state while paging, fails r1065_659_tspg_03_04_enter_activates_and_paging_preserves_document_state).
// traceability: untraced - R1065-659-TSPG-03 R1065-659-TSPG-04 (#659) Enter after Page Up or Page Down activates the highlighted tab and closes the Switch Tab picker while paging preserves every tab's document bytes, caret position, selection, buffer revision and undo history
#[test]
fn r1065_659_tspg_03_04_enter_activates_and_paging_preserves_document_state() {
    let (mut app, _dir, paths) = three_tabs();
    app.handle_key("alt+1");
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    let before = snapshot(&app);

    // Scenario: Enter after Page Down activates the last tab [R1065-659-TSPG-03]
    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    app.handle_key("page-down");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.handle_key("enter");
    assert!(
        app.tabs.switcher.is_none(),
        "Enter after Page Down must close the Switch Tab picker"
    );
    assert_eq!(active_and_path(&app), (2, paths[2].as_path()));
    assert_eq!(source(&app), "cGamma\n");
    assert_eq!(snapshot(&app), before);

    // Enter after Page Up activates the first tab.
    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 2);
    app.handle_key("page-up");
    assert!(app.tabs.switcher.is_some());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 0);
    app.handle_key("enter");
    assert!(
        app.tabs.switcher.is_none(),
        "Enter after Page Up must close the Switch Tab picker"
    );
    assert_eq!(active_and_path(&app), (0, paths[0].as_path()));
    assert_eq!(source(&app), "aAlpha\n");
    assert_eq!(snapshot(&app), before);

    // Scenario: Paging in the Switch Tab picker preserves document state and caret [R1065-659-TSPG-04]
    app.handle_key("alt+2");
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);

    let snap_before = snapshot(&app);
    let rev_before = app.editor_state.document.revision();
    let sel_before = app.selection_range();
    let gen_before = app.tabs.generation;

    run_palette(&mut app, "switch tab");
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), 1);

    for (key, want) in [
        ("page-down", 2usize),
        ("page-up", 0),
        ("pagedown", 2),
        ("pageup", 0),
    ] {
        app.handle_key(key);
        assert!(app.tabs.switcher.is_some());
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected(), want);
        assert_eq!(snapshot(&app), snap_before);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
        assert_eq!(app.selection_range(), sel_before);
        assert_eq!(app.editor_state.document.revision(), rev_before);
        assert_eq!(app.tabs.generation, gen_before);
        assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    }

    app.handle_key("esc");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(active_and_path(&app), (1, paths[1].as_path()));
    assert_eq!(snapshot(&app), snap_before);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(app.selection_range(), sel_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(app.tabs.generation, gen_before);

    // Undo history is preserved and closed switcher does not consume page keys.
    assert!(!app.try_tab_switcher_key("page-up"));
    assert!(!app.try_tab_switcher_key("pageup"));
    assert!(!app.try_tab_switcher_key("page-down"));
    assert!(!app.try_tab_switcher_key("pagedown"));
    app.handle_key("ctrl+z");
    assert_eq!(source(&app), "Beta\n");
    app.handle_key("ctrl+y");
    assert_eq!(source(&app), "bBeta\n");
}

mod save_as_shortcut {
    use super::*;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use editxr_core::state::{DocumentKey, PathKey};
    use editxr_document::{BufferRevision, History};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    type TabSnapshot = (
        Option<DocumentKey>,
        Option<PathKey>,
        std::path::PathBuf,
        Vec<u8>,
        (BufferRevision, BufferRevision),
        bool,
        (usize, usize),
        (Option<usize>, Option<usize>),
        History,
    );

    fn tabs() -> (EditorApp, crate::testutil::ScratchDir) {
        let (mut app, dir) = create_test_app("Alpha 漢字\nsecond row\n");
        app.handle_key("x");
        app.handle_key("y");
        app.handle_key("ctrl+z");
        let b = dir.write("save-as-other.md", b"Beta\nsecond row\n");
        open_from_palette(&mut app, &b);
        app.handle_key("b");
        app.handle_key("z");
        app.handle_key("ctrl+z");
        app.handle_key("alt+1");
        (app, dir)
    }

    fn snapshots(app: &EditorApp) -> Vec<TabSnapshot> {
        (0..=app.tabs.parked.len())
            .map(|i| {
                let tab = app.tab_at(i).unwrap();
                (
                    tab.editor_state.document_key,
                    tab.editor_state.path_key.clone(),
                    tab.session.resolved_path().to_path_buf(),
                    tab.document_bytes(),
                    (
                        tab.editor_state.document.revision(),
                        tab.editor_state.document.saved_revision(),
                    ),
                    tab.editor_state.document.is_clean(),
                    (tab.cursor_row, tab.cursor_col),
                    (tab.selection_anchor_row, tab.selection_anchor_col),
                    tab.editor_state.document.history().clone(),
                )
            })
            .collect()
    }

    fn disks(app: &EditorApp) -> Vec<Vec<u8>> {
        order(app)
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect()
    }

    fn shortcut(app: &mut EditorApp) {
        let event = Event::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        let Some(InputEvent::Key(key)) = editxr_terminal::decode_event(&event) else {
            panic!("Save As key must decode");
        };
        assert_eq!(key, "ctrl+shift+s");
        app.handle_key(&key);
    }

    fn picker_on_other(app: &mut EditorApp) {
        run_palette(app, "switch tab");
        app.handle_key("end");
        assert_eq!(app.tabs.active, 0);
        assert_eq!(app.tab_switcher_selected(), 2);
    }

    // mutant: omit ctrl+shift+s from reserved keys, or activate the highlight before routing it.
    // traceability: untraced - TSSA-01/03 (#674) post-v1 picker Save As uses the active tab and existing closed-picker route.
    #[test]
    fn tssa_save_as_targets_active_document_once_with_and_without_picker() {
        for with_picker in [true, false] {
            let (mut app, dir) = tabs();
            let before = snapshots(&app);
            assert!(before
                .iter()
                .all(|tab| !tab.8.applied().is_empty() && !tab.8.redoable().is_empty()));
            let disk_before = disks(&app);
            let writes = Arc::new(AtomicUsize::new(0));
            let observed = writes.clone();
            app.save_worker = crate::save_worker::SaveWorker::spawn_with(
                24,
                Box::new(move |path, expected, snapshot| {
                    observed.fetch_add(1, Ordering::SeqCst);
                    crate::effect_executor::write_snapshot(path, expected, snapshot)
                }),
            );
            if with_picker {
                picker_on_other(&mut app);
            }
            let generation = app.tabs.generation;
            shortcut(&mut app);
            assert!(
                app.tabs.switcher.is_none(),
                "Save As must dismiss the picker"
            );
            assert_eq!(app.save_as_destination.as_deref(), Some(""));
            assert!(app.editor_state.save_as_modal.is_some());
            assert_eq!(app.tabs.active, 0);
            assert_eq!(app.tabs.generation, generation);
            assert_eq!(snapshots(&app), before);
            assert_eq!(disks(&app), disk_before);
            assert_eq!(writes.load(Ordering::SeqCst), 0);
            let dest = dir.path().join("active-copy.md");
            for ch in dest.to_str().unwrap().chars() {
                app.handle_key(&ch.to_string());
            }
            app.handle_key("enter");
            settle_saves(&mut app);
            assert_eq!(
                writes.load(Ordering::SeqCst),
                1,
                "one confirmed Save As write"
            );
            assert_eq!(std::fs::read(&dest).unwrap(), before[0].3);
            assert_eq!(app.tabs.active, 0);
            assert_eq!(
                std::fs::canonicalize(app.session.resolved_path()).unwrap(),
                std::fs::canonicalize(&dest).unwrap()
            );
            assert_eq!(snapshots(&app)[1], before[1]);
            assert_eq!(app.editor_state.document.history(), &before[0].8);
            for (index, tab) in before.iter().enumerate() {
                assert_eq!(std::fs::read(&tab.2).unwrap(), disk_before[index]);
            }
        }
    }

    // mutant: swallow Save As, activate the highlight, or dispatch the read-only guard twice.
    // traceability: untraced - TSSA-02/03 (#674) post-v1 Save As preserves higher-owner input and counts one guarded denial for the active document.
    #[test]
    fn tssa_save_as_respects_higher_owner_and_counts_readonly_guard_once() {
        let (mut app, _dir) = tabs();
        let before = snapshots(&app);
        let disk_before = disks(&app);
        picker_on_other(&mut app);
        app.link_confirmation = Some((
            "https://example.com".into(),
            app.editor_state.document.revision(),
        ));
        let confirmation = app.link_confirmation.clone();
        shortcut(&mut app);
        assert_eq!(app.link_confirmation, confirmation);
        assert!(app.tabs.switcher.is_some());
        assert_eq!(app.tab_switcher_selected(), 2);
        assert!(app.save_as_destination.is_none());
        assert!(app.editor_state.save_as_modal.is_none());
        assert_eq!(snapshots(&app), before);
        assert_eq!(disks(&app), disk_before);
        app.link_confirmation = None;
        app.readonly = true;
        app.editor_state.set_read_only(true);
        let denials = app
            .audit_manager
            .get_records(AuditCategory::SecurityAudit)
            .len();
        shortcut(&mut app);
        assert!(
            app.tabs.switcher.is_none(),
            "denied Save As still dismisses picker"
        );
        assert_eq!(
            app.audit_manager
                .get_records(AuditCategory::SecurityAudit)
                .len(),
            denials + 1,
            "exactly one call to the existing Save As read-only guard"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Cannot save: document is read-only")
        );
        assert!(app.save_as_destination.is_none());
        assert!(app.editor_state.save_as_modal.is_none());
        assert!(app.editor_state.save_flight.is_none());
        assert_eq!(app.tabs.active, 0);
        assert_eq!(snapshots(&app), before);
        assert_eq!(disks(&app), disk_before);
        // The same guard remains authoritative with the picker closed.
        shortcut(&mut app);
        assert_eq!(
            app.audit_manager
                .get_records(AuditCategory::SecurityAudit)
                .len(),
            denials + 2
        );
        assert_eq!(snapshots(&app), before);
        assert_eq!(disks(&app), disk_before);
    }
}
