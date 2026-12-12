//! One cell-level witness per prompt, modal and menu (editxr #470, #490): the
//! cell a person reads carries the colours and attributes of its theme role, in
//! truecolor and under `NO_COLOR`. Every expectation is computed from
//! `editxr_core::modal_theme`, never from a literal colour.

use super::tests::create_test_app;
use super::*;
use editxr_core::modal_theme::{modal_cell_style, modal_style, ModalRole};
use editxr_core::theme::{ColorMode, Theme};

const MODES: [ColorMode; 2] = [ColorMode::TrueColor, ColorMode::Disabled];

/// What a cell must look like for `role`. Title and top border start their
/// gradient at column 0, so the first glyph of either is checked.
fn want(role: ModalRole, mode: ColorMode) -> (Color, Color, Modifiers) {
    let theme = Theme::charmtone_pantera();
    let s = if matches!(role, ModalRole::Title | ModalRole::BorderTop) {
        modal_cell_style(&theme, mode, role, 0, 2)
    } else {
        modal_style(&theme, mode, role)
    };
    (s.fg, s.bg, s.modifiers)
}

fn text_of(frame: &Frame, row: u16) -> String {
    (0..frame.width())
        .map(|col| {
            frame
                .cell(CellPosition { row, col })
                .map_or(' ', |c| c.glyph.chars().next().unwrap_or(' '))
        })
        .collect()
}

/// The first cell of `needle` on the first row containing `line`.
fn find(frame: &Frame, line: &str, needle: &str) -> Cell {
    for row in 0..frame.height() {
        let text = text_of(frame, row);
        if let Some(at) = text.find(line) {
            let col = text[..at].chars().count() + line.find(needle).expect("needle in line");
            return frame
                .cell(CellPosition {
                    row,
                    col: u16::try_from(col).expect("col"),
                })
                .expect("cell")
                .clone();
        }
    }
    panic!("no row contains {line:?}");
}

fn check(frame: &Frame, mode: ColorMode, line: &str, needle: &str, role: ModalRole) {
    let cell = find(frame, line, needle);
    let (fore, back, attrs) = want(role, mode);
    assert_eq!(
        (cell.fg, cell.bg, cell.modifiers),
        (fore, back, attrs),
        "{needle:?} in {line:?} should be {role:?} in {mode:?}"
    );
}

fn render(app: &mut EditorApp, mode: ColorMode) -> Frame {
    app.test_color_mode = Some(mode);
    app.render_frame(100, 24)
}

fn dirty_app() -> EditorApp {
    let (mut app, dir) = create_test_app("Base\n");
    std::mem::forget(dir);
    app.handle_key("x");
    app.handle_key("ctrl+q");
    app
}

// traceability: untraced - #470 per-prompt witness: dirty-exit prompt roles.
#[test]
fn dirty_exit_prompt_witness() {
    for mode in MODES {
        let mut app = dirty_app();
        let f = render(&mut app, mode);
        let opts = "[S] Save and exit   [D] Discard   [C] Cancel";
        check(&f, mode, "UNSAVED CHANGES", "U", ModalRole::Title);
        check(&f, mode, "has unsaved changes", "h", ModalRole::Body);
        check(&f, mode, opts, "[S]", ModalRole::OptionKey);
        check(&f, mode, opts, "Save", ModalRole::OptionLabel);
        check(&f, mode, opts, "[D]", ModalRole::DangerKey);
        check(&f, mode, opts, "Discard", ModalRole::DangerLabel);
        check(&f, mode, opts, "[C]", ModalRole::MutedKey);
        check(&f, mode, opts, "Cancel", ModalRole::MutedLabel);
        check(&f, mode, "Nothing is selected", "N", ModalRole::Hint);
    }
}

// traceability: untraced - #470 per-prompt witness: discard confirmation roles.
#[test]
fn discard_confirm_witness() {
    for mode in MODES {
        let mut app = dirty_app();
        app.handle_key("d");
        let f = render(&mut app, mode);
        let opts = "[Y] Yes, discard them   [C] Cancel";
        check(&f, mode, "DISCARD UNSAVED CHANGES?", "D", ModalRole::Title);
        check(&f, mode, "Every unsaved edit", "E", ModalRole::Body);
        check(&f, mode, opts, "[Y]", ModalRole::DangerKey);
        check(&f, mode, opts, "Yes, discard", ModalRole::DangerLabel);
        check(&f, mode, opts, "[C]", ModalRole::MutedKey);
        check(&f, mode, opts, "Cancel", ModalRole::MutedLabel);
    }
}

// traceability: untraced - #470 per-prompt witness: Save As roles.
#[test]
fn save_as_prompt_witness() {
    for mode in MODES {
        let (mut app, _dir) = create_test_app("Base\n");
        app.handle_key("ctrl+shift+s");
        let f = render(&mut app, mode);
        check(&f, mode, "Save As", "S", ModalRole::Title);
        check(&f, mode, "Destination:", "D", ModalRole::Body);
        check(
            &f,
            mode,
            "Enter to save, Esc to cancel.",
            "E",
            ModalRole::Hint,
        );
    }
}

// traceability: untraced - #470 per-prompt witness: Find roles.
#[test]
fn find_prompt_witness() {
    for mode in MODES {
        let (mut app, _dir) = create_test_app("Base\n");
        app.handle_key("ctrl+f");
        let f = render(&mut app, mode);
        check(&f, mode, "Find", "F", ModalRole::Title);
        check(&f, mode, "Search:", "S", ModalRole::Body);
        check(&f, mode, "Enter for next match", "E", ModalRole::Hint);
    }
}

// traceability: untraced - #470 per-prompt witness: crash-recovery roles.
#[test]
fn recovery_prompt_witness() {
    for mode in MODES {
        let (mut app, dir) = create_test_app("hello\n");
        let checkpoint = dir.write("pending.exr", b"unsaved edits");
        app.editor_state.recovery_modal = Some(editxr_core::state::RecoveryModal {
            canonical_path: app.session.resolved_path().to_path_buf(),
            recovered_revision: BufferRevision::from_u64(1),
            disk_status: editxr_core::state::RecoveryDiskMatch::DiskUnchanged,
            record_path: checkpoint,
            recovered_content: "xhello\n".to_owned(),
            disk_content: Some("hello\n".to_owned()),
        });
        let f = render(&mut app, mode);
        let opts = "R Recover  D Discard  V View Diff";
        check(&f, mode, "Crash recovery found", "C", ModalRole::Title);
        check(&f, mode, "Disk:", "D", ModalRole::Body);
        check(&f, mode, opts, "R Recover", ModalRole::OptionKey);
        check(&f, mode, opts, "Recover", ModalRole::OptionLabel);
        check(&f, mode, opts, "D Discard", ModalRole::DangerKey);
        check(&f, mode, opts, "Discard", ModalRole::DangerLabel);
        check(&f, mode, opts, "V View", ModalRole::OptionKey);
    }
}

// traceability: untraced - #470 per-prompt witness: consent preview (boxed) roles.
#[test]
fn consent_preview_witness() {
    for mode in MODES {
        let (mut app, _dir) = create_test_app("- Item A: 10\n- Item B: 20\n");
        app.submit_intent_prompt("convert to table".to_string());
        assert!(app.consent_preview.is_some());
        let f = render(&mut app, mode);
        let opts = "[Y] Approve & Commit Transaction";
        check(&f, mode, "╔", "╔", ModalRole::BorderTop);
        check(&f, mode, "║", "║", ModalRole::Border);
        check(&f, mode, "VISUAL CONSENT PREVIEW", "V", ModalRole::Title);
        check(&f, mode, "Confidence:", "C", ModalRole::Body);
        check(&f, mode, opts, "[Y]", ModalRole::OptionKey);
        check(&f, mode, opts, "Approve", ModalRole::OptionLabel);
        check(&f, mode, "[N / Esc] Reject", "[N", ModalRole::MutedKey);
        check(
            &f,
            mode,
            "[N / Esc] Reject",
            "Reject",
            ModalRole::MutedLabel,
        );
    }
}

// traceability: untraced - #470 per-prompt witness: conflict modal roles.
#[test]
fn conflict_modal_witness() {
    for mode in MODES {
        let (mut app, _dir) = create_test_app("Base\n");
        app.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
            local_revision: app.editor_state.document.revision(),
            disk_identity: editxr_core::state::DiskIdentity {
                len: 1,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            },
            path_key: app.editor_state.path_key.clone().expect("path key"),
        });
        let f = render(&mut app, mode);
        let opts = "R Reload  K Keep local  D Diff  O Overwrite disk  Esc Cancel";
        check(&f, mode, "┌", "┌", ModalRole::BorderTop);
        check(&f, mode, "│File changed", "│", ModalRole::Border);
        check(&f, mode, "File changed on disk", "F", ModalRole::Title);
        check(&f, mode, "Local revision", "L", ModalRole::Body);
        check(&f, mode, opts, "R Reload", ModalRole::OptionKey);
        check(&f, mode, opts, "Keep local", ModalRole::OptionLabel);
        check(&f, mode, opts, "O Overwrite", ModalRole::DangerKey);
        check(&f, mode, opts, "Overwrite disk", ModalRole::DangerLabel);
        check(&f, mode, opts, "Esc", ModalRole::MutedKey);
        check(&f, mode, opts, "Cancel", ModalRole::MutedLabel);

        // The diff view of the same modal: title, body and border.
        app.conflict_diff_lines = Some(vec![
            "Disk differs from local".to_owned(),
            "- old line".to_owned(),
            "+ new line".to_owned(),
        ]);
        let f = render(&mut app, mode);
        check(&f, mode, "┌", "┌", ModalRole::BorderTop);
        check(&f, mode, "Disk differs", "D", ModalRole::Title);
        check(&f, mode, "- old line", "o", ModalRole::Body);
        check(&f, mode, "+ new line", "n", ModalRole::Body);
    }
}

// traceability: untraced - #470 #490 per-prompt witness: command palette header, selected row, key hint.
#[test]
fn command_palette_witness() {
    for mode in MODES {
        let (mut app, _dir) = create_test_app("hello\n");
        app.handle_key("ctrl+p");
        let f = render(&mut app, mode);
        check(&f, mode, ">", ">", ModalRole::Title);
        // The chosen row is the first "> " row below the header.
        let rows: Vec<u16> = (0..f.height())
            .filter(|r| text_of(&f, *r).contains("> "))
            .collect();
        let selected = rows.get(1).copied().expect("a selected palette row");
        let line = text_of(&f, selected);
        let col = u16::try_from(line.find("> ").expect("marker")).expect("col");
        let cell = f.cell(CellPosition { row: selected, col }).expect("cell");
        let (fore, back, attrs) = want(ModalRole::Selected, mode);
        assert_eq!(
            (cell.fg, cell.bg, cell.modifiers),
            (fore, back, attrs),
            "selected in {mode:?}"
        );
        // A key hint on an unselected row.
        let key_row = (0..f.height())
            .find(|r| *r > selected && text_of(&f, *r).contains('['))
            .expect("a row with a key hint");
        let line = text_of(&f, key_row);
        let col = u16::try_from(line.find('[').expect("bracket")).expect("col");
        let cell = f.cell(CellPosition { row: key_row, col }).expect("cell");
        let (fore, back, attrs) = want(ModalRole::MenuKey, mode);
        assert_eq!(
            (cell.fg, cell.bg, cell.modifiers),
            (fore, back, attrs),
            "key hint in {mode:?}"
        );
    }
}

// traceability: untraced - #470 per-prompt witness: context menu selected and plain rows.
#[test]
fn context_menu_witness() {
    for mode in MODES {
        let (mut app, _dir) = create_test_app("hello\n");
        app.handle_mouse(&MouseInput::RightClick { row: 0, col: 1 });
        let menu = app.context_menu.as_ref().expect("menu open");
        let first = menu.actions[0].label.clone();
        let second = menu.actions[1].label.clone();
        let f = render(&mut app, mode);
        check(&f, mode, &first, &first[..1], ModalRole::Selected);
        check(&f, mode, &second, &second[..1], ModalRole::Body);
    }
}

// traceability: untraced - #470 per-prompt witness: doctor and audit report bodies.
#[test]
fn doctor_and_audit_report_witness() {
    for mode in MODES {
        let (mut app, _dir) = create_test_app("hello\n");
        app.handle_key("f1");
        assert!(app.doctor_report.is_some());
        let first = app.doctor_report_lines()[0].clone();
        let f = render(&mut app, mode);
        check(&f, mode, first.trim(), &first.trim()[..1], ModalRole::Body);

        let (mut app, _dir) = create_test_app("hello\n");
        app.handle_key("ctrl+p");
        for ch in "audit".chars() {
            app.handle_key(&ch.to_string());
        }
        app.handle_key("enter");
        assert!(app.audit_report.is_some());
        let first = app.audit_report_lines()[0].clone();
        let f = render(&mut app, mode);
        check(&f, mode, first.trim(), &first.trim()[..1], ModalRole::Body);
    }
}
