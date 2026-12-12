//! R1067-408 F-016 discovery probes for fake markers and real worktrees.
use super::*;
use crate::testutil::ScratchDir;
use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|key| key.starts_with("GIT_")) {
            command.env_remove(key);
        }
    }
    let output = command
        .args([
            "-c",
            "user.name=F-016 fixture",
            "-c",
            "user.email=f016@example.invalid",
            "-C",
        ])
        .arg(root)
        .args(args)
        .output()
        .expect("fixture git");
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

// traceability: F-016-UNW-01 - a fake .git marker is rejected as a repository
#[test]
fn r1067_408_gap_01_fake_git_entry_is_not_a_repository() {
    let scratch = ScratchDir::new("f016-fake-git");
    let root = scratch.path().join("fake-repository");
    let document = root.join("docs/a.md");
    std::fs::create_dir_all(document.parent().unwrap()).unwrap();
    std::fs::write(&document, "not a repository\n").unwrap();
    std::fs::write(root.join(".git"), b"").unwrap();

    assert!(
        !EditorApp::path_has_git_ancestor(&document),
        "an empty fake .git file was treated as a repository"
    );
}

// traceability: F-016-UBI-02 - real primary and linked worktrees are discovered
#[test]
fn r1067_408_gap_02_linked_worktree_is_a_repository() {
    let scratch = ScratchDir::new("f016-linked-git");
    let primary = scratch.path().join("primary");
    let linked = scratch.path().join("linked");
    std::fs::create_dir_all(primary.join("docs")).unwrap();
    git(&primary, &["init", "-q", "--template=", "-b", "main"]);
    std::fs::write(primary.join("docs/a.md"), "tracked document\n").unwrap();
    git(&primary, &["add", "--", "docs/a.md"]);
    let tree = git(&primary, &["write-tree"]);
    let commit = git(&primary, &["commit-tree", &tree, "-m", "F-016 fixture"]);
    git(&primary, &["update-ref", "refs/heads/main", &commit]);
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-topic",
            linked.to_str().unwrap(),
        ],
    );

    assert!(EditorApp::path_has_git_ancestor(&primary.join("docs/a.md")));
    assert!(EditorApp::path_has_git_ancestor(&linked.join("docs/a.md")));
}
