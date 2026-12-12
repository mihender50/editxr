//! R1066-408: F-016 worktree failure-class witnesses on real linked worktrees (`git worktree add`).
use super::tests::settle_saves;
use super::*;
use crate::cli::OpenOptions;
use crate::session::Session;
use crate::testutil::ScratchDir;
use std::path::{Path, PathBuf};

const REL: &str = "docs/a.md";

fn git(root: &Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|key| key.starts_with("GIT_")) {
            command.env_remove(key);
        }
    }
    let output = command
        .args([
            "-c",
            "user.name=Worktree fixture",
            "-c",
            "user.email=worktree@example.invalid",
            "-C",
        ])
        .arg(root)
        .args(args)
        .output()
        .expect("fixture git");
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// A primary checkout `primary` with docs/a.md committed, plus one linked worktree per name.
fn fixture(dir: &ScratchDir, linked: &[&str]) -> PathBuf {
    let primary = dir.path().join("primary");
    std::fs::create_dir_all(primary.join("docs")).unwrap();
    git(&primary, &["init", "-q", "--template=", "-b", "main"]);
    std::fs::write(primary.join(REL), b"shared base\n").unwrap();
    git(&primary, &["add", "--", REL]);
    let tree = git(&primary, &["write-tree"]);
    let commit = git(&primary, &["commit-tree", &tree, "-m", "fixture"]);
    git(&primary, &["update-ref", "refs/heads/main", &commit]);
    for name in linked {
        let path = dir.path().join(name);
        git(
            &primary,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
    }
    primary
}

fn open(root: &Path) -> EditorApp {
    let path = root.join(REL);
    let (session, document) = Session::open(&path).unwrap();
    EditorApp::new(
        session,
        &document,
        &OpenOptions {
            path,
            readonly: false,
            line: None,
            workspace_root: None,
        },
    )
}

/// Runs the coalesced reader to completion and returns the displayed context.
fn read(app: &mut EditorApp) -> String {
    app.drain_git_refresh(Instant::now() + Duration::from_secs(2));
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.git_refresh.has_pending() {
        app.drain_git_refresh(Instant::now());
        assert!(Instant::now() < deadline, "status reader did not finish");
        std::thread::yield_now();
    }
    app.git_status.clone().expect("repository context")
}

fn assert_only(context: &str, own: &[&str], foreign: &[&str]) {
    for want in own {
        assert!(context.contains(want), "{want} missing from {context}");
    }
    for other in foreign {
        assert!(!context.contains(other), "{other} leaked into {context}");
    }
}

// traceability: untraced - R1066-408-F016-01 (F-016 failure-class witness; the manifest scenario names stay mapped to the core tests).
// mutant: drop the worktree identity from the status row, or run the index query from the primary checkout.
#[test]
fn r1066_408_f016_01_same_path_two_worktrees_keep_their_own_state() {
    let dir = ScratchDir::new("r1066-408-f016-01");
    let primary = fixture(&dir, &["wt-a", "wt-b"]);
    std::fs::write(dir.path().join("wt-b").join(REL), b"edited in b\n").unwrap();

    let mut a = open(&dir.path().join("wt-a"));
    let mut b = open(&dir.path().join("wt-b"));
    let mut p = open(&primary);
    let (a_row, b_row, p_row) = (read(&mut a), read(&mut b), read(&mut p));

    assert_only(
        &a_row,
        &["wt-a", "[wt:linked:wt-a]", "[file:clean]"],
        &["wt-b", "unstaged", "primary"],
    );
    assert_only(
        &b_row,
        &["wt-b", "[wt:linked:wt-b]", "[file:unstaged]"],
        &["wt-a", "[file:clean]", "primary"],
    );
    assert_only(
        &p_row,
        &["main", "[wt:primary:primary]", "[file:clean]"],
        &["wt-a", "wt-b", "unstaged"],
    );
}

// traceability: untraced - R1066-408-F016-02 (F-016 failure-class witness).
// mutant: key the displayed read by the relative path only, so one copy's result serves another.
#[test]
fn r1066_408_f016_02_three_copies_are_keyed_by_worktree_identity() {
    let dir = ScratchDir::new("r1066-408-f016-02");
    let primary = fixture(&dir, &["agent-one", "agent-two"]);
    // Human copy stays clean; agent one stages an edit; agent two leaves an unstaged edit.
    let one = dir.path().join("agent-one");
    std::fs::write(one.join(REL), b"agent one\n").unwrap();
    git(&one, &["add", "--", REL]);
    std::fs::write(dir.path().join("agent-two").join(REL), b"agent two\n").unwrap();

    let mut apps = vec![
        ("primary", "[file:clean]", open(&primary)),
        ("agent-one", "[file:staged]", open(&one)),
        (
            "agent-two",
            "[file:unstaged]",
            open(&dir.path().join("agent-two")),
        ),
    ];
    let names = ["primary", "agent-one", "agent-two"];
    for (name, state, app) in &mut apps {
        let row = read(app);
        let others: Vec<String> = names
            .iter()
            .filter(|other| *other != name)
            .map(|other| format!(":{other}]"))
            .collect();
        let others: Vec<&str> = others.iter().map(String::as_str).collect();
        assert_only(&row, &[&format!(":{name}]"), state], &others);
        let wrong: Vec<&str> = ["[file:clean]", "[file:staged]", "[file:unstaged]"]
            .into_iter()
            .filter(|candidate| candidate != state)
            .collect();
        assert_only(&row, &[], &wrong);
        assert_eq!(
            app.git_verified_path.as_deref(),
            app.session.resolved_path_opt(),
            "{name}: the verified read belongs to this copy's own path"
        );
    }
}

// traceability: untraced - R1066-408-F016-03 (F-016 failure-class witness).
// mutant: apply a completed read for another worktree's copy to the active document.
#[test]
fn r1066_408_f016_03_cross_worktree_result_is_discarded() {
    let dir = ScratchDir::new("r1066-408-f016-03");
    let primary = fixture(&dir, &["wt-a", "wt-b"]);
    let mut app = open(&dir.path().join("wt-a"));
    assert_only(&read(&mut app), &["[wt:linked:wt-a]"], &["wt-b"]);

    // A read for worktree A's copy is held in flight by the worker.
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
    app.git_refresh = crate::git_refresh::GitRefresh::spawn(move |_| {
        entered_tx.send(()).unwrap();
        let _ = release_rx.recv();
        Ok(Some("foreign [wt:linked:wt-a] [file:clean]".into()))
    });
    let path_a = app.session.resolved_path_opt().unwrap().to_path_buf();
    app.git_refresh.tick(
        Instant::now() + Duration::from_secs(2),
        &path_a,
        app.git_refresh_generation,
    );
    entered_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the read for worktree A started");

    // The active document moves to worktree B's copy of the same relative path.
    let destination = dir.path().join("wt-b").join("docs/copy.md");
    app.handle_key("x");
    app.handle_key("ctrl+shift+s");
    app.save_as_destination = Some(destination.to_string_lossy().into_owned());
    app.handle_save_as_key("enter");
    settle_saves(&mut app);
    assert_eq!(
        app.session.path_opt().unwrap().canonicalize().unwrap(),
        destination.canonicalize().unwrap()
    );
    // The open-time read is bounded at 100 ms, so B's context may or may not be there yet;
    // it must never be A's.
    let shown = app.git_status.clone();
    if let Some(row) = shown.as_deref() {
        assert_only(row, &["[wt:linked:wt-b]"], &["wt-a", "foreign"]);
    }
    let revision = app.editor_state.document.revision();

    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.git_refresh.has_pending() {
        app.drain_git_refresh(Instant::now());
        assert!(Instant::now() < deadline, "foreign read was never reduced");
        std::thread::yield_now();
    }

    assert_eq!(app.git_status, shown, "the foreign result is discarded");
    assert_eq!(app.git_verified_path, None);
    assert_eq!(app.editor_state.document.revision(), revision);
    let _ = primary;
}
