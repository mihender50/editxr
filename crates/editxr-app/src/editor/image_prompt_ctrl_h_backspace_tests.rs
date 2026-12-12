//! `R1116-471-CHBS-01..04`: `Ctrl+H` in the Generate Image prompt aliases the existing `Backspace` route.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::find::{self, FindStep};
use editxr_core::save_as::{self, SaveAsStep};
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_document::{BufferRevision, History};
use editxr_imagegen::provider::MAX_PROMPT_CHARS;
use editxr_imagegen::{ImageError, ImageProvider};

use super::super::tests::create_test_app;
use super::*;

struct RecordingProvider {
    calls: Arc<AtomicUsize>,
}

impl ImageProvider for RecordingProvider {
    fn generate(
        &self,
        _request: &editxr_imagegen::ImageRequest,
        _cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        let info = editxr_imagegen::image_check::inspect(&bytes).expect("valid stub PNG");
        Ok(GeneratedImage {
            bytes,
            info,
            model_version: None,
        })
    }
}

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = editxr_terminal::decode_event(&event) else {
        panic!("decode_event produced no key for {code:?} {modifiers:?} {kind:?}");
    };
    app.handle_key(&name);
    name
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    press_decoded_kind(app, code, modifiers, KeyEventKind::Press)
}

fn type_decoded(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            press_decoded(app, KeyCode::Char(' '), KeyModifiers::NONE);
        } else {
            press_decoded(app, KeyCode::Char(ch), KeyModifiers::NONE);
        }
    }
}

fn open_image_prompt_via_palette(app: &mut EditorApp) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open empty"
    );
    app.notification = None;
}

fn open_doc_via_palette(app: &mut EditorApp, path: &Path) {
    press_decoded(app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    app.command_palette.set_query("open document");
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
    type_decoded(app, path.to_str().unwrap());
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
}

fn prompt_text(app: &EditorApp) -> &str {
    match &app.image_generation.phase {
        Phase::Prompt(text) => text,
        Phase::Idle => panic!("expected open Generate Image prompt, found Phase::Idle"),
        Phase::Consent { .. } => {
            panic!("expected open Generate Image prompt, found Phase::Consent")
        }
        Phase::Flight(_) => panic!("expected open Generate Image prompt, found Phase::Flight"),
        Phase::Fallback { .. } => {
            panic!("expected open Generate Image prompt, found Phase::Fallback")
        }
        Phase::Disposition { .. } => {
            panic!("expected open Generate Image prompt, found Phase::Disposition")
        }
    }
}

type TabSnap = (
    Option<DocumentKey>,
    Option<PathKey>,
    PathBuf,
    Vec<u8>,
    Vec<u8>,
    bool,
    (BufferRevision, BufferRevision),
    (usize, usize),
    (Option<usize>, Option<usize>),
    (usize, bool),
    History,
);

#[derive(Debug, PartialEq, Eq)]
struct ImagePromptFullSnapshot {
    tabs: Vec<TabSnap>,
    active_tab: usize,
    parked_count: usize,
    tab_generation: u64,
    open_prompt: Option<String>,
    find_query: Option<String>,
    save_as_destination: Option<String>,
    export_prompt: Option<(editxr_core::export::ExportFormat, String)>,
    clipboard: Option<String>,
    notification: Option<String>,
    worker_occupied: bool,
    provider_calls: usize,
    credential_lookups: usize,
}

fn full_snapshot(
    app: &EditorApp,
    calls: &Arc<AtomicUsize>,
    lookups: &Arc<AtomicUsize>,
) -> ImagePromptFullSnapshot {
    let tabs = (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            let resolved = tab.session.resolved_path().to_path_buf();
            let disk = std::fs::read(&resolved).expect("tab fixture disk bytes readable");
            (
                tab.editor_state.document_key,
                tab.editor_state.path_key.clone(),
                resolved,
                tab.document_bytes(),
                disk,
                tab.editor_state.document.is_clean(),
                (
                    tab.editor_state.document.revision(),
                    tab.editor_state.document.saved_revision(),
                ),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                (tab.scroll_offset, tab.user_scrolled),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect();
    ImagePromptFullSnapshot {
        tabs,
        active_tab: app.tabs.active,
        parked_count: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        open_prompt: app.tabs.open_prompt.clone(),
        find_query: app.find_query.clone(),
        save_as_destination: app.save_as_destination.clone(),
        export_prompt: app.export_prompt.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        worker_occupied: app.image_generation.worker.occupied(),
        provider_calls: calls.load(Ordering::SeqCst),
        credential_lookups: lookups.load(Ordering::SeqCst),
    }
}

fn two_dirty_tabs_with_stub() -> (
    EditorApp,
    crate::testutil::ScratchDir,
    PathBuf,
    PathBuf,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let (mut app, dir) = create_test_app("Alpha e\u{301}cole\nrow two\nrow three\n");
    let a = app.session.resolved_path().to_path_buf();

    let b_raw = dir.write("b-漢字.md", "Beta 漢字\nsecond row\nthird row\n".as_bytes());
    open_doc_via_palette(&mut app, &b_raw);
    let b = std::fs::canonicalize(&b_raw).unwrap();
    app.handle_key("b");
    app.scroll_offset = 1;

    app.handle_key("alt+1");
    app.handle_key("a");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard
        .set_internal_buffer("seeded-image-prompt-clipboard-文");

    let calls = Arc::new(AtomicUsize::new(0));
    let lookups = Arc::new(AtomicUsize::new(0));
    let lookup_count = Arc::clone(&lookups);
    app.image_generation.worker = EditorImageWorker::recording_stub(
        Arc::new(RecordingProvider {
            calls: Arc::clone(&calls),
        }),
        Arc::new(move || {
            lookup_count.fetch_add(1, Ordering::SeqCst);
            Ok(StubCredential::Ready)
        }),
    );
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    (app, dir, a, b, calls, lookups)
}

fn assert_chbs_01_interior_caret(alias_app: &mut EditorApp, ref_app: &mut EditorApp) {
    // Interior caret: move left 3 clusters (before " hi"), then test Ctrl+H Press and Repeat.
    for app in [&mut *alias_app, &mut *ref_app] {
        for _ in 0..3 {
            press_decoded(app, KeyCode::Left, KeyModifiers::NONE);
        }
        assert_eq!(app.image_generation.prompt_caret, Some(6));
    }
    press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(prompt_text(alias_app), "sunse hi");
    assert_eq!(alias_app.image_generation.prompt_caret, Some(5));
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );

    press_decoded_kind(
        alias_app,
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    press_decoded_kind(
        ref_app,
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(prompt_text(alias_app), "suns hi");
    assert_eq!(alias_app.image_generation.prompt_caret, Some(4));
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );
}

fn assert_chbs_01_cap_and_notice_recovery(alias_app: &mut EditorApp, ref_app: &mut EditorApp) {
    // Prompt cap (MAX_PROMPT_CHARS) and PROMPT_LIMIT_NOTICE recovery at tail caret.
    let cap_prefix = "界".repeat(MAX_PROMPT_CHARS - 1);
    let capped = format!("{cap_prefix}z");
    for app in [&mut *alias_app, &mut *ref_app] {
        app.image_generation.phase = Phase::Prompt(capped.clone());
        app.image_generation.prompt_caret = None;
        app.handle_key("q");
        assert_eq!(prompt_text(app).chars().count(), MAX_PROMPT_CHARS);
        assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));
    }
    press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(prompt_text(alias_app), cap_prefix);
    assert_eq!(prompt_text(alias_app).chars().count(), MAX_PROMPT_CHARS - 1);
    assert_eq!(alias_app.notification, None);
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(alias_app.notification, ref_app.notification);

    alias_app.handle_key("a");
    ref_app.handle_key("a");
    assert_eq!(prompt_text(alias_app).chars().count(), MAX_PROMPT_CHARS);
    assert!(prompt_text(alias_app).ends_with('a'));
    assert_eq!(alias_app.notification, None);
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
}

// mutant: M1 omit "ctrl+h" from the "backspace" arm in EditorApp::generation_prompt_key in crates/editxr-app/src/editor/image_generation.rs.
// traceability: untraced - R1116-471-CHBS-01, R1116-471-CHBS-04 (#471) decoded Ctrl+H Press and Repeat match Backspace at tail and interior carets with an independent expected ASCII deletion assertion, prompt cap deletion, and limit-notice recovery; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1116_471_chbs_01_decoded_alias_matches_backspace() {
    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(editxr_terminal::decode_event(&release_event), None);

    let (mut alias_app, _alias_dir, _a1, _b1, alias_calls, alias_lookups) =
        two_dirty_tabs_with_stub();
    let (mut ref_app, _ref_dir, _a2, _b2, ref_calls, ref_lookups) = two_dirty_tabs_with_stub();

    for app in [&mut alias_app, &mut ref_app] {
        open_image_prompt_via_palette(app);
        type_decoded(app, "sunset hill");
        app.notification = Some("keep-image-prompt-notice".to_owned());
    }

    assert_eq!(
        press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL),
        "ctrl+h"
    );
    assert_eq!(
        press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE),
        "backspace"
    );
    assert_eq!(
        prompt_text(&alias_app),
        "sunset hil",
        "Ctrl+H Press must remove one trailing ASCII character from Generate Image prompt"
    );
    assert_eq!(alias_app.image_generation.prompt_caret, None);
    assert_eq!(
        alias_app.notification.as_deref(),
        Some("keep-image-prompt-notice")
    );
    assert_eq!(prompt_text(&alias_app), prompt_text(&ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );
    assert_eq!(alias_app.notification, ref_app.notification);

    assert_eq!(
        press_decoded_kind(
            &mut alias_app,
            KeyCode::Char('h'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        ),
        "ctrl+h"
    );
    assert_eq!(
        press_decoded_kind(
            &mut ref_app,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ),
        "backspace"
    );
    assert_eq!(
        prompt_text(&alias_app),
        "sunset hi",
        "Ctrl+H Repeat must remove the next trailing ASCII character"
    );
    assert_eq!(prompt_text(&alias_app), prompt_text(&ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );

    assert_chbs_01_interior_caret(&mut alias_app, &mut ref_app);
    assert_chbs_01_cap_and_notice_recovery(&mut alias_app, &mut ref_app);

    assert_eq!(alias_calls.load(Ordering::SeqCst), 0);
    assert_eq!(alias_lookups.load(Ordering::SeqCst), 0);
    assert_eq!(ref_calls.load(Ordering::SeqCst), 0);
    assert_eq!(ref_lookups.load(Ordering::SeqCst), 0);
}

fn assert_chbs_02_cap_boundary_pair(
    alias_app: &mut EditorApp,
    ref_app: &mut EditorApp,
    cap_chars: usize,
    below_cap_chars: usize,
) {
    // Boundary pair at MAX_PROMPT_CHARS / MAX_PROMPT_CHARS - 1: caret at Some(0) is a no-op
    // that preserves PROMPT_LIMIT_NOTICE, while interior caret Some(3) deletes one CJK scalar
    // to MAX_PROMPT_CHARS - 1 and retires PROMPT_LIMIT_NOTICE.
    let full_cjk = "界".repeat(cap_chars);
    for app in [&mut *alias_app, &mut *ref_app] {
        app.image_generation.phase = Phase::Prompt(full_cjk.clone());
        app.image_generation.prompt_caret = None;
        app.handle_key("z");
        assert_eq!(prompt_text(app).chars().count(), cap_chars);
        assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));
        press_decoded(app, KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(app.image_generation.prompt_caret, Some(0));
    }
    press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(prompt_text(alias_app).chars().count(), cap_chars);
    assert_eq!(alias_app.image_generation.prompt_caret, Some(0));
    assert_eq!(alias_app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(alias_app.notification, ref_app.notification);

    for app in [&mut *alias_app, &mut *ref_app] {
        press_decoded(app, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(app.image_generation.prompt_caret, Some("界".len()));
    }
    press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(prompt_text(alias_app).chars().count(), below_cap_chars);
    assert_eq!(alias_app.image_generation.prompt_caret, Some(0));
    assert_eq!(alias_app.notification, None);
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );
}

fn assert_chbs_02_unicode_clusters(alias_app: &mut EditorApp, ref_app: &mut EditorApp, a: &Path) {
    // Unicode extended grapheme clusters (combining mark, CJK, ZWJ family, 4-byte emoji)
    // at interior caret and at end-of-prompt.
    let zwj_family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    let unicode_seed = format!("ae\u{0301}漢{zwj_family}🦀z");
    for app in [&mut *alias_app, &mut *ref_app] {
        app.image_generation.phase = Phase::Prompt(unicode_seed.clone());
        app.image_generation.prompt_caret = None;
        app.notification = Some("keep-image-prompt-notice".to_owned());
        // Move left twice: before '🦀' and 'z', so caret sits right after zwj_family.
        press_decoded(app, KeyCode::Left, KeyModifiers::NONE);
        press_decoded(app, KeyCode::Left, KeyModifiers::NONE);
    }

    // Delete ZWJ family at interior caret via Ctrl+H Press.
    press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(prompt_text(alias_app), "ae\u{0301}漢🦀z");
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        Some("ae\u{0301}漢".len())
    );
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );

    // Delete CJK '漢' at interior caret via Ctrl+H Repeat.
    press_decoded_kind(
        alias_app,
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    press_decoded_kind(
        ref_app,
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(prompt_text(alias_app), "ae\u{0301}🦀z");
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        Some("ae\u{0301}".len())
    );
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );

    // Delete combining sequence 'e\u{0301}' at interior caret via Ctrl+H Press.
    press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(prompt_text(alias_app), "a🦀z");
    assert_eq!(alias_app.image_generation.prompt_caret, Some(1));
    assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
    assert_eq!(
        alias_app.image_generation.prompt_caret,
        ref_app.image_generation.prompt_caret
    );

    // Move to end and peel remaining clusters ('z', '🦀', 'a') to empty.
    for app in [&mut *alias_app, &mut *ref_app] {
        press_decoded(app, KeyCode::End, KeyModifiers::NONE);
        assert_eq!(app.image_generation.prompt_caret, None);
    }
    for expected in ["a🦀", "a", ""] {
        press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
        press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(prompt_text(alias_app), expected);
        assert_eq!(alias_app.image_generation.prompt_caret, None);
        assert_eq!(prompt_text(alias_app), prompt_text(ref_app));
        assert_eq!(alias_app.tabs.parked.len(), 1);
        assert_eq!(
            (alias_app.tabs.active, alias_app.session.resolved_path()),
            (0, a)
        );
    }
}

// mutant: M2 map "ctrl+h" to "enter" (or invoke confirm) in EditorApp::generation_prompt_key in crates/editxr-app/src/editor/image_generation.rs.
// traceability: untraced - R1116-471-CHBS-02, R1116-471-CHBS-04 (#471) empty, combining, ZWJ, CJK, and multibyte boundaries at tail and interior carets match Backspace without confirming, closing, or mutating document/clipboard/tabs/history/disk/worker state; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1116_471_chbs_02_boundaries_and_preservation() {
    let (mut alias_app, dir, a, _b, alias_calls, alias_lookups) = two_dirty_tabs_with_stub();
    let (mut ref_app, _ref_dir, _ra, _rb, ref_calls, ref_lookups) = two_dirty_tabs_with_stub();
    let extra_file = dir.write("extra-文.md", "Extra 文\nrow two\n".as_bytes());
    let extra_disk_before = std::fs::read(&extra_file).unwrap();

    alias_app.notification = Some("keep-image-prompt-notice".to_owned());
    let snap_before = full_snapshot(&alias_app, &alias_calls, &alias_lookups);
    assert!(
        !snap_before.tabs[0].10.applied().is_empty()
            && !snap_before.tabs[0].10.redoable().is_empty()
    );
    assert!(!snap_before.tabs[0].5 && !snap_before.tabs[1].5);

    open_image_prompt_via_palette(&mut alias_app);
    open_image_prompt_via_palette(&mut ref_app);
    alias_app.notification = Some("keep-image-prompt-notice".to_owned());
    ref_app.notification = Some("keep-image-prompt-notice".to_owned());

    // 1. Empty prompt: Ctrl+H Press and Repeat stay empty and open without confirming or closing.
    press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(prompt_text(&alias_app), "");
    assert_eq!(alias_app.image_generation.prompt_caret, None);
    assert_eq!(prompt_text(&alias_app), prompt_text(&ref_app));

    press_decoded_kind(
        &mut alias_app,
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    press_decoded_kind(
        &mut ref_app,
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(prompt_text(&alias_app), "");
    assert_eq!(alias_app.image_generation.prompt_caret, None);
    assert_eq!(prompt_text(&alias_app), prompt_text(&ref_app));

    assert_chbs_02_cap_boundary_pair(
        &mut alias_app,
        &mut ref_app,
        MAX_PROMPT_CHARS,
        MAX_PROMPT_CHARS - 1,
    );
    assert_chbs_02_unicode_clusters(&mut alias_app, &mut ref_app, a.as_path());

    press_decoded(&mut alias_app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(matches!(alias_app.image_generation.phase, Phase::Idle));
    assert_eq!(
        full_snapshot(&alias_app, &alias_calls, &alias_lookups),
        snap_before
    );
    assert_eq!(std::fs::read(&extra_file).unwrap(), extra_disk_before);
    assert_eq!(ref_calls.load(Ordering::SeqCst), 0);
    assert_eq!(ref_lookups.load(Ordering::SeqCst), 0);
}

// mutant: M3 map printable "h" to "backspace" in EditorApp::generation_prompt_key in crates/editxr-app/src/editor/image_generation.rs.
// traceability: untraced - R1116-471-CHBS-03, R1116-471-CHBS-04 (#471) printable h appends to the Generate Image prompt, Ctrl+H Release yields None, closed prompt and non-prompt phases ignore Ctrl+H, higher-priority modals shield the prompt, and core helpers remain unchanged; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1116_471_chbs_03_closed_and_shielded_routes() {
    assert_eq!(
        save_as::prompt_step_for_key("ctrl+h", "notes.md"),
        SaveAsStep::Ignore
    );
    assert_eq!(find::find_intent_for_key("ctrl+h"), None);
    assert_eq!(find::prompt_step_for_key("ctrl+h", "fox"), FindStep::Ignore);

    let (mut app, _dir, _a, _b, calls, lookups) = two_dirty_tabs_with_stub();
    let closed_snap = full_snapshot(&app, &calls, &lookups);

    // 1. Closed prompt (Phase::Idle): Ctrl+H does not open the image prompt or mutate editor state.
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(full_snapshot(&app, &calls, &lookups), closed_snap);

    // 2. Printable 'h' (Press/Repeat) and 'H' (SHIFT) append at tail and interior carets.
    open_image_prompt_via_palette(&mut app);
    type_decoded(&mut app, "sky ");
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
    press_decoded_kind(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    press_decoded(&mut app, KeyCode::Char('H'), KeyModifiers::SHIFT);
    assert_eq!(
        prompt_text(&app),
        "sky hhH",
        "printable h (Press/Repeat) and H must append to the Generate Image prompt rather than delete"
    );

    press_decoded(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(app.image_generation.prompt_caret, Some(6));
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
    assert_eq!(prompt_text(&app), "sky hhhH");
    assert_eq!(app.image_generation.prompt_caret, Some(7));

    // 3. Higher-priority owners shield Phase::Prompt and its interior caret from Ctrl+H.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(prompt_text(&app), "sky hhhH");
    assert_eq!(app.image_generation.prompt_caret, Some(7));
    app.exit_phase = ExitPhase::Editing;

    app.recovery_diagnostic = Some("recovery notice".to_owned());
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(prompt_text(&app), "sky hhhH");
    assert_eq!(app.image_generation.prompt_caret, Some(7));

    app.save_as_destination = Some("draft.md".to_owned());
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(app.save_as_destination.as_deref(), Some("draft.md"));
    assert_eq!(prompt_text(&app), "sky hhhH");
    assert_eq!(app.image_generation.prompt_caret, Some(7));
    app.save_as_destination = None;

    app.find_query = Some("needle".to_owned());
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(app.find_query.as_deref(), Some("needl"));
    assert_eq!(prompt_text(&app), "sky hhhH");
    assert_eq!(app.image_generation.prompt_caret, Some(7));
    app.find_query = None;

    // 4. Once shielding modals are closed, Ctrl+H acts on Phase::Prompt at the interior caret.
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(prompt_text(&app), "sky hhH");
    assert_eq!(app.image_generation.prompt_caret, Some(6));

    // 5. Phase::Consent ignores Ctrl+H without granting consent, reopening the prompt, or calling worker.
    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
}
