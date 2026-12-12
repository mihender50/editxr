//! R1180 (#659), post-v1 close-right command through the real palette.
use super::super::tests::create_test_app;
use super::super::*;
use std::path::{Path, PathBuf};

fn run(app: &mut EditorApp) {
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

// traceability: untraced - CTR-01/03/04 post-v1 #659, right range and a dirty noncandidate (EX-659).
// mutant: close all parked drivers instead of only the right range.
#[test]
fn r1180_ctr_01_right_range_and_non_candidate_dirty() {
    let (mut app, dir, paths) = fixture(5, 0);
    let historical = dir.write("historical.md", b"History\n");
    open(&mut app, &historical);
    app.handle_key("ctrl+w");
    goto(&mut app, 0);
    assert_eq!(
        app.tabs.closed,
        vec![std::fs::canonicalize(&historical).unwrap()]
    );
    app.handle_key("x");
    goto(&mut app, 2);
    app.handle_key("y");
    let before = snapshot(&app);
    let disk: Vec<_> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let closed = app.tabs.closed.clone();
    let generation = app.tabs.generation;
    run(&mut app);
    assert_eq!(
        snapshot(&app),
        before[..3],
        "retain precisely the left and active documents"
    );
    assert_eq!(app.tabs.active, 2);
    assert_eq!(app.tabs.generation, generation + 1);
    assert_eq!(app.tabs.closed, closed);
    assert_eq!(
        app.notification.as_deref(),
        Some("Closed 2 tabs to the right")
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
    run(&mut app);
    assert_eq!(snapshot(&app), unchanged);
    assert_eq!(app.tabs.generation, generation);
    assert_eq!(app.notification.as_deref(), Some("No tabs to the right"));
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"Doc2\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"yDoc2\n");
    goto(&mut app, 0);
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"Alpha\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"xAlpha\n");

    let (mut busy_left, _dir, _) = fixture(4, 1);
    parked_mut(&mut busy_left, 0).editor_state.pending_save = true;
    run(&mut busy_left);
    assert_eq!(busy_left.tabs.parked.len(), 1);
    assert!(parked_mut(&mut busy_left, 0).editor_state.pending_save);
    assert_eq!(
        busy_left.notification.as_deref(),
        Some("Closed 2 tabs to the right")
    );

    for (count, active) in [(2, 0), (8, 0), (8, 6)] {
        let (mut edge, _dir, _) = fixture(count, active);
        let before = snapshot(&edge);
        run(&mut edge);
        assert_eq!(snapshot(&edge), before[..=active]);
        let removed = count - active - 1;
        assert_eq!(
            edge.notification.as_deref(),
            Some(
                format!(
                    "Closed {removed} tab{} to the right",
                    if removed == 1 { "" } else { "s" }
                )
                .as_str()
            )
        );
    }
}

fn real_conflict_control() {
    // A real external change on a dirty candidate produces the existing conflict
    // modal; close_blocker reports unsaved first and preserves that modal and disk.
    let (mut conflicted, _dir, paths) = fixture(4, 1);
    let target = parked_mut(&mut conflicted, 3);
    target.handle_key("x");
    target.file_watcher = Some(editxr_fs::PollingWatcher::new(std::time::Duration::ZERO));
    target.file_watcher.as_mut().unwrap().track(&paths[3]);
    target.file_watcher_path = Some(paths[3].clone());
    std::fs::write(&paths[3], b"External version with a different size\n").unwrap();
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
    run(&mut conflicted);
    assert_eq!(snapshot(&conflicted), conflict_before);
    assert!(parked_mut(&mut conflicted, 3)
        .editor_state
        .conflict_modal
        .is_some());
    assert_eq!(
        conflicted.notification.as_deref(),
        Some("Close Tabs to Right refused: tab 4 unsaved")
    );
    assert_eq!(
        std::fs::read(&paths[3]).unwrap(),
        b"External version with a different size\n"
    );
}

fn in_flight_save_control() {
    // Keep a real save in flight on a right candidate until after the attempted close.
    let (mut app, _dir, paths) = fixture(4, 3);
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
    goto(&mut app, 1);
    let before = snapshot(&app);
    run(&mut app);
    let after = snapshot(&app);
    let notice = app.notification.clone();
    release_tx.send(()).unwrap();
    assert_eq!(after, before);
    assert_eq!(
        notice.as_deref(),
        Some("Close Tabs to Right refused: tab 4 saving")
    );
    let mut screen = Screen::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !app.tab_at(3).unwrap().editor_state.document.is_clean() {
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
    assert_eq!(std::fs::read(&paths[3]).unwrap(), b"xDoc3\n");
}

// traceability: untraced - CTR-02/03 post-v1 #659, preflight all candidate blockers before removal (EX-659).
// mutant: remove a clean candidate before looking at the later blocked candidate.
// mutant: ignore save_flight when classifying a candidate with a save in flight.
#[test]
fn r1180_ctr_02_atomic_each_blocker() {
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
        let (mut app, _dir, paths) = fixture(5, 1);
        poke(parked_mut(&mut app, 4));
        let before = snapshot(&app);
        let generation = app.tabs.generation;
        let closed = app.tabs.closed.clone();
        let disk: Vec<_> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
        run(&mut app);
        assert_eq!(snapshot(&app), before, "{reason}");
        assert_eq!(app.tabs.generation, generation, "{reason}");
        assert_eq!(app.tabs.closed, closed, "{reason}");
        assert_eq!(
            app.notification.as_deref(),
            Some(format!("Close Tabs to Right refused: tab 5 {reason}").as_str())
        );
        assert_eq!(
            paths
                .iter()
                .map(|p| std::fs::read(p).unwrap())
                .collect::<Vec<_>>(),
            disk
        );
    }
    real_conflict_control();

    let (mut app, _dir, _) = fixture(5, 1);
    parked_mut(&mut app, 3).editor_state.pending_save = true;
    parked_mut(&mut app, 4).save_as_destination = Some(String::new());
    run(&mut app);
    assert_eq!(
        app.notification.as_deref(),
        Some("Close Tabs to Right refused: tab 4 saving")
    );

    in_flight_save_control();
}

fn catalogue_and_owner_control() {
    let (mut single, _dir, _) = fixture(1, 0);
    single.handle_key("ctrl+p");
    single
        .command_palette
        .set_query("file: close tabs to right");
    let rows = single.command_palette.filtered_commands();
    let row = rows
        .iter()
        .find(|r| r.id == "file.close_tabs_to_right")
        .expect("row exists");
    assert!(!row.is_enabled);
    assert_eq!(row.title, "File: Close Tabs to Right");
    assert_eq!(
        row.category,
        editxr_core::command_palette::CommandCategory::File
    );
    assert_eq!(row.keybinding, None);
    assert_eq!(row.required_capability, None);
    let mut conflict = CommandPalette::new();
    conflict.open(PaletteContext {
        in_conflict_modal: true,
        ..PaletteContext::default()
    });
    conflict.set_query("file: close tabs to right");
    assert!(conflict.filtered_commands().is_empty());
    let (mut blocked, _blocked_dir, _) = fixture(3, 0);
    blocked.handle_key("ctrl+p");
    blocked
        .command_palette
        .set_query("file: close tabs to right");
    blocked.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let unchanged = snapshot(&blocked);
    blocked.handle_command_palette_key("enter");
    assert_eq!(
        snapshot(&blocked),
        unchanged,
        "execution rechecks exit ownership"
    );
}

// traceability: untraced - CTR-04 post-v1 #659, a captured picker cannot act on the new generation (EX-659).
// mutant: omit the successful generation bump.
#[test]
fn r1180_ctr_03_teardown_and_picker() {
    catalogue_and_owner_control();

    // Compare the retained budget after closing the right pair with the established
    // single-clean-close path, with equal per-driver projection charges.
    let setup = || {
        let (mut app, dir, paths) = fixture(4, 1);
        for i in 0..4 {
            goto(&mut app, i);
            let _ = app.projection_mut();
        }
        goto(&mut app, 1);
        (app, dir, paths)
    };
    let (mut reference, _ref_dir, _) = setup();
    goto(&mut reference, 3);
    reference.handle_key("ctrl+w");
    goto(&mut reference, 2);
    reference.handle_key("ctrl+w");
    let (mut actual, _actual_dir, _) = setup();
    run(&mut actual);
    assert_eq!(
        actual
            .runtime_budget
            .used(editxr_core::runtime_budget::BudgetPool::ProjectionCache),
        reference
            .runtime_budget
            .used(editxr_core::runtime_budget::BudgetPool::ProjectionCache)
    );

    let (mut with_picker, _picker_dir, _) = fixture(4, 1);
    with_picker.open_tab_switcher();
    assert!(with_picker.tabs.switcher.is_some());
    with_picker.command_palette.open(PaletteContext {
        tab_count: 4,
        ..PaletteContext::default()
    });
    with_picker
        .command_palette
        .set_query("file: close tabs to right");
    with_picker.handle_command_palette_key("enter");
    assert!(
        with_picker.tabs.switcher.is_none(),
        "successful close dismisses a captured picker"
    );
    assert_eq!(with_picker.tabs.parked.len(), 1);

    let (mut app, _dir, _paths) = fixture(4, 1);
    app.open_tab_switcher();
    let captured = app.tabs.switcher.take().unwrap();
    let before = app.tabs.generation;
    run(&mut app);
    assert_eq!(app.tabs.parked.len(), 1);
    assert_eq!(app.tabs.generation, before + 1);
    assert!(app.tabs.switcher.is_none());
    let snap = snapshot(&app);
    app.tabs.switcher = Some(captured);
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(snapshot(&app), snap);
    assert_eq!(app.tabs.active, 1);
}
