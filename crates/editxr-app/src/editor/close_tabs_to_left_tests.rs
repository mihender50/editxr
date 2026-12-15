//! R1181 (#659), post-v1 close-left command through the real palette.
use super::super::tests::create_test_app;
use super::super::*;
use std::path::{Path, PathBuf};

fn run_left(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("file: close tabs to left");
    app.handle_key("enter");
}

fn run_right(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("file: close tabs to right");
    app.handle_key("enter");
}

fn goto(app: &mut EditorApp, position: usize) {
    while app.tabs.active != position {
        app.handle_key(if app.tabs.active < position {
            "ctrl+page-down"
        } else {
            "ctrl+page-up"
        });
    }
}

fn open(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for c in path.to_str().unwrap().chars() {
        app.handle_key(&c.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(path).unwrap()
    );
}

fn fixture(count: usize, active: usize) -> (EditorApp, crate::testutil::ScratchDir, Vec<PathBuf>) {
    let (mut app, dir) = create_test_app("Alpha\n");
    let mut paths = vec![app.session.resolved_path().to_path_buf()];
    for i in 1..count {
        let p = dir.write(&format!("t{i}.md"), format!("Doc{i}\n").as_bytes());
        open(&mut app, &p);
        paths.push(std::fs::canonicalize(p).unwrap());
    }
    goto(&mut app, active);
    (app, dir, paths)
}

#[derive(Debug, PartialEq, Eq)]
struct TabSnapshot {
    key: Option<editxr_core::state::DocumentKey>,
    path: Option<editxr_core::state::PathKey>,
    bytes: Vec<u8>,
    revision: String,
    clean: bool,
    cursor: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    clipboard: Option<String>,
}

fn snapshot(app: &EditorApp) -> Vec<TabSnapshot> {
    (0..=app.tabs.parked.len())
        .map(|i| {
            let t = app.tab_at(i).unwrap();
            TabSnapshot {
                key: t.editor_state.document_key,
                path: t.editor_state.path_key.clone(),
                bytes: t.editor_state.document.rope().to_bytes(),
                revision: format!("{:?}", t.editor_state.document.revision()),
                clean: t.editor_state.document.is_clean(),
                cursor: (t.cursor_row, t.cursor_col),
                selection: (t.selection_anchor_row, t.selection_anchor_col),
                scroll_offset: t.scroll_offset,
                clipboard: t.clipboard.internal_buffer().map(str::to_owned),
            }
        })
        .collect()
}

fn parked_mut(app: &mut EditorApp, index: usize) -> &mut EditorApp {
    let parked = if index < app.tabs.active {
        index
    } else {
        index - 1
    };
    &mut app.tabs.parked[parked]
}

fn assert_right_noncandidates_do_not_block_left_close() {
    let (mut busy_right, _dir, _) = fixture(4, 2);
    parked_mut(&mut busy_right, 3).editor_state.pending_save = true;
    let before = snapshot(&busy_right);
    run_left(&mut busy_right);
    assert_eq!(snapshot(&busy_right), before[2..]);
    assert_eq!(busy_right.tabs.active, 0);
    assert!(parked_mut(&mut busy_right, 1).editor_state.pending_save);
    assert_eq!(
        busy_right.notification.as_deref(),
        Some("Closed 2 tabs to the left")
    );

    let (mut conflict_right, _dir, _) = fixture(4, 2);
    parked_mut(&mut conflict_right, 3).conflict_read_pending = Some(());
    let before = snapshot(&conflict_right);
    run_left(&mut conflict_right);
    assert_eq!(snapshot(&conflict_right), before[2..]);
    assert_eq!(conflict_right.tabs.active, 0);
    assert!(parked_mut(&mut conflict_right, 1)
        .conflict_read_pending
        .is_some());
    assert_eq!(
        conflict_right.notification.as_deref(),
        Some("Closed 2 tabs to the left")
    );
}

fn assert_left_boundary_counts() {
    for (count, active) in [(2, 1), (4, 2), (8, 7), (8, 1)] {
        let (mut edge, _dir, _) = fixture(count, active);
        let before = snapshot(&edge);
        let active_key = edge.editor_state.document_key;
        run_left(&mut edge);
        assert_eq!(
            snapshot(&edge),
            before[active..],
            "count={count} active={active} must retain active and right survivors"
        );
        assert_eq!(edge.tabs.active, 0);
        assert_eq!(edge.editor_state.document_key, active_key);
        assert_eq!(
            edge.notification.as_deref(),
            Some(
                format!(
                    "Closed {active} tab{} to the left",
                    if active == 1 { "" } else { "s" }
                )
                .as_str()
            )
        );
    }

    let (mut at_first, _dir, _) = fixture(2, 0);
    let before = snapshot(&at_first);
    let generation = at_first.tabs.generation;
    run_left(&mut at_first);
    assert_eq!(snapshot(&at_first), before);
    assert_eq!(at_first.tabs.active, 0);
    assert_eq!(at_first.tabs.generation, generation);
    assert_eq!(
        at_first.notification.as_deref(),
        Some("No tabs to the left")
    );
}

// traceability: untraced - CTL-01/03/04 post-v1 #659, left range, active lifetime, dirty right noncandidate and first-edge no-op (EX-659).
// mutant: M1 select the right range instead of the left.
// mutant: M2 scan all parked tabs, including dirty right noncandidates.
// mutant: M4 activate the first survivor instead of keeping the active driver.
#[test]
fn r1181_ctl_01_left_range_and_dirty_right() {
    let (mut app, dir, paths) = fixture(5, 0);
    let historical = dir.write("historical.md", b"History\n");
    open(&mut app, &historical);
    app.handle_key("ctrl+w");
    assert_eq!(
        app.tabs.closed,
        vec![std::fs::canonicalize(&historical).unwrap()]
    );
    goto(&mut app, 4);
    app.handle_key("x");
    app.scroll_offset = 3;
    app.clipboard.set_internal_buffer("right-clip");
    goto(&mut app, 2);
    app.handle_key("y");
    app.scroll_offset = 2;
    app.clipboard.set_internal_buffer("active-clip");
    let active_key = app.editor_state.document_key;
    let before = snapshot(&app);
    let disk: Vec<_> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let closed = app.tabs.closed.clone();
    let generation = app.tabs.generation;
    run_left(&mut app);
    assert_eq!(
        snapshot(&app),
        before[2..],
        "retain precisely the active and right-side documents in order"
    );
    assert_eq!(app.tabs.active, 0);
    assert_eq!(app.editor_state.document_key, active_key);
    assert_eq!(app.tabs.generation, generation + 1);
    assert_eq!(app.tabs.closed, closed);
    assert_eq!(
        app.notification.as_deref(),
        Some("Closed 2 tabs to the left")
    );
    assert_eq!(
        paths
            .iter()
            .map(|p| std::fs::read(p).unwrap())
            .collect::<Vec<_>>(),
        disk
    );

    let unchanged = snapshot(&app);
    let generation = app.tabs.generation;
    run_left(&mut app);
    assert_eq!(snapshot(&app), unchanged);
    assert_eq!(app.tabs.active, 0);
    assert_eq!(app.tabs.generation, generation);
    assert_eq!(app.tabs.closed, closed);
    assert_eq!(app.notification.as_deref(), Some("No tabs to the left"));

    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"Doc2\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"yDoc2\n");
    goto(&mut app, 2);
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"Doc4\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"xDoc4\n");

    assert_right_noncandidates_do_not_block_left_close();
    assert_left_boundary_counts();
}

fn real_conflict_left_control() {
    let (mut conflicted, _dir, paths) = fixture(4, 2);
    let target = parked_mut(&mut conflicted, 1);
    target.handle_key("x");
    target.file_watcher = Some(editxr_fs::PollingWatcher::new(std::time::Duration::ZERO));
    target.file_watcher.as_mut().unwrap().track(&paths[1]);
    target.file_watcher_path = Some(paths[1].clone());
    std::fs::write(&paths[1], b"External version with a different size\n").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while target.editor_state.conflict_modal.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "conflict never arrived"
        );
        target.drain_file_watcher();
        std::thread::yield_now();
    }
    let conflict_before = snapshot(&conflicted);
    run_left(&mut conflicted);
    assert_eq!(snapshot(&conflicted), conflict_before);
    assert!(parked_mut(&mut conflicted, 1)
        .editor_state
        .conflict_modal
        .is_some());
    assert_eq!(
        conflicted.notification.as_deref(),
        Some("Close Tabs to Left refused: tab 2 unsaved")
    );
    assert_eq!(
        std::fs::read(&paths[1]).unwrap(),
        b"External version with a different size\n"
    );
}

fn in_flight_save_left_control() {
    let (mut app, _dir, paths) = fixture(4, 1);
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
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("release save");
            crate::effect_executor::write_snapshot(path, expected, snapshot)
        }),
    );
    app.handle_key("ctrl+s");
    started_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    goto(&mut app, 2);
    let before = snapshot(&app);
    run_left(&mut app);
    let after = snapshot(&app);
    let notice = app.notification.clone();
    release_tx.send(()).unwrap();
    assert_eq!(
        after, before,
        "in-flight left save must leave all tabs intact"
    );
    assert_eq!(
        notice.as_deref(),
        Some("Close Tabs to Left refused: tab 2 saving")
    );
    let mut screen = Screen::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !app.tab_at(1).unwrap().editor_state.document.is_clean() {
        assert!(std::time::Instant::now() < deadline, "save never completed");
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
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"xDoc1\n");
}

// traceability: untraced - CTL-02/03 post-v1 #659, atomic refusal for every close_blocker class and late save attribution (EX-659).
// mutant: M3 consume one candidate before checking the next blocker.
#[test]
fn r1181_ctl_02_atomic_blockers_and_late_save() {
    type Poke = fn(&mut EditorApp);
    let cases: [(&str, Poke); 4] = [
        ("unsaved", |t| {
            t.handle_key("x");
        }),
        ("saving", |t| {
            t.editor_state.pending_save = true;
        }),
        ("conflict", |t| {
            t.conflict_read_pending = Some(());
        }),
        ("prompt", |t| {
            assert!(t.try_save_as_key("ctrl+shift+s"));
            assert!(t.save_as_destination.is_some());
        }),
    ];
    for (reason, poke) in cases {
        let (mut app, _dir, paths) = fixture(5, 2);
        poke(parked_mut(&mut app, 1));
        let before = snapshot(&app);
        let generation = app.tabs.generation;
        let closed = app.tabs.closed.clone();
        let disk: Vec<_> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
        run_left(&mut app);
        assert_eq!(snapshot(&app), before, "{reason}");
        assert_eq!(app.tabs.generation, generation, "{reason}");
        assert_eq!(app.tabs.closed, closed, "{reason}");
        assert_eq!(
            app.notification.as_deref(),
            Some(format!("Close Tabs to Left refused: tab 2 {reason}").as_str())
        );
        assert_eq!(
            paths
                .iter()
                .map(|p| std::fs::read(p).unwrap())
                .collect::<Vec<_>>(),
            disk
        );
    }
    real_conflict_left_control();

    let (mut app, _dir, _) = fixture(5, 2);
    parked_mut(&mut app, 0).editor_state.pending_save = true;
    parked_mut(&mut app, 1).save_as_destination = Some(String::new());
    let before = snapshot(&app);
    run_left(&mut app);
    assert_eq!(snapshot(&app), before);
    assert_eq!(
        app.notification.as_deref(),
        Some("Close Tabs to Left refused: tab 1 saving")
    );

    in_flight_save_left_control();
}

fn catalogue_and_owner_controls() {
    let (mut single, _dir, _) = fixture(1, 0);
    single.handle_key("ctrl+p");
    single.command_palette.set_query("file: close tabs to left");
    let rows = single.command_palette.filtered_commands();
    let row = rows.iter().find(|r| r.id == "file.close_tabs_to_left");
    assert!(
        row.is_some(),
        "file.close_tabs_to_left must be listed in the palette catalogue"
    );
    let row = row.unwrap();
    assert!(!row.is_enabled);
    assert_eq!(
        row.disabled_reason.as_deref(),
        Some("Requires two or more open tabs")
    );
    assert_eq!(row.title, "File: Close Tabs to Left");
    assert_eq!(
        row.category,
        editxr_core::command_palette::CommandCategory::File
    );
    assert_eq!(row.keybinding, None);
    assert_eq!(row.required_capability, None);

    let single_before = snapshot(&single);
    let single_gen = single.tabs.generation;
    let single_closed = single.tabs.closed.clone();
    single.handle_key("enter");
    assert_eq!(snapshot(&single), single_before);
    assert_eq!(single.tabs.generation, single_gen);
    assert_eq!(single.tabs.closed, single_closed);

    let mut conflict = CommandPalette::new();
    conflict.open(PaletteContext {
        in_conflict_modal: true,
        tab_count: 3,
        ..PaletteContext::default()
    });
    conflict.set_query("file: close tabs to left");
    assert!(conflict.filtered_commands().is_empty());

    let mut standard = CommandPalette::new();
    standard.open(PaletteContext {
        tab_count: 3,
        ..PaletteContext::default()
    });
    let ids: Vec<_> = standard
        .filtered_commands()
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert!(ids.len() <= editxr_core::command_palette::MAX_STANDARD_CATALOG_ROWS);
    let prefix = [
        "file.save",
        "file.save_as",
        "file.open",
        "file.switch_tab",
        "file.move_tab_left",
        "file.move_tab_right",
        "file.close_other_tabs",
        "file.quit",
    ];
    assert_eq!(&ids[..prefix.len()], &prefix[..]);
    let right_pos = ids
        .iter()
        .position(|id| *id == "file.close_tabs_to_right")
        .expect("file.close_tabs_to_right retained");
    let left_pos = ids
        .iter()
        .position(|id| *id == "file.close_tabs_to_left")
        .expect("file.close_tabs_to_left appended");
    assert!(left_pos > right_pos);

    let (mut blocked, _blocked_dir, _) = fixture(3, 2);
    blocked.handle_key("ctrl+p");
    blocked
        .command_palette
        .set_query("file: close tabs to left");
    blocked.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let unchanged = snapshot(&blocked);
    blocked.handle_command_palette_key("enter");
    assert_eq!(
        snapshot(&blocked),
        unchanged,
        "execution rechecks exit ownership"
    );
    assert_eq!(
        blocked.notification.as_deref(),
        Some("Close Tabs to Left refused: input is owned")
    );
}

fn teardown_picker_and_right_parity_controls() {
    let setup = || {
        let (mut app, dir, paths) = fixture(4, 2);
        for i in 0..4 {
            goto(&mut app, i);
            let _ = app.projection_mut();
        }
        goto(&mut app, 2);
        (app, dir, paths)
    };
    let (mut reference, _ref_dir, _) = setup();
    goto(&mut reference, 1);
    reference.handle_key("ctrl+w");
    goto(&mut reference, 0);
    reference.handle_key("ctrl+w");
    let (mut actual, _actual_dir, _) = setup();
    run_left(&mut actual);
    assert_eq!(
        actual
            .runtime_budget
            .used(editxr_core::runtime_budget::BudgetPool::ProjectionCache),
        reference
            .runtime_budget
            .used(editxr_core::runtime_budget::BudgetPool::ProjectionCache)
    );

    let (mut with_picker, _picker_dir, _) = fixture(4, 2);
    with_picker.open_tab_switcher();
    assert!(with_picker.tabs.switcher.is_some());
    with_picker.command_palette.open(PaletteContext {
        tab_count: 4,
        ..PaletteContext::default()
    });
    with_picker
        .command_palette
        .set_query("file: close tabs to left");
    with_picker.handle_command_palette_key("enter");
    assert!(
        with_picker.tabs.switcher.is_none(),
        "successful close dismisses a captured picker"
    );
    assert_eq!(with_picker.tabs.parked.len(), 1);
    assert_eq!(with_picker.tabs.active, 0);

    let (mut left_app, _ldir, _) = fixture(5, 2);
    left_app.open_tab_switcher();
    let captured_left = left_app.tabs.switcher.take().unwrap();
    let before_left = snapshot(&left_app);
    let left_gen = left_app.tabs.generation;
    run_left(&mut left_app);
    assert_eq!(snapshot(&left_app), before_left[2..]);
    assert_eq!(left_app.tabs.active, 0);
    assert_eq!(left_app.tabs.generation, left_gen + 1);
    let snap_left = snapshot(&left_app);
    left_app.tabs.switcher = Some(captured_left);
    left_app.handle_key("enter");
    assert!(left_app.tabs.switcher.is_none());
    assert_eq!(snapshot(&left_app), snap_left);
    assert_eq!(left_app.tabs.active, 0);

    let (mut right_app, _rdir, _) = fixture(5, 2);
    right_app.open_tab_switcher();
    let captured_right = right_app.tabs.switcher.take().unwrap();
    let before_right = snapshot(&right_app);
    let right_gen = right_app.tabs.generation;
    run_right(&mut right_app);
    assert_eq!(snapshot(&right_app), before_right[..3]);
    assert_eq!(right_app.tabs.active, 2);
    assert_eq!(right_app.tabs.generation, right_gen + 1);
    assert_eq!(
        right_app.notification.as_deref(),
        Some("Closed 2 tabs to the right")
    );
    let snap_right = snapshot(&right_app);
    right_app.tabs.switcher = Some(captured_right);
    right_app.handle_key("enter");
    assert!(right_app.tabs.switcher.is_none());
    assert_eq!(snapshot(&right_app), snap_right);
    assert_eq!(right_app.tabs.active, 2);
}

// traceability: untraced - CTL-03/04 post-v1 #659, catalogue controls, teardown parity, stale picker and retained right-action parity (EX-659).
// mutant: omit the generation bump on close_tabs_to_left so a captured picker stays valid.
#[test]
fn r1181_ctl_03_right_action_and_catalogue_controls() {
    catalogue_and_owner_controls();
    teardown_picker_and_right_parity_controls();
}
