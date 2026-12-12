//! R1147 PRR-01..03: public preview target ordering and its real overlay route.
use super::{
    build_preview_lines, parse_definition_result, LspDefinitionOverlay, LspDefinitionResult,
    LspDefinitionTarget, MAX_LSP_PREVIEW_LINES, MAX_LSP_PREVIEW_LINE_CHARS,
};
use editxr_document::{DocumentRope, DocumentState};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn target(start: (u32, u32), end: (u32, u32)) -> LspDefinitionTarget {
    LspDefinitionTarget {
        uri: String::new(),
        start_line: start.0,
        start_char: start.1,
        end_line: end.0,
        end_char: end.1,
    }
}

// traceability: untraced - PRR-01 public constructible target boundary is post-v1 #661; manifest outside slice scope.
// mutant: M1 remove ordering guard; M2 compare only line numbers.
#[test]
fn prr_01_direct_reversed_targets_are_refused() {
    for (text, start, end) in [
        ("abcd\nefgh\n", (0, 3), (0, 1)),
        ("abcd\nefgh\n", (1, 1), (0, 3)),
        ("a😀z\r\nbe\u{301}\r\n", (0, 3), (0, 1)),
        ("a😀z\r\nbe\u{301}\r\n", (1, 2), (0, 3)),
    ] {
        let bytes = text.as_bytes().to_vec();
        let before = bytes.clone();
        assert_eq!(
            build_preview_lines(&bytes, &target(start, end)),
            Err("target range is reversed".to_owned()),
            "individually valid endpoints {start:?} -> {end:?}"
        );
        assert_eq!(bytes, before);
    }
}

// traceability: untraced - PRR-02 established zero-width/UTF-16/bounds/limits controls for #661, no manifest edit authorized.
// mutant: M3 use >= and reject equal endpoints; M4 move reversal check before UTF-8 admission.
#[test]
fn prr_02_valid_ranges_and_error_precedence() {
    let text = "a😀z\r\nbe\u{301}\r\n";
    for (start, end, expected) in [
        (
            (0, 1),
            (0, 3),
            vec!["    1 | a😀z", "    2 | be\u{301}", "    3 | "],
        ),
        (
            (0, 3),
            (1, 2),
            vec!["    1 | a😀z", "    2 | be\u{301}", "    3 | "],
        ),
        (
            (0, 3),
            (0, 3),
            vec!["    1 | a😀z", "    2 | be\u{301}", "    3 | "],
        ),
        ((2, 0), (2, 0), vec!["    3 | "]),
    ] {
        assert_eq!(
            build_preview_lines(text.as_bytes(), &target(start, end)),
            Ok(expected.into_iter().map(str::to_owned).collect())
        );
    }
    assert_eq!(
        build_preview_lines(b"", &target((0, 0), (0, 0))),
        Ok(vec!["    1 | ".to_owned()])
    );
    for (start, end) in [((0, 0), (0, 0)), ((1, 0), (0, 0))] {
        assert_eq!(
            build_preview_lines(&[0xff], &target(start, end)),
            Err("target is not UTF-8 text".to_owned())
        );
    }
    for (start, end, why) in [
        ((0, 2), (0, 3), "target range is outside the line"),
        ((0, 0), (0, 2), "target range is outside the line"),
        ((0, 0), (0, 9), "target range is outside the line"),
        ((0, 0), (3, 0), "target range is outside the file"),
    ] {
        assert_eq!(
            build_preview_lines(text.as_bytes(), &target(start, end)),
            Err(why.to_owned())
        );
    }
    for count in [MAX_LSP_PREVIEW_LINES, MAX_LSP_PREVIEW_LINES + 1] {
        let lines = build_preview_lines("line\n".repeat(count).as_bytes(), &target((0, 0), (0, 0)))
            .unwrap();
        assert_eq!(lines.len(), MAX_LSP_PREVIEW_LINES);
    }
    for count in [MAX_LSP_PREVIEW_LINE_CHARS, MAX_LSP_PREVIEW_LINE_CHARS + 1] {
        let raw = format!("\x1b[31m{}\x1b[0m\x07", "😀".repeat(count));
        let lines = build_preview_lines(raw.as_bytes(), &target((0, 0), (0, 0))).unwrap();
        assert_eq!(
            lines,
            vec![format!(
                "    1 | {}",
                "😀".repeat(MAX_LSP_PREVIEW_LINE_CHARS)
            )]
        );
    }
    let wire = editxr_ipc::json::JsonValue::parse("{\"uri\":\"file:///unused\",\"range\":{\"start\":{\"line\":0,\"character\":2},\"end\":{\"line\":0,\"character\":1}}}").unwrap();
    assert!(
        parse_definition_result(Some(&wire)).is_err(),
        "wire-level refusal is an already-green control"
    );
}

static NEXT: AtomicU64 = AtomicU64::new(0);
struct OwnedDir(PathBuf);
impl OwnedDir {
    fn new() -> Self {
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-prr-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for OwnedDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

// traceability: untraced - PRR-03 real overlay.select refuses public invalid range without buffer/disk mutation (#661).
// mutant: M1 remove build_preview_lines ordering guard so overlay exposes reversed target lines.
#[test]
fn prr_03_overlay_has_no_partial_preview() {
    let dir = OwnedDir::new();
    let file = dir.0.join("owned.md");
    std::fs::write(&file, b"disk version stays untouched\n").unwrap();
    let doc = DocumentState::new(DocumentRope::from_bytes("alpha😀\r\nbeta\n".as_bytes()).unwrap());
    let before = doc.clone();
    let disk = std::fs::read(&file).unwrap();
    let mut targets = vec![
        target((0, 0), (0, 1)),
        target((0, 7), (0, 1)),
        target((1, 2), (0, 1)),
    ];
    for t in &mut targets {
        t.uri = super::file_uri_for(&file);
    }
    let mut overlay = LspDefinitionOverlay::new(LspDefinitionResult {
        revision: doc.revision(),
        workspace_root: dir.0.clone(),
        doc_path: file,
        targets,
    });
    overlay.select(|| doc.rope().to_bytes()).unwrap();
    assert!(
        overlay.preview_lines()[0].contains("alpha😀"),
        "current buffer, not disk"
    );
    for expected_selection in [1, 2] {
        overlay.move_selection(true);
        assert_eq!(overlay.selected(), expected_selection);
        assert_eq!(
            overlay.select(|| doc.rope().to_bytes()),
            Err("LSP definition unavailable: target range is reversed".to_owned())
        );
        assert!(overlay.preview_lines().is_empty());
        assert_eq!(
            overlay.notice.as_deref(),
            Some("LSP definition unavailable: target range is reversed")
        );
        assert!(overlay
            .render_lines()
            .iter()
            .any(|line| line == "LSP definition unavailable: target range is reversed"));
        assert!(overlay
            .render_lines()
            .iter()
            .all(|line| !line.starts_with("Preview (") && !line.contains("alpha😀")));
        assert_eq!(overlay.revision(), doc.revision());
        assert_eq!(
            doc, before,
            "bytes/revision/history/clean state remain unchanged"
        );
        assert_eq!(std::fs::read(dir.0.join("owned.md")).unwrap(), disk);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}
