//! R1182-659-NUT-01..04: `File: New Tab` creates an independently editable untitled tab at the model end.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use editxr_core::command_palette::{CommandCategory, CommandPalette, PaletteContext};
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{BufferRevision, History};

use crate::testutil::ScratchDir;

use super::super::tests::{create_test_app, settle_saves};
use super::super::{loop_step, DirtyExit, EditorApp, ExitPhase, OpenOptions, Screen, Session};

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
        std::fs::canonicalize(path).unwrap()
    );
}

fn run_palette(app: &mut EditorApp, query: &str) {
    app.handle_key("ctrl+p");
    assert!(
        app.command_palette.is_open(),
        "ordinary palette must own input"
    );
    app.command_palette.set_query(query);
    app.handle_key("enter");
}

fn goto(app: &mut EditorApp, index: usize) {
    while app.tabs.active != index {
        app.handle_key(if app.tabs.active < index {
            "ctrl+page-down"
        } else {
            "ctrl+page-up"
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TabSnapshot {
    key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    session_path: Option<PathBuf>,
    resolved_path: Option<PathBuf>,
    workspace_id: Option<String>,
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    disk_revision: Option<BufferRevision>,
    clean: bool,
    history: History,
    caret: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    selection: Option<(usize, usize)>,
    scroll: usize,
    readonly: (bool, bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AppSnapshot {
    active: usize,
    generation: u64,
    lifetimes: String,
    closed: Vec<PathBuf>,
    clipboard: Option<String>,
    tabs: Vec<TabSnapshot>,
}

fn capture_app(app: &EditorApp) -> AppSnapshot {
    let tabs = (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            let st = &tab.editor_state;
            TabSnapshot {
                key: st.document_key,
                path_key: st.path_key.clone(),
                session_path: tab.session.path_opt().map(Path::to_path_buf),
                resolved_path: tab.session.resolved_path_opt().map(Path::to_path_buf),
                workspace_id: st.workspace_id().map(str::to_owned),
                bytes: st.document.rope().to_bytes(),
                revision: st.document.revision(),
                saved_revision: st.document.saved_revision(),
                disk_revision: st.disk_revision,
                clean: st.document.is_clean(),
                history: st.document.history().clone(),
                caret: (tab.cursor_row, tab.cursor_col),
                anchor: (tab.selection_anchor_row, tab.selection_anchor_col),
                selection: tab.selection_range(),
                scroll: tab.scroll_offset,
                readonly: (tab.readonly, st.is_read_only()),
            }
        })
        .collect();
    AppSnapshot {
        active: app.tabs.active,
        generation: app.tabs.generation,
        lifetimes: format!("{:?}", app.tabs.lifetimes),
        closed: app.tabs.closed.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        tabs,
    }
}

fn setup_two_tab_app() -> (EditorApp, ScratchDir, PathBuf, PathBuf) {
    let (mut app, dir) = create_test_app("Alpha\nLine2\n");
    let first_path = app.session.resolved_path().to_path_buf();
    let second_path = std::fs::canonicalize(dir.write("second.md", b"Beta\nRow2\n")).unwrap();
    open_from_palette(&mut app, &second_path);
    app.handle_key("q");
    app.cursor_row = 1;
    app.cursor_col = 2;
    goto(&mut app, 0);
    assert_eq!(app.tabs.active, 0);
    app.handle_key("x");
    app.handle_key("y");
    app.handle_key("z");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard.set_internal_buffer("shared-clip");
    app.config.set_keybinding("ctrl+k", "file.save").unwrap();
    app.link_trust = editxr_core::WorkspaceTrust::Trusted;
    app.open_lsp = Some((Vec::new(), vec!["lsp Launch Refusal".to_owned()]));
    (app, dir, first_path, second_path)
}

fn assert_fresh_untitled_state(app: &EditorApp) {
    assert_eq!(app.session.path_opt(), None);
    assert_eq!(app.session.resolved_path_opt(), None);
    assert!(app.session.identity_opt().is_none());
    assert_eq!(app.editor_state.path_key, None);
    assert_eq!(app.editor_state.disk_identity, None);
    assert_eq!(app.editor_state.disk_revision, None);
    assert!(!app.editor_state.path_verified);
    assert_eq!(app.editor_state.workspace_id(), None);
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"");
    assert!(app.editor_state.document.is_clean());
    assert!(!app.editor_state.document.history().can_undo());
    assert!(!app.editor_state.document.history().can_redo());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (None, None)
    );
    assert_eq!(
        app.config
            .active()
            .keybindings
            .get("ctrl+k")
            .map(String::as_str),
        Some("file.save")
    );
    assert_eq!(app.link_trust, editxr_core::WorkspaceTrust::Trusted);
    assert_eq!(app.clipboard.internal_buffer(), Some("shared-clip"));
    assert_eq!(app.lsp_client.last_status(), Some("lsp Launch Refusal"));
}

fn assert_untitled_undo_and_lifetimes(
    app: &mut EditorApp,
    dir: &ScratchDir,
    before: &AppSnapshot,
    k0: DocumentKey,
    k1: DocumentKey,
    k2: DocumentKey,
) {
    assert_eq!(k2.editor_instance_id, k0.editor_instance_id);
    assert_eq!(k1.editor_instance_id, k0.editor_instance_id);
    assert!(
        k0.open_generation < k1.open_generation && k1.open_generation < k2.open_generation,
        "generations must strictly advance across file and untitled opens: {k0:?}, {k1:?}, {k2:?}"
    );
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"");
    assert_eq!(&capture_app(app).tabs[..2], &before.tabs[..]);
    app.handle_key("U");
    app.handle_key("V");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"UV");
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"U");
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"");
    app.handle_key("ctrl+y");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"U");
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"");
    assert_eq!(&capture_app(app).tabs[..2], &before.tabs[..]);

    run_palette(app, "File: New Tab");
    assert_eq!(app.tabs.active, 3);
    let k3 = app.editor_state.document_key.expect("untitled 2 key");
    assert_eq!(k3.editor_instance_id, k0.editor_instance_id);
    assert!(k3.open_generation > k2.open_generation);
    let third_path = std::fs::canonicalize(dir.write("third.md", b"Gamma\n")).unwrap();
    open_from_palette(app, &third_path);
    let k4 = app.editor_state.document_key.expect("third file key");
    assert_eq!(k4.editor_instance_id, k0.editor_instance_id);
    assert!(k4.open_generation > k3.open_generation);
    goto(app, 3);
    assert_eq!(app.session.path_opt(), None);
    app.handle_key("ctrl+w");
    assert!(
        app.tabs.closed.is_empty(),
        "closing a pathless untitled tab must not record a closed path"
    );
}

fn assert_new_tab_catalogue_contract() {
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext::default());
    let all = palette.filtered_commands();
    // Later slices append after the row, so its position is found, not pinned to the tail.
    let at = all
        .iter()
        .position(|c| c.id == "file.new_tab")
        .expect("file.new_tab present");
    assert_eq!(
        all[at - 1].id,
        "file.clear_closed_tab_history",
        "historical catalogue prefix order must be preserved"
    );
    let row = &all[at];
    assert_eq!(row.title, "File: New Tab");
    assert_eq!(row.category, CommandCategory::File);
    assert_eq!(row.keybinding, None);
    assert_eq!(row.required_capability, None);
    assert!(row.is_enabled);
    assert_eq!(row.disabled_reason, None);

    let mut conflict = CommandPalette::new();
    conflict.open(PaletteContext {
        in_conflict_modal: true,
        ..PaletteContext::default()
    });
    conflict.set_query("File: New Tab");
    assert!(conflict.filtered_commands().is_empty());
}

// mutant: M1 create a new OpenSequence for each untitled tab; M3 clone/reuse the active document
// and history instead of empty state; M4 call file-backed Session::open with a placeholder path.
// traceability: untraced - R1182-659-NUT-01/02 (#659) real palette untitled tab, shared lifetimes and independent Undo (EX-659).
#[test]
fn r1182_nut_01_real_palette_and_independent_undo() {
    let (mut app, dir, first_path, second_path) = setup_two_tab_app();
    let disk_before = (
        std::fs::read(&first_path).unwrap(),
        std::fs::read(&second_path).unwrap(),
    );
    app.handle_key("ctrl+n");
    assert_eq!(app.tabs.parked.len(), 1, "Ctrl+N must not open a new tab");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let before = capture_app(&app);

    run_palette(&mut app, "File: New Tab");
    assert_eq!(
        app.tabs.parked.len(),
        2,
        "File: New Tab must add exactly one tab"
    );
    assert_eq!(
        app.tabs.active, 2,
        "the new untitled tab must be appended and activated at the model end"
    );
    assert_eq!(app.tabs.generation, before.generation + 1);
    assert_eq!(
        app.notification.as_deref(),
        Some("Tab 3/3; Ctrl+PageUp/PageDown switch, Ctrl+W close")
    );
    let after_create = capture_app(&app);
    assert_eq!(&after_create.tabs[..2], &before.tabs[..]);
    assert_eq!(
        (
            std::fs::read(&first_path).unwrap(),
            std::fs::read(&second_path).unwrap()
        ),
        disk_before
    );
    assert_fresh_untitled_state(&app);
    let k0 = after_create.tabs[0].key.expect("tab 0 key");
    let k1 = after_create.tabs[1].key.expect("tab 1 key");
    let k2 = app.editor_state.document_key.expect("untitled 1 key");
    assert_untitled_undo_and_lifetimes(&mut app, &dir, &before, k0, k1, k2);

    goto(&mut app, 0);
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"xyAlpha\nLine2\n"
    );
    app.handle_key("ctrl+y");
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"xyzAlpha\nLine2\n"
    );
    app.handle_key("ctrl+z");
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"xyAlpha\nLine2\n"
    );
    assert_new_tab_catalogue_contract();
}

fn assert_exhaustion_owner_and_readonly_guards(dir: &ScratchDir) {
    let (mut exhausted, edir) = create_test_app("Origin\n");
    let epath = exhausted.session.resolved_path().to_path_buf();
    let hist = edir.write("hist.md", b"Hist\n");
    open_from_palette(&mut exhausted, &hist);
    exhausted.handle_key("ctrl+w");
    exhausted.handle_key("m");
    exhausted.tabs.lifetimes.exhaust_for_test();
    let ex_before = capture_app(&exhausted);
    let ex_disk = std::fs::read(&epath).unwrap();
    run_palette(&mut exhausted, "File: New Tab");
    assert_eq!(
        exhausted.notification.as_deref(),
        Some("Open refused: document identity space is exhausted")
    );
    assert_eq!(capture_app(&exhausted), ex_before);
    assert_eq!(std::fs::read(&epath).unwrap(), ex_disk);

    let (mut owned, _odir) = create_test_app("Owned\n");
    owned.handle_key("x");
    for kind in ["open_prompt", "save_as", "dirty_exit", "switcher"] {
        if kind == "switcher" && owned.tabs.parked.is_empty() {
            run_palette(&mut owned, "File: New Tab");
            goto(&mut owned, 0);
        }
        owned.command_palette.open(PaletteContext::default());
        owned.command_palette.set_query("File: New Tab");
        match kind {
            "open_prompt" => owned.tabs.open_prompt = Some("pending.md".into()),
            "save_as" => owned.save_as_destination = Some("dest.md".into()),
            "dirty_exit" => owned.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt),
            "switcher" => owned.open_tab_switcher(),
            _ => unreachable!(),
        }
        let modal_before = capture_app(&owned);
        owned.handle_command_palette_key("enter");
        assert_eq!(
            capture_app(&owned),
            modal_before,
            "higher input owner {kind} must prevent File: New Tab"
        );
        owned.tabs.open_prompt = None;
        owned.save_as_destination = None;
        owned.exit_phase = ExitPhase::Editing;
        owned.tabs.switcher = None;
    }

    let ro_path = dir.write("readonly.md", b"ReadOnly\n");
    let (ro_session, ro_doc) = Session::open(&ro_path).unwrap();
    let ro_opts = OpenOptions {
        path: std::fs::canonicalize(&ro_path).unwrap(),
        readonly: true,
        line: None,
        workspace_root: None,
    };
    let mut ro_app = EditorApp::new(ro_session, &ro_doc, &ro_opts);
    run_palette(&mut ro_app, "File: New Tab");
    assert_eq!((ro_app.tabs.parked.len(), ro_app.tabs.active), (1, 1));
    assert!(ro_app.readonly && ro_app.editor_state.is_read_only());
    ro_app.handle_key("a");
    assert_eq!(ro_app.editor_state.document.rope().to_bytes(), b"");
    ro_app.handle_key("ctrl+shift+s");
    assert!(ro_app.save_as_destination.is_none());
}

// mutant: M2 skip the MAX_TABS guard in EditorApp::new_untitled_tab.
// traceability: untraced - R1182-659-NUT-02/03 (#659) 8-tab cap, exhausted sequence, readonly and modal owner guards (EX-659).
#[test]
fn r1182_nut_02_capacity_identity_and_owner_refusal() {
    let (mut app, dir) = create_test_app("Tab0\n");
    let mut paths = vec![app.session.resolved_path().to_path_buf()];
    let closed_seed = dir.write("closed_seed.md", b"Closed\n");
    open_from_palette(&mut app, &closed_seed);
    app.handle_key("ctrl+w");
    assert_eq!(app.tabs.closed.len(), 1);

    for i in 1..=5 {
        let p = dir.write(&format!("f{i}.md"), format!("File{i}\n").as_bytes());
        open_from_palette(&mut app, &p);
        paths.push(std::fs::canonicalize(&p).unwrap());
    }
    run_palette(&mut app, "File: New Tab");
    assert_eq!(app.tabs.parked.len(), 6, "7 tabs open before boundary");

    run_palette(&mut app, "File: New Tab");
    assert_eq!(
        app.tabs.parked.len(),
        7,
        "7->8 boundary must admit the eighth tab"
    );
    assert_eq!(app.tabs.active, 7);

    goto(&mut app, 2);
    app.handle_key("d");
    let cap_before = capture_app(&app);
    let disk_before: Vec<_> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();

    run_palette(&mut app, "File: New Tab");

    assert_eq!(
        app.notification.as_deref(),
        Some("Open refused: 8 tabs are already open")
    );
    assert_eq!(
        capture_app(&app),
        cap_before,
        "at MAX_TABS neither tab membership nor OpenSequence lifetimes may advance"
    );
    let disk_after: Vec<_> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert_eq!(disk_after, disk_before);

    assert_exhaustion_owner_and_readonly_guards(&dir);
}

fn assert_dirty_close_and_first_save_as(
    app: &mut EditorApp,
    dir: &ScratchDir,
    first_path: &Path,
    t0_key: DocumentKey,
    u1_key: DocumentKey,
) {
    goto(app, 0);
    assert_eq!(app.editor_state.document_key, Some(t0_key));
    app.handle_key("!");
    let t0_dirty_snap = capture_app(app).tabs[0].clone();
    goto(app, 1);
    assert_eq!(app.editor_state.document_key, Some(u1_key));

    app.handle_key("ctrl+w");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.handle_key("c");
    assert_eq!(app.exit_phase, ExitPhase::Editing);
    assert_eq!((app.tabs.parked.len(), app.tabs.active), (1, 1));
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"N");
    assert!(!app.editor_state.document.is_clean());
    assert!(app.tabs.closed.is_empty());

    let dest = dir.path().join("untitled_saved.md");
    let u1_rev_before_save = app.editor_state.document.revision();
    run_palette(app, "File: Save As");
    assert!(app.save_as_destination.is_some());
    for ch in dest.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    settle_saves(app);

    let canonical_dest = std::fs::canonicalize(&dest).unwrap();
    assert_eq!(std::fs::read(&canonical_dest).unwrap(), b"N");
    assert_eq!(app.editor_state.document_key, Some(u1_key));
    assert!(app.editor_state.document.is_clean());
    assert_eq!(app.editor_state.disk_revision, Some(u1_rev_before_save));
    assert_eq!(
        std::fs::canonicalize(app.session.resolved_path()).unwrap(),
        canonical_dest
    );
    assert!(app.editor_state.workspace_id().is_some());
    assert_eq!(capture_app(app).tabs[0], t0_dirty_snap);
    assert_eq!(std::fs::read(first_path).unwrap(), b"xAlpha\n");

    goto(app, 0);
    assert_eq!(app.editor_state.document_key, Some(t0_key));
    assert_eq!(app.session.resolved_path(), first_path);
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"x!Alpha\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    goto(app, 1);
    assert_eq!(app.editor_state.document_key, Some(u1_key));
    assert_eq!(
        std::fs::canonicalize(app.session.resolved_path()).unwrap(),
        canonical_dest
    );
}

// mutant: M5 apply the parked file completion to the new active driver instead of the originating parked tab.
// traceability: untraced - R1182-659-NUT-04 (#659) dirty-close cancel, first Save As and delayed parked save completion (EX-659).
#[test]
fn r1182_nut_03_dirty_close_save_as_and_delayed_origin() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let first_path = app.session.resolved_path().to_path_buf();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (written_tx, written_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    app.save_worker = crate::save_worker::SaveWorker::spawn_with(
        24,
        Box::new(move |path, expected, snapshot| {
            started_tx.send(()).unwrap();
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
            let res = crate::effect_executor::write_snapshot(path, expected, snapshot);
            let _ = written_tx.send(());
            res
        }),
    );

    app.handle_key("x");
    let t0_key = app.editor_state.document_key.expect("tab 0 key");
    let t0_saved_snap_rev = app.editor_state.document.revision();
    app.handle_key("ctrl+s");
    started_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("originating save started");

    run_palette(&mut app, "File: New Tab");
    let created_untitled = app.tabs.parked.len() == 1 && app.tabs.active == 1;
    if !created_untitled {
        let _ = release_tx.send(());
        assert!(created_untitled, "File: New Tab must create untitled tab");
    }
    let u1_key = app.editor_state.document_key.expect("untitled key");
    assert_eq!(u1_key.editor_instance_id, t0_key.editor_instance_id);
    assert!(u1_key.open_generation > t0_key.open_generation);

    app.handle_key("N");
    app.handle_key("M");
    app.handle_key("ctrl+z");
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"N");
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(
        app.tabs.parked[0].editor_state.document.rope().to_bytes(),
        b"xAlpha\n"
    );

    release_tx.send(()).unwrap();
    written_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("originating save finished disk write");
    let mut screen = Screen::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.tabs.parked[0].editor_state.document.is_clean() && Instant::now() < deadline {
        loop_step(
            &mut app,
            &mut screen,
            (80, 24),
            &mut |_| Ok(()),
            &mut |_| Ok(None),
        )
        .unwrap();
    }
    assert!(app.tabs.parked[0].editor_state.document.is_clean());
    assert_eq!(
        app.tabs.parked[0].editor_state.disk_revision,
        Some(t0_saved_snap_rev)
    );
    assert_eq!(app.tabs.parked[0].editor_state.document_key, Some(t0_key));
    assert_eq!(std::fs::read(&first_path).unwrap(), b"xAlpha\n");
    assert_eq!(app.editor_state.document_key, Some(u1_key));
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(app.session.path_opt(), None);
    assert_eq!(app.editor_state.path_key, None);
    assert_eq!(app.editor_state.disk_revision, None);

    assert_dirty_close_and_first_save_as(&mut app, &dir, &first_path, t0_key, u1_key);
}
