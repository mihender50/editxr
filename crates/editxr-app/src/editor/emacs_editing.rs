//! Opt-in, bounded, document-local editing state (R935-EMACS-01..09).
//! Source publication stays in the existing semantic transaction path.

use super::{prev_cluster_boundary, text_columns, text_input, EditorApp};
use editxr_core::markdown_projection::display_clusters;
use editxr_core::state::DocumentKey;

const ENTRY_BYTES: usize = 64 * 1024;
const RING_BYTES: usize = 256 * 1024;
const RING_ENTRIES: usize = 8;
const QUERY_BYTES: usize = 256;
const CASE_BYTES: usize = 256;
const SEARCH_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(super) struct EmacsEditing {
    pub(super) enabled: bool,
    identity: Option<DocumentKey>,
    revision: u64,
    mark: bool,
    ring: Vec<String>,
    generation: u64,
    receipt: Option<YankReceipt>,
    search: Option<Search>,
    #[cfg(test)]
    pub(super) deny_preparation_allocation: bool,
}

struct YankReceipt {
    identity: DocumentKey,
    revision: u64,
    generation: u64,
    index: usize,
    start: usize,
    end: usize,
}

struct Search {
    identity: DocumentKey,
    revision: u64,
    origin: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    mark: bool,
    query: String,
    forward: bool,
    hit: Option<usize>,
}

fn reserved(key: &str) -> bool {
    matches!(
        key,
        "ctrl+s" | "ctrl+shift+s" | "ctrl+q" | "ctrl+p" | "ctrl+f" | "ctrl+z" | "ctrl+y" | "ctrl+r"
    )
}

fn boundary(text: &str, offset: usize) -> bool {
    offset == text.len() || display_clusters(text).any(|(at, _, _)| at == offset)
}

impl EditorApp {
    fn emacs_other_profile(&self) -> bool {
        self.modal_editing.label().is_some()
            || self.config.active().keybindings
                != editxr_core::config::AppConfig::default().keybindings
    }

    /// Both profile activations meet at the app's validated palette dispatcher.
    pub(super) fn emacs_toggle_modal_profile(&mut self) {
        if self.emacs.enabled {
            self.notification =
                Some("Modal subset unavailable: another input profile is active".into());
        } else {
            self.toggle_modal_subset();
        }
    }

    /// Called before input and paint, including after externally reduced edits.
    pub(super) fn emacs_sync(&mut self) {
        if !self.emacs.enabled {
            return;
        }
        if !self.raw_view
            || self.emacs.identity != self.editor_state.document_key
            || self.emacs_other_profile()
        {
            self.emacs_reset();
            return;
        }
        let revision = self.editor_state.document.revision().get();
        if self.emacs.revision != revision {
            self.emacs_interrupt();
            self.emacs.revision = revision;
        }
        if self.modal_owns_input() {
            self.emacs_interrupt();
        }
    }

    pub(super) fn emacs_reset(&mut self) {
        self.emacs_interrupt();
        self.emacs = EmacsEditing::default();
    }

    /// Overlay/mouse/history/suspend takeover never restores old coordinates.
    pub(super) fn emacs_interrupt(&mut self) {
        if self.emacs.mark {
            self.clear_selection();
        }
        self.emacs.mark = false;
        self.emacs.search = None;
        self.emacs.receipt = None;
    }

    /// Ctrl+W is the tab-close chord (#659) and the subset's region kill (R935-EMACS-02 table).
    /// While the opt-in subset owns ordinary document input the spec table wins; no tab closes.
    pub(super) fn emacs_claims_tab_chord(&mut self, key: &str) -> bool {
        if !self.emacs.enabled {
            return false;
        }
        if key.starts_with("ctrl+page") {
            // Leaving this document parks its driver; transient mark/search/pop state must not resume.
            self.emacs_interrupt();
            return false;
        }
        if key != "ctrl+w" {
            return false;
        }
        self.emacs_sync();
        self.emacs.enabled && !self.modal_owns_input()
    }

    /// At narrow widths the ordinary status renderer owns the whole budget,
    /// especially for errors; the optional profile tag must not overflow it.
    pub(super) fn emacs_status_tag(&self, width: u16) -> Option<String> {
        (self.emacs.enabled && width >= 24).then(|| {
            if self.emacs.mark {
                "Emacs mark".to_string()
            } else {
                "Emacs subset".to_string()
            }
        })
    }

    pub(super) fn emacs_preserves_selection(&self) -> bool {
        self.emacs.enabled && (self.emacs.mark || self.emacs.search.is_some())
    }

    pub(super) fn emacs_prepare_key(&mut self, key: &str) -> bool {
        let stale_search = self.emacs.search.as_ref().is_some_and(|search| {
            self.editor_state.document_key != Some(search.identity)
                || self.editor_state.document.revision().get() != search.revision
                || !self.raw_view
        });
        let consume = stale_search && !reserved(key) && !self.modal_owns_input();
        self.emacs_sync();
        if key != "alt+shift+y" {
            self.emacs.receipt = None;
        }
        if reserved(key) && self.emacs.search.is_some() {
            self.emacs_cancel_search(true, false);
        }
        consume
    }

    pub(super) fn emacs_toggle(&mut self) {
        if self.emacs.enabled {
            self.emacs_reset();
            self.notification = Some("Emacs-style subset off".into());
            return;
        }
        if !self.raw_view {
            self.notification = Some("Switch to raw source (Ctrl+R) first".into());
            return;
        }
        if self.modal_owns_input() || self.emacs_other_profile() {
            self.notification = Some(
                "Emacs-style subset unavailable: another input profile or dialog is active".into(),
            );
            return;
        }
        let Some(identity) = self.editor_state.document_key else {
            self.notification =
                Some("Emacs-style subset unavailable: document identity missing".into());
            return;
        };
        self.emacs = EmacsEditing {
            enabled: true,
            identity: Some(identity),
            revision: self.editor_state.document.revision().get(),
            ..EmacsEditing::default()
        };
        self.notification = Some("Emacs-style subset on (Alt+S/R search, Alt+Y yank)".into());
    }

    pub(super) fn emacs_command(&mut self, id: &str) {
        self.emacs_sync();
        if id == "edit.toggle_emacs_subset" {
            self.emacs_toggle();
        } else if !self.emacs.enabled {
            self.notification = Some("Enable the Emacs-style subset first".into());
        } else {
            match id {
                "edit.emacs_set_mark" => self.emacs_set_mark(),
                "edit.emacs_kill_line" => self.emacs_kill(false),
                "edit.emacs_kill_region" => self.emacs_kill(true),
                "edit.emacs_yank" => self.emacs_yank(false),
                "edit.emacs_yank_pop" => self.emacs_yank(true),
                "edit.emacs_isearch_forward" => self.emacs_search_start(true),
                "edit.emacs_isearch_backward" => self.emacs_search_start(false),
                _ => {}
            }
        }
    }

    /// Recenter in the current text area without changing the caret or document.
    fn emacs_recenter(&mut self) {
        let (width, height) = self.viewport;
        let text_height = usize::from(height.saturating_sub(1));
        if text_height == 0 {
            return;
        }
        let caret_row = if self.soft_wrap {
            let Some((row, _)) =
                self.source_to_visual_point(self.cursor_row, self.cursor_col, width, height)
            else {
                return;
            };
            row
        } else {
            self.cursor_row
        };
        self.scroll_offset = caret_row.saturating_sub(text_height / 2);
        self.user_scrolled = false;
    }

    pub(super) fn emacs_key(&mut self, key: &str) -> bool {
        if !self.emacs.enabled {
            return false;
        }
        if self.emacs.search.is_some() {
            return self.emacs_search_key(key);
        }
        match key {
            "ctrl+l" => self.emacs_recenter(),
            "ctrl+space" | "ctrl+2" => self.emacs_set_mark(),
            "alt+@" | "alt+shift+@" => self.emacs_mark_word(),
            "ctrl+k" => self.emacs_kill(false),
            // R1066-668-EJS: a selection or active mark keeps the ordinary handling.
            "alt+space" if !self.emacs.mark && self.selection_range().is_none() => {
                self.emacs_just_one_space();
            }
            // R1068-668-DHS: a selection or active mark keeps the ordinary handling.
            "alt+\\" if !self.emacs.mark && self.selection_range().is_none() => {
                self.emacs_delete_horizontal_space();
            }
            // R1066-668-EDI: a selection or active mark keeps ordinary handling.
            "alt+^" | "alt+shift+^" if !self.emacs.mark && self.selection_range().is_none() => {
                self.emacs_delete_indentation();
            }
            "ctrl+w" => self.emacs_kill(true),
            "alt+w" => self.emacs_copy_region(),
            "alt+d" => self.emacs_kill_word(),
            "alt+delete" if !self.config.active().keybindings.contains_key(key) => {
                self.emacs_kill_word();
            }
            "alt+backspace" => self.emacs_kill_word_backward(),
            "alt+y" => self.emacs_yank(false),
            "alt+shift+y" => self.emacs_yank(true),
            "alt+s" => self.emacs_search_start(true),
            "alt+r" => self.emacs_search_start(false),
            "alt+f" | "alt+b" => self.emacs_move_word(key == "alt+f"),
            "alt+}" | "alt+shift+}" | "alt+{" | "alt+shift+{" => {
                self.emacs_move_paragraph(matches!(key, "alt+}" | "alt+shift+}"));
            }
            // A live selection keeps the ordinary editor's existing Alt+T behavior.
            "alt+t" if !self.emacs.mark && self.selection_range().is_none() => {
                self.emacs_transpose_words();
            }
            "alt+<" | "alt+shift+<" | "alt+>" | "alt+shift+>" => {
                self.emacs_move_buffer_edge(matches!(key, "alt+>" | "alt+shift+>"));
            }
            "alt+v" => self.emacs_page_up(),
            "alt+shift+v" | "alt+shift+V" | "alt+V"
                if !self.config.active().keybindings.contains_key("alt+shift+v")
                    && !self.config.active().keybindings.contains_key(key) =>
            {
                self.emacs_page_down();
            }
            "alt+u" | "alt+l" | "alt+c" => self.emacs_case_word(key),
            "esc" | "ctrl+g" if self.emacs.mark => self.emacs_interrupt(),
            "ctrl+b" | "ctrl+a" | "ctrl+e" | "ctrl+n" | "alt+m" => {
                self.emacs_move(key);
            }
            _ => return false,
        }
        true
    }

    fn emacs_move(&mut self, key: &str) {
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        if key == "ctrl+n" {
            let goal = self
                .goal_screen_col
                .unwrap_or_else(|| text_columns(&line[..col]));
            self.goal_screen_col = Some(goal);
            if self.cursor_row + 1 < self.line_count() {
                self.cursor_row += 1;
                let next = self.current_line_content();
                let mut used = 0;
                self.cursor_col = next.len();
                for (at, _, width) in display_clusters(&next) {
                    if used + usize::from(width) > goal {
                        self.cursor_col = at;
                        break;
                    }
                    used += usize::from(width);
                }
            } else {
                self.cursor_col = line.len();
            }
        } else {
            self.goal_screen_col = None;
            self.cursor_col = match key {
                "ctrl+b" => prev_cluster_boundary(&line, col),
                "ctrl+a" => 0,
                // R1059-668-EBTI-01..03: the first cluster that is not a space or a tab, else the end.
                "alt+m" => display_clusters(&line)
                    .find(|(_, cluster, _)| !matches!(*cluster, " " | "\t"))
                    .map_or(line.len(), |(at, _, _)| at),
                _ => line.len(),
            };
        }
        self.caret_focus = Some(self.cursor_row);
    }

    /// Select forward by the shared word policy without moving the caret.
    /// Validate a live anchor using borrowed line views, not a document-sized copy.
    fn emacs_mark_word(&mut self) {
        let caret = self.current_byte_offset();
        let mut start = caret;
        if let (true, Some(anchor_row), Some(anchor_col)) = (
            self.emacs.mark,
            self.selection_anchor_row,
            self.selection_anchor_col,
        ) {
            let mut row = 0;
            let mut line_start = 0;
            self.editor_state.document.rope().for_each_line(|line| {
                if row == anchor_row
                    && anchor_col <= line.trim_end_matches(['\r', '\n']).len()
                    && boundary(line, anchor_col)
                {
                    let anchor = line_start + anchor_col;
                    if anchor > caret {
                        start = anchor;
                    }
                }
                row += 1;
                line_start += line.len();
            });
        }
        let target = self.emacs_word_target(start, true);
        if target <= start {
            return;
        }
        let (row, col) = self.row_col_for_offset(target);
        self.selection_anchor_row = Some(row);
        self.selection_anchor_col = Some(col);
        self.emacs.mark = true;
    }

    /// Move across whole word graphemes without materializing a second document string.
    /// Each call visits each rope line at most once and keeps only byte offsets.
    fn emacs_move_word(&mut self, forward: bool) {
        let caret = self.current_byte_offset();
        let target = self.emacs_word_target(caret, forward);
        let (row, col) = self.row_col_for_offset(target);
        self.cursor_row = row;
        self.cursor_col = col;
        self.goal_screen_col = None;
        self.caret_focus = Some(row);
    }

    fn emacs_move_paragraph(&mut self, forward: bool) {
        if !self.emacs.mark {
            self.clear_selection();
        }
        self.modal_paragraph_motion(forward);
        self.goal_screen_col = None;
        self.caret_focus = Some(self.cursor_row);
    }

    fn emacs_move_buffer_edge(&mut self, to_end: bool) {
        if !self.emacs.mark {
            self.clear_selection();
        }
        if to_end {
            let last_row = self.line_count().saturating_sub(1);
            self.cursor_row = last_row;
            self.cursor_col = self.current_line_content().len();
        } else {
            self.cursor_row = 0;
            self.cursor_col = 0;
        }
        self.goal_screen_col = None;
        self.caret_focus = Some(self.cursor_row);
    }

    fn emacs_page_up(&mut self) {
        if !self.emacs.mark {
            self.clear_selection();
        }
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        let goal = self
            .goal_screen_col
            .unwrap_or_else(|| text_columns(&line[..col]));
        self.goal_screen_col = Some(goal);
        let step = usize::from(self.viewport.1).saturating_sub(1).max(1);
        self.cursor_row = self.cursor_row.saturating_sub(step);
        let target = self.current_line_content();
        let mut used = 0;
        self.cursor_col = target.len();
        for (at, _, width) in display_clusters(&target) {
            if used + usize::from(width) > goal {
                self.cursor_col = at;
                break;
            }
            used += usize::from(width);
        }
        self.caret_focus = Some(self.cursor_row);
    }

    fn emacs_page_down(&mut self) {
        if !self.emacs.mark {
            self.clear_selection();
        }
        let line = self.current_line_content();
        let col = self.cursor_col.min(line.len());
        let goal = self
            .goal_screen_col
            .unwrap_or_else(|| text_columns(&line[..col]));
        self.goal_screen_col = Some(goal);
        let step = usize::from(self.viewport.1).saturating_sub(1).max(1);
        let last_row = self.line_count().saturating_sub(1);
        self.cursor_row = self.cursor_row.saturating_add(step).min(last_row);
        let target = self.current_line_content();
        let mut used = 0;
        self.cursor_col = target.len();
        for (at, _, width) in display_clusters(&target) {
            if used + usize::from(width) > goal {
                self.cursor_col = at;
                break;
            }
            used += usize::from(width);
        }
        self.caret_focus = Some(self.cursor_row);
    }

    fn emacs_word_target(&self, caret: usize, forward: bool) -> usize {
        let rope = self.editor_state.document.rope();
        let mut line_start = 0usize;
        let mut target = None;

        if forward {
            let mut in_word = false;
            rope.for_each_line(|line| {
                if target.is_some() {
                    line_start += line.len();
                    return;
                }
                for (at, cluster, _) in display_clusters(line) {
                    let absolute = line_start + at;
                    if absolute < caret {
                        continue;
                    }
                    let is_word_cluster = cluster.chars().next().is_some_and(char::is_alphanumeric);
                    if in_word && !is_word_cluster {
                        target = Some(absolute);
                        break;
                    }
                    in_word |= is_word_cluster;
                }
                if target.is_none() && in_word {
                    // A physical line is a separator even if the rope line view omits its
                    // terminator from grapheme iteration.
                    target = Some(line_start + line.trim_end_matches(['\r', '\n']).len());
                }
                line_start += line.len();
            });
            *target.get_or_insert(rope.len_bytes())
        } else {
            let mut in_word = false;
            let mut last_word_start = None;
            let mut reached_caret = false;
            rope.for_each_line(|line| {
                if reached_caret {
                    line_start += line.len();
                    return;
                }
                for (at, cluster, _) in display_clusters(line) {
                    let absolute = line_start + at;
                    if absolute >= caret {
                        reached_caret = true;
                        break;
                    }
                    let is_word_cluster = cluster.chars().next().is_some_and(char::is_alphanumeric);
                    if is_word_cluster {
                        if !in_word {
                            last_word_start = Some(absolute);
                        }
                        in_word = true;
                    } else {
                        in_word = false;
                    }
                }
                line_start += line.len();
            });
            last_word_start.unwrap_or(0)
        }
    }

    fn emacs_set_mark(&mut self) {
        if self.emacs.mark {
            self.emacs_interrupt();
        } else {
            let line = self.current_line_content();
            if !boundary(&line, self.cursor_col) {
                self.cursor_col = prev_cluster_boundary(&line, self.cursor_col);
            }
            self.selection_anchor_row = Some(self.cursor_row);
            self.selection_anchor_col = Some(self.cursor_col);
            self.emacs.mark = true;
            self.notification = Some("Emacs mark set".into());
        }
    }

    /// Capacity is checked before copying; callers bound the range first.
    fn emacs_copy_range(&self, start: usize, end: usize) -> Option<String> {
        let rope = self.editor_state.document.rope();
        if start > end || end > rope.len_bytes() {
            return None;
        }
        let mut text = String::new();
        text.try_reserve_exact(end - start).ok()?;
        let mut offset = 0usize;
        let mut valid = true;
        rope.for_each_line(|line| {
            let next = offset + line.len();
            let from = start.saturating_sub(offset).min(line.len());
            let to = end.saturating_sub(offset).min(line.len());
            if from < to {
                if let Some(part) = line.get(from..to) {
                    text.push_str(part);
                } else {
                    valid = false;
                }
            }
            offset = next;
        });
        (valid && text.len() == end - start).then_some(text)
    }

    fn emacs_valid_endpoint(&self, offset: usize) -> bool {
        if offset > self.editor_state.document.rope().len_bytes() {
            return false;
        }
        let (row, col) = self.row_col_for_offset(offset);
        let rope = self.editor_state.document.rope();
        // A row/column round trip rejects a byte in the middle of CRLF.
        if rope.byte_of_row(row) + col != offset {
            return false;
        }
        let line = rope.line_to_string(row).unwrap_or_default();
        boundary(&line, col)
    }

    fn emacs_can_edit(&mut self) -> bool {
        if self.readonly || self.editor_state.conflict_modal.is_some() || self.modal_owns_input() {
            self.notification =
                Some("Cannot edit: document is read-only or another dialog owns input".into());
            false
        } else {
            true
        }
    }

    /// Alt+Space: collapse the run of spaces and tabs touching the caret into
    /// one space, or insert one when none touches it (R1066-668-EJS-01..04).
    fn emacs_just_one_space(&mut self) {
        if !self.emacs_can_edit() {
            return;
        }
        let line = self.current_line_content();
        let caret = self.cursor_col.min(line.len());
        let blank = |byte: &u8| matches!(byte, b' ' | b'\t');
        let bytes = line.as_bytes();
        let from = bytes[..caret]
            .iter()
            .rposition(|b| !blank(b))
            .map_or(0, |at| at + 1);
        let to = bytes[caret..]
            .iter()
            .position(|b| !blank(b))
            .map_or(bytes.len(), |at| caret + at);
        if &line[from..to] == " " {
            self.cursor_col = to;
            return;
        }
        let row_start = self
            .editor_state
            .document
            .rope()
            .byte_of_row(self.cursor_row);
        let (start, end) = (row_start + from, row_start + to);
        if !self.emacs_valid_endpoint(start) || !self.emacs_valid_endpoint(end) {
            self.notification = Some("Just-one-space refused: invalid grapheme range".into());
            return;
        }
        let identity = self.editor_state.document_key;
        let revision = self.editor_state.document.revision().get();
        if identity != self.emacs.identity
            || revision != self.emacs.revision
            || !self.commit_replace(start, end, " ", "emacs-just-one-space")
        {
            return;
        }
        self.clear_secondary_cursors();
        self.emacs.receipt = None;
        self.emacs.revision = self.editor_state.document.revision().get();
    }

    /// Alt+\: remove every space and tab touching the caret on its line, in one
    /// history step and without touching the kill ring (R1068-668-DHS-01..03).
    fn emacs_delete_horizontal_space(&mut self) {
        if !self.emacs_can_edit() {
            return;
        }
        let line = self.current_line_content();
        let caret = self.cursor_col.min(line.len());
        let blank = |byte: &u8| matches!(byte, b' ' | b'\t');
        let bytes = line.as_bytes();
        let from = bytes[..caret]
            .iter()
            .rposition(|b| !blank(b))
            .map_or(0, |at| at + 1);
        let to = bytes[caret..]
            .iter()
            .position(|b| !blank(b))
            .map_or(bytes.len(), |at| caret + at);
        if from == to {
            return;
        }
        let row_start = self
            .editor_state
            .document
            .rope()
            .byte_of_row(self.cursor_row);
        let (start, end) = (row_start + from, row_start + to);
        if !self.emacs_valid_endpoint(start) || !self.emacs_valid_endpoint(end) {
            self.notification =
                Some("Delete-horizontal-space refused: invalid grapheme range".into());
            return;
        }
        let identity = self.editor_state.document_key;
        let revision = self.editor_state.document.revision().get();
        if identity != self.emacs.identity
            || revision != self.emacs.revision
            || !self.commit_replace(start, end, "", "emacs-delete-horizontal-space")
        {
            return;
        }
        self.clear_secondary_cursors();
        self.emacs.receipt = None;
        self.emacs.revision = self.editor_state.document.revision().get();
    }

    fn emacs_kill_word(&mut self) {
        if !self.emacs_can_edit() {
            return;
        }
        let start = self.current_byte_offset();
        let end = self.emacs_word_target(start, true);
        self.emacs_kill_range(
            (start < end).then_some((start, end)),
            "Nothing to kill: no word after the caret",
            "emacs-kill-word",
        );
    }

    fn emacs_kill_word_backward(&mut self) {
        if !self.emacs_can_edit() {
            return;
        }
        let end = self.current_byte_offset();
        let start = self.emacs_word_target(end, false);
        self.emacs_kill_range(
            (start < end).then_some((start, end)),
            "Nothing to kill: no word before the caret",
            "emacs-kill-word-backward",
        );
    }

    fn emacs_kill(&mut self, region: bool) {
        if !self.emacs_can_edit() {
            return;
        }
        let range = if region {
            self.emacs.mark.then(|| self.selection_range()).flatten()
        } else {
            let start = self.current_byte_offset();
            let rope = self.editor_state.document.rope();
            let line = rope.line_to_string(self.cursor_row).unwrap_or_default();
            let content = line.trim_end_matches(&['\r', '\n'][..]).len();
            let end = rope.byte_of_row(self.cursor_row)
                + if self.cursor_col < content {
                    content
                } else {
                    line.len()
                };
            (start < end).then_some((start, end))
        };
        self.emacs_kill_range(
            range,
            "Nothing to kill: no nonempty region or line suffix",
            "emacs-kill",
        );
    }

    fn emacs_copy_region(&mut self) {
        if self.editor_state.conflict_modal.is_some() || self.modal_owns_input() {
            self.notification = Some("Cannot copy: another dialog owns input".into());
            return;
        }
        let range = self
            .emacs
            .mark
            .then(|| self.selection_range())
            .flatten()
            .filter(|(s, e)| s < e);
        let Some((start, end)) = range else {
            self.notification = Some("Nothing to copy: no nonempty region".into());
            return;
        };
        if end - start > ENTRY_BYTES {
            self.notification = Some("Copy refused: entry exceeds 64 KiB".into());
            return;
        }
        if !self.emacs_valid_endpoint(start) || !self.emacs_valid_endpoint(end) {
            self.notification = Some("Copy refused: invalid grapheme range".into());
            return;
        }
        #[cfg(test)]
        if self.emacs.deny_preparation_allocation {
            self.notification = Some("Copy refused: injected preparation allocation denial".into());
            return;
        }
        let Some(generation) = self.emacs.generation.checked_add(1) else {
            self.notification = Some("Copy refused: ring generation exhausted".into());
            return;
        };
        if self
            .emacs
            .ring
            .try_reserve(RING_ENTRIES.saturating_sub(self.emacs.ring.len()))
            .is_err()
        {
            self.notification = Some("Copy refused: ring allocation unavailable".into());
            return;
        }
        let Some(payload) = self.emacs_copy_range(start, end) else {
            self.notification = Some("Copy refused: payload allocation unavailable".into());
            return;
        };
        let identity = self.editor_state.document_key;
        let revision = self.editor_state.document.revision().get();
        if identity != self.emacs.identity || revision != self.emacs.revision {
            return;
        }
        while self.emacs.ring.len() >= RING_ENTRIES
            || self.emacs.ring.iter().map(String::len).sum::<usize>() + payload.len() > RING_BYTES
        {
            self.emacs.ring.pop();
        }
        self.emacs.ring.insert(0, payload);
        self.emacs.generation = generation;
        self.emacs.mark = false;
        self.emacs.receipt = None;
        self.clear_selection();
    }

    fn emacs_kill_range(
        &mut self,
        range: Option<(usize, usize)>,
        empty_notice: &'static str,
        history_label: &'static str,
    ) {
        let Some((start, end)) = range else {
            self.notification = Some(empty_notice.into());
            return;
        };
        if end - start > ENTRY_BYTES {
            self.notification = Some("Kill refused: entry exceeds 64 KiB".into());
            return;
        }
        if !self.emacs_valid_endpoint(start) || !self.emacs_valid_endpoint(end) {
            self.notification = Some("Kill refused: invalid grapheme range".into());
            return;
        }
        #[cfg(test)]
        if self.emacs.deny_preparation_allocation {
            self.notification = Some("Kill refused: injected preparation allocation denial".into());
            return;
        }
        let Some(generation) = self.emacs.generation.checked_add(1) else {
            self.notification = Some("Kill refused: ring generation exhausted".into());
            return;
        };
        if self
            .emacs
            .ring
            .try_reserve(RING_ENTRIES.saturating_sub(self.emacs.ring.len()))
            .is_err()
        {
            self.notification = Some("Kill refused: ring allocation unavailable".into());
            return;
        }
        let Some(payload) = self.emacs_copy_range(start, end) else {
            self.notification = Some("Kill refused: payload allocation unavailable".into());
            return;
        };
        let identity = self.editor_state.document_key;
        let revision = self.editor_state.document.revision().get();
        if identity != self.emacs.identity
            || revision != self.emacs.revision
            || !self.commit_replace(start, end, "", history_label)
        {
            return;
        }
        self.clear_secondary_cursors();
        // All ring capacity and payload allocation precede the semantic commit.
        while self.emacs.ring.len() >= RING_ENTRIES
            || self.emacs.ring.iter().map(String::len).sum::<usize>() + payload.len() > RING_BYTES
        {
            self.emacs.ring.pop();
        }
        self.emacs.ring.insert(0, payload);
        self.emacs.generation = generation;
        self.emacs.mark = false;
        self.emacs.receipt = None;
        self.emacs.revision = self.editor_state.document.revision().get();
    }

    /// Alt+U / Alt+L / Alt+C: case-map the next word on the current logical line.
    /// Ctrl+T is deliberately absent: it is the line-number gutter toggle (R935-EMACS2 narrowing).
    fn emacs_case_word(&mut self, key: &str) {
        if !self.emacs_can_edit() {
            return;
        }
        let line = self.current_line_content();
        let caret = self.cursor_col.min(line.len());
        let Some((from, to)) = next_word_range(&line, caret) else {
            self.notification = Some("No following word on this line".into());
            return;
        };
        if to - from > CASE_BYTES {
            self.notification = Some("Case change refused: word exceeds 256 bytes".into());
            return;
        }
        let row_start = self
            .editor_state
            .document
            .rope()
            .byte_of_row(self.cursor_row);
        let (start, end) = (row_start + from, row_start + to);
        if !self.emacs_valid_endpoint(start) || !self.emacs_valid_endpoint(end) {
            self.notification = Some("Case change refused: invalid grapheme range".into());
            return;
        }
        #[cfg(test)]
        if self.emacs.deny_preparation_allocation {
            self.notification = Some("Case change refused: injected allocation denial".into());
            return;
        }
        let mut mapped = String::new();
        if mapped.try_reserve_exact((to - from) * 3).is_err() {
            self.notification = Some("Case change refused: allocation unavailable".into());
            return;
        }
        map_case(&line[from..to], key, &mut mapped);
        let identity = self.editor_state.document_key;
        let revision = self.editor_state.document.revision().get();
        if identity != self.emacs.identity
            || revision != self.emacs.revision
            || !self.commit_replace(start, end, &mapped, "emacs-case")
        {
            return;
        }
        self.clear_secondary_cursors();
        self.emacs.mark = false;
        self.emacs.receipt = None;
        self.emacs.revision = self.editor_state.document.revision().get();
    }

    /// Alt+T swaps the two words selected by the shared Emacs word-boundary walker.
    fn emacs_transpose_words(&mut self) {
        if !self.emacs_can_edit() {
            return;
        }
        let row_start = self
            .editor_state
            .document
            .rope()
            .byte_of_row(self.cursor_row);
        let line = self.current_line_content();
        let line_end = row_start + line.len();
        let caret = row_start + self.cursor_col.min(line.len());

        let first_start = self.emacs_word_target(caret, false);
        let first_end = self.emacs_word_target(first_start, true);
        if first_start < row_start || first_start >= first_end || first_end > line_end {
            self.notification = Some("Nothing to transpose".into());
            return;
        }

        let candidate_end = self.emacs_word_target(first_end, true);
        let candidate_start = self.emacs_word_target(candidate_end, false);
        let (start, middle_start, middle_end, end) =
            if candidate_start > first_start && candidate_end > first_end {
                (first_start, first_end, candidate_start, candidate_end)
            } else {
                let previous_start = self.emacs_word_target(first_start, false);
                let previous_end = self.emacs_word_target(previous_start, true);
                if previous_start < row_start
                    || previous_start >= first_start
                    || previous_end <= previous_start
                    || previous_end > first_start
                {
                    self.notification = Some("Nothing to transpose".into());
                    return;
                }
                (previous_start, previous_end, first_start, first_end)
            };
        if end > line_end || middle_start > middle_end {
            self.notification = Some("Nothing to transpose".into());
            return;
        }

        let first = line[start - row_start..middle_start - row_start].to_string();
        let separator = line[middle_start - row_start..middle_end - row_start].to_string();
        let second = line[middle_end - row_start..end - row_start].to_string();
        let mut swapped = String::with_capacity(second.len() + separator.len() + first.len());
        swapped.push_str(&second);
        swapped.push_str(&separator);
        swapped.push_str(&first);

        let identity = self.editor_state.document_key;
        let revision = self.editor_state.document.revision().get();
        if identity != self.emacs.identity
            || revision != self.emacs.revision
            || !self.commit_replace(start, end, &swapped, "emacs-transpose-words")
        {
            return;
        }
        let (row, col) = self.row_col_for_offset(end);
        self.cursor_row = row;
        self.cursor_col = col;
        self.goal_screen_col = None;
        self.caret_focus = Some(row);
        self.emacs.mark = false;
        self.emacs.receipt = None;
        self.emacs.revision = self.editor_state.document.revision().get();
    }

    /// Alt+^ joins the current logical line onto the previous one.
    fn emacs_delete_indentation(&mut self) {
        if !self.emacs_can_edit() {
            return;
        }
        if self.cursor_row == 0 {
            self.notification = Some("Nothing to join: first line".into());
            return;
        }

        let rope = self.editor_state.document.rope();
        let previous = rope.line_to_string(self.cursor_row - 1).unwrap_or_default();
        let current = rope.line_to_string(self.cursor_row).unwrap_or_default();
        let previous = previous.trim_end_matches(&['\r', '\n'][..]);
        let current = current.trim_end_matches(&['\r', '\n'][..]);
        let blank = |byte: &u8| matches!(byte, b' ' | b'\t');
        let previous_end = previous
            .as_bytes()
            .iter()
            .rposition(|byte| !blank(byte))
            .map_or(0, |at| at + 1);
        let current_start = current
            .as_bytes()
            .iter()
            .position(|byte| !blank(byte))
            .unwrap_or(current.len());
        let previous_start = rope.byte_of_row(self.cursor_row - 1);
        let current_row_start = rope.byte_of_row(self.cursor_row);
        let start = previous_start + previous_end;
        let end = current_row_start + current_start;
        if !self.emacs_valid_endpoint(start) || !self.emacs_valid_endpoint(end) {
            self.notification = Some("Join refused: invalid grapheme range".into());
            return;
        }

        let previous_nonblank = previous_end > 0;
        let current_nonblank = current_start < current.len();
        let replacement = if previous_nonblank && current_nonblank {
            " "
        } else {
            ""
        };

        let identity = self.editor_state.document_key;
        let revision = self.editor_state.document.revision().get();
        if identity != self.emacs.identity
            || revision != self.emacs.revision
            || !self.commit_replace(start, end, replacement, "emacs-delete-indentation")
        {
            return;
        }
        let (row, col) = self.row_col_for_offset(start);
        self.cursor_row = row;
        self.cursor_col = col;
        self.goal_screen_col = None;
        self.caret_focus = Some(row);
        self.clear_secondary_cursors();
        self.emacs.mark = false;
        self.emacs.receipt = None;
        self.emacs.revision = self.editor_state.document.revision().get();
    }

    fn emacs_yank(&mut self, pop: bool) {
        if !self.emacs_can_edit() {
            return;
        }
        let Some(identity) = self.editor_state.document_key else {
            return;
        };
        let revision = self.editor_state.document.revision().get();
        let (index, start, end) = if pop {
            let Some(receipt) = &self.emacs.receipt else {
                self.notification = Some("Yank-pop refused: no immediately preceding yank".into());
                return;
            };
            if receipt.identity != identity
                || receipt.revision != revision
                || receipt.generation != self.emacs.generation
                || self.emacs.ring.is_empty()
                || receipt.index >= self.emacs.ring.len()
            {
                self.emacs.receipt = None;
                self.notification = Some("Yank-pop refused: stale receipt".into());
                return;
            }
            (
                (receipt.index + 1) % self.emacs.ring.len(),
                receipt.start,
                receipt.end,
            )
        } else {
            let range = if self.emacs.mark {
                self.selection_range()
            } else {
                None
            };
            let at = self.current_byte_offset();
            let (start, end) = range.unwrap_or((at, at));
            (0, start, end)
        };
        let Some(entry) = self.emacs.ring.get(index) else {
            self.notification = Some("Nothing to yank: ring is empty".into());
            return;
        };
        if entry.len() > self.paste_limit_bytes
            || entry.contains('\0')
            || !self.emacs_valid_endpoint(start)
            || !self.emacs_valid_endpoint(end)
        {
            self.notification = Some("Yank refused: paste limit or invalid range".into());
            return;
        }
        let mut payload = String::new();
        if payload.try_reserve_exact(entry.len()).is_err() {
            self.notification = Some("Yank refused: allocation unavailable".into());
            return;
        }
        payload.push_str(entry);
        if pop {
            // Pop replaces the previous entry, not the next one.
            let previous = self
                .emacs
                .receipt
                .as_ref()
                .and_then(|r| self.emacs.ring.get(r.index));
            if self.emacs_copy_range(start, end).as_ref() != previous {
                self.emacs.receipt = None;
                self.notification = Some("Yank-pop refused: inserted bytes changed".into());
                return;
            }
        }
        if self.emacs.identity != Some(identity)
            || self.emacs.revision != revision
            || !self.commit_replace(start, end, &payload, "emacs-yank")
        {
            return;
        }
        self.clear_secondary_cursors();
        self.emacs.mark = false;
        self.emacs.revision = self.editor_state.document.revision().get();
        self.emacs.receipt = Some(YankReceipt {
            identity,
            revision: self.emacs.revision,
            generation: self.emacs.generation,
            index,
            start,
            end: start + payload.len(),
        });
    }

    fn emacs_search_start(&mut self, forward: bool) {
        if self.editor_state.document.rope().len_bytes() > SEARCH_BYTES {
            self.notification = Some("Emacs search unavailable: document exceeds 1 MiB".into());
            return;
        }
        let Some(identity) = self.editor_state.document_key else {
            return;
        };
        let mut query = String::new();
        if query.try_reserve_exact(QUERY_BYTES).is_err() {
            self.notification = Some("Emacs search unavailable: allocation refused".into());
            return;
        }
        self.emacs.search = Some(Search {
            identity,
            revision: self.editor_state.document.revision().get(),
            origin: (self.cursor_row, self.cursor_col),
            anchor: (self.selection_anchor_row, self.selection_anchor_col),
            mark: self.emacs.mark,
            query,
            forward,
            hit: None,
        });
        self.emacs.receipt = None;
        self.notification =
            Some("Emacs search: type a literal query; Enter accepts, Esc cancels".into());
    }

    fn emacs_cancel_search(&mut self, restore: bool, restore_mark: bool) {
        let Some(search) = self.emacs.search.take() else {
            return;
        };
        let valid = self.editor_state.document_key == Some(search.identity)
            && self.editor_state.document.revision().get() == search.revision;
        self.emacs.mark = false;
        if restore && valid {
            (self.cursor_row, self.cursor_col) = search.origin;
            if restore_mark {
                (self.selection_anchor_row, self.selection_anchor_col) = search.anchor;
                self.emacs.mark = search.mark;
            } else {
                self.clear_selection();
            }
        } else {
            self.clear_selection();
        }
        self.notification = None;
    }

    fn emacs_search_key(&mut self, key: &str) -> bool {
        match key {
            "esc" | "ctrl+g" | "ctrl+c" => self.emacs_cancel_search(true, true),
            "enter" => {
                self.emacs.search = None;
                self.emacs.mark = false;
                self.clear_selection();
                self.notification = None;
            }
            "alt+s" | "alt+r" => {
                if let Some(search) = &mut self.emacs.search {
                    search.forward = key == "alt+s";
                }
                self.emacs_search_preview(true);
            }
            "backspace" => {
                if let Some(search) = &mut self.emacs.search {
                    let at = prev_cluster_boundary(&search.query, search.query.len());
                    search.query.truncate(at);
                }
                self.emacs_search_preview(false);
            }
            "ctrl+u" => {
                if let Some(search) = &mut self.emacs.search {
                    search.query.clear();
                }
                self.emacs_search_preview(false);
            }
            "space" => {
                self.emacs_search_append(" ");
            }
            other => {
                if let Some(ch) = text_input::printable(other) {
                    let mut bytes = [0; 4];
                    self.emacs_search_append(ch.encode_utf8(&mut bytes));
                }
            }
        }
        true
    }

    fn emacs_search_append(&mut self, text: &str) {
        let Some(search) = &mut self.emacs.search else {
            return;
        };
        if text.len() > QUERY_BYTES.saturating_sub(search.query.len()) {
            self.notification = Some("Emacs search refused: query exceeds 256 bytes".into());
            return;
        }
        search.query.push_str(text); // QUERY_BYTES capacity was reserved at activation.
        self.emacs_search_preview(false);
    }

    pub(super) fn emacs_paste(&mut self, text: &str) -> bool {
        let owned_search = self.emacs.search.is_some();
        let higher_owner = self.modal_owns_input();
        self.emacs_sync();
        if owned_search && self.emacs.search.is_none() && !higher_owner {
            return true;
        }
        self.emacs.receipt = None;
        if self.emacs.search.is_some() && !self.modal_owns_input() {
            self.emacs_search_append(text);
            true
        } else {
            false
        }
    }

    fn emacs_search_preview(&mut self, repeat: bool) {
        let Some(search) = self.emacs.search.as_ref() else {
            return;
        };
        let valid = self.editor_state.document_key == Some(search.identity)
            && self.editor_state.document.revision().get() == search.revision;
        let len = self.editor_state.document.rope().len_bytes();
        if !valid || len > SEARCH_BYTES {
            self.emacs_interrupt();
            return;
        }
        let origin = self.offset_for(search.origin.0, search.origin.1);
        if search.query.is_empty() {
            (self.cursor_row, self.cursor_col) = search.origin;
            self.emacs.search.as_mut().expect("active search").hit = None;
            self.notification = Some("Emacs search: empty query (original caret)".into());
            return;
        }
        let Some(source) = self.emacs_copy_range(0, len) else {
            self.notification =
                Some("Emacs search unavailable: snapshot allocation refused".into());
            return;
        };
        let pivot = if repeat {
            search.hit.unwrap_or(origin)
        } else {
            origin
        };
        let strict = repeat && search.hit.is_some();
        let hit = literal_hit(&source, &search.query, pivot, strict, search.forward);
        let position = hit.map_or(search.origin, |at| self.row_col_for_offset(at));
        (self.cursor_row, self.cursor_col) = position;
        self.emacs.search.as_mut().expect("active search").hit = hit;
        self.notification = Some(
            if hit.is_some() {
                "Emacs search: match (Alt+S/R repeats; Enter accepts, Esc cancels)"
            } else {
                "Emacs search: no match (Enter keeps the original caret)"
            }
            .into(),
        );
    }

    pub(super) fn emacs_search_prompt(&self) -> Option<Vec<String>> {
        let search = self.emacs.search.as_ref()?;
        // The bounded query is prompt content only; never a log or source edit.
        // Control scalars are replaced before the existing dialog renderer.
        let query: String = search
            .query
            .chars()
            .map(|c| if c.is_control() { '�' } else { c })
            .collect();
        Some(vec![
            format!("Emacs literal search: {query}"),
            if search.hit.is_some() {
                "Match".into()
            } else {
                "No match / empty query".into()
            },
            "Alt+S forward | Alt+R backward | Enter accept | Esc cancel".into(),
        ])
    }
}

/// Byte range of the next word at or after `caret` on one line, taken on whole grapheme
/// clusters: separators are skipped, and a word is a maximal run of clusters whose first
/// scalar is alphanumeric, so a combining mark stays attached to its base.
fn next_word_range(line: &str, caret: usize) -> Option<(usize, usize)> {
    let mut from = None;
    let mut to = line.len();
    for (at, cluster, _) in display_clusters(line) {
        if at < caret {
            continue;
        }
        let alnum = cluster.chars().next().is_some_and(char::is_alphanumeric);
        match from {
            None if alnum => from = Some(at),
            Some(_) if !alnum => {
                to = at;
                break;
            }
            _ => {}
        }
    }
    from.map(|from| (from, to))
}

fn map_case(word: &str, key: &str, out: &mut String) {
    for (index, ch) in word.chars().enumerate() {
        let upper = key == "alt+u" || (key == "alt+c" && index == 0);
        if upper {
            out.extend(ch.to_uppercase());
        } else {
            out.extend(ch.to_lowercase());
        }
    }
}

/// Single grapheme traversal with a fixed-size window of boundary offsets.
/// The window holds positions, never match payloads or an unbounded match list.
fn literal_hit(
    source: &str,
    query: &str,
    pivot: usize,
    strict: bool,
    forward: bool,
) -> Option<usize> {
    if query.is_empty() || query.len() > QUERY_BYTES {
        return None;
    }
    let mut boundaries = [0usize; QUERY_BYTES + 1];
    let mut first = 0usize;
    let mut count = 0usize;
    let mut primary = None;
    let mut wrapped = None;
    for end in display_clusters(source)
        .map(|(at, _, _)| at)
        .chain(std::iter::once(source.len()))
    {
        while count > 0 && boundaries[first] + query.len() < end {
            first = (first + 1) % boundaries.len();
            count -= 1;
        }
        if count > 0 && boundaries[first] + query.len() == end {
            let at = boundaries[first];
            if &source[at..end] == query {
                if forward {
                    if at > pivot || (!strict && at == pivot) {
                        if primary.is_none() {
                            primary = Some(at);
                        }
                    } else if wrapped.is_none() {
                        wrapped = Some(at);
                    }
                } else if at < pivot || (!strict && at == pivot) {
                    primary = Some(at);
                } else {
                    wrapped = Some(at);
                }
            }
        }
        // At most query.len()+1 byte-distinct boundaries can be in the window.
        boundaries[(first + count) % boundaries.len()] = end;
        count += 1;
    }
    primary.or(wrapped)
}

#[cfg(test)]
#[path = "emacs_just_one_space_tests.rs"]
mod emacs_just_one_space_tests;

#[cfg(test)]
#[path = "emacs_paragraph_tests.rs"]
mod emacs_paragraph_tests;

#[cfg(test)]
#[path = "emacs_transpose_words_tests.rs"]
mod emacs_transpose_words_tests;

#[cfg(test)]
#[path = "emacs_alt_v_tests.rs"]
mod emacs_alt_v_tests;

#[cfg(test)]
#[path = "emacs_delete_indentation_tests.rs"]
mod emacs_delete_indentation_tests;

#[cfg(test)]
#[path = "emacs_alt_delete_tests.rs"]
mod emacs_alt_delete_tests;

#[cfg(test)]
#[path = "emacs_mark_word_tests.rs"]
mod emacs_mark_word_tests;

#[cfg(test)]
#[path = "emacs_page_down_tests.rs"]
mod emacs_page_down_tests;

#[cfg(test)]
#[path = "emacs_horizontal_space_tests.rs"]
mod emacs_horizontal_space_tests;

#[cfg(test)]
#[path = "emacs_search_ctrl_c_cancel_tests.rs"]
mod emacs_search_ctrl_c_cancel_tests;
