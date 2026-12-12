//! Palette-to-preview route, job completion, limits, ownership and lifecycle tests (#669, R935-HTML-01..10).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use editxr_core::WorkspaceTrust;

use super::tests::create_test_app;
use super::EditorApp;
use crate::testutil::ScratchDir;

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

/// Everything the spec says a preview must leave untouched.
#[derive(Debug, PartialEq, Eq)]
struct DocState {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    clean: bool,
    path: PathBuf,
    cursor: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    history_len: usize,
    can_undo: bool,
    can_redo: bool,
    key: Option<editxr_core::state::DocumentKey>,
}

fn doc_state(app: &EditorApp) -> DocState {
    let doc = &app.editor_state.document;
    DocState {
        bytes: doc.rope().to_bytes(),
        revision: doc.revision().get(),
        saved_revision: doc.saved_revision().get(),
        clean: doc.is_clean(),
        path: app.session.resolved_path().to_path_buf(),
        cursor: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        history_len: doc.history().len(),
        can_undo: doc.history().can_undo(),
        can_redo: doc.history().can_redo(),
        key: app.editor_state.document_key,
    }
}

struct Fixture {
    app: EditorApp,
    dir: ScratchDir,
    log: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn lines(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn stub(dir: &Path, exit_code: i32) -> (PathBuf, PathBuf) {
    let log = dir.join("opener.log");
    let script = dir.join(format!("opener-{exit_code}.sh"));
    stub_writer::write_executable_stub(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nexit {exit_code}\n",
            log.display()
        ),
    )
    .unwrap();
    (script, log)
}

fn fixture(text: &str) -> Fixture {
    let (mut app, dir) = create_test_app(text);
    app.link_trust = WorkspaceTrust::Trusted;
    let root = dir.path().join("tmp-root");
    fs::create_dir_all(&root).unwrap();
    app.html_preview.store = editxr_fs::html_preview::PreviewStore::with_temp_root(root.clone());
    let (script, log) = stub(dir.path(), 0);
    app.html_preview.opener_program = Some(script.into_os_string());
    Fixture {
        app,
        dir,
        log,
        root,
    }
}

fn request(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("HTML snapshot");
    app.handle_command_palette_key("enter");
}

fn settle(app: &mut EditorApp) {
    for _ in 0..1000 {
        app.drain_html_preview();
        if !app.html_preview.busy() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("preview did not settle");
}

fn unescape(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Decodes the only srcdoc attribute of a wrapper once (the attribute step).
fn child_of(wrapper: &str) -> String {
    assert_eq!(wrapper.matches("<iframe").count(), 1, "exactly one iframe");
    assert_eq!(
        wrapper.matches("sandbox=\"\"").count(),
        1,
        "one empty sandbox"
    );
    assert!(!wrapper.contains("<script"));
    let start = wrapper.find("srcdoc=\"").unwrap() + "srcdoc=\"".len();
    let end = start + wrapper[start..].find('"').unwrap();
    unescape(&wrapper[start..end])
}

fn artifact(app: &EditorApp) -> (PathBuf, String) {
    let path = app
        .html_preview
        .last_receipt
        .as_ref()
        .and_then(|r| r.artifact.clone())
        .expect("a launched artifact path");
    let text = fs::read_to_string(&path).unwrap();
    (path, text)
}

// traceability: untraced - R935-HTML-01 the palette lists and routes Preview: HTML snapshot
// mutant: omit the palette row, or route preview.html to the generic "Executed:" fallback
#[test]
fn palette_lists_preview_html_snapshot_and_routes_it_through_execute_selected() {
    let mut fx = fixture("# Doc\n");
    let before = doc_state(&fx.app);
    fx.app.handle_key("ctrl+p");
    fx.app.command_palette.set_query("HTML snapshot");
    let matches = fx.app.command_palette.filtered_commands();
    assert_eq!(matches.len(), 1, "exactly one Preview: HTML snapshot row");
    assert_eq!(matches[0].id, "preview.html");
    assert_eq!(matches[0].title, "Preview: HTML snapshot");
    assert_eq!(matches[0].keybinding, None);
    fx.app.handle_command_palette_key("enter");
    let status = fx.app.notification.clone().unwrap();
    assert!(!status.starts_with("Executed:"), "{status}");
    assert!(status.contains("revision"), "{status}");
    assert_eq!(doc_state(&fx.app), before);
}

// traceability: untraced - R935-HTML-01/02/06/10 real palette route renders the dirty whole snapshot
// mutant: capture only the viewport, capture at completion time instead of request time, or edit/save the document
#[test]
fn palette_route_renders_dirty_whole_snapshot_and_leaves_document_state_unchanged() {
    let mut fx = fixture("# Title\n\nBody with **bold** and *italic* and `code`.\n");
    let mut tail = "filler\n\n".repeat(120);
    tail.push_str("Offscreen final paragraph.\n");
    let end = fx.app.document_bytes().len();
    fx.app.commit_replace(end, end, &tail, "preview-dirty");
    assert!(!fx.app.editor_state.document.is_clean());
    let before = doc_state(&fx.app);
    let captured = before.revision;

    request(&mut fx.app);
    // The palette closed through the ordinary guard and the job is in flight or done.
    assert!(!fx.app.command_palette.is_open());
    settle(&mut fx.app);

    let (path, wrapper) = artifact(&fx.app);
    let child = child_of(&wrapper);
    for needle in [
        "<h1>Title</h1>",
        "<strong>bold</strong>",
        "<em>italic</em>",
        "<code>code</code>",
        "Offscreen final paragraph.",
    ] {
        assert!(child.contains(needle), "missing {needle}");
    }
    assert!(child.contains(&format!("revision {captured}")));
    assert_eq!(
        doc_state(&fx.app),
        before,
        "preview must not touch the document"
    );
    assert!(!fx.app.editor_state.document.is_clean(), "still dirty");
    assert_eq!(
        fx.lines(),
        vec![path.display().to_string()],
        "one launch of the owned artifact"
    );
    let status = fx.app.notification.clone().unwrap();
    assert!(status.contains(&format!("revision {captured}")), "{status}");
    assert!(status.contains("rendering not verified"), "{status}");
    assert!(!status.contains("rendered successfully"));
    // Nothing was written beside the document.
    assert!(!fx.dir.path().join("test.md.html").exists());
}

// traceability: untraced - R935-HTML-06 a completion is attributed to its captured identity and revision
// mutant: label or render the completion with the current revision or document key
#[test]
fn stale_completion_is_attributed_to_the_captured_snapshot_only() {
    let mut fx = fixture("# Original\n");
    let hold = Arc::new(AtomicBool::new(true));
    fx.app.html_preview.hold = Some(Arc::clone(&hold));
    let first_key = fx.app.editor_state.document_key;
    let first_rev = fx.app.editor_state.document.revision();

    request(&mut fx.app);
    // Edit and switch document identity while the job is open.
    let end = fx.app.document_bytes().len();
    fx.app
        .commit_replace(end, end, "Edited after capture.\n", "after-capture");
    fx.app
        .editor_state
        .document_key
        .as_mut()
        .unwrap()
        .open_generation += 1;
    let after_edit = doc_state(&fx.app);
    assert_ne!(after_edit.revision, first_rev.get());
    hold.store(false, Ordering::SeqCst);
    settle(&mut fx.app);

    let receipt = fx.app.html_preview.last_receipt.clone().unwrap();
    assert_eq!(receipt.document_key, first_key);
    assert_eq!(receipt.revision, first_rev);
    let (_, wrapper) = artifact(&fx.app);
    let child = child_of(&wrapper);
    assert!(child.contains("Original"));
    assert!(!child.contains("Edited after capture."));
    assert!(child.contains(&format!("revision {}", first_rev.get())));
    let status = fx.app.notification.clone().unwrap();
    assert!(
        status.contains(&format!("document {}", first_key.unwrap().open_generation)),
        "{status}"
    );
    assert_eq!(
        doc_state(&fx.app),
        after_edit,
        "completion changed no document state"
    );
}

// traceability: untraced - R935-HTML-05 restricted trust refuses before any artifact or launch, including at dispatch
// mutant: skip the trust check at request, skip the recheck at dispatch, or let start_preview ignore trust
#[test]
fn restricted_trust_cannot_launch_at_request_or_at_dispatch() {
    let mut fx = fixture("# Doc\n");
    fx.app.link_trust = WorkspaceTrust::Restricted;
    let before = doc_state(&fx.app);
    request(&mut fx.app);
    assert_eq!(
        fx.app.notification.as_deref(),
        Some("Preview blocked: restricted trust")
    );
    assert!(!fx.app.html_preview.busy());
    assert!(fx.app.html_preview.store.dir().is_none());
    assert!(fx.lines().is_empty());

    // Permission revoked after the request: the dispatch recheck stops the launch.
    fx.app.link_trust = WorkspaceTrust::Trusted;
    let hold = Arc::new(AtomicBool::new(true));
    fx.app.html_preview.hold = Some(Arc::clone(&hold));
    request(&mut fx.app);
    fx.app.link_trust = WorkspaceTrust::Restricted;
    hold.store(false, Ordering::SeqCst);
    settle(&mut fx.app);
    assert_eq!(
        fx.app.notification.as_deref(),
        Some("Preview blocked: restricted trust")
    );
    assert!(
        fx.app.html_preview.store.dir().is_none(),
        "no artifact allocated"
    );
    assert!(fx.lines().is_empty());
    assert_eq!(doc_state(&fx.app), before);

    // The typed opener entry also refuses on its own, before spawning.
    fx.app.link_trust = WorkspaceTrust::Trusted;
    let mut store = editxr_fs::html_preview::PreviewStore::with_temp_root(fx.root.clone());
    let target = store.publish(1, b"x").unwrap();
    let program = fx.app.html_preview.opener_program.clone();
    assert!(crate::link_opener::Pending::start_preview(
        &target,
        WorkspaceTrust::Restricted,
        program
    )
    .is_err());
    assert!(fx.lines().is_empty(), "nothing spawned");
}

// traceability: untraced - R935-HTML-05 ordinary Open Link authority is unchanged
// mutant: let validate accept file: or javascript: targets, or drop the restricted-trust refusal
#[test]
fn ordinary_open_link_still_rejects_local_and_script_targets() {
    use crate::link_opener::{validate, Pending};
    for url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<script>1</script>",
        "/tmp/editxr-preview/preview-0-r1.html",
        "file://localhost/etc/passwd",
    ] {
        assert!(validate(url, WorkspaceTrust::Trusted).is_err(), "{url}");
        assert!(
            Pending::start(url, WorkspaceTrust::Trusted).is_err(),
            "{url}"
        );
    }
    assert!(validate("https://example.com/", WorkspaceTrust::Trusted).is_ok());
    assert!(validate("http://example.com/", WorkspaceTrust::Trusted).is_ok());
    assert_eq!(
        validate("https://example.com/", WorkspaceTrust::Restricted),
        Err("Open Link blocked: restricted trust")
    );
}

// traceability: untraced - R935-HTML-07/08 one job, input bounds, capacity notice without launch
// mutant: admit a second job, raise any bound, or allocate/launch for the ninth request
#[test]
fn one_job_at_a_time_bounded_input_and_nine_request_capacity() {
    let mut fx = fixture("# Doc\n");
    let hold = Arc::new(AtomicBool::new(true));
    fx.app.html_preview.hold = Some(Arc::clone(&hold));
    request(&mut fx.app);
    assert!(fx.app.html_preview.busy());
    request(&mut fx.app);
    assert_eq!(
        fx.app.notification.as_deref(),
        Some("Preview busy: a preview is already in progress")
    );
    hold.store(false, Ordering::SeqCst);
    fx.app.html_preview.hold = None;
    settle(&mut fx.app);
    assert_eq!(fx.lines().len(), 1, "the busy request launched nothing");

    for _ in 1..8 {
        request(&mut fx.app);
        settle(&mut fx.app);
    }
    assert_eq!(fx.lines().len(), 8);
    assert_eq!(fx.app.html_preview.store.artifact_count(), 8);
    let dir = fx.app.html_preview.store.dir().unwrap().to_path_buf();
    let files = |dir: &Path| fs::read_dir(dir).unwrap().count();
    let before_files = files(&dir);
    request(&mut fx.app);
    let status = fx.app.notification.clone().unwrap();
    assert!(status.starts_with("Preview capacity reached"), "{status}");
    assert!(
        !fx.app.html_preview.busy(),
        "no job or launch for the ninth request"
    );
    settle(&mut fx.app);
    assert_eq!(fx.lines().len(), 8, "no automatic retry or extra launch");
    assert_eq!(files(&dir), before_files, "no extra allocation");
}

// traceability: untraced - R935-HTML-07 exact source byte limit passes, one over fails before capture
// mutant: compare with >= instead of >, or copy the buffer before checking
#[test]
fn exact_source_limit_previews_and_one_byte_over_is_refused_before_a_job() {
    let exact = format!("{}\n", "a".repeat(65_535));
    let mut ok = fixture(&exact);
    assert_eq!(ok.app.document_bytes().len(), 65_536);
    request(&mut ok.app);
    settle(&mut ok.app);
    assert_eq!(ok.lines().len(), 1);

    let over = format!("{}\n", "a".repeat(65_536));
    let mut bad = fixture(&over);
    request(&mut bad.app);
    let status = bad.app.notification.clone().unwrap();
    assert!(
        status.starts_with("Preview refused: source size 65537 bytes"),
        "{status}"
    );
    assert!(!bad.app.html_preview.busy());
    assert!(bad.app.html_preview.store.dir().is_none());
    assert!(bad.lines().is_empty());
}

// traceability: untraced - R935-HTML-09 failures are bounded, nonfatal and remove only the job's artifact
// mutant: leave the artifact after a failed launch, or remove other artifacts
#[test]
fn failed_launch_removes_only_its_artifact_and_the_editor_stays_responsive() {
    let mut fx = fixture("# Doc\n");
    request(&mut fx.app);
    settle(&mut fx.app);
    let (kept, _) = artifact(&fx.app);

    let (failing, _) = stub(fx.dir.path(), 3);
    fx.app.html_preview.opener_program = Some(failing.into_os_string());
    request(&mut fx.app);
    settle(&mut fx.app);
    assert_eq!(
        fx.app.notification.as_deref(),
        Some("Preview failed: opener exited unsuccessfully")
    );
    assert_eq!(fx.app.html_preview.store.artifact_count(), 1);
    assert!(kept.exists(), "earlier artifact untouched");
    let dir = fx.app.html_preview.store.dir().unwrap().to_path_buf();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

    fx.app.html_preview.opener_program = Some("/nonexistent/opener".into());
    request(&mut fx.app);
    settle(&mut fx.app);
    assert_eq!(
        fx.app.notification.as_deref(),
        Some("Preview failed: opener unavailable")
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    // Still responsive: a normal edit works.
    fx.app.handle_key("x");
    assert!(!fx.app.editor_state.document.is_clean());
}

// traceability: untraced - R935-HTML-09 forced creation failure launches nothing and is nonfatal
// mutant: launch with a missing artifact, or panic on creation failure
#[test]
fn forced_creation_failure_launches_nothing() {
    let mut fx = fixture("# Doc\n");
    fx.app.html_preview.store =
        editxr_fs::html_preview::PreviewStore::with_temp_root(fx.dir.path().join("missing-root"));
    let before = doc_state(&fx.app);
    request(&mut fx.app);
    settle(&mut fx.app);
    let status = fx.app.notification.clone().unwrap();
    assert!(
        status.starts_with("Preview failed while creating the private directory"),
        "{status}"
    );
    assert!(fx.lines().is_empty());
    assert_eq!(doc_state(&fx.app), before);
}

// traceability: untraced - R935-HTML-09 normal exit removes only this instance's artifacts
// mutant: skip cleanup on drop, or prune the ambient temp root recursively
#[test]
fn normal_exit_removes_owned_artifacts_and_directory_but_nothing_else() {
    let mut fx = fixture("# Doc\n");
    let sentinel = fx.root.join("unrelated.txt");
    fs::write(&sentinel, b"keep").unwrap();
    let crash_leftover = fx.root.join("editxr-preview-9999-old");
    fs::create_dir(&crash_leftover).unwrap();
    fs::write(crash_leftover.join("preview-0-r1.html"), b"old crash").unwrap();
    request(&mut fx.app);
    settle(&mut fx.app);
    let (path, _) = artifact(&fx.app);
    let dir = path.parent().unwrap().to_path_buf();
    let Fixture {
        app,
        root,
        dir: scratch,
        ..
    } = fx;
    drop(app);
    assert!(!path.exists() && !dir.exists());
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
    assert!(
        crash_leftover.join("preview-0-r1.html").exists(),
        "no cleanup scan of old leftovers"
    );
    drop((root, scratch));
}

// traceability: untraced - R935-HTML-01 trusted read-only documents may preview
// mutant: refuse preview on a read-only document
#[test]
fn trusted_read_only_document_can_preview_without_mutation() {
    let mut fx = fixture("# Read only\n");
    fx.app.readonly = true;
    let before = doc_state(&fx.app);
    request(&mut fx.app);
    settle(&mut fx.app);
    assert_eq!(fx.lines().len(), 1);
    assert_eq!(doc_state(&fx.app), before);
}

// traceability: untraced - R935-HTML-10 an opener that exits zero without displaying is reported as launch only
// mutant: report "rendered" or "displayed" from a zero exit
#[test]
fn zero_exit_opener_is_reported_as_a_launch_not_as_rendering() {
    let mut fx = fixture("# Doc\n");
    request(&mut fx.app);
    settle(&mut fx.app);
    let status = fx.app.notification.clone().unwrap();
    assert!(
        status.starts_with("Preview launch handed off for snapshot of document"),
        "{status}"
    );
    assert!(status.ends_with("(rendering not verified)"));
    for claim in ["rendered", "displayed", "opened successfully", "verified)"] {
        if claim == "verified)" {
            assert!(status.contains("not verified)"));
        } else {
            assert!(!status.contains(claim), "{claim}");
        }
    }
}

// traceability: untraced - R935-HTML-05/09 pre-existing symlink and a swap before dispatch launch nothing
// mutant: follow a planted symlink, skip the dispatch recheck of the artifact, or leave the failed artifact
#[test]
fn planted_symlink_and_swap_before_dispatch_launch_nothing_and_keep_sentinels() {
    let mut fx = fixture("# Doc\n");
    let sentinel = fx.root.join("sentinel.txt");
    fs::write(&sentinel, b"keep me").unwrap();
    let rev = fx.app.editor_state.document.revision().get();
    // A symlink already sits at the next artifact path.
    let dir = fx
        .app
        .html_preview
        .store
        .ensure_dir()
        .unwrap()
        .to_path_buf();
    std::os::unix::fs::symlink(&sentinel, dir.join(format!("preview-0-r{rev}.html"))).unwrap();
    request(&mut fx.app);
    settle(&mut fx.app);
    let status = fx.app.notification.clone().unwrap();
    assert!(
        status.starts_with("Preview failed while creating the artifact"),
        "{status}"
    );
    assert!(fx.lines().is_empty());
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep me");

    // The next artifact is swapped for a symlink after publication and before dispatch.
    let swap_target = sentinel.clone();
    fx.app.html_preview.before_dispatch = Some(Box::new(move |path: &Path| {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(path).unwrap();
        std::os::unix::fs::symlink(&swap_target, path).unwrap();
    }));
    request(&mut fx.app);
    settle(&mut fx.app);
    let status = fx.app.notification.clone().unwrap();
    assert_eq!(status, "Preview refused: artifact is not a regular file");
    assert!(fx.lines().is_empty(), "nothing launched");
    assert_eq!(
        fs::read(&sentinel).unwrap(),
        b"keep me",
        "the link target is never touched"
    );
    assert_eq!(
        fx.app.html_preview.store.artifact_count(),
        0,
        "failed artifact released"
    );
    assert!(
        fs::symlink_metadata(dir.join(format!("preview-1-r{rev}.html"))).is_err(),
        "link entry removed"
    );
}
