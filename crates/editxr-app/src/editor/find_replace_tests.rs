//! find-replace1 (#1328): literal Replace and Replace All in the Find prompt.
use super::tests::create_test_app;
use super::*;
use crate::testutil::ScratchDir;
use editxr_core::find_replace::MAX_FIND_MATCHES;

fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        let key = if ch == ' ' {
            "space".to_owned()
        } else {
            ch.to_string()
        };
        app.handle_key(&key);
    }
}

/// Opens the prompt through its palette command and checks the command exists.
fn open_from_palette(app: &mut EditorApp, title: &str, id: &str) {
    app.open_command_palette();
    app.command_palette.set_query(title);
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|command| command.id.as_str()),
        Some(id),
        "the palette offers {title}"
    );
    app.handle_key("enter");
    assert_eq!(
        app.find_query.as_deref(),
        Some(""),
        "{title} opens the prompt"
    );
}

/// Opens `Find and Replace` (or `Replace All`), types both fields and leaves the
/// Replace field focused.
fn open_with(app: &mut EditorApp, all: bool, query: &str, replacement: &str) {
    if all {
        open_from_palette(app, "Replace All", "find.replace_all");
    } else {
        open_from_palette(app, "Find and Replace", "find.replace");
    }
    type_text(app, query);
    app.handle_key("tab");
    type_text(app, replacement);
    assert_eq!(app.find_query.as_deref(), Some(query));
    assert_eq!(replacement_text(app), replacement);
}

fn replacement_text(app: &EditorApp) -> String {
    app.find_replace
        .as_ref()
        .map(|field| field.text.clone())
        .expect("the Replace field is present")
}

fn source(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("utf-8 document")
}

fn notice(app: &EditorApp) -> &str {
    app.find_notice.as_deref().unwrap_or_default()
}

fn caret_byte(app: &EditorApp) -> usize {
    app.current_byte_offset()
}

/// An editor on a file with exactly these bytes (BOM and CRLF included).
fn app_with_bytes(dir: &ScratchDir, bytes: &[u8]) -> EditorApp {
    let path = dir.write("doc.md", bytes);
    let (session, document) = Session::open(&path).expect("fixture document opens");
    let options = OpenOptions {
        path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new(session, &document, &options)
}

// traceability: untraced - find-replace1 R1 (#1328) post-v1, outside the v1 feature manifest.
// mutant: make Enter in the Replace field fall through to Find (delete the `"enter" if field.focused` arm of handle_replace_key); the text stays "a cat, a cat" and the notice is "Match 1 of 2".
#[test]
fn fr01_enter_in_the_replace_field_replaces_one_match_and_moves_to_the_next() {
    let (mut app, _dir) = create_test_app("a cat, a cat\n");
    let revision = app.editor_state.document.revision();
    open_with(&mut app, false, "cat", "dog");
    app.handle_key("enter");
    assert_eq!(source(&app), "a dog, a cat\n");
    assert_eq!(notice(&app), "Replaced 1; 1 left");
    assert_eq!(caret_byte(&app), 9, "the caret is on the next match");
    app.handle_key("enter");
    assert_eq!(source(&app), "a dog, a dog\n");
    assert_eq!(notice(&app), "Replaced 1; 0 left");
    assert_eq!(
        caret_byte(&app),
        12,
        "no match is left: after the replacement"
    );
    assert_eq!(
        app.editor_state.document.revision().get(),
        revision.get() + 2,
        "one revision per replace"
    );
    app.handle_key("enter");
    assert_eq!(source(&app), "a dog, a dog\n");
    assert_eq!(notice(&app), "Replace: no match");
    assert!(app.find_query.is_some(), "the prompt stays open");
    // Each replace is its own undo step.
    app.handle_key("esc");
    app.handle_key("ctrl+z");
    assert_eq!(source(&app), "a dog, a cat\n");
    app.handle_key("ctrl+z");
    assert_eq!(source(&app), "a cat, a cat\n");
}

// traceability: untraced - find-replace1 R1 target choice (#1328) post-v1, outside the v1 feature manifest.
// mutant: change `found.start >= caret` to `>` in replace_one; with the caret on a match start the second match is replaced first ("cat dog cat").
#[test]
fn fr01_the_match_at_the_caret_is_replaced_first_and_the_end_wraps_to_the_top() {
    let (mut app, _dir) = create_test_app("cat cat cat\n");
    open_with(&mut app, false, "cat", "dog");
    assert_eq!(caret_byte(&app), 0);
    app.handle_key("enter");
    assert_eq!(source(&app), "dog cat cat\n");
    assert_eq!((caret_byte(&app), notice(&app)), (4, "Replaced 1; 2 left"));
    app.handle_key("enter");
    assert_eq!(source(&app), "dog dog cat\n");
    assert_eq!((caret_byte(&app), notice(&app)), (8, "Replaced 1; 1 left"));

    // A caret past the last match takes the first match in the document.
    let (mut app, _dir) = create_test_app("cat cat end\n");
    app.cursor_col = 9;
    open_with(&mut app, false, "cat", "dog");
    app.handle_key("enter");
    assert_eq!(source(&app), "dog cat end\n");
    assert_eq!((caret_byte(&app), notice(&app)), (4, "Replaced 1; 1 left"));

    // An empty replacement deletes the match.
    let (mut app, _dir) = create_test_app("a cat b\n");
    open_with(&mut app, false, "cat ", "");
    app.handle_key("enter");
    assert_eq!(source(&app), "a b\n");
    assert_eq!(notice(&app), "Replaced 1; 0 left");
}

// traceability: untraced - find-replace1 R2/R5 (#1328) post-v1, outside the v1 feature manifest.
// mutant: make replace_all call replace_one (replace only the first match); the text is "aaaa" and the notice "Replaced 1; 4 left".
#[test]
fn fr02_replace_all_is_one_undo_step_and_does_not_rescan_the_replacement() {
    for (all_command, from_search_field) in [(true, false), (false, false), (false, true)] {
        let case = format!("all_command={all_command} from_search_field={from_search_field}");
        let (mut app, _dir) = create_test_app("aaa\n");
        let revision = app.editor_state.document.revision();
        open_with(&mut app, all_command, "a", "aa");
        if all_command {
            app.handle_key("enter");
        } else {
            if from_search_field {
                app.handle_key("tab");
            }
            app.handle_key("alt+enter");
        }
        assert_eq!(source(&app), "aaaaaa\n", "{case}");
        assert_eq!(notice(&app), "Replaced 3", "{case}");
        assert_eq!(
            app.editor_state.document.revision().get(),
            revision.get() + 1,
            "{case}: the revision advances once"
        );
        assert_eq!(caret_byte(&app), 4, "{case}: start of the last replacement");
        assert!(app.find_query.is_some(), "{case}: the prompt stays open");
        app.handle_key("esc");
        app.handle_key("ctrl+z");
        assert_eq!(source(&app), "aaa\n", "{case}: one undo restores the text");
        app.handle_key("ctrl+z");
        assert_eq!(source(&app), "aaa\n", "{case}: nothing further to undo");
        app.handle_key("ctrl+y");
        assert_eq!(source(&app), "aaaaaa\n", "{case}: redo re-applies it");
    }
}

// traceability: untraced - find-replace1 R1/R5 (#1328) post-v1, outside the v1 feature manifest.
// mutant: make overlaps_inserted return false (search the inserted text again); on "aa" with a -> aaa the third Enter replaces inside the first replacement instead of reporting no match.
#[test]
fn fr05_a_replacement_that_contains_the_query_is_not_searched_again() {
    let (mut app, _dir) = create_test_app("aa\n");
    open_with(&mut app, true, "a", "aaa");
    app.handle_key("enter");
    assert_eq!(source(&app), "aaaaaa\n");
    assert_eq!(notice(&app), "Replaced 2");

    // One at a time: the count is of the matches the text had before the edit.
    let (mut app, _dir) = create_test_app("ab\n");
    open_with(&mut app, false, "a", "aaa");
    app.handle_key("enter");
    assert_eq!(source(&app), "aaab\n");
    assert_eq!(notice(&app), "Replaced 1; 0 left");
    assert_eq!(caret_byte(&app), 3, "nothing left: after the replacement");

    let (mut app, _dir) = create_test_app("aa\n");
    open_with(&mut app, false, "a", "aaa");
    app.handle_key("enter");
    assert_eq!(source(&app), "aaaa\n");
    assert_eq!(notice(&app), "Replaced 1; 1 left");
    assert_eq!(caret_byte(&app), 3, "the next original match");
    app.handle_key("enter");
    assert_eq!(source(&app), "aaaaaa\n");
    assert_eq!(notice(&app), "Replaced 1; 0 left");
    let revision = app.editor_state.document.revision();
    app.handle_key("enter");
    assert_eq!(
        notice(&app),
        "Replace: no match",
        "inserted text is no match"
    );
    assert_eq!(source(&app), "aaaaaa\n");
    assert_eq!(app.editor_state.document.revision(), revision);

    // Wrapping to the top does not land on inserted text either, and a match
    // that is half inserted text ("ab" from the inserted "a") is none.
    let (mut app, _dir) = create_test_app("ab-ab\n");
    app.cursor_col = 3;
    open_with(&mut app, false, "ab", "aab");
    app.handle_key("enter");
    assert_eq!(source(&app), "ab-aab\n");
    assert_eq!((notice(&app), caret_byte(&app)), ("Replaced 1; 1 left", 0));
    app.handle_key("enter");
    assert_eq!(source(&app), "aab-aab\n");
    assert_eq!(notice(&app), "Replaced 1; 0 left");
    app.handle_key("enter");
    assert_eq!(notice(&app), "Replace: no match");
    assert_eq!(source(&app), "aab-aab\n");

    // A changed replacement starts over: the text is searched as it is now.
    app.handle_key("backspace");
    app.handle_key("c");
    assert_eq!(replacement_text(&app), "aac");
    app.handle_key("enter");
    assert_eq!(notice(&app), "Replaced 1; 1 left");
    assert_eq!(source(&app).matches("aac").count(), 1);
}

// traceability: untraced - find-replace1 R3 (#1328) post-v1, outside the v1 feature manifest.
// mutant: delete the `more` (truncated search) refusal in replace_all; the document with MAX_FIND_MATCHES + 1 matches is changed and the notice is "Replaced 10000".
#[test]
fn fr03_replace_all_boundary_exact_search_limit_replaces_and_one_more_refuses() {
    let at_limit = format!("{}\n", "a".repeat(MAX_FIND_MATCHES));
    let (mut app, _dir) = create_test_app(&at_limit);
    open_with(&mut app, true, "a", "b");
    app.handle_key("enter");
    assert_eq!(notice(&app), format!("Replaced {MAX_FIND_MATCHES}"));
    assert_eq!(source(&app), format!("{}\n", "b".repeat(MAX_FIND_MATCHES)));
    assert_eq!(caret_byte(&app), MAX_FIND_MATCHES - 1);

    let over_limit = format!("{}\n", "a".repeat(MAX_FIND_MATCHES + 1));
    let (mut app, _dir) = create_test_app(&over_limit);
    let revision = app.editor_state.document.revision();
    open_with(&mut app, true, "a", "b");
    app.handle_key("enter");
    assert_eq!(
        notice(&app),
        "Replace All refused: more matches than the search limit"
    );
    assert_eq!(source(&app), over_limit);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert!(!app.editor_state.document.history().can_undo());
    assert_eq!(caret_byte(&app), 0);

    // One at a time still works there, and says the count is a lower bound.
    app.handle_key("esc");
    let longer = format!("{}\n", "a".repeat(MAX_FIND_MATCHES + 2));
    let (mut app, _dir) = create_test_app(&longer);
    open_with(&mut app, false, "a", "b");
    app.handle_key("enter");
    assert_eq!(
        notice(&app),
        format!("Replaced 1; {}+ left", MAX_FIND_MATCHES - 1)
    );
    assert!(source(&app).starts_with("ba"));
}

/// A refusal changed nothing: text, revision, undo history, caret.
fn assert_refused(app: &mut EditorApp, key: &str, text: &str, reason: &str, case: &str) {
    let revision = app.editor_state.document.revision();
    let caret = caret_byte(app);
    let could_undo = app.editor_state.document.history().can_undo();
    app.handle_key(key);
    assert_eq!(notice(app), reason, "{case}");
    assert_eq!(source(app), text, "{case}: text");
    assert_eq!(app.editor_state.document.revision(), revision, "{case}");
    assert_eq!(
        app.editor_state.document.history().can_undo(),
        could_undo,
        "{case}: undo history"
    );
    assert_eq!(caret_byte(app), caret, "{case}: caret");
    assert!(app.find_query.is_some(), "{case}: the prompt stays open");
}

// traceability: untraced - find-replace1 R4 (#1328) post-v1, outside the v1 feature manifest.
// mutant: return None at the top of replace_refusal; the read-only, selection and extra-cursor rows change the document.
#[test]
fn fr04_refusals_name_their_reason_and_change_nothing() {
    let text = "a cat\na cat\n";
    for (all, key) in [(false, "enter"), (true, "enter"), (false, "alt+enter")] {
        let case = |name: &str| format!("{name} all={all} key={key}");

        let (mut app, _dir) = create_test_app(text);
        open_with(&mut app, all, "cat", "dog");
        app.readonly = true;
        let reason = "Replace refused: document is read-only";
        assert_refused(&mut app, key, text, reason, &case("read-only"));

        let (mut app, _dir) = create_test_app(text);
        app.handle_key("shift+right");
        assert!(app.selection_anchor_row.is_some());
        let selection = (app.selection_anchor_row, app.selection_anchor_col);
        open_with(&mut app, all, "cat", "dog");
        let reason = "Replace refused: clear selection and extra cursors first";
        assert_refused(&mut app, key, text, reason, &case("selection"));
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            selection
        );

        let (mut app, _dir) = create_test_app(text);
        app.handle_key("ctrl+alt+down");
        assert!(app.has_secondary_cursors());
        let cursors = app.secondary_cursors().to_vec();
        open_with(&mut app, all, "cat", "dog");
        assert_refused(&mut app, key, text, reason, &case("extra cursors"));
        assert_eq!(app.secondary_cursors(), cursors.as_slice());

        let (mut app, _dir) = create_test_app(text);
        open_with(&mut app, all, "", "dog");
        let reason = "Replace refused: empty find text";
        assert_refused(&mut app, key, text, reason, &case("empty query"));

        let (mut app, _dir) = create_test_app(text);
        open_with(&mut app, all, "bird", "dog");
        assert_refused(&mut app, key, text, "Replace: no match", &case("no match"));

        // The reducer refuses the edit (no document key): reported, nothing changed.
        let (mut app, _dir) = create_test_app(text);
        open_with(&mut app, all, "cat", "dog");
        app.editor_state.document_key = None;
        let reason = "Replace refused: the edit was not accepted";
        assert_refused(&mut app, key, text, reason, &case("not accepted"));
    }
}

// traceability: untraced - find-replace1 R4 size rule (#1328) post-v1, outside the v1 feature manifest.
// mutant: change `inserted > self.paste_limit_bytes` to `>=` in replace_size_refusal; the replace that inserts exactly the limit is refused.
#[test]
fn fr04_size_limit_boundary_exact_paste_limit_replaces_and_one_more_byte_refuses() {
    let text = "a cat\na cat\n";
    // One at a time: the replacement is 3 bytes.
    for (limit, refused) in [(2, true), (3, false), (4, false)] {
        let (mut app, _dir) = create_test_app(text);
        app.paste_limit_bytes = limit;
        open_with(&mut app, false, "cat", "dog");
        if refused {
            let reason =
                "Replace refused: 3 bytes is over the 2 byte paste limit (EDITXR_PASTE_LIMIT)";
            assert_refused(&mut app, "enter", text, reason, "one, over");
        } else {
            app.handle_key("enter");
            assert_eq!(source(&app), "a dog\na cat\n", "limit {limit}");
        }
    }
    // Replace All: two matches insert 6 bytes; the bytes kept between them do not count.
    for (limit, refused) in [(5, true), (6, false), (7, false)] {
        let (mut app, _dir) = create_test_app(text);
        app.paste_limit_bytes = limit;
        open_with(&mut app, true, "cat", "dog");
        if refused {
            let reason =
                "Replace refused: 6 bytes is over the 5 byte paste limit (EDITXR_PASTE_LIMIT)";
            assert_refused(&mut app, "enter", text, reason, "all, over");
        } else {
            app.handle_key("enter");
            assert_eq!(source(&app), "a dog\na dog\n", "limit {limit}");
        }
    }
}

// traceability: untraced - find-replace1 R6 (#1328) post-v1, outside the v1 feature manifest.
// mutant: set `mark` to 0 in replace_matches (keep the byte-order mark in the offsets); the edit lands 3 bytes late and is refused or changes the wrong bytes.
#[test]
fn fr06_bom_crlf_and_multi_byte_text_outside_the_matches_is_kept_byte_for_byte() {
    let original = "\u{feff}\u{732b} x \u{e9}x\r\n\r\nx\u{732b}x\r\nend x\u{1f600}";
    for all in [true, false] {
        let dir = ScratchDir::new("find-replace-bytes");
        let mut app = app_with_bytes(&dir, original.as_bytes());
        let before = source(&app);
        let matches = before.matches('x').count();
        assert_eq!(matches, 5);
        open_with(&mut app, all, "x", "\u{72ac}\u{e9}");
        if all {
            app.handle_key("enter");
            assert_eq!(notice(&app), "Replaced 5");
        } else {
            for left in (0..matches).rev() {
                app.handle_key("enter");
                assert_eq!(notice(&app), format!("Replaced 1; {left} left"));
            }
        }
        let expected = before.replace('x', "\u{72ac}\u{e9}");
        assert_eq!(app.document_bytes(), expected.as_bytes(), "all={all}");
        assert_eq!(expected.matches("\r\n").count(), 3, "CRLF kept");
        app.handle_key("esc");
        for _ in 0..if all { 1 } else { matches } {
            app.handle_key("ctrl+z");
        }
        assert_eq!(app.document_bytes(), before.as_bytes(), "all={all}: undo");
    }
}

// traceability: untraced - find-replace1 R5/R6 bounded property check (#1328) post-v1, outside the v1 feature manifest.
// mutant: make keeps_line_endings return true for each gap (one span across a line ending of the other style); a CRLF between two matches in an LF file comes back as LF.
#[test]
fn fr06_replace_all_equals_str_replace_on_generated_multi_byte_documents() {
    const PIECES: [&str; 9] = [
        "a", "b", "ab", "\u{e9}", "\u{732b}", " ", "\r\n", "\n", "ba",
    ];
    const WORDS: [&str; 6] = ["a", "ab", "b", "\u{e9}", "\u{732b}a", "ba"];
    const REPLACEMENTS: [&str; 6] = ["", "a", "aa", "\u{72ac}", "b a", "ab\u{e9}"];
    // A fixed linear congruential sequence: the cases are the same on every run.
    let mut state: u64 = 0x1328;
    let mut next = |bound: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(state >> 33).unwrap_or(0) % bound
    };
    let mut replaced_cases = 0;
    for case in 0..48 {
        let length = 1 + next(24);
        let text: String = (0..length).map(|_| PIECES[next(PIECES.len())]).collect();
        let query = WORDS[next(WORDS.len())];
        let replacement = REPLACEMENTS[next(REPLACEMENTS.len())];
        let dir = ScratchDir::new("find-replace-generated");
        let mut app = app_with_bytes(&dir, text.as_bytes());
        let before = source(&app);
        let count = before.matches(query).count();
        open_with(&mut app, true, query, replacement);
        app.handle_key("enter");
        let label = format!("case {case}: {before:?} {query:?} -> {replacement:?}");
        if count == 0 {
            assert_eq!(notice(&app), "Replace: no match", "{label}");
            assert_eq!(source(&app), before, "{label}");
            continue;
        }
        replaced_cases += 1;
        assert_eq!(notice(&app), format!("Replaced {count}"), "{label}");
        assert_eq!(source(&app), before.replace(query, replacement), "{label}");
        app.handle_key("esc");
        app.handle_key("ctrl+z");
        assert_eq!(source(&app), before, "{label}: undo");
    }
    assert!(
        replaced_cases >= 24,
        "only {replaced_cases} cases had a match"
    );
}

// traceability: untraced - find-replace1 R7 (#1328) post-v1, outside the v1 feature manifest.
// mutant: delete `self.find_replace = None` in the Cancel arm of handle_find_key; the Replace field survives Esc.
#[test]
fn fr07_plain_find_is_unchanged_and_never_replaces() {
    let (mut app, _dir) = create_test_app("a cat, a cat\n");
    let revision = app.editor_state.document.revision();
    app.handle_key("ctrl+f");
    assert!(app.find_replace.is_none());
    type_text(&mut app, "cat");
    assert_eq!(
        app.find_prompt_lines(),
        [
            "Find",
            "",
            "Search: cat",
            "",
            "Enter for next match, Esc to close."
        ]
    );
    for key in ["tab", "alt+enter"] {
        app.handle_key(key);
        assert_eq!(app.find_query.as_deref(), Some("cat"), "{key}");
        assert_eq!(app.find_notice, None, "{key}");
        assert!(app.find_replace.is_none(), "{key}");
    }
    app.handle_key("enter");
    assert_eq!(notice(&app), "Match 1 of 2");
    app.handle_key("enter");
    assert_eq!(notice(&app), "Match 2 of 2");
    assert_eq!(source(&app), "a cat, a cat\n");
    assert_eq!(app.editor_state.document.revision(), revision);
    app.handle_key("esc");
    assert!(app.find_query.is_none());

    // The Replace field goes away with the prompt, by each cancel key.
    for cancel in ["esc", "ctrl+g", "ctrl+c"] {
        open_with(&mut app, false, "cat", "dog");
        app.handle_key(cancel);
        assert!(app.find_query.is_none(), "{cancel}");
        assert!(app.find_replace.is_none(), "{cancel}");
        assert_eq!(app.find_notice, None, "{cancel}");
        app.handle_key("ctrl+f");
        assert!(app.find_replace.is_none(), "{cancel}: plain Find after it");
        assert_eq!(app.find_prompt_lines().len(), 5, "{cancel}");
        app.handle_key("esc");
    }
    assert_eq!(source(&app), "a cat, a cat\n");
}

// traceability: untraced - find-replace1 R7 keys inside the replace prompt (#1328) post-v1, outside the v1 feature manifest.
// mutant: return true for the Cancel, Confirm and Previous steps of the focused Replace field in handle_replace_key (`FindStep::Cancel | Confirm | Previous => true`); Down, Up and Esc stop working there.
#[test]
fn fr07_find_keys_keep_their_meaning_inside_the_replace_prompt() {
    let (mut app, _dir) = create_test_app("a cat, a cat\n");
    let revision = app.editor_state.document.revision();
    open_from_palette(&mut app, "Find and Replace", "find.replace");
    type_text(&mut app, "cat");
    // Search field focused: Enter walks the matches and replaces nothing.
    app.handle_key("enter");
    assert_eq!((notice(&app), caret_byte(&app)), ("Match 1 of 2", 2));
    app.handle_key("tab");
    type_text(&mut app, "dog");
    // Replace field focused: Down, Up, Ctrl+N, Ctrl+P and Shift+Enter still navigate.
    for (key, expected, caret) in [
        ("down", "Match 2 of 2", 9),
        ("up", "Match 1 of 2", 2),
        ("ctrl+n", "Match 2 of 2", 9),
        ("ctrl+p", "Match 1 of 2", 2),
        ("shift+enter", "Match 2 of 2 (wrapped to the bottom)", 9),
    ] {
        app.handle_key(key);
        assert_eq!((notice(&app), caret_byte(&app)), (expected, caret), "{key}");
        assert_eq!(replacement_text(&app), "dog", "{key}");
    }
    assert_eq!(source(&app), "a cat, a cat\n");
    assert_eq!(app.editor_state.document.revision(), revision);
    // Tab goes back to the search text; typing extends the query, not the replacement.
    app.handle_key("tab");
    type_text(&mut app, "s");
    assert_eq!(app.find_query.as_deref(), Some("cats"));
    assert_eq!(replacement_text(&app), "dog");
    app.handle_key("ctrl+h");
    assert_eq!(app.find_query.as_deref(), Some("cat"));
    app.handle_key("esc");
    assert!(app.find_query.is_none() && app.find_replace.is_none());
}

// traceability: untraced - find-replace1 prompt text (#1328) post-v1, outside the v1 feature manifest.
// mutant: mark the Search line with `mark(field.focused)` in find_prompt_lines; the star sits on the wrong field.
#[test]
fn fr07_replace_prompt_shows_both_fields_and_marks_the_focused_one() {
    let (mut app, _dir) = create_test_app("a cat\n");
    open_from_palette(&mut app, "Find and Replace", "find.replace");
    type_text(&mut app, "cat");
    assert_eq!(
        app.find_prompt_lines(),
        [
            "Find and Replace",
            "",
            "Search*: cat",
            "Replace with: ",
            "",
            "Tab switches field, Enter in Replace replaces one, Alt+Enter all."
        ]
    );
    app.handle_key("tab");
    type_text(&mut app, "a dog");
    app.handle_key("enter");
    assert_eq!(
        app.find_prompt_lines(),
        [
            "Find and Replace",
            "",
            "Search: cat",
            "Replace with*: a dog",
            "",
            "Replaced 1; 0 left"
        ]
    );
    app.handle_key("esc");
    open_from_palette(&mut app, "Replace All", "find.replace_all");
    assert_eq!(
        app.find_prompt_lines(),
        [
            "Replace All",
            "",
            "Search*: ",
            "Replace with: ",
            "",
            "Tab switches field, Enter in Replace replaces all, Esc closes."
        ]
    );
}

// traceability: untraced - find-replace1 R8 (#1328) post-v1, outside the v1 feature manifest.
// mutant: write the overflow notice with the Find wording in handle_replace_key ("Find query limit: 256 UTF-8 bytes"); the Replace field reports the wrong limit text.
#[test]
fn fr08_replacement_cap_boundary_exact_256_bytes_fits_and_one_more_is_refused() {
    let cap = find::MAX_FIND_QUERY_BYTES;
    assert_eq!(cap, 256);
    let (mut app, _dir) = create_test_app("a cat\n");
    open_from_palette(&mut app, "Find and Replace", "find.replace");
    type_text(&mut app, "cat");
    app.handle_key("tab");
    type_text(&mut app, &"r".repeat(cap - 1));
    assert_eq!(replacement_text(&app).len(), cap - 1);
    assert_eq!(app.find_notice, None);
    // A two-byte character does not fit in the one byte that is left.
    app.handle_key("\u{e9}");
    assert_eq!(replacement_text(&app).len(), cap - 1);
    assert_eq!(notice(&app), "Replace text limit: 256 UTF-8 bytes");
    app.handle_key("r");
    assert_eq!(replacement_text(&app).len(), cap, "exactly the cap fits");
    assert_eq!(app.find_notice, None, "a successful edit clears the notice");
    for key in ["r", "space"] {
        app.handle_key(key);
        assert_eq!(replacement_text(&app).len(), cap, "{key}");
        assert_eq!(notice(&app), "Replace text limit: 256 UTF-8 bytes", "{key}");
    }
    // The query keeps its own cap and wording.
    assert_eq!(app.find_query.as_deref(), Some("cat"));
    app.handle_key("tab");
    type_text(&mut app, &"q".repeat(cap - 3));
    app.handle_key("q");
    assert_eq!(notice(&app), "Find query limit: 256 UTF-8 bytes");
    assert_eq!(app.find_query.as_ref().map(String::len), Some(cap));
    assert_eq!(replacement_text(&app).len(), cap);
}

// traceability: untraced - find-replace1 R8 control characters and editing keys (#1328) post-v1, outside the v1 feature manifest.
// mutant: pass `query` instead of `&field.text` to prompt_step_for_key in handle_replace_key; typing in the Replace field copies the query into it.
#[test]
fn fr08_replacement_refuses_control_characters_and_honours_the_editing_keys() {
    let (mut app, _dir) = create_test_app("a cat\n");
    open_with(&mut app, false, "cat", "one two");
    for key in ["\u{7}", "\u{1b}[", "left", "f5", "ctrl+x", "backtab"] {
        app.handle_key(key);
        assert_eq!(replacement_text(&app), "one two", "{key:?}");
        assert_eq!(app.find_notice, None, "{key:?}");
        assert_eq!(app.find_query.as_deref(), Some("cat"), "{key:?}");
    }
    app.handle_key("backspace");
    assert_eq!(replacement_text(&app), "one tw");
    app.handle_key("ctrl+h");
    assert_eq!(replacement_text(&app), "one t");
    app.handle_key("ctrl+w");
    assert_eq!(replacement_text(&app), "one ");
    app.handle_key("ctrl+u");
    assert_eq!(replacement_text(&app), "");
    assert_eq!(app.find_query.as_deref(), Some("cat"));
    assert_eq!(source(&app), "a cat\n");
}

// traceability: untraced - find-replace1 R2/R6 mixed line endings (#1328) post-v1, outside the v1 feature manifest.
// mutant: change `spans.len() > MAX_OPS_PER_TRANSACTION` to `>=` in replace_all; the file with exactly 256 spans is refused.
#[test]
fn fr06_mixed_line_endings_boundary_exact_256_spans_replace_and_257_refuse() {
    let limit = editxr_document::MAX_OPS_PER_TRANSACTION;
    assert_eq!(limit, 256);
    // LF is the dominant style, so every CRLF between two matches ends a span.
    let mixed = |spans: usize| format!("{}{}x", "\n".repeat(300), "x\r\n".repeat(spans - 1));
    for spans in [limit - 1, limit] {
        let dir = ScratchDir::new("find-replace-mixed");
        let mut app = app_with_bytes(&dir, mixed(spans).as_bytes());
        let before = source(&app);
        let revision = app.editor_state.document.revision();
        open_with(&mut app, true, "x", "yy");
        app.handle_key("enter");
        assert_eq!(notice(&app), format!("Replaced {spans}"));
        assert_eq!(source(&app), before.replace('x', "yy"), "CRLF kept");
        assert_eq!(
            app.editor_state.document.revision().get(),
            revision.get() + 1
        );
        assert_eq!(caret_byte(&app), source(&app).len() - 2);
        app.handle_key("esc");
        app.handle_key("ctrl+z");
        assert_eq!(source(&app), before, "one undo");
    }
    let dir = ScratchDir::new("find-replace-mixed");
    let text = mixed(limit + 1);
    let mut app = app_with_bytes(&dir, text.as_bytes());
    open_with(&mut app, true, "x", "yy");
    let reason = "Replace All refused: mixed line endings split the matches into too many edits";
    assert_refused(&mut app, "enter", &text, reason, "257 spans");

    // CRLF dominant: a bare LF between two matches ends a span, CRLF does not.
    let dir = ScratchDir::new("find-replace-mixed");
    let text = "x\r\nx\r\nx\nx\r\n\r\n";
    let mut app = app_with_bytes(&dir, text.as_bytes());
    open_with(&mut app, true, "x", "yy");
    app.handle_key("enter");
    assert_eq!(notice(&app), "Replaced 4");
    assert_eq!(source(&app), "yy\r\nyy\r\nyy\nyy\r\n\r\n");
}

fn frame_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for row in 0..height {
        for col in 0..width {
            if let Some(cell) = frame.cell(CellPosition { row, col }) {
                out.push_str(&cell.glyph);
            }
        }
        out.push('\n');
    }
    // A wide glyph is followed by its continuation cell; drop the padding so
    // the text reads as typed.
    out.replace(' ', "")
}

// traceability: untraced - find-replace1 prompt rendering (#1328) post-v1, outside the v1 feature manifest.
// mutant: drop the "Replace with" line from find_prompt_lines; the drawn prompt has no Replace field.
#[test]
fn fr07_replace_prompt_draws_wide_text_and_survives_one_to_three_columns() {
    let (mut app, _dir) = create_test_app("\u{732b} cat\n");
    open_with(&mut app, false, "\u{732b}", "\u{72ac}\u{1f600}");
    let wide = frame_text(&mut app, 80, 24);
    assert!(wide.contains("FindandReplace"), "{wide}");
    assert!(wide.contains("Search:\u{732b}"), "{wide}");
    assert!(wide.contains("Replacewith*:\u{72ac}\u{1f600}"), "{wide}");
    // Narrow, then wide again (a resize): nothing panics and the prompt is back.
    for width in 1..=3 {
        for height in 1..=3 {
            let _ = frame_text(&mut app, width, height);
        }
    }
    let _ = frame_text(&mut app, 23, 6);
    let again = frame_text(&mut app, 80, 24);
    assert!(again.contains("Replacewith*:\u{72ac}\u{1f600}"), "{again}");
    app.handle_key("enter");
    assert_eq!(source(&app), "\u{72ac}\u{1f600} cat\n");
    let after = frame_text(&mut app, 80, 24);
    assert!(after.contains("Replaced1;0left"), "{after}");
}
