//! Typing, selection, Delete, and the clipboard keys (EX-253, lane A).
//!
//! Five defects of #253 lived in the places a key meets the document, and they
//! share one shape: a key was named, the editor had no arm for the name, and the
//! catch-all dropped it without a word.
//!
//! * `+` and Space did not type. The insert arms asked "does the key name
//!   contain a plus?" to tell a chord (`ctrl+s`) from a glyph, so the glyph `+`
//!   was a chord, and the Space key is named `space` (five characters) so the
//!   one-character test in Find and Save As turned it away. [`printable`] is the
//!   one place that decides whether a key is a character, and every typing
//!   surface asks it.
//! * Delete had no arm. [`EditorApp::delete_forward`] is the mirror of
//!   [`EditorApp::delete_backward`], by character and not by byte.
//! * A selection was drawn from the mouse (`selection_anchor_*`) and read by
//!   nothing. Typing, Backspace, Delete, Enter, cut and paste now act on the
//!   range between the anchor and the caret as ONE replace, so one Ctrl+Z puts
//!   it back (F-006-STA-01).
//! * Ctrl+X, Ctrl+C and Ctrl+V did nothing. The copy goes through the clipboard
//!   chain of `editxr-clipboard` (F-007-EVT-01), and the editor keeps the text
//!   in the chain's internal buffer, which is what Ctrl+V pastes (F-007-STA-01).
//! * An open context menu left the keyboard to the document, so `z` typed behind
//!   the menu. [`EditorApp::try_context_menu_key`] gives the menu the keyboard.
//!
//! # What a selection is
//!
//! The half-open byte range between the anchor and the caret, in either order.
//! A drag over `ell` in `hello` is the range 1..4, so the cell under the
//! pointer at the end of the drag is not part of it. An anchor equal to the
//! caret is no selection.
//!
//! The anchor is two numbers (row, byte column) and the document can change
//! under them, so [`EditorApp::selection_range`] clamps both to the document as
//! it is now and snaps to a character boundary. A stale anchor therefore cannot
//! split a character or index past the end; the history keys also clear it.

use editxr_core::context_menu::{resolve_semantic_context_at, ContextActionId, SemanticContext};
use editxr_core::markdown_projection::{next_cluster_boundary, prev_char_boundary};
use editxr_core::task_list::{toggle_task_line, TaskState};

use super::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, EditOp, EditorApp, LogicalPosition,
    MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};
use crate::effect_executor::copy_to_clipboard;

/// The character a key types, if it types one.
///
/// A key name is either a glyph (`a`, `+`, `é`), the Space key (`space`), or a
/// name made of a modifier prefix and a code (`ctrl+s`, `alt++`, `left`). Only
/// the first two are text. A glyph is exactly one character; testing for a plus
/// sign instead is what made `+` untypeable, and testing for "contains no
/// plus" and then taking every character of the name is what would type `left`
/// into a prompt.
pub(super) fn printable(key: &str) -> Option<char> {
    if key == "space" {
        return Some(' ');
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if !ch.is_control() => Some(ch),
        _ => None,
    }
}

/// Whether `key` is one of the keys this module handles in the editing state.
pub(super) fn is_text_input_key(key: &str) -> bool {
    matches!(
        key,
        "delete"
            | "ctrl+x"
            | "ctrl+c"
            | "ctrl+v"
            | "ctrl+insert"
            | "shift+insert"
            | "shift+left"
            | "shift+right"
            | "shift+up"
            | "shift+down"
            | "shift+home"
            | "shift+end"
            | "ctrl+shift+home"
            | "ctrl+shift+end"
            | "ctrl+shift+left"
            | "ctrl+shift+right"
    )
}

/// Whether `key` moves the caret without extending a selection, which ends it.
pub(super) fn clears_selection(key: &str) -> bool {
    matches!(
        key,
        "up" | "down" | "left" | "right" | "home" | "end" | "page-up" | "page-down"
    )
}

/// Whether `key` is a Shift+arrow or Shift+Home/End, the kind of key that moves
/// the caret and keeps the selection (F-006-EVT-04). Every other key that moves
/// the caret ends it (F-006-EVT-07): see `EditorApp::handle_key_after_graphics`.
pub(super) fn extends_selection(key: &str) -> bool {
    plain_move(key).is_some()
}

/// The plain movement a Shift+arrow or Shift+Home/End extends the selection with.
fn plain_move(key: &str) -> Option<&'static str> {
    match key {
        "shift+left" => Some("left"),
        "shift+right" => Some("right"),
        "shift+up" => Some("up"),
        "shift+down" => Some("down"),
        "shift+home" => Some("home"),
        "shift+end" => Some("end"),
        "ctrl+shift+home" => Some("ctrl+home"),
        "ctrl+shift+end" => Some("ctrl+end"),
        "ctrl+shift+left" => Some("ctrl+left"),
        "ctrl+shift+right" => Some("ctrl+right"),
        _ => None,
    }
}

const READ_ONLY: &str = "Cannot edit: document is read-only";

/// Default paste limit (ADR-036 decision 6, Coordinator 2026-10-11): 1 MiB.
pub(super) const DEFAULT_PASTE_LIMIT_BYTES: usize = 1024 * 1024;

/// The paste limit from `EDITXR_PASTE_LIMIT` (bytes). Unset, empty, zero or
/// not a number falls back to [`DEFAULT_PASTE_LIMIT_BYTES`]. Pure, so a test
/// can assert it without touching the shared process environment (the
/// `EDITXR_GRAPHICS` precedent in `graphics_reply.rs`).
pub(super) fn paste_limit_of(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_PASTE_LIMIT_BYTES)
}

impl EditorApp {
    /// A line's text without its terminator.
    fn line_without_terminator(&self, row: usize) -> String {
        self.editor_state
            .document
            .rope()
            .line_to_string(row)
            .map(|s| s.trim_end_matches(&['\r', '\n'][..]).to_owned())
            .unwrap_or_default()
    }

    /// The document byte offset of (`row`, `col`), clamped to the document as
    /// it is now and snapped back to a character boundary.
    pub(super) fn offset_for(&self, row: usize, col: usize) -> usize {
        let row = row.min(self.line_count().saturating_sub(1));
        let line = self.line_without_terminator(row);
        let mut col = col.min(line.len());
        if !line.is_char_boundary(col) {
            col = prev_char_boundary(&line, col);
        }
        self.editor_state.document.rope().byte_of_row(row) + col
    }

    /// The (row, byte column) of a document byte offset.
    pub(super) fn row_col_for_offset(&self, offset: usize) -> (usize, usize) {
        let rope = self.editor_state.document.rope();
        let (mut low, mut high) = (0, self.line_count());
        while low + 1 < high {
            let mid = usize::midpoint(low, high);
            if rope.byte_of_row(mid) <= offset {
                low = mid;
            } else {
                high = mid;
            }
        }
        let line_len = self.line_without_terminator(low).len();
        (low, (offset - rope.byte_of_row(low)).min(line_len))
    }

    /// The selected range as document byte offsets, start before end, or `None`
    /// when there is no anchor or the anchor is the caret.
    pub(super) fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.offset_for(self.selection_anchor_row?, self.selection_anchor_col?);
        let caret = self.offset_for(self.cursor_row, self.cursor_col);
        (anchor != caret).then(|| (anchor.min(caret), anchor.max(caret)))
    }

    /// Drops the selection without touching the document.
    pub(super) fn clear_selection(&mut self) {
        self.selection_anchor_row = None;
        self.selection_anchor_col = None;
    }

    /// A right click (F-010-EVT-01).
    ///
    /// When the click lands inside a standing selection (`start..end`), the
    /// click changes neither the selection nor the caret (F-010-EVT-08): the
    /// menu opens at the click and its Cut and Copy act on what is selected,
    /// while Paste replaces it. When the click lands outside a standing
    /// selection, or when no selection exists, the caret moves to the click,
    /// the selection ends, and the menu opens at the click so Paste lands there
    /// (F-010-EVT-11).
    pub(super) fn handle_right_click(&mut self, row: usize, col: usize) {
        self.user_scrolled = false;
        self.selected_image = None;
        let (click_row, click_col) = if self.soft_wrap {
            let (width, height) = if self.viewport.0 > 0 && self.viewport.1 > 0 {
                self.viewport
            } else {
                (80, 24)
            };
            let scroll = self.scroll_offset;
            let layout = self.reflow_layout(width, height).clone();
            let max_vrow = layout.visual_line_count().saturating_sub(1);
            let vrow = (scroll + row).min(max_vrow);
            if let Some(pos) = layout.visual_to_source_point(vrow, col) {
                pos
            } else if self.selection_range().is_some() {
                self.open_context_menu(self.cursor_row, self.cursor_col);
                return;
            } else {
                (self.cursor_row, self.cursor_col)
            }
        } else {
            let click_row = self
                .line_at_screen_row(row)
                .min(self.line_count().saturating_sub(1));
            let click_col = self
                .source_col_for_screen(click_row, col)
                .min(self.line_without_terminator(click_row).len());
            (click_row, click_col)
        };
        let click_offset = self.offset_for(click_row, click_col);
        if self
            .selection_range()
            .is_some_and(|(start, end)| (start..end).contains(&click_offset))
        {
            self.open_context_menu(click_row, click_col);
            return;
        }
        self.cursor_row = click_row;
        self.cursor_col = click_col;
        // A click says where the column is now (round 3, finding 2).
        self.goal_screen_col = None;
        self.engage_caret();
        // A zero-width anchor or a selection outside the click must not outlive the click.
        self.clear_selection();
        self.open_context_menu(self.cursor_row, self.cursor_col);
    }

    /// Puts the caret on a document byte offset.
    fn place_caret_at(&mut self, offset: usize) {
        let (row, col) = self.row_col_for_offset(offset);
        self.cursor_row = row;
        self.cursor_col = col;
        self.goal_screen_col = None;
    }

    /// Replaces `start..end` with `text` as ONE semantic transaction and puts
    /// the caret after the inserted text. Returns whether it committed.
    ///
    /// One transaction, so the revision advances once and one Ctrl+Z restores
    /// both the removed text and the caret's neighbourhood. `text` may be empty
    /// (a delete) and the range may be empty (an insert).
    ///
    /// The caret is placed from the document's length before and after, not
    /// from `text.len()`: the document converts a `\n` it is handed to the
    /// file's own line ending, so in a CRLF file the inserted text is longer
    /// than the string passed in.
    pub(super) fn commit_replace(
        &mut self,
        start: usize,
        end: usize,
        text: &str,
        tag: &str,
    ) -> bool {
        let rev = self.editor_state.document.revision();
        let len_before = self.editor_state.document.rope().len_bytes();
        let start_id = AnchorId(format!("{tag}_start"));
        let end_id = AnchorId(format!("{tag}_end"));
        let anchors = vec![
            Anchor {
                id: start_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(start),
            },
            Anchor {
                id: end_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(end),
            },
        ];
        let range = AnchorRange {
            start: AnchorRef {
                anchor_id: start_id.clone(),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: end_id,
                affinity: Affinity::After,
            },
        };
        let op = if start == end {
            EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: start_id,
                    affinity: Affinity::After,
                },
                text: text.to_owned(),
            }
        } else if text.is_empty() {
            EditOp::DeleteRange { range }
        } else {
            EditOp::ReplaceRange {
                range,
                text: text.to_owned(),
            }
        };
        let tx = Transaction {
            id: TransactionId(format!("{tag}-{}", rev.get())),
            origin: MutationOrigin::HumanInput,
            base_revision: rev,
            ops: vec![op],
            metadata: TransactionMetadata::default(),
        };
        if !self.commit_semantic_edit(tx, anchors) {
            return false;
        }
        let len_after = self.editor_state.document.rope().len_bytes();
        let inserted = (len_after + (end - start)).saturating_sub(len_before);
        self.place_caret_at(start + inserted);
        self.clear_selection();
        self.notification = None;
        true
    }

    /// Replaces the selection with `text` when there is one. Returns whether a
    /// selection existed, so a caller can fall through to its plain insert.
    /// A read-only document refuses, and the selection stays.
    pub(super) fn replace_selection(&mut self, text: &str) -> bool {
        let Some((start, end)) = self.selection_range() else {
            // A zero-width anchor is no selection, and must not outlive the
            // edit that follows it.
            self.clear_selection();
            return false;
        };
        if self.readonly {
            self.notification = Some(READ_ONLY.into());
            return true;
        }
        self.commit_replace(start, end, text, "sel");
        true
    }

    /// Delete: the character after the caret, or the selection if there is one.
    ///
    /// At the end of a line it removes the line terminator, which joins the
    /// next line up (two bytes in a CRLF file). At the end of the document it
    /// does nothing, and commits nothing, so the revision does not move.
    pub(super) fn delete_forward(&mut self) {
        if self.readonly {
            self.notification = Some(READ_ONLY.into());
            return;
        }
        if self.replace_selection("") {
            return;
        }
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        let width = if col < line.len() {
            // One grapheme CLUSTER, the span the Right arrow crosses, never one
            // byte or one scalar: a range that ends inside a multi-byte character
            // is refused by the document layer, and a scalar would leave a
            // fragment of an emoji or a base letter without its accent.
            next_cluster_boundary(&line, col) - col
        } else if self.cursor_row + 1 < self.line_count() {
            let raw = self
                .editor_state
                .document
                .rope()
                .line_to_string(self.cursor_row)
                .unwrap_or_default();
            raw.len() - line.len()
        } else {
            0
        };
        if width == 0 {
            return;
        }
        let start = self.current_byte_offset();
        self.commit_replace(start, start + width, "", "delf");
    }

    /// Copies `text` through the clipboard chain. The document is not touched
    /// either way (F-007-UNW-01); a failure is said aloud (F-007-UNW-02).
    fn copy_text(&mut self, text: &str) -> bool {
        match copy_to_clipboard(&mut self.clipboard, text) {
            Ok(outcome) => {
                if let Some(sequence) = outcome.terminal_sequence {
                    // Written after the next frame with the other protocol
                    // bytes, never into the document (spec 21.2).
                    self.pending_graphics.extend_from_slice(sequence.as_bytes());
                }
                self.notification = Some(format!("Copied {} characters", text.chars().count()));
                true
            }
            Err(error) => {
                self.notification = Some(format!("Copy failed, nothing changed: {error}"));
                false
            }
        }
    }

    /// The selected text, if any.
    fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection_range()?;
        self.editor_state
            .document
            .rope()
            .slice_to_string(start..end)
            .ok()
    }

    /// Ctrl+C: copies the selection and leaves the document alone.
    pub(super) fn copy_selection(&mut self) {
        match self.selected_text() {
            Some(text) => {
                self.copy_text(&text);
            }
            None => self.notification = Some("Nothing selected to copy".into()),
        }
    }

    /// Ctrl+X: copies the selection, then removes it. If the copy fails the
    /// selection stays, so nothing is lost to a clipboard that did not take it.
    pub(super) fn cut_selection(&mut self) {
        if self.refuse_modal_paste_or_cut() {
            return;
        }
        if self.readonly {
            self.notification = Some(READ_ONLY.into());
            return;
        }
        let Some(text) = self.selected_text() else {
            self.notification = Some("Nothing selected to cut".into());
            return;
        };
        if self.copy_text(&text) {
            self.replace_selection("");
            self.notification = Some(format!("Cut {} characters", text.chars().count()));
        }
    }

    /// Ctrl+V: inserts the editor's clipboard text at the caret, in place of the
    /// selection if there is one, as one transaction.
    pub(super) fn paste_clipboard(&mut self) {
        if self.refuse_modal_paste_or_cut() {
            return;
        }
        if self.readonly {
            self.notification = Some(READ_ONLY.into());
            return;
        }
        let Some(text) = self
            .clipboard
            .paste()
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
        else {
            self.notification = Some("Clipboard is empty".into());
            return;
        };
        if self.replace_selection(&text) {
            return;
        }
        let at = self.current_byte_offset();
        self.commit_replace(at, at, &text, "paste");
    }

    /// One bracketed paste (ADR-036): the terminal's whole paste, already
    /// normalised to LF by the adapter, applied exactly as Ctrl+V applies the
    /// clipboard -- one `HumanInput` transaction through `commit_replace`, in
    /// place of the selection if one exists, one undo step.
    ///
    /// It never goes through `insert_char`/`insert_newline`, the per-key path
    /// where trigger recognition belongs (F-004-STA-01, by construction). It is
    /// refused with a notice, changing nothing, while a modal or prompt owns
    /// input, in a read-only document, or above the paste limit (INV-011);
    /// never truncated.
    pub(super) fn handle_paste(&mut self, text: &str) {
        // R935-MODAL3-05: an open prompt owns paste before the Normal/Visual refusal.
        self.sync_modal_subset();
        if self.emacs_paste(text) {
            return;
        }
        if self.modal_owns_input() {
            self.user_scrolled = false;
            self.notification =
                Some("Paste goes to the document: close the open prompt first".into());
            return;
        }
        if self.refuse_modal_paste_or_cut() {
            return;
        }
        self.user_scrolled = false;
        if text.is_empty() {
            return;
        }
        if text.len() > self.paste_limit_bytes {
            self.notification = Some(format!(
                "Paste refused: {} bytes is over the {} byte paste limit (EDITXR_PASTE_LIMIT)",
                text.len(),
                self.paste_limit_bytes
            ));
            return;
        }
        // A paste ends an image gesture and engages the caret's line exactly as
        // the Ctrl+V edit key does (F-055-UBI-06; `caret_act`).
        self.end_image_gesture_for_key("ctrl+v");
        let act = self.begin_caret_act("ctrl+v");
        if self.readonly {
            self.notification = Some(READ_ONLY.into());
        } else if !self.replace_selection(text) {
            let at = self.current_byte_offset();
            self.commit_replace(at, at, text, "paste");
        }
        self.end_caret_act("ctrl+v", act);
    }

    /// Shift+arrow: moves the caret as the plain arrow does and keeps the
    /// anchor, setting it to where the caret was if there was none.
    fn extend_selection(&mut self, key: &str) {
        let Some(plain) = plain_move(key) else {
            return;
        };
        if matches!(plain, "ctrl+home" | "ctrl+end" | "ctrl+left" | "ctrl+right")
            && !self.default_profile_owns_key()
        {
            return;
        }
        let (row, col) = match (self.selection_anchor_row, self.selection_anchor_col) {
            (Some(row), Some(col)) => (row, col),
            _ => (self.cursor_row, self.cursor_col),
        };
        // The plain arrow ends a selection (`clears_selection`); run it, then
        // put the anchor back. That reuses its caret rules wholesale -- hidden
        // syntax, the goal column, the reveal of the row entered.
        self.handle_editor_key(plain);
        self.selection_anchor_row = Some(row);
        self.selection_anchor_col = Some(col);
    }

    /// The keys of [`is_text_input_key`].
    pub(super) fn handle_text_input_key(&mut self, key: &str) {
        match key {
            "delete" => self.delete_forward(),
            "ctrl+x" => self.cut_selection(),
            "ctrl+c" => self.copy_selection(),
            "ctrl+v" => self.paste_clipboard(),
            "ctrl+insert" | "shift+insert"
                if self.modal_editing.mode == super::modal_editing::Mode::Disabled
                    && !self.emacs.enabled =>
            {
                if key == "ctrl+insert" {
                    self.copy_selection();
                } else {
                    let act = self.begin_caret_act("ctrl+v");
                    self.paste_clipboard();
                    self.end_caret_act("ctrl+v", act);
                }
            }
            "ctrl+insert" | "shift+insert" => {}
            _ => self.extend_selection(key),
        }
    }

    /// The open context menu owns the keyboard (F-010-STA-02).
    ///
    /// Returns whether it consumed the key. Up, Down, Home, End, Page Up,
    /// Page Down, Tab and Shift+Tab move the highlight. Digits 1..9 highlight an
    /// action if present. Enter runs the highlighted action and closes; Esc
    /// closes. Other keys are consumed and do nothing: before this, a key typed
    /// behind the menu edited the document the menu was drawn over. Ctrl+Q alone
    /// is let through after the menu closes, so a menu can never stand between
    /// the reader and quitting.
    pub(super) fn try_context_menu_key(&mut self, key: &str) -> bool {
        let Some(menu) = self.context_menu.as_mut() else {
            return false;
        };
        match key {
            "up" | "shift+tab" | "k" => menu.select_prev(),
            "down" | "tab" | "j" => menu.select_next(),
            "home" | "page-up" | "pageup" | "ctrl+home" => menu.select_first(),
            "end" | "page-down" | "pagedown" | "ctrl+end" => menu.select_last(),
            "esc" | "ctrl+g" | "ctrl+c" | "ctrl+[" => {
                self.context_menu = None;
                self.notification = None;
            }
            "enter" => {
                let label = menu.selected_action().map(|a| a.label.clone());
                let action = menu.execute_selected();
                let click_row = menu.click_position.0;
                self.context_menu = None;
                self.run_menu_action(action.as_ref(), label, click_row);
            }
            "ctrl+q" => {
                self.context_menu = None;
                return false;
            }
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                let d = usize::from(key.as_bytes()[0] - b'0');
                if d <= menu.actions.len() {
                    menu.selected_index = d - 1;
                }
            }
            _ => {}
        }
        true
    }

    /// Toggles the task checkbox on `row` through one `commit_replace` of that
    /// line's text without its terminator (`tag` is `"menu_task_toggle"` for the
    /// context menu and `"tasktoggle"` for `alt+enter`).
    fn toggle_task_row(
        &mut self,
        row: usize,
        tag: &str,
        missing_notice: &str,
    ) -> Option<TaskState> {
        if self.readonly {
            self.notification = Some(READ_ONLY.into());
            return None;
        }
        let line = self.line_without_terminator(row);
        let Some((replacement, state)) = toggle_task_line(&line) else {
            self.notification = Some(missing_notice.into());
            return None;
        };
        let start = self.editor_state.document.rope().byte_of_row(row);
        self.commit_replace(start, start + line.len(), &replacement, tag)
            .then_some(state)
    }

    /// `alt+enter` in the default profile (R1056-253-TT-01..06): toggles the
    /// task checkbox on the caret line in one edit, keeps the caret column and
    /// line terminator, clears any selection, and sets the status notice.
    pub(super) fn try_alt_enter_toggle_task(&mut self) -> bool {
        if self.has_secondary_cursors()
            || self.modal_owns_input()
            || self.modal_editing.mode != super::modal_editing::Mode::Disabled
            || self.emacs.enabled
        {
            return false;
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        if !self.readonly {
            self.clear_selection();
            let raw_bytes = self.editor_state.document.rope().to_bytes();
            let text = String::from_utf8_lossy(&raw_bytes);
            if matches!(
                resolve_semantic_context_at(&text, row),
                SemanticContext::CodeFence { .. }
            ) {
                self.notification = Some("Not a task item".into());
                return true;
            }
        }
        if let Some(state) = self.toggle_task_row(row, "tasktoggle", "Not a task item") {
            self.cursor_row = row;
            self.cursor_col = col.min(self.line_without_terminator(row).len());
            self.caret_focus = Some(row);
            self.notification = Some(
                match state {
                    TaskState::Checked => "Task checked",
                    TaskState::Unchecked => "Task unchecked",
                }
                .into(),
            );
        }
        true
    }

    /// Runs the action Enter chose. Cut, Copy and Paste are the editor's own
    /// and run as the keys do. Task toggles apply to the menu's clicked row in
    /// one semantic transaction. Other actions still report their unavailability.
    fn run_menu_action(
        &mut self,
        action: Option<&ContextActionId>,
        label: Option<String>,
        click_row: usize,
    ) {
        match action {
            Some(&ContextActionId::TextCut) => self.cut_selection(),
            Some(&ContextActionId::TextCopy) => self.copy_selection(),
            Some(&ContextActionId::TextPaste) => self.paste_clipboard(),
            Some(&ContextActionId::TaskToggleComplete) => {
                self.toggle_task_row(
                    click_row,
                    "menu_task_toggle",
                    "Cannot toggle: task marker unavailable",
                );
            }
            Some(_) => {
                let label = label.unwrap_or_default();
                self.notification = Some(format!("{label}: not available in this build yet"));
            }
            None => self.notification = None,
        }
    }
}

#[cfg(test)]
#[path = "context_menu_ctrl_g_cancel_tests.rs"]
mod context_menu_ctrl_g_cancel_tests;

#[cfg(test)]
#[path = "context_menu_ctrl_home_end_tests.rs"]
mod context_menu_ctrl_home_end_tests;

#[cfg(test)]
#[path = "context_menu_ctrl_c_cancel_tests.rs"]
mod context_menu_ctrl_c_cancel_tests;

#[cfg(test)]
#[path = "context_menu_ctrl_bracket_cancel_tests.rs"]
mod context_menu_ctrl_bracket_cancel_tests;

#[cfg(test)]
#[path = "clipboard_insert_shortcuts_tests.rs"]
mod clipboard_insert_shortcuts_tests;
