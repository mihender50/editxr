//! Bounded document drivers. Inactive tabs are moved, never cloned: their
//! reducer, Session, view state and file workers remain one ownership unit.
//! Only the root owns a tab collection; parked drivers have empty collections.
use editxr_core::markdown_projection::{display_clusters, prefix_within_columns, text_columns};
use editxr_core::state::{DiskIdentity, DocumentKey, PathKey};
use editxr_document::DocumentState;

use super::{
    exit, record_path, save_as, EditorApp, ExitPhase, FrameSlotOwner, NotificationSeverity,
    OpenOptions, SaveAsStep, Session, StatusBarModel,
};
use crate::open_sequence::{open_loaded, OpenSequence};

/// Maximum open tabs: the active tab plus every parked tab. An open is
/// synchronous, so the Open prompt is the only pending open and holds none.
pub(super) const MAX_TABS: usize = 8;
/// Presentation bounds for the switcher (R935-TABS2-06). They do not change `MAX_TABS`.
const MAX_SWITCHER_ENTRIES: usize = 16;
const MAX_LABEL_GRAPHEMES: usize = 64;
const MAX_LABEL_BYTES: usize = 4096;
const PLACEHOLDER: &str = "\u{FFFD}";
const MAX_OPEN_PATH_BYTES: usize = 4096;
/// Closed-tab history bound (R935-REOPEN-01).
pub(super) const MAX_CLOSED_TABS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabClose {
    One,
    All,
}

#[derive(Clone, Copy)]
enum TabCloseSide {
    Left,
    Right,
}

impl TabCloseSide {
    const fn label(self) -> &'static str {
        match self {
            Self::Left => "Close Tabs to Left",
            Self::Right => "Close Tabs to Right",
        }
    }

    const fn side_word(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

pub(super) struct TabState {
    pub(super) parked: Vec<EditorApp>,
    pub(super) active: usize,
    pub(super) open_prompt: Option<String>,
    closing: Option<TabClose>,
    recovery_enabled: bool,
    /// At most one switcher picker (R935-TABS2-01).
    pub(super) switcher: Option<TabSwitcher>,
    /// Structural generation of the tab model: bumped by open, close, reorder and activation.
    pub(super) generation: u64,
    /// The one key sequence for every tab of this app, live or closed.
    pub(super) lifetimes: OpenSequence,
    /// In-memory stack of closed file paths, newest last (R935-REOPEN-01). Paths only: no
    /// content, cursor or history, never persisted.
    pub(super) closed: Vec<std::path::PathBuf>,
}

/// One captured tab lifetime. The label is presentation only; activation authority is the
/// reducer-owned `DocumentKey` plus the canonical path binding (R935-TABS2-04).
struct SwitcherEntry {
    key: DocumentKey,
    path: Option<PathKey>,
    label: String,
}

pub(super) struct TabSwitcher {
    generation: u64,
    original: DocumentKey,
    entries: Vec<SwitcherEntry>,
    selected: usize,
}

impl TabSwitcher {
    fn jump_to_ascii_initial(&mut self, initial: u8) {
        let len = self.entries.len();
        for offset in 1..=len {
            let index = (self.selected + offset) % len;
            if self.entries[index]
                .label
                .as_bytes()
                .first()
                .is_some_and(|first| first.eq_ignore_ascii_case(&initial))
            {
                self.selected = index;
                return;
            }
        }
    }
    #[cfg(test)]
    pub(super) fn selected(&self) -> usize {
        self.selected
    }
    #[cfg(test)]
    pub(super) fn labels(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.label.as_str()).collect()
    }
}

/// Accumulates one sanitized label under the grapheme and byte ceilings (R935-TABS2-06).
#[derive(Default)]
struct LabelBuilder {
    out: String,
    cuts: Vec<usize>,
    overflow: bool,
}

impl LabelBuilder {
    fn push_os(&mut self, text: &std::ffi::OsStr) {
        if self.overflow {
            return;
        }
        let bytes = text.as_encoded_bytes();
        // A grapheme starting within the output budget needs another full budget of
        // lookahead to establish whether it is oversized, without buffering the path.
        let take = bytes.len().min(2 * MAX_LABEL_BYTES + 4);
        let cut = String::from_utf8_lossy(&bytes[..take]);
        // A cut inside a scalar decodes to one trailing replacement; it is not content.
        let kept = if take < bytes.len() {
            cut.strip_suffix('\u{FFFD}').unwrap_or(&cut)
        } else {
            &cut
        };
        for (_, cluster, _) in display_clusters(kept) {
            self.push_str(cluster);
            if self.overflow {
                return;
            }
            // Once a large cluster has been replaced, the remaining lookahead
            // may no longer cover a whole output budget of source bytes.
            if cluster.len() > MAX_LABEL_BYTES && bytes.len() > MAX_LABEL_BYTES + 4 {
                self.overflow = true;
                return;
            }
        }
        if bytes.len() > MAX_LABEL_BYTES + 4 {
            self.overflow = true;
        }
    }

    fn push_str(&mut self, text: &str) {
        for (_, cluster, _) in display_clusters(text) {
            if self.overflow {
                return;
            }
            let mut piece = cluster;
            if cluster.chars().any(is_unsafe_char) {
                let clean = cluster
                    .chars()
                    .map(|c| if is_unsafe_char(c) { '\u{FFFD}' } else { c })
                    .collect::<String>();
                self.push_str(&clean);
                continue;
            }
            // A single grapheme beyond the byte ceiling is replaced, never split.
            if piece.len() > MAX_LABEL_BYTES {
                piece = PLACEHOLDER;
            }
            if self.cuts.len() == MAX_LABEL_GRAPHEMES
                || self.out.len() + piece.len() > MAX_LABEL_BYTES
            {
                self.overflow = true;
                return;
            }
            self.out.push_str(piece);
            self.cuts.push(self.out.len());
        }
    }

    fn finish(mut self) -> String {
        if self.overflow {
            let ellipsis = "\u{2026}";
            while self.cuts.len() > MAX_LABEL_GRAPHEMES - 1
                || self
                    .cuts
                    .last()
                    .is_some_and(|&c| c + ellipsis.len() > MAX_LABEL_BYTES)
            {
                self.cuts.pop();
            }
            self.out.truncate(self.cuts.last().copied().unwrap_or(0));
            self.out.push_str(ellipsis);
        }
        self.out
    }
}

fn parent_name(p: &std::path::Path) -> Option<&std::ffi::OsStr> {
    p.parent().and_then(std::path::Path::file_name)
}

fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200B}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// Label of one tab: its basename, plus up to `parents` ancestor names when basenames collide.
pub(super) fn bounded_label(path: Option<&std::path::Path>, parents: usize) -> String {
    let mut label = LabelBuilder::default();
    let Some(path) = path else {
        label.push_str("[untitled]");
        return label.finish();
    };
    label.push_os(path.file_name().unwrap_or(path.as_os_str()));
    if parents > 0 {
        let mut names: [Option<&std::ffi::OsStr>; MAX_LABEL_GRAPHEMES] =
            [None; MAX_LABEL_GRAPHEMES];
        for (slot, ancestor) in names.iter_mut().zip(path.ancestors().skip(1)).take(parents) {
            *slot = ancestor.file_name();
        }
        label.push_str(" (");
        let mut first = true;
        for name in names.iter().rev().flatten() {
            if !first {
                label.push_str("/");
            }
            first = false;
            label.push_os(name);
        }
        label.push_str(")");
    }
    label.finish()
}

fn disambiguated_label(label: &str, index: usize) -> String {
    let suffix = format!(" [{}]", index + 1);
    let mut builder = LabelBuilder::default();
    builder.push_str(label);
    if builder.cuts.len() + suffix.len() > MAX_LABEL_GRAPHEMES
        || builder.out.len() + suffix.len() > MAX_LABEL_BYTES
    {
        let ellipsis = "\u{2026}";
        while builder.cuts.len() + 1 + suffix.len() > MAX_LABEL_GRAPHEMES
            || builder.cuts.last().copied().unwrap_or(0) + ellipsis.len() + suffix.len()
                > MAX_LABEL_BYTES
        {
            builder.cuts.pop();
        }
        builder
            .out
            .truncate(builder.cuts.last().copied().unwrap_or(0));
        builder.out.push_str(ellipsis);
    }
    builder.out.push_str(&suffix);
    builder.out
}

impl TabState {
    pub(super) fn new(recovery_enabled: bool) -> Self {
        Self {
            parked: Vec::new(),
            active: 0,
            open_prompt: None,
            closing: None,
            recovery_enabled,
            switcher: None,
            generation: 0,
            lifetimes: OpenSequence::new(),
            closed: Vec::new(),
        }
    }

    /// Records one closed file path: a repeat moves to the top, the oldest whole entry is
    /// dropped when full, an over-long path is not recorded.
    fn record_closed(&mut self, path: &std::path::Path) {
        if path.as_os_str().len() > MAX_OPEN_PATH_BYTES {
            return;
        }
        self.closed.retain(|p| p != path);
        if self.closed.len() >= MAX_CLOSED_TABS {
            self.closed.remove(0);
        }
        self.closed.push(path.to_path_buf());
    }
}

impl EditorApp {
    /// Swap the document driver, retaining the application's terminal, clipboard
    /// and single IPC listener. File workers intentionally move WITH the reducer
    /// that submitted their snapshots, including parked and queued saves.
    fn exchange_tab_driver(&mut self, other: &mut Self) {
        self.invalidate_placements();
        // Soft wrap and the workspace root are session state, like the configuration: the outgoing active driver holds the
        // resolved values, so the driver swapped in (a new, reopened or untitled tab starts from the default configuration
        // and no workspace root; a parked tab may be stale) must take them over. The driver swapped out already has them.
        let soft_wrap = self.soft_wrap;
        let workspace_root = self.lsp_workspace_root.take();
        std::mem::swap(self, other);
        macro_rules! retain_app {
            ($($field:ident),+ $(,)?) => { $(std::mem::swap(&mut self.$field, &mut other.$field);)+ };
        }
        retain_app!(
            tabs,
            graphics,
            placements,
            pending_graphics,
            desired_placements,
            last_desired_placements,
            last_graphics_caret,
            viewport,
            clipboard,
            runtime_budget,
            frame_slots,
            retained_displayed,
            frame_proof,
            test_color_mode,
            color_env,
            test_has_osc66,
            pending_osc66,
            last_painted_osc66,
            config,
            link_trust,
            open_lsp,
            web,
            web_link_modal,
            pending_sensitive_terminal_bytes,
            test_sensitive_clipboard_backends,
        );
        self.refuse_backward_find_after_tab_switch(other);
        // The settings are app-wide: the parked driver mirrors the active
        // one, so a parked tab autosaves with the launch configuration.
        other.config = self.config.clone();
        self.soft_wrap = soft_wrap;
        other.lsp_workspace_root.clone_from(&workspace_root);
        self.lsp_workspace_root = workspace_root;
        other.link_trust = self.link_trust;
        other.open_lsp.clone_from(&self.open_lsp);
        #[cfg(unix)]
        retain_app!(ipc, ipc_unavailable);
        // links-file1: the session's explicit workspace root stays with the app, so a tab
        // opened after launch keeps the containment root of the launch document.
        retain_app!(file_link_workspace_root);
    }

    fn activate_tab(&mut self, target: usize) {
        let active = self.tabs.active;
        if target == active || target > self.tabs.parked.len() {
            return;
        }
        let index = if target < active { target } else { target - 1 };
        let mut next = self.tabs.parked.remove(index);
        self.exchange_tab_driver(&mut next);
        let previous = if active < target { active } else { active - 1 };
        self.tabs.parked.insert(previous, next);
        self.tabs.active = target;
        self.tabs.generation += 1;
        self.tab_notice();
    }

    fn tab_notice(&mut self) {
        self.notification = Some(format!(
            "Tab {}/{}; Ctrl+PageUp/PageDown switch, Ctrl+W close",
            self.tabs.active + 1,
            self.tabs.parked.len() + 1,
        ));
    }

    pub(super) fn try_tab_chord(&mut self, key: &str) -> bool {
        if self.modal_owns_input() {
            return false;
        }
        let count = self.tabs.parked.len() + 1;
        match key {
            "ctrl+page-up" | "ctrl+pageup" => {
                self.activate_tab((self.tabs.active + count - 1) % count);
            }
            "ctrl+page-down" | "ctrl+pagedown" => {
                self.activate_tab((self.tabs.active + 1) % count);
            }
            "ctrl+shift+page-up" | "ctrl+shift+pageup" => self.move_active_tab(false),
            "ctrl+shift+page-down" | "ctrl+shift+pagedown" => self.move_active_tab(true),
            "alt+shift+page-up"
            | "alt+shift+pageup"
            | "alt+shift+page-down"
            | "alt+shift+pagedown" => {
                if self.config.active().keybindings.contains_key(key) {
                    return false;
                }
                self.move_active_tab(key.ends_with("down"));
            }
            "alt+shift+left" | "alt+shift+right" => {
                if self.config.active().keybindings.contains_key(key) {
                    return false;
                }
                self.move_active_tab(key.ends_with("right"));
            }
            "ctrl+w" => {
                self.tabs.closing = Some(TabClose::One);
                self.request_quit();
            }
            "alt+0" => {
                if self.config.active().keybindings.contains_key(key) {
                    return false;
                }
                self.activate_tab(count - 1);
            }
            "alt+1" | "alt+2" | "alt+3" | "alt+4" | "alt+5" | "alt+6" | "alt+7" | "alt+8"
            | "alt+9" => {
                if self.config.active().keybindings.contains_key(key) {
                    return false;
                }
                self.activate_tab(usize::from(key.as_bytes()[4] - b'1'));
            }
            _ => return false,
        }
        true
    }

    pub(super) fn begin_open_document(&mut self) {
        self.tabs.open_prompt = Some(String::new());
        self.notification = self
            .tab_capacity_reached()
            .then(|| format!("Tab limit of {MAX_TABS} reached; only an open path can be selected"));
    }

    fn tab_capacity_reached(&self) -> bool {
        self.tabs.parked.len() + 1 >= MAX_TABS
    }

    pub(super) fn try_open_document_key(&mut self, key: &str) -> bool {
        if self.tabs.open_prompt.is_none() {
            return false;
        }
        self.handle_open_document_key(key);
        true
    }

    fn handle_open_document_key(&mut self, key: &str) {
        let key = if matches!(key, "ctrl+g" | "ctrl+c" | "ctrl+[") {
            "esc"
        } else {
            key
        };
        let typed = self.tabs.open_prompt.clone().unwrap_or_default();
        let key = if key == "ctrl+h" { "backspace" } else { key };
        match save_as::prompt_step_for_key(key, &typed) {
            SaveAsStep::Cancel => {
                self.tabs.open_prompt = None;
                self.notification = Some("Open cancelled".into());
            }
            SaveAsStep::Edit(next) if next.len() <= MAX_OPEN_PATH_BYTES => {
                self.tabs.open_prompt = Some(next);
            }
            SaveAsStep::Confirm if !typed.trim().is_empty() => {
                self.tabs.open_prompt = None;
                self.open_document_tab(std::path::Path::new(&typed));
            }
            _ => {}
        }
    }

    fn open_document_tab(&mut self, path: &std::path::Path) {
        let Ok(canonical) = std::fs::canonicalize(path) else {
            self.notification = Some("Open failed: file is unavailable".into());
            return;
        };
        // Deduplicate before either allocating another driver or reading bytes.
        // Reopening a dirty file must select its existing buffer, not disk data.
        // The file identity (device, inode) also counts: a hard link has a
        // different canonical path but is the same file.
        let ids = std::fs::metadata(&canonical).ok().and_then(|meta| {
            editxr_fs::FileIdentity::from_metadata(&meta)
                .to_disk_identity()
                .unix_ids
        });
        let same = |session: &Session| {
            session.matches_canonical_path(&canonical) || session.matches_file_ids(ids)
        };
        if same(&self.session) {
            self.tab_notice();
            return;
        }
        if let Some(index) = self.tabs.parked.iter().position(|tab| same(&tab.session)) {
            let target = if index < self.tabs.active {
                index
            } else {
                index + 1
            };
            self.activate_tab(target);
            return;
        }
        if self.tab_capacity_reached() {
            self.notification = Some(format!("Open refused: {MAX_TABS} tabs are already open"));
            return;
        }
        if !self.tabs.lifetimes.can_mint() {
            self.notification = Some("Open refused: document identity space is exhausted".into());
            return;
        }
        let Ok((session, document)) = Session::open(&canonical) else {
            self.notification = Some("Open failed: not an editable document".into());
            return;
        };
        let options = OpenOptions {
            path: canonical,
            readonly: self.readonly,
            line: None,
            workspace_root: None,
        };
        let recovery = if self.tabs.recovery_enabled {
            session.resolved_path_opt().and_then(record_path)
        } else {
            None
        };
        let mut next = Self::new_with_open_sequence(
            session,
            &document,
            &options,
            recovery,
            None,
            &mut self.tabs.lifetimes,
        );
        // All tabs charge the same application budget. The terminal retains one
        // frame-slot owner; an inactive driver never retains a painted grid.
        next.runtime_budget = self.runtime_budget.clone();
        next.frame_slots = FrameSlotOwner::new(next.runtime_budget.clone());
        next.frame_proof = None;
        let active = self.tabs.active;
        let new_index = self.tabs.parked.len() + 1;
        // Config and trust reach the new driver through the swap mirror; the LSP
        // setup is started here, for the new document, from the launch snapshot.
        next.open_lsp.clone_from(&self.open_lsp);
        next.configure_lsp_from_shared();
        self.exchange_tab_driver(&mut next);
        self.tabs.parked.insert(active, next);
        self.tabs.active = new_index;
        self.tabs.generation += 1;
        self.tab_notice();
    }

    /// Mints one fresh `DocumentKey` from the shared `OpenSequence` in memory without probing
    /// the filesystem or installing a disk path on any live session.
    fn mint_untitled_document_key(seq: &mut OpenSequence) -> DocumentKey {
        let mut carrier = Session::untitled();
        carrier.bind_first_save(
            std::path::Path::new(""),
            &DiskIdentity {
                len: 0,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            },
        );
        open_loaded(&carrier, &DocumentState::default(), seq, false).document_key
    }

    /// `File: New Tab` (R1182-659-NUT-01..04): creates one fresh empty untitled tab at the end
    /// of model order, activates it, and parks the previous active driver in its logical slot.
    pub(super) fn new_untitled_tab(&mut self) {
        if self.exit_phase != ExitPhase::Editing || self.non_palette_modal_owns_input() {
            return;
        }
        if self.tab_capacity_reached() {
            self.notification = Some(format!("Open refused: {MAX_TABS} tabs are already open"));
            return;
        }
        if !self.tabs.lifetimes.can_mint() {
            self.notification = Some("Open refused: document identity space is exhausted".into());
            return;
        }
        let document_key = Self::mint_untitled_document_key(&mut self.tabs.lifetimes);
        let session = Session::untitled();
        let document = DocumentState::default();
        let options = OpenOptions {
            path: std::path::PathBuf::new(),
            readonly: self.readonly,
            line: None,
            workspace_root: None,
        };
        let mut next = Self::new_with_open_sequence(
            session,
            &document,
            &options,
            None,
            None,
            &mut self.tabs.lifetimes,
        );
        next.editor_state.document = document;
        next.editor_state.editor_instance_id = Some(document_key.editor_instance_id);
        next.editor_state.last_open_generation = document_key.open_generation;
        next.editor_state.document_key = Some(document_key);
        next.editor_state.set_read_only(self.readonly);
        next.runtime_budget = self.runtime_budget.clone();
        next.frame_slots = FrameSlotOwner::new(next.runtime_budget.clone());
        next.frame_proof = None;
        let active = self.tabs.active;
        let new_index = self.tabs.parked.len() + 1;
        next.open_lsp.clone_from(&self.open_lsp);
        next.configure_lsp_from_shared();
        self.exchange_tab_driver(&mut next);
        self.tabs.parked.insert(active, next);
        self.tabs.active = new_index;
        self.tabs.generation += 1;
        self.tab_notice();
    }

    /// Clear only the bounded in-memory path history; no paths are shown in the notice.
    pub(super) fn clear_closed_tab_history(&mut self) {
        if self.non_palette_modal_owns_input() {
            return;
        }
        self.tabs.closed.clear();
        self.notification = Some("Closed tab history cleared".into());
    }

    /// `File: Reopen Closed Tab` (R935-REOPEN-02/03): opens the newest closed path through the
    /// ordinary open path and pops it only once that open added a tab.
    pub(super) fn reopen_closed_tab(&mut self) {
        // A dialog or conflict owner keeps the command from running (R935-REOPEN-06).
        if self.non_palette_modal_owns_input() {
            return;
        }
        let Some(path) = self.tabs.closed.last().cloned() else {
            self.notification = Some("No closed tab to reopen".into());
            return;
        };
        let before = self.tabs.parked.len();
        self.open_document_tab(&path);
        if self.tabs.parked.len() > before {
            self.tabs.closed.pop();
        }
    }

    pub(super) fn drain_file_completions(&mut self) {
        self.refresh_tab_switcher();
        self.drain_active_file_completions();
        for tab in &mut self.tabs.parked {
            tab.drain_active_file_completions();
            tab.drain_file_watcher();
            tab.drain_conflict_reads();
            tab.drain_reload_reads();
            tab.tick_recovery();
            tab.tick_autosave();
        }
        self.finish_tab_exit();
    }

    /// A whole-app quit must not skip dirty inactive buffers. A close-tab
    /// request speaks only for the active document and reuses its exit machine.
    pub(super) fn prepare_tab_quit(&mut self) {
        if self.tabs.parked.is_empty() {
            return;
        }
        if self.tabs.closing.is_none() {
            self.tabs.closing = Some(TabClose::All);
        }
        if self.tabs.closing == Some(TabClose::All) && self.editor_state.document.is_clean() {
            if let Some(index) = self
                .tabs
                .parked
                .iter()
                .position(|tab| !tab.editor_state.document.is_clean())
            {
                let target = if index < self.tabs.active {
                    index
                } else {
                    index + 1
                };
                self.activate_tab(target);
            }
        }
    }

    pub(super) fn finish_tab_exit(&mut self) {
        let Some(action) = self.tabs.closing else {
            return;
        };
        if self.exit_phase == ExitPhase::Editing {
            self.tabs.closing = None;
            return;
        }
        if !exit::is_closing(self.exit_phase) || self.tabs.parked.is_empty() {
            return;
        }
        let previous = self.tabs.active;
        let target = previous.saturating_sub(1);
        let mut next = self.tabs.parked.remove(target);
        self.exchange_tab_driver(&mut next);
        self.tabs.active = target;
        self.tabs.generation += 1;
        self.tabs.closing = None;
        if action == TabClose::One {
            if let Some(path) = next.session.resolved_path_opt() {
                self.tabs.record_closed(path);
            }
        }
        self.tab_notice();
        if action == TabClose::All {
            // Each recursive close consumes one driver; bounded by MAX_TABS.
            self.tabs.closing = Some(TabClose::All);
            self.request_quit();
        }
        Self::release_closed_tab(next);
    }

    /// The one place a closed tab driver is consumed (R935-TABS3-01): dropping it as a whole
    /// ownership unit tears down its file workers, watcher and recovery artifact. Single
    /// clean close and `file.close_other_tabs` both end here; there is no second teardown.
    fn release_closed_tab(closed: Self) {
        drop(closed);
    }
}

impl EditorApp {
    fn tab_count(&self) -> usize {
        self.tabs.parked.len() + 1
    }

    /// The driver at model position `index` (the active one is not in `parked`).
    pub(super) fn tab_at(&self, index: usize) -> Option<&EditorApp> {
        let active = self.tabs.active;
        match index.cmp(&active) {
            std::cmp::Ordering::Equal => Some(self),
            std::cmp::Ordering::Less => self.tabs.parked.get(index),
            std::cmp::Ordering::Greater => self.tabs.parked.get(index - 1),
        }
    }

    fn tab_identity(tab: &EditorApp) -> Option<(DocumentKey, Option<PathKey>)> {
        Some((
            tab.editor_state.document_key?,
            tab.editor_state.path_key.clone(),
        ))
    }

    /// `File: Switch Tab` (R935-TABS2-01). Builds one bounded picker; changes no tab.
    pub(super) fn open_tab_switcher(&mut self) {
        self.tabs.switcher = None;
        let count = self.tab_count();
        if count > MAX_SWITCHER_ENTRIES {
            self.notification = Some("Switcher unavailable: too many tabs".into());
            return;
        }
        if count < 2 {
            self.notification = Some("Switcher unavailable: only one tab".into());
            return;
        }
        let untitled_count = (0..count)
            .filter_map(|index| self.tab_at(index))
            .filter(|tab| tab.session.resolved_path_opt().is_none())
            .count();
        let mut entries = Vec::with_capacity(count);
        let mut depths = Vec::with_capacity(count);
        for index in 0..count {
            let Some(tab) = self.tab_at(index) else { break };
            let Some((key, path)) = Self::tab_identity(tab) else {
                self.notification = Some("Switcher unavailable: tab identity missing".into());
                return;
            };
            let parents = self.label_parents(index);
            depths.push(parents);
            entries.push(SwitcherEntry {
                key,
                path,
                label: if untitled_count > 1 && tab.session.resolved_path_opt().is_none() {
                    format!("[untitled {}]", index + 1)
                } else {
                    bounded_label(tab.session.resolved_path_opt(), parents)
                },
            });
        }
        for _ in 0..MAX_LABEL_GRAPHEMES {
            let collisions: Vec<bool> = entries
                .iter()
                .enumerate()
                .map(|(i, entry)| {
                    entries
                        .iter()
                        .enumerate()
                        .any(|(j, other)| i != j && entry.label == other.label)
                })
                .collect();
            if !collisions.iter().any(|&collision| collision) {
                break;
            }
            for (index, entry) in entries.iter_mut().enumerate() {
                if collisions[index]
                    && depths[index] < MAX_LABEL_GRAPHEMES
                    && self.tab_at(index).is_some_and(|tab| {
                        untitled_count <= 1 || tab.session.resolved_path_opt().is_some()
                    })
                {
                    depths[index] += 1;
                    entry.label = bounded_label(
                        self.tab_at(index)
                            .and_then(|tab| tab.session.resolved_path_opt()),
                        depths[index],
                    );
                }
            }
        }
        if entries.iter().enumerate().any(|(i, entry)| {
            entries
                .iter()
                .enumerate()
                .any(|(j, other)| i != j && entry.label == other.label)
        }) {
            for (index, entry) in entries.iter_mut().enumerate() {
                if untitled_count <= 1
                    || self
                        .tab_at(index)
                        .is_some_and(|tab| tab.session.resolved_path_opt().is_some())
                {
                    entry.label = disambiguated_label(&entry.label, index);
                }
            }
        }
        let Some(original) = self.editor_state.document_key else {
            return;
        };
        self.tabs.switcher = Some(TabSwitcher {
            generation: self.tabs.generation,
            original,
            entries,
            selected: self.tabs.active,
        });
        self.notification = Some("Switch Tab: Up/Down select, Enter switch, Esc cancel".into());
    }

    /// 0 when the basename is unique, 1 when a parent name separates it, else 2.
    fn label_parents(&self, index: usize) -> usize {
        let name = |i: usize| self.tab_at(i).and_then(|t| t.session.resolved_path_opt());
        let Some(me) = name(index) else { return 0 };
        let mut depth = 0;
        for other in (0..self.tab_count()).filter(|&i| i != index) {
            let Some(them) = name(other) else { continue };
            if them.file_name() == me.file_name() {
                depth = depth.max(if parent_name(them) == parent_name(me) {
                    2
                } else {
                    1
                });
            }
        }
        depth
    }

    pub(super) fn dismiss_tab_switcher(&mut self) {
        self.tabs.switcher = None;
    }

    /// Drops a picker whose active document context is gone (R935-TABS2-05).
    pub(super) fn refresh_tab_switcher(&mut self) {
        if self
            .tabs
            .switcher
            .as_ref()
            .is_some_and(|s| self.editor_state.document_key != Some(s.original))
        {
            self.tabs.switcher = None;
        }
    }

    /// Whether the captured model still matches the live one, entry by entry.
    fn switcher_is_current(&self) -> bool {
        let Some(switcher) = self.tabs.switcher.as_ref() else {
            return false;
        };
        switcher.generation == self.tabs.generation
            && self.editor_state.document_key == Some(switcher.original)
            && switcher.entries.len() == self.tab_count()
            && switcher.entries.iter().enumerate().all(|(i, entry)| {
                self.tab_at(i).and_then(Self::tab_identity) == Some((entry.key, entry.path.clone()))
            })
    }

    /// Owns the keyboard while the picker is up (R935-TABS2-02, R935-TABS2-05). Up, Down, Shift+Tab and Tab step the highlighted
    /// entry with wraparound (R1058-659-TSTC-01..02, R1067-659-TSJK-01..02); Home/Page Up and End/Page Down clamp to the first and last entry (R1055-659-TSWH-01..02, R1065-659-TSPG-01..02).
    pub(super) fn try_tab_switcher_key(&mut self, key: &str) -> bool {
        let Some(switcher) = self.tabs.switcher.as_mut() else {
            return false;
        };
        let len = switcher.entries.len();
        match key {
            "esc" | "ctrl+g" | "ctrl+c" | "ctrl+[" | "q" => {
                self.tabs.switcher = None;
                self.notification = None;
            }
            "up" | "ctrl+up" | "left" | "shift+tab" | "backtab" | "k" | "K" | "h" => {
                switcher.selected = (switcher.selected + len - 1) % len;
            }
            "down" | "ctrl+down" | "right" | "tab" | "j" | "J" | "l" => {
                switcher.selected = (switcher.selected + 1) % len;
            }
            "home" | "ctrl+home" | "alt+home" | "page-up" | "pageup" | "g" => switcher.selected = 0,
            "end" | "ctrl+end" | "alt+end" | "page-down" | "pagedown" | "G" => {
                switcher.selected = len - 1;
            }
            "*" | "#" => {
                let selected = switcher.selected;
                if !self.switcher_is_current() {
                    self.tabs.switcher = None;
                    self.notification = Some("Switch Tab cancelled: tabs changed".into());
                } else if let Some(index) = (1..=len)
                    .map(|offset| {
                        if key == "#" {
                            (selected + len - offset) % len
                        } else {
                            (selected + offset) % len
                        }
                    })
                    .find(|&index| {
                        self.tab_at(index)
                            .is_some_and(|tab| !tab.editor_state.document.is_clean())
                    })
                {
                    self.tabs.switcher.as_mut().unwrap().selected = index;
                }
            }
            "enter" | "space" => {
                let selected = switcher.selected;
                if self.switcher_is_current() {
                    self.tabs.switcher = None;
                    self.activate_tab(selected);
                } else {
                    self.tabs.switcher = None;
                    self.notification = Some("Switch Tab cancelled: tabs changed".into());
                }
            }
            // Reserved actions leave the picker and reach their original guard once.
            "ctrl+s" | "ctrl+shift+s" | "ctrl+q" | "ctrl+p" => {
                self.tabs.switcher = None;
                return false;
            }
            "0" => switcher.selected = len - 1,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                let d = usize::from(key.as_bytes()[0] - b'0');
                if d <= len {
                    switcher.selected = d - 1;
                }
            }
            _ if key.len() == 5
                && key.starts_with("alt+")
                && key.as_bytes()[4].is_ascii_lowercase() =>
            {
                switcher.jump_to_ascii_initial(key.as_bytes()[4]);
            }
            _ => {}
        }
        true
    }

    /// Picker rows clipped to `width` columns; empty at width 0 (R935-TABS2-06).
    pub(super) fn tab_switcher_lines(&self, width: usize) -> Vec<String> {
        let Some(switcher) = self.tabs.switcher.as_ref() else {
            return Vec::new();
        };
        let mut lines = Vec::with_capacity(switcher.entries.len() + 1);
        lines.push("Switch Tab".to_owned());
        for (index, entry) in switcher.entries.iter().enumerate() {
            let dirty = (0..self.tab_count())
                .filter_map(|i| self.tab_at(i))
                .find(|t| t.editor_state.document_key == Some(entry.key))
                .is_some_and(|t| !t.editor_state.document.is_clean());
            lines.push(format!(
                "{} {} {}{}",
                if index == switcher.selected { ">" } else { " " },
                if entry.key == switcher.original {
                    "@"
                } else {
                    " "
                },
                if dirty { "*" } else { " " },
                entry.label
            ));
        }
        lines
            .into_iter()
            .map(|line| prefix_within_columns(&line, width).to_owned())
            .collect()
    }

    pub(super) fn tab_switcher_selected(&self) -> usize {
        self.tabs.switcher.as_ref().map_or(0, |s| s.selected + 1)
    }

    /// `File: Move Tab Left/Right`: swaps the active tab with its neighbour, no wrap (R935-TABS2-03).
    /// Parked drivers keep their relative order; only the active position moves.
    pub(super) fn move_active_tab(&mut self, right: bool) {
        self.tabs.switcher = None;
        let count = self.tab_count();
        let active = self.tabs.active;
        let at_end = if right {
            active + 1 >= count
        } else {
            active == 0
        };
        if count < 2 || at_end {
            self.notification = Some(
                if right {
                    "Tab is already last"
                } else {
                    "Tab is already first"
                }
                .into(),
            );
            return;
        }
        self.tabs.active = if right { active + 1 } else { active - 1 };
        self.tabs.generation += 1;
        self.tab_notice();
    }

    /// `File: Move Tab First/Last` (R1183-674): moves the active tab straight to an endpoint.
    /// Only the active insertion position changes, so every parked driver keeps its relative
    /// order and the active document, its key and every per-tab state stay as they are.
    pub(super) fn move_active_tab_to_edge(&mut self, last: bool) {
        self.tabs.switcher = None;
        let count = self.tab_count();
        let target = if last { count.saturating_sub(1) } else { 0 };
        if count < 2 || self.tabs.active == target {
            self.notification = Some(
                if last {
                    "Tab is already last"
                } else {
                    "Tab is already first"
                }
                .into(),
            );
            return;
        }
        self.tabs.active = target;
        self.tabs.generation += 1;
        self.tab_notice();
    }

    /// Why a parked tab is not safe to drop without losing data, if it is not (R935-TABS3-02).
    /// A save in flight is reported before the unsaved edit it is writing.
    fn close_blocker(tab: &Self) -> Option<&'static str> {
        let state = &tab.editor_state;
        if state.save_flight.is_some()
            || state.pending_save
            || state.identity_check.is_some()
            || tab.parked_save.is_some()
        {
            return Some("saving");
        }
        if !state.document.is_clean() {
            return Some("unsaved");
        }
        if state.conflict_modal.is_some()
            || tab.conflict_read_pending.is_some()
            || tab.reload.flight.is_some()
            || state.pending_reload_identity.is_some()
        {
            return Some("conflict");
        }
        if state.recovery_modal.is_some()
            || tab.save_as_destination.is_some()
            || tab.tabs.open_prompt.is_some()
            || tab.export_prompt.is_some()
            || tab.exit_phase != ExitPhase::Editing
        {
            return Some("prompt");
        }
        None
    }

    /// `File: Close Other Tabs` (R935-TABS3-01..06). All-or-nothing and prompt-free: every
    /// parked tab is checked first, and only then are the drivers released.
    pub(super) fn close_other_tabs(&mut self) {
        if self.tabs.parked.is_empty() {
            self.notification = Some("No other tabs".into());
            return;
        }
        if self.exit_phase != ExitPhase::Editing {
            self.notification = Some("Close Other Tabs refused: exit in progress".into());
            return;
        }
        let active = self.tabs.active;
        let blocker = self
            .tabs
            .parked
            .iter()
            .enumerate()
            .find_map(|(i, tab)| Self::close_blocker(tab).map(|reason| (i, reason)));
        if let Some((index, reason)) = blocker {
            let position = if index < active { index } else { index + 1 } + 1;
            self.notification = Some(format!("Close Other Tabs refused: tab {position} {reason}"));
            return;
        }
        self.tabs.switcher = None;
        let closed = self.tabs.parked.len();
        for driver in std::mem::take(&mut self.tabs.parked) {
            Self::release_closed_tab(driver);
        }
        self.tabs.active = 0;
        self.tabs.generation += 1;
        self.notification = Some(format!(
            "Closed {closed} other tab{}",
            if closed == 1 { "" } else { "s" }
        ));
    }

    /// Close a bounded logical range that excludes the active driver, after checking
    /// every selected driver. The range maps contiguously into the parked vector.
    fn close_selected_tab_range(&mut self, start: usize, end: usize, side: TabCloseSide) {
        let active = self.tabs.active;
        let count = self.tab_count();
        if start > end || end > count || (start <= active && active < end) {
            return;
        }
        if start == end {
            self.notification = Some(format!("No tabs to the {}", side.side_word()));
            return;
        }
        let parked_start = if start > active { start - 1 } else { start };
        let parked_end = if end > active { end - 1 } else { end };
        if let Some((offset, reason)) = self.tabs.parked[parked_start..parked_end]
            .iter()
            .enumerate()
            .find_map(|(offset, tab)| Self::close_blocker(tab).map(|reason| (offset, reason)))
        {
            let position = start + offset + 1;
            self.notification = Some(format!("{} refused: tab {position} {reason}", side.label()));
            return;
        }
        self.tabs.switcher = None;
        for driver in self.tabs.parked.drain(parked_start..parked_end) {
            Self::release_closed_tab(driver);
        }
        let closed = end - start;
        if end <= active {
            self.tabs.active -= closed;
        }
        self.tabs.generation += 1;
        self.notification = Some(format!(
            "Closed {closed} tab{} to the {}",
            if closed == 1 { "" } else { "s" },
            side.side_word()
        ));
    }

    fn close_tabs_on_side(&mut self, side: TabCloseSide) {
        // A captured switcher is invalidated on success, but other higher owners
        // and an exit in progress must prevent execution.
        let switcher = self.tabs.switcher.take();
        let blocked = self.exit_phase != ExitPhase::Editing || self.non_palette_modal_owns_input();
        self.tabs.switcher = switcher;
        if blocked {
            self.notification = Some(format!("{} refused: input is owned", side.label()));
            return;
        }
        let (start, end) = match side {
            TabCloseSide::Left => (0, self.tabs.active),
            TabCloseSide::Right => (self.tabs.active + 1, self.tab_count()),
        };
        self.close_selected_tab_range(start, end, side);
    }

    /// Close clean tabs to the right without saving or changing the active driver.
    pub(super) fn close_tabs_to_right(&mut self) {
        self.close_tabs_on_side(TabCloseSide::Right);
    }

    /// Close clean tabs to the left without saving or changing the active driver.
    pub(super) fn close_tabs_to_left(&mut self) {
        self.close_tabs_on_side(TabCloseSide::Left);
    }

    const TAB_STATUS_RESERVED_COLS: usize = 24;

    /// Multi-tab strip (`<1:*a.md> 2:b.md`) or bounded overflow summary when `2+` tabs are open.
    pub(super) fn status_line_with_tabs(
        &self,
        width: u16,
        base_text: String,
        status_model: &StatusBarModel,
        aux_tags: &[String],
    ) -> String {
        if self.tabs.parked.is_empty() {
            return base_text;
        }
        let render_with_tab = |tab_prefix: &str| -> String {
            let used = u16::try_from(text_columns(tab_prefix) + 3).unwrap_or(u16::MAX);
            let rem = width.saturating_sub(used);
            let rest = if aux_tags.is_empty() {
                status_model.render_line(rem)
            } else {
                let prefix = aux_tags.join(" ");
                let aux_used = u16::try_from(text_columns(&prefix) + 3).unwrap_or(u16::MAX);
                format!(
                    "{prefix} | {}",
                    status_model.render_line(rem.saturating_sub(aux_used))
                )
            };
            format!("{tab_prefix} | {rest}")
        };
        let notice = status_model.active_notification.as_ref();
        let priority_notice = notice.map(|n| n.message.as_str()).filter(|msg| {
            notice.is_some_and(|n| n.severity == NotificationSeverity::Error)
                || !(msg.starts_with("Tab ") && msg.contains("Ctrl+PageUp/PageDown"))
        });
        let max_cols = usize::from(width);
        if let Some(msg) = priority_notice {
            if max_cols >= 80 && text_columns(&base_text) <= max_cols && base_text.contains(msg) {
                let r = Self::TAB_STATUS_RESERVED_COLS + 3;
                let opts = [
                    self.tab_status_entry(max_cols - r),
                    self.tab_status_compact(max_cols - 48),
                ];
                for tabs in opts.into_iter().flatten() {
                    let cand = render_with_tab(&tabs);
                    if text_columns(&cand) <= max_cols && cand.contains(&format!("[{msg}")) {
                        return cand;
                    }
                }
            }
            return base_text;
        }
        let r = Self::TAB_STATUS_RESERVED_COLS + 3;
        let tab_text = match max_cols {
            0 => String::new(),
            1..=12 => self.tab_status_compact(max_cols).unwrap_or_default(),
            13..=27 => self
                .tab_status_compact(max_cols - 8)
                .map_or(base_text, |t| render_with_tab(&t)),
            _ => self
                .tab_status_entry(max_cols - r)
                .map_or(base_text, |t| render_with_tab(&t)),
        };
        prefix_within_columns(&tab_text, max_cols).to_owned()
    }

    fn tab_dirty_and_label(&self, index: usize) -> Option<(&'static str, String)> {
        let tab = self.tab_at(index)?;
        let dirty = ["*", ""][usize::from(tab.editor_state.document.is_clean())];
        let path = tab.session.resolved_path_opt().or(tab.session.path_opt());
        Some((dirty, bounded_label(path, self.label_parents(index))))
    }

    /// Ordered tab strip (`<1:*a.md> 2:b.md`) or bounded active/total summary with `\u{2026}`.
    pub(super) fn tab_status_entry(&self, max_cols: usize) -> Option<String> {
        let count = self.tab_count();
        if count < 2 || max_cols == 0 {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        for index in 0..count {
            let (dirty, label) = self.tab_dirty_and_label(index)?;
            let num = index + 1;
            let (l, r) = if index == self.tabs.active {
                ("<", ">")
            } else {
                ("", "")
            };
            entries.push(format!("{l}{num}:{dirty}{label}{r}"));
        }
        let full = entries.join(" ");
        (text_columns(&full) <= max_cols)
            .then_some(full)
            .or_else(|| self.tab_status_compact(max_cols))
    }

    pub(super) fn tab_status_compact(&self, max_cols: usize) -> Option<String> {
        let count = self.tab_count();
        if count < 2 || max_cols == 0 {
            return None;
        }
        let active = self.tabs.active + 1;
        let (dirty, active_label) = self.tab_dirty_and_label(self.tabs.active)?;
        let dirty_count = usize::from(!self.editor_state.document.is_clean())
            + self
                .tabs
                .parked
                .iter()
                .filter(|tab| !tab.editor_state.document.is_clean())
                .count();
        let count_suffix = (dirty_count > 0).then(|| format!(" +{dirty_count}*"));
        if let Some(suffix) = count_suffix {
            if let Some(available) = max_cols.checked_sub(text_columns(&suffix)) {
                if let Some(compact) =
                    Self::compact_tab_summary(active, count, dirty, &active_label, available)
                {
                    return Some(format!("{compact}{suffix}"));
                }
            }
        }
        Self::compact_tab_summary(active, count, dirty, &active_label, max_cols)
    }

    fn compact_tab_summary(
        active: usize,
        count: usize,
        dirty: &str,
        active_label: &str,
        max_cols: usize,
    ) -> Option<String> {
        let (prefix, suffix) = (format!("<{active}/{count}:{dirty}"), ">\u{2026}");
        let chrome_cols = text_columns(&prefix) + text_columns(suffix);
        if max_cols > chrome_cols {
            let clipped = prefix_within_columns(active_label, max_cols - chrome_cols);
            if !clipped.is_empty() {
                return Some(format!("{prefix}{clipped}{suffix}"));
            }
        }
        let d = active.min(9);
        [
            format!("Tab {active}/{count}{dirty}\u{2026}"),
            format!("{active}/{count}{dirty}\u{2026}"),
            format!("{active}/{count}\u{2026}"),
            format!("{d}/\u{2026}"),
            format!("{d}\u{2026}"),
            "\u{2026}".to_owned(),
        ]
        .into_iter()
        .find(|c| text_columns(c) <= max_cols)
    }
}

#[cfg(test)]
#[path = "tab_compact_dirty_count_tests.rs"]
mod tab_compact_dirty_count_tests;

#[cfg(test)]
#[path = "tab_reorder_key_tests.rs"]
mod tab_reorder_key_tests;

#[cfg(test)]
#[path = "tab_reorder_alt_page_tests.rs"]
mod tab_reorder_alt_page_tests;

#[cfg(test)]
#[path = "tab_reorder_alt_arrow_tests.rs"]
mod tab_reorder_alt_arrow_tests;

#[cfg(test)]
#[path = "tab_move_edge_tests.rs"]
mod tab_move_edge_tests;

#[cfg(test)]
#[path = "open_document_ctrl_h_backspace_tests.rs"]
mod open_document_ctrl_h_backspace_tests;

#[cfg(test)]
#[path = "tab_switcher_ctrl_home_end_tests.rs"]
mod tab_switcher_ctrl_home_end_tests;

#[cfg(test)]
#[path = "tab_switcher_ctrl_g_cancel_tests.rs"]
mod tab_switcher_ctrl_g_cancel_tests;

#[cfg(test)]
#[path = "tab_switcher_alt_letter_tests.rs"]
mod tab_switcher_alt_letter_tests;

#[cfg(test)]
#[path = "open_document_ctrl_g_cancel_tests.rs"]
mod open_document_ctrl_g_cancel_tests;

#[cfg(test)]
#[path = "open_document_ctrl_c_cancel_tests.rs"]
mod open_document_ctrl_c_cancel_tests;

#[cfg(test)]
#[path = "tab_switcher_left_right_tests.rs"]
mod tab_switcher_left_right_tests;

#[cfg(test)]
#[path = "tab_switcher_backtab_previous_tests.rs"]
mod tab_switcher_backtab_previous_tests;

#[cfg(test)]
#[path = "tab_last_tests.rs"]
mod tab_last_tests;

#[cfg(test)]
#[path = "tab_switcher_ctrl_c_cancel_tests.rs"]
mod tab_switcher_ctrl_c_cancel_tests;

#[cfg(test)]
#[path = "open_document_ctrl_bracket_cancel_tests.rs"]
mod open_document_ctrl_bracket_cancel_tests;

#[cfg(test)]
#[path = "tab_switcher_ctrl_bracket_cancel_tests.rs"]
mod tab_switcher_ctrl_bracket_cancel_tests;

#[cfg(test)]
#[path = "clear_closed_tab_history_tests.rs"]
mod clear_closed_tab_history_tests;

#[cfg(test)]
#[path = "new_untitled_tab_tests.rs"]
mod new_untitled_tab_tests;

#[cfg(test)]
#[path = "tab_switcher_alt_home_end_tests.rs"]
mod tab_switcher_alt_home_end_tests;

#[cfg(test)]
#[path = "tab_switcher_uppercase_j_k_tests.rs"]
mod tab_switcher_uppercase_j_k_tests;

#[cfg(test)]
#[path = "tab_switcher_ctrl_up_down_tests.rs"]
mod tab_switcher_ctrl_up_down_tests;

#[cfg(test)]
#[path = "tab_switcher_next_dirty_tests.rs"]
mod tab_switcher_next_dirty_tests;

#[cfg(test)]
#[path = "tab_switcher_space_confirm_tests.rs"]
mod tab_switcher_space_confirm_tests;

#[cfg(test)]
#[path = "tab_switcher_h_l_step_tests.rs"]
mod tab_switcher_h_l_step_tests;

#[cfg(test)]
#[path = "tab_switcher_previous_dirty_tests.rs"]
mod tab_switcher_previous_dirty_tests;

#[cfg(test)]
#[path = "tab_switcher_zero_last_tests.rs"]
mod tab_switcher_zero_last_tests;

#[cfg(test)]
#[path = "tab_switcher_active_marker_tests.rs"]
mod tab_switcher_active_marker_tests;

#[cfg(test)]
#[path = "tab_switcher_g_top_bottom_tests.rs"]
mod tab_switcher_g_top_bottom_tests;

#[cfg(test)]
#[path = "tab_switcher_q_cancel_tests.rs"]
mod tab_switcher_q_cancel_tests;

#[cfg(test)]
#[path = "close_tabs_to_right_tests.rs"]
mod close_tabs_to_right_tests;

#[cfg(test)]
#[path = "close_tabs_to_left_tests.rs"]
mod close_tabs_to_left_tests;
