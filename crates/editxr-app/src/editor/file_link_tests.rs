//! links-file1 (#1327): Open Link follows a relative Markdown file link into a tab.
use super::tab_state::MAX_TABS;
use super::tests::create_test_app;
use super::*;
use crate::testutil::ScratchDir;
use editxr_core::WorkspaceTrust;
use std::path::{Path, PathBuf};

const UNSUPPORTED: &str = "Open Link blocked: unsupported target";
const RESTRICTED: &str = "Open Link blocked: restricted trust";

fn write_at(dir: &ScratchDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::create_dir_all(path.parent().expect("fixture parent")).expect("fixture directory");
    std::fs::write(&path, bytes).expect("fixture file");
    path
}

/// An editor on `name` (relative to the scratch directory) whose only line is `text`.
fn app_at(dir: &ScratchDir, name: &str, text: &str, root: Option<PathBuf>) -> EditorApp {
    let path = write_at(dir, name, text.as_bytes());
    let (session, document) = Session::open(&path).expect("fixture document opens");
    let options = OpenOptions {
        path,
        readonly: false,
        line: None,
        workspace_root: root,
    };
    EditorApp::new(session, &document, &options)
}

/// Runs Open Link through its key with the caret inside the link that starts line 0.
fn follow(app: &mut EditorApp) {
    app.cursor_row = 0;
    app.cursor_col = 1;
    app.handle_key("ctrl+enter");
}

fn notice(app: &EditorApp) -> String {
    app.notification.clone().unwrap_or_default()
}

fn source(app: &EditorApp) -> String {
    String::from_utf8(app.editor_state.document.rope().to_bytes()).expect("utf-8 document")
}

fn active_path(app: &EditorApp) -> Option<PathBuf> {
    app.session.resolved_path_opt().map(Path::to_path_buf)
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).expect("fixture path exists")
}

/// Neither the consent dialog nor the OS opener was reached.
fn assert_opener_untouched(app: &EditorApp, case: &str) {
    assert!(
        app.link_confirmation.is_none(),
        "{case}: consent dialog shown"
    );
    assert!(app.link_pending.is_none(), "{case}: opener started");
    assert_eq!(app.link_confirmed, [false; 2], "{case}: consent recorded");
}

/// The refusal left the one tab on `document` with its text.
fn assert_nothing_opened(app: &EditorApp, document: &Path, text: &str, case: &str) {
    assert!(app.tabs.parked.is_empty(), "{case}: a tab opened");
    assert!(
        app.tabs.open_prompt.is_none(),
        "{case}: open prompt left up"
    );
    assert_eq!(
        active_path(app),
        Some(canonical(document)),
        "{case}: active tab"
    );
    assert_eq!(source(app), text, "{case}: document text");
}

fn open_from_palette(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().expect("utf-8 fixture path").chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(active_path(app), Some(canonical(path)));
}

// traceability: untraced - links-file1 R1/R5 (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete the is_relative_file_link arm in request_open_link; every case reports "Open Link blocked: unsupported target" (Trusted) or "restricted trust" (Restricted) and no tab opens.
#[test]
fn lf01_relative_file_link_opens_in_a_tab_without_consent() {
    for (target, file) in [
        ("other.md", "other.md"),
        ("./sub/other.md#sec", "sub/other.md"),
        ("Notes%20Two.md", "Notes Two.md"),
        ("other.md?v=1", "other.md"),
        ("other.md?v=1#sec", "other.md"),
    ] {
        for trust in [WorkspaceTrust::Restricted, WorkspaceTrust::Trusted] {
            let case = format!("{target} under {trust:?}");
            let dir = ScratchDir::new("file-link-open");
            let text = format!("[x]({target})\n");
            let mut app = app_at(&dir, "a.md", &text, None);
            let opened = write_at(&dir, file, b"Target\n");
            app.link_trust = trust;
            follow(&mut app);
            assert_eq!(active_path(&app), Some(canonical(&opened)), "{case}");
            assert_eq!(source(&app), "Target\n", "{case}");
            assert_eq!(app.tabs.parked.len(), 1, "{case}: exactly one new tab");
            assert!(
                app.tabs.open_prompt.is_none(),
                "{case}: open prompt left up"
            );
            assert_opener_untouched(&app, &case);
            assert_eq!(app.link_trust, trust, "{case}: trust changed");
        }
    }
}

// traceability: untraced - links-file1 R2 (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete the is_relative_file_link arm in request_open_link; the second follow reports "unsupported target" and the first tab stays active.
#[test]
fn lf02_link_to_an_open_dirty_file_selects_its_tab_and_keeps_the_buffer() {
    let dir = ScratchDir::new("file-link-select");
    let mut app = app_at(&dir, "a.md", "[x](other.md)\n", None);
    let first = active_path(&app);
    let other = write_at(&dir, "other.md", b"Other\n");
    follow(&mut app);
    assert_eq!(active_path(&app), Some(canonical(&other)));
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.handle_key("y");
    assert_eq!(source(&app), "yOther\n");
    let revision = app.editor_state.document.revision();
    app.handle_key("ctrl+page-up");
    assert_eq!(active_path(&app), first, "back on the linking document");
    // A reread would show this text instead of the unsaved buffer.
    std::fs::write(&other, b"Disk\n").expect("rewrite fixture");
    follow(&mut app);
    assert_eq!(active_path(&app), Some(canonical(&other)));
    assert_eq!(source(&app), "yOther\n", "the unsaved buffer was replaced");
    assert_eq!(app.editor_state.document.revision(), revision);
    assert!(!app.editor_state.document.is_clean());
    assert_eq!(app.tabs.parked.len(), 1, "no second tab for the same file");
    assert_opener_untouched(&app, "already open");
}

// traceability: untraced - links-file1 R3 (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete the is_relative_file_link arm in request_open_link; each case reports "unsupported target" instead of its named reason.
#[test]
fn lf03_link_outside_missing_or_not_a_file_refuses_with_its_reason() {
    let mut cases = vec![
        (
            "../outside.md",
            "Open Link blocked: link leaves the workspace",
        ),
        ("missing.md", "Open Link blocked: file not found"),
        ("sub", "Open Link blocked: not a regular file"),
        ("sub/", "Open Link blocked: not a regular file"),
    ];
    if cfg!(unix) {
        cases.push(("escape.md", "Open Link blocked: link leaves the workspace"));
    }
    for (target, reason) in cases {
        let dir = ScratchDir::new("file-link-refuse");
        let text = format!("[x]({target})\n");
        let mut app = app_at(&dir, "ws/a.md", &text, None);
        let outside = write_at(&dir, "outside.md", b"Outside\n");
        std::fs::create_dir(dir.path().join("ws/sub")).expect("fixture directory");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.path().join("ws/escape.md"))
            .expect("fixture symlink");
        follow(&mut app);
        assert_eq!(notice(&app), reason, "{target}");
        assert_nothing_opened(&app, &dir.path().join("ws/a.md"), &text, target);
        assert_opener_untouched(&app, target);
        assert_eq!(std::fs::read(&outside).expect("outside file"), b"Outside\n");
    }
}

// traceability: untraced - links-file1 R3 (#1327) post-v1, outside the v1 feature manifest.
// mutant: fall back to `Path::new(".")` when the document has no parent in resolve_file_link; the notice becomes "Open Link blocked: file not found".
#[test]
fn lf03_link_in_an_untitled_document_refuses_for_no_document_path() {
    let (mut app, dir) = create_test_app("First\n");
    // A file the link would find if the working directory were used as the base.
    dir.write("other.md", b"Other\n");
    app.new_untitled_tab();
    assert_eq!(active_path(&app), None, "the new tab is untitled");
    app.handle_paste("[x](other.md)");
    assert_eq!(source(&app), "[x](other.md)");
    follow(&mut app);
    assert_eq!(notice(&app), "Open Link blocked: no document path");
    assert_eq!(active_path(&app), None);
    assert_eq!(app.tabs.parked.len(), 1, "no third tab");
    assert_opener_untouched(&app, "untitled");
}

// traceability: untraced - links-file1 rule 4 workspace root (#1327) post-v1, outside the v1 feature manifest.
// mutant: return None from file_link_root; the explicit-root and config-root cases refuse with "link leaves the workspace".
#[test]
fn lf03_workspace_root_is_explicit_then_config_ancestor_then_document_directory() {
    let link = "[x](../other.md)\n";
    // Explicit workspace root above the document: the parent directory is inside it.
    let dir = ScratchDir::new("file-link-root");
    let mut app = app_at(&dir, "ws/sub/a.md", link, Some(dir.path().join("ws")));
    let other = write_at(&dir, "ws/other.md", b"Other\n");
    follow(&mut app);
    assert_eq!(active_path(&app), Some(canonical(&other)), "explicit root");

    // No explicit root, but an ancestor holds the workspace config file.
    let dir = ScratchDir::new("file-link-root");
    let mut app = app_at(&dir, "ws/sub/a.md", link, None);
    let other = write_at(&dir, "ws/other.md", b"Other\n");
    let config = crate::config_loader::workspace_config_path(&dir.path().join("ws"));
    write_at(
        &dir,
        config
            .strip_prefix(dir.path())
            .expect("config under scratch")
            .to_str()
            .expect("utf-8 config path"),
        b"",
    );
    follow(&mut app);
    assert_eq!(active_path(&app), Some(canonical(&other)), "config root");

    // Neither: the root is the document's own directory, so its parent is outside.
    let dir = ScratchDir::new("file-link-root");
    let mut app = app_at(&dir, "ws/sub/a.md", link, None);
    write_at(&dir, "ws/other.md", b"Other\n");
    follow(&mut app);
    assert_eq!(notice(&app), "Open Link blocked: link leaves the workspace");
    assert_nothing_opened(&app, &dir.path().join("ws/sub/a.md"), link, "no root");

    // An explicit root does not widen to its own parent.
    let dir = ScratchDir::new("file-link-root");
    let mut app = app_at(&dir, "ws/a.md", link, Some(dir.path().join("ws")));
    write_at(&dir, "other.md", b"Other\n");
    follow(&mut app);
    assert_eq!(notice(&app), "Open Link blocked: link leaves the workspace");
    assert_nothing_opened(&app, &dir.path().join("ws/a.md"), link, "above root");
}

// traceability: untraced - links-file1 R4 (#1327) post-v1, outside the v1 feature manifest.
// mutant: return Some(text.to_owned()) at the top of percent_decode_once; "a%2Fb.md" and "a%5Cb.md" report "file not found" instead of "unsupported target".
#[test]
fn lf04_unsupported_targets_refuse_and_never_reach_the_opener() {
    for target in [
        "mailto:x@y",
        "file:///etc/hosts",
        "/etc/hosts",
        "//example.com/x.md",
        "~/x.md",
        "a%2Fb.md",
        "a%5Cb.md",
        "a%00b.md",
        "a%zzb.md",
        "a b.md",
        "a\\b.md",
        "?v=1",
    ] {
        let dir = ScratchDir::new("file-link-unsupported");
        let text = format!("[x]({target})\n");
        let mut app = app_at(&dir, "a.md", &text, None);
        app.link_trust = WorkspaceTrust::Trusted;
        follow(&mut app);
        assert_eq!(notice(&app), UNSUPPORTED, "{target}");
        assert_nothing_opened(&app, &dir.path().join("a.md"), &text, target);
        assert_opener_untouched(&app, target);
    }
}

// traceability: untraced - links-file1 R5 (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete the starts_with('#') refusal in resolve_file_link; the notice becomes "unsupported target".
#[test]
fn lf05_fragment_only_link_refuses_as_not_supported_yet() {
    for trust in [WorkspaceTrust::Restricted, WorkspaceTrust::Trusted] {
        let dir = ScratchDir::new("file-link-fragment");
        let text = "[x](#sec)\n";
        let mut app = app_at(&dir, "a.md", text, None);
        app.link_trust = trust;
        follow(&mut app);
        assert_eq!(
            notice(&app),
            "Open Link blocked: fragment-only link (not supported yet)",
            "{trust:?}"
        );
        assert_nothing_opened(&app, &dir.path().join("a.md"), text, "fragment");
        assert_opener_untouched(&app, "fragment");
    }
}

// traceability: untraced - links-file1 R6 (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete the is_relative_file_link arm in request_open_link; the notice is "unsupported target" instead of the tab-cap text.
#[test]
fn lf06_tab_cap_keeps_its_message_at_the_limit_and_opens_one_below_it() {
    for (open_tabs, refused) in [(MAX_TABS - 1, false), (MAX_TABS, true)] {
        let dir = ScratchDir::new("file-link-cap");
        let mut app = app_at(&dir, "a.md", "[x](other.md)\n", None);
        let first = active_path(&app);
        let other = write_at(&dir, "other.md", b"Other\n");
        for index in 1..open_tabs {
            let path = write_at(&dir, &format!("cap{index}.md"), b"Cap\n");
            open_from_palette(&mut app, &path);
        }
        assert_eq!(app.tabs.parked.len() + 1, open_tabs);
        while active_path(&app) != first {
            app.handle_key("ctrl+page-up");
        }
        follow(&mut app);
        if refused {
            assert_eq!(
                notice(&app),
                format!("Open refused: {MAX_TABS} tabs are already open")
            );
            assert_eq!(active_path(&app), first);
            assert_eq!(app.tabs.parked.len() + 1, MAX_TABS);
        } else {
            assert_eq!(active_path(&app), Some(canonical(&other)));
            assert_eq!(app.tabs.parked.len() + 1, MAX_TABS);
        }
        assert!(app.tabs.open_prompt.is_none());
    }
}

// traceability: untraced - links-file1 R6 (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete the is_relative_file_link arm in request_open_link; the notice is "unsupported target" instead of the open-failure text.
#[test]
fn lf06_file_that_is_not_an_editable_document_keeps_the_open_failure_message() {
    let dir = ScratchDir::new("file-link-binary");
    let text = "[x](blob.bin)\n";
    let mut app = app_at(&dir, "a.md", text, None);
    write_at(&dir, "blob.bin", &[0xff, 0xfe, 0x00, 0x80]);
    follow(&mut app);
    assert_eq!(notice(&app), "Open failed: not an editable document");
    assert_nothing_opened(&app, &dir.path().join("a.md"), text, "binary");
}

// traceability: untraced - links-file1 R7 (#1327) post-v1, outside the v1 feature manifest.
// mutant: drop the `if is_relative_file_link` guard so every validate refusal goes to open_file_link; ftp, mailto and the other Restricted rows report "unsupported target" instead of "restricted trust".
#[test]
fn lf07_web_links_and_restricted_trust_refusals_are_unchanged() {
    let dir = ScratchDir::new("file-link-web");
    let url = "https://example.com/x";
    let mut app = app_at(&dir, "a.md", "[x](https://example.com/x)\n", None);
    app.link_trust = WorkspaceTrust::Trusted;
    follow(&mut app);
    assert_eq!(
        app.link_confirmation
            .as_ref()
            .map(|(shown, _)| shown.as_str()),
        Some(url),
        "a web link still asks first"
    );
    assert!(app.link_pending.is_none());
    assert!(app.tabs.parked.is_empty());

    for (target, trust, reason) in [
        ("ftp://example.com/", WorkspaceTrust::Trusted, UNSUPPORTED),
        (
            "https://user@example.com/",
            WorkspaceTrust::Trusted,
            UNSUPPORTED,
        ),
        (
            "https://example.com/x",
            WorkspaceTrust::Restricted,
            RESTRICTED,
        ),
        ("ftp://example.com/", WorkspaceTrust::Restricted, RESTRICTED),
        ("mailto:x@y", WorkspaceTrust::Restricted, RESTRICTED),
        ("/etc/hosts", WorkspaceTrust::Restricted, RESTRICTED),
        ("~/x.md", WorkspaceTrust::Restricted, RESTRICTED),
        ("a b.md", WorkspaceTrust::Restricted, RESTRICTED),
    ] {
        let case = format!("{target} under {trust:?}");
        let dir = ScratchDir::new("file-link-web");
        let text = format!("[x]({target})\n");
        let mut app = app_at(&dir, "a.md", &text, None);
        app.link_trust = trust;
        follow(&mut app);
        assert_eq!(notice(&app), reason, "{case}");
        assert_nothing_opened(&app, &dir.path().join("a.md"), &text, &case);
        assert_opener_untouched(&app, &case);
    }
}

/// Switches to the tab on `path`.
fn activate(app: &mut EditorApp, path: &Path) {
    let wanted = Some(canonical(path));
    for _ in 0..=app.tabs.parked.len() {
        if active_path(app) == wanted {
            return;
        }
        app.handle_key("ctrl+page-up");
    }
    panic!("no tab on {}", path.display());
}

// traceability: untraced - links-file1 R1 second hop (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete `retain_app!(file_link_workspace_root)` in exchange_tab_driver; the second hop reports "Open Link blocked: link leaves the workspace".
#[test]
fn lf08_explicit_workspace_root_still_allows_the_second_hop() {
    for via_link in [true, false] {
        let case = if via_link {
            "link hop"
        } else {
            "Open Document"
        };
        let dir = ScratchDir::new("file-link-hop");
        let root = Some(dir.path().join("ws"));
        let mut app = app_at(&dir, "ws/a.md", "[hop](sub/b.md)\n", root);
        let second = write_at(&dir, "ws/sub/b.md", b"[up](../c.md)\n");
        let third = write_at(&dir, "ws/c.md", b"Third\n");
        if via_link {
            follow(&mut app);
        } else {
            open_from_palette(&mut app, &second);
        }
        assert_eq!(active_path(&app), Some(canonical(&second)), "{case}");
        follow(&mut app);
        assert_eq!(
            notice(&app),
            "Tab 3/3; Ctrl+PageUp/PageDown switch, Ctrl+W close"
        );
        assert_eq!(active_path(&app), Some(canonical(&third)), "{case}");
        assert_eq!(source(&app), "Third\n", "{case}");
        assert_eq!(app.tabs.parked.len(), 2, "{case}");
    }
}

// traceability: untraced - links-file1 R3 containment across tabs (#1327) post-v1, outside the v1 feature manifest.
// mutant: delete `retain_app!(file_link_workspace_root)` in exchange_tab_driver; the tab opened after launch widens its root to the outer config directory and opens secret.md.
#[test]
fn lf08_explicit_workspace_root_is_not_widened_by_an_outer_config_in_a_later_tab() {
    for via_link in [true, false] {
        for close_launch_tab in [false, true] {
            let case = format!("via_link={via_link} close_launch_tab={close_launch_tab}");
            let dir = ScratchDir::new("file-link-outer");
            let root = Some(dir.path().join("outer/ws"));
            let mut app = app_at(&dir, "outer/ws/a.md", "[hop](b.md)\n", root);
            let first = dir.path().join("outer/ws/a.md");
            let escape = "[escape](../secret.md)\n";
            let second = write_at(&dir, "outer/ws/b.md", escape.as_bytes());
            let secret = write_at(&dir, "outer/secret.md", b"Secret\n");
            let config = crate::config_loader::workspace_config_path(&dir.path().join("outer"));
            std::fs::create_dir_all(config.parent().expect("config parent"))
                .expect("config directory");
            std::fs::write(&config, b"").expect("config file");
            if via_link {
                follow(&mut app);
            } else {
                open_from_palette(&mut app, &second);
            }
            assert_eq!(active_path(&app), Some(canonical(&second)), "{case}");
            if close_launch_tab {
                activate(&mut app, &first);
                app.handle_key("ctrl+w");
                assert!(app.tabs.parked.is_empty(), "{case}: launch tab closed");
            } else {
                // A round trip through the launch tab must not lose the root either.
                activate(&mut app, &first);
                activate(&mut app, &second);
            }
            assert_eq!(active_path(&app), Some(canonical(&second)), "{case}");
            let tabs = app.tabs.parked.len();
            follow(&mut app);
            assert_eq!(
                notice(&app),
                "Open Link blocked: link leaves the workspace",
                "{case}"
            );
            assert_eq!(active_path(&app), Some(canonical(&second)), "{case}");
            assert_eq!(source(&app), escape, "{case}");
            assert_eq!(app.tabs.parked.len(), tabs, "{case}: a tab opened");
            assert_eq!(std::fs::read(&secret).expect("secret file"), b"Secret\n");
        }
    }
}
