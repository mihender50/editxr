//! Command Palette and Discoverability (F-029).
//!
//! Enforces:
//! - F-029-UBI-01: Canonical source, revision, capability, and single-writer invariants preserved.
//! - F-029-UBI-02: Consistent user-visible state with current buffer revision and workspace identity.
//! - F-029-EVT-01: Build command list from current capabilities and semantic context when opened.
//! - F-029-STA-01: Restrict available commands to safe conflict/help commands during active conflict modal.
//! - F-029-UNW-01: Revalidate command capability on execution.

use crate::markdown_projection::{display_clusters, fit_columns, text_columns};

/// Upper bound on the standard (non-conflict) catalogue length.
///
/// Catalogue tests assert `len() <= MAX_STANDARD_CATALOG_ROWS`, never an exact count, so a slice
/// that appends rows does not edit any pinned total. Raise this only when the catalogue truly
/// outgrows it.
///
/// Golden rule: the 80x24 empty-query palette viewport (`app_state_palette_80x24`) draws only the
/// first 18 rows (through `help.audit`). Append new rows after `link.open` (the end of the
/// catalogue) and the golden stays byte-stable; a row inserted among the first 18 must update the
/// golden and `palette_golden_viewport_prefix_is_stable`.
pub const MAX_STANDARD_CATALOG_ROWS: usize = 64;

/// Number of matching commands advanced by a Command Palette page key.
pub const COMMAND_PALETTE_PAGE_ROWS: usize = 8;

/// Category of a palette command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandCategory {
    /// File and session operations (Save, Reload).
    File,
    /// Standard buffer editing operations.
    Edit,
    /// Spreadsheet-style table operations.
    Table,
    /// Agent and autonomous controls.
    Agent,
    /// Conflict resolution modal commands.
    Conflict,
    /// Documentation and diagnostic doctor commands.
    Help,
}

/// A command item available in the command palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCommand {
    /// Stable command identifier (e.g. "file.save").
    pub id: String,
    /// Human-readable display title.
    pub title: String,
    /// Command category.
    pub category: CommandCategory,
    /// Keyboard shortcut if one exists.
    pub keybinding: Option<String>,
    /// Whether command is currently executable.
    pub is_enabled: bool,
    /// Explanatory reason if disabled.
    pub disabled_reason: Option<String>,
    /// Required capability name to execute.
    pub required_capability: Option<String>,
}

/// Active context in which the command palette is invoked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaletteContext {
    /// Whether document has an active conflict modal (F-029-STA-01).
    pub in_conflict_modal: bool,
    /// Whether cursor is currently inside a table.
    pub in_table: bool,
    /// Whether autonomous agents are active / permitted.
    pub agent_permitted: bool,
    /// Active workspace identifier.
    pub workspace_id: Option<String>,
    /// Set of currently held capabilities.
    pub active_capabilities: Vec<String>,
    /// Open document tabs; the tab commands are admitted at two or more (R935-TABS2).
    pub tab_count: usize,
}

/// Whether the Git changed-hunk navigation commands can run (R935-GIT2-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitHunkAdmission {
    /// A bound HEAD baseline holds at least one changed hunk.
    Available,
    /// No HEAD baseline is bound.
    #[default]
    NoBaseline,
    /// A baseline is bound but the buffer has no changed hunk.
    NoHunks,
}

impl GitHunkAdmission {
    fn disabled_reason(self) -> Option<&'static str> {
        match self {
            Self::Available => None,
            Self::NoBaseline => Some("No HEAD baseline"),
            Self::NoHunks => Some("No changed hunks against HEAD"),
        }
    }
}

/// Palette ids of the Git changed-hunk navigation commands.
const GIT_HUNK_COMMAND_IDS: [&str; 2] = ["git.next_hunk", "git.prev_hunk"];

/// Stable command identifier for explicit human-authorized local IPC resume (F-027 / #419).
pub const RESUME_AGENT_WRITES_COMMAND_ID: &str = "agent.resume_writes";

/// Human-readable Command Palette title for explicit local IPC resume (F-027 / #419).
///
/// Deliberately avoids `"agent"`, `"doctor"` and `"audit"` so existing single-hit
/// palette filter contracts (`f047_*`, `f050_*`) remain unambiguous.
pub const RESUME_AGENT_WRITES_COMMAND_TITLE: &str = "IPC: Resume stopped writes";

/// Stable command identifier for `Web: Show browser link` (`F-060-EVT-03`).
pub const WEB_SHOW_LINK_COMMAND_ID: &str = "web.show_link";
/// Stable command identifier for `Web: Copy browser link` (`F-060-EVT-04`).
pub const WEB_COPY_LINK_COMMAND_ID: &str = "web.copy_link";
/// Stable command identifier for `Web: End browser session` (`F-060-EVT-33`).
pub const WEB_END_SESSION_COMMAND_ID: &str = "web.end_session";

const WEB_COMMAND_IDS: [&str; 3] = [
    WEB_SHOW_LINK_COMMAND_ID,
    WEB_COPY_LINK_COMMAND_ID,
    WEB_END_SESSION_COMMAND_ID,
];

/// The command palette state and query filtering engine.
#[derive(Debug, Clone, Default)]
pub struct CommandPalette {
    is_open: bool,
    query: String,
    selected_index: usize,
    /// First row of the visible window; moved only by [`Self::render_dialog`] so the
    /// selection stays drawn with the least scroll (AUD-SURFACE-02).
    scroll: std::cell::Cell<usize>,
    context: PaletteContext,
    all_commands: Vec<PaletteCommand>,
    raw_source: bool,
    git_hunks: GitHunkAdmission,
    web_active: bool,
}

/// The palette's query line, `> query_`. When it is wider than `width` it keeps
/// the end, where the user types: `> …` + the newest whole clusters + the caret.
fn query_line(query: &str, width: usize) -> String {
    let line = format!("> {query}_");
    if text_columns(&line) <= width {
        return line;
    }
    let budget = width.saturating_sub(4);
    let clusters: Vec<(&str, usize)> = display_clusters(query)
        .map(|(_, cluster, cols)| (cluster, usize::from(cols)))
        .collect();
    let mut tail: Vec<&str> = Vec::new();
    let mut used = 0;
    for (cluster, cols) in clusters.iter().rev() {
        if used + cols > budget {
            break;
        }
        used += cols;
        tail.push(cluster);
    }
    tail.reverse();
    format!("> …{}_", tail.concat())
}

impl CommandPalette {
    /// Creates a new command palette instance.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Supplies the app's current source-view context without changing capability grants.
    pub fn set_raw_source(&mut self, raw_source: bool) {
        self.raw_source = raw_source;
    }

    /// Supplies the app's current Git hunk admission and refreshes the open rows (R935-GIT2-05).
    pub fn set_git_hunk_admission(&mut self, admission: GitHunkAdmission) {
        self.git_hunks = admission;
        for cmd in &mut self.all_commands {
            if GIT_HUNK_COMMAND_IDS.contains(&cmd.id.as_str()) {
                cmd.is_enabled = admission == GitHunkAdmission::Available;
                cmd.disabled_reason = admission.disabled_reason().map(str::to_owned);
            }
        }
    }

    /// Supplies whether the opt-in `--web` browser listener is active (`F-060`).
    pub fn set_web_active(&mut self, active: bool) {
        self.web_active = active;
        for cmd in &mut self.all_commands {
            if WEB_COMMAND_IDS.contains(&cmd.id.as_str()) {
                cmd.is_enabled = active;
                cmd.disabled_reason =
                    (!active).then(|| "Start editxr with --web to use browser editing".into());
            }
        }
    }

    /// Whether the palette is currently open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// Opens the command palette in the given context (F-029-EVT-01, F-029-STA-01).
    pub fn open(&mut self, context: PaletteContext) {
        self.is_open = true;
        self.query.clear();
        self.selected_index = 0;
        self.scroll.set(0);
        self.context = context;
        self.all_commands = self.build_commands();
    }

    /// Supply app-owned raw/profile state without changing the shared context
    /// literal used by existing callers. Restricted conflict catalogs stay intact.
    pub fn configure_emacs_subset(&mut self, raw: bool, enabled: bool) {
        for command in &mut self.all_commands {
            if command.id == "edit.toggle_emacs_subset" {
                command.is_enabled = raw || enabled;
                command.disabled_reason =
                    (!command.is_enabled).then(|| "Switch to raw source (Ctrl+R) first".into());
            } else if command.id.starts_with("edit.emacs_") {
                command.is_enabled = raw && enabled;
                command.disabled_reason =
                    (!command.is_enabled).then(|| "Enable the Emacs-style subset first".into());
            }
        }
    }

    /// Closes the command palette.
    pub fn close(&mut self) {
        self.is_open = false;
        self.query.clear();
        self.selected_index = 0;
        self.scroll.set(0);
    }

    /// Revokes a capability from the active palette context before execution (F-029-UNW-01).
    pub fn revoke_capability(&mut self, capability: &str) {
        self.context
            .active_capabilities
            .retain(|held| held != capability);
    }

    /// Returns the current query filter.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Updates the search filter query.
    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.selected_index = 0;
        self.scroll.set(0);
    }

    /// Selects next matching command.
    pub fn select_next(&mut self) {
        let count = self.filtered_commands().len();
        if count > 0 {
            self.selected_index = (self.selected_index + 1) % count;
        }
    }

    /// Selects previous matching command.
    pub fn select_prev(&mut self) {
        let count = self.filtered_commands().len();
        if count > 0 {
            if self.selected_index == 0 {
                self.selected_index = count - 1;
            } else {
                self.selected_index -= 1;
            }
        }
    }

    /// Moves the highlighted match by one page, clamping at either end without wrapping.
    pub fn select_page(&mut self, down: bool) {
        let count = self.filtered_commands().len();
        if count > 0 {
            self.selected_index = if down {
                self.selected_index
                    .saturating_add(COMMAND_PALETTE_PAGE_ROWS)
                    .min(count - 1)
            } else {
                self.selected_index
                    .saturating_sub(COMMAND_PALETTE_PAGE_ROWS)
            };
        }
    }

    /// Returns matching commands filtered by query words.
    #[must_use]
    pub fn filtered_commands(&self) -> Vec<&PaletteCommand> {
        let q = self.query.trim().to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        self.all_commands
            .iter()
            .filter(|cmd| {
                if words.is_empty() {
                    true
                } else {
                    let searchable = format!("{} {:?}", cmd.title, cmd.category).to_lowercase();
                    words.iter().all(|w| searchable.contains(w))
                }
            })
            .collect()
    }

    /// Currently selected command (if any matches).
    #[must_use]
    pub fn selected_command(&self) -> Option<&PaletteCommand> {
        let filtered = self.filtered_commands();
        filtered.get(self.selected_index).copied()
    }

    /// Executes the selected command, revalidating capabilities (F-029-UNW-01).
    ///
    /// # Errors
    ///
    /// Returns an error if the command is disabled or lacks required capability.
    pub fn execute_selected(&self) -> Result<String, String> {
        let Some(cmd) = self.selected_command() else {
            return Err("No command selected".to_string());
        };

        if matches!(
            cmd.id.as_str(),
            "edit.select_next_occurrence"
                | "edit.select_previous_occurrence"
                | "edit.select_all_occurrences"
        ) && (!self.raw_source || self.context.in_table)
        {
            return Err("Requires ordinary raw source selection".into());
        }
        if GIT_HUNK_COMMAND_IDS.contains(&cmd.id.as_str()) {
            if let Some(reason) = self.git_hunks.disabled_reason() {
                return Err(reason.to_owned());
            }
        }
        if !cmd.is_enabled {
            return Err(cmd
                .disabled_reason
                .clone()
                .unwrap_or_else(|| "Command is currently disabled".to_string()));
        }

        // F-029-UNW-01: Revalidate required capability at execution time
        if let Some(cap) = &cmd.required_capability {
            if !self.context.active_capabilities.contains(cap) {
                return Err(format!("Capability '{cap}' was revoked before execution"));
            }
        }

        Ok(cmd.id.clone())
    }

    /// Renders visual dialog lines for the command palette, adapting to width (Scenario: Narrow terminal).
    #[must_use]
    pub fn render_dialog(&self, width: u16, max_lines: usize) -> Vec<String> {
        if !self.is_open || width < 10 {
            return Vec::new();
        }

        let w = width as usize;
        let mut lines = Vec::new();

        // Header / Prompt line
        // Width is counted in screen columns by grapheme cluster, never in
        // characters (F-031-STA-02): `{:<w$}` and `take(w)` count scalars, so a
        // CJK query or title overran the box and a combining mark was cut off
        // its base.
        lines.push(fit_columns(&query_line(&self.query, w), w));
        lines.push("─".repeat(w));

        let filtered = self.filtered_commands();
        // Scroll window: the selected row is always inside it, and it moves by
        // the least amount that makes that true (AUD-SURFACE-02).
        let visible = max_lines.saturating_sub(2);
        let mut start = self.scroll.get();
        if visible > 0 {
            if self.selected_index < start {
                start = self.selected_index;
            } else if self.selected_index >= start + visible {
                start = self.selected_index + 1 - visible;
            }
            start = start.min(filtered.len().saturating_sub(visible));
        } else {
            start = 0;
        }
        self.scroll.set(start);
        for (i, cmd) in filtered.iter().enumerate().skip(start).take(visible) {
            let cursor = if i == self.selected_index { ">" } else { " " };
            let key = cmd
                .keybinding
                .as_deref()
                .map(|k| format!("[{k}]"))
                .unwrap_or_default();
            let status = match (cmd.is_enabled, cmd.disabled_reason.as_deref()) {
                (true, _) => String::new(),
                (false, Some(reason)) => format!(" (disabled: {reason})"),
                (false, None) => " (disabled)".to_string(),
            };
            let key_suffix = if key.is_empty() {
                String::new()
            } else {
                format!(" {key}")
            };

            let line_content = format!("{cursor} {}{status}{key_suffix}", cmd.title);
            lines.push(fit_columns(&line_content, w));
        }

        lines
    }

    #[allow(clippy::too_many_lines)]
    fn build_commands(&self) -> Vec<PaletteCommand> {
        let mut list = Vec::new();

        // F-029-STA-01: When conflict modal is active, restrict strictly to Conflict & Help commands
        if self.context.in_conflict_modal {
            list.push(PaletteCommand {
                id: "conflict.overwrite".to_string(),
                title: "Conflict: Overwrite Disk File".to_string(),
                category: CommandCategory::Conflict,
                keybinding: Some("O".to_string()),
                is_enabled: true,
                disabled_reason: None,
                required_capability: None,
            });
            list.push(PaletteCommand {
                id: "conflict.reload".to_string(),
                title: "Conflict: Reload from Disk".to_string(),
                category: CommandCategory::Conflict,
                keybinding: Some("R".to_string()),
                is_enabled: true,
                disabled_reason: None,
                required_capability: None,
            });
            list.push(PaletteCommand {
                id: "conflict.save_copy".to_string(),
                title: "Conflict: Save As Copy".to_string(),
                category: CommandCategory::Conflict,
                keybinding: Some("S".to_string()),
                is_enabled: true,
                disabled_reason: None,
                required_capability: None,
            });
            list.push(PaletteCommand {
                id: "help.doctor".to_string(),
                title: "Help: Integration Doctor".to_string(),
                category: CommandCategory::Help,
                keybinding: None,
                is_enabled: true,
                disabled_reason: None,
                required_capability: None,
            });
            return list;
        }

        // Standard command catalog
        list.push(PaletteCommand {
            id: "file.save".to_string(),
            title: "File: Save Document".to_string(),
            category: CommandCategory::File,
            keybinding: Some("ctrl+s".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        list.push(PaletteCommand {
            id: "file.save_as".to_string(),
            title: "File: Save As".to_string(),
            category: CommandCategory::File,
            keybinding: Some("ctrl+shift+s".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        list.push(PaletteCommand {
            id: "file.open".to_string(),
            title: "File: Open Document".to_string(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        let tabs_ok = self.context.tab_count >= 2;
        for (id, title) in [
            ("file.switch_tab", "File: Switch Tab"),
            ("file.move_tab_left", "File: Move Tab Left"),
            ("file.move_tab_right", "File: Move Tab Right"),
        ] {
            list.push(PaletteCommand {
                id: id.to_string(),
                title: title.to_string(),
                category: CommandCategory::File,
                keybinding: None,
                is_enabled: tabs_ok,
                disabled_reason: Some("Requires two or more open tabs".to_string()),
                required_capability: None,
            });
        }
        list.push(PaletteCommand {
            id: "file.close_other_tabs".to_string(),
            title: "File: Close Other Tabs".to_string(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: self.context.tab_count >= 2,
            disabled_reason: Some("No other tabs".to_string()),
            required_capability: None,
        });
        // #253 F10d: titles are the short discoverability names; ids are the
        // existing handler ids (file.quit / history.* / find.open for ctrl+f).
        list.push(PaletteCommand {
            id: "file.quit".to_string(),
            title: "Quit".to_string(),
            category: CommandCategory::File,
            keybinding: Some("ctrl+q".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });

        // LIMIT: one fixed built-in row; runtime input cannot grow the catalogue.
        list.push(PaletteCommand {
            id: "image.insert_reference".to_string(),
            title: "Insert Image Reference".to_string(),
            category: CommandCategory::Edit,
            keybinding: Some("ctrl+shift+i".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });

        list.push(PaletteCommand {
            id: "image.generate".to_string(),
            title: "Generate image".to_string(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: Some("edit".to_string()),
        });

        // LIMIT: one fixed built-in row; catalog size 20 is pinned by the existing test.
        list.push(PaletteCommand {
            id: "edit.select_next_occurrence".to_string(),
            title: "Edit: Select Next Occurrence".to_string(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: self.raw_source && !self.context.in_table,
            disabled_reason: Some("Requires ordinary raw source selection".to_string()),
            required_capability: Some("edit".to_string()),
        });

        // LIMIT: one fixed built-in row; select-all shares select-next's admission.
        list.push(PaletteCommand {
            id: "edit.select_all_occurrences".to_string(),
            title: "Edit: Select All Occurrences".to_string(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: self.raw_source && !self.context.in_table,
            disabled_reason: Some("Requires ordinary raw source selection".to_string()),
            required_capability: Some("edit".to_string()),
        });

        // Intent / TypeSafe Jev commands (F-029)
        list.push(PaletteCommand {
            id: "intent.dispatch".to_string(),
            title: "Intent: Transform Selection with TypeSafe Jev".to_string(),
            category: CommandCategory::Edit,
            keybinding: Some("ctrl+i".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        list.push(PaletteCommand {
            id: "find.open".to_string(),
            title: "Find".to_string(),
            category: CommandCategory::Edit,
            keybinding: Some("ctrl+f".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        list.push(PaletteCommand {
            id: "history.undo".to_string(),
            title: "Undo".to_string(),
            category: CommandCategory::Edit,
            keybinding: Some("ctrl+z".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        list.push(PaletteCommand {
            id: "history.redo".to_string(),
            title: "Redo".to_string(),
            category: CommandCategory::Edit,
            keybinding: Some("ctrl+y".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        // F-040 / ADR-390-007 O2: always listed. CAP: fixed built-in catalog, size pinned to 16 by test.
        list.push(PaletteCommand {
            id: "edit.front_matter".to_string(),
            title: "Edit front matter".to_string(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });

        // Table commands
        list.push(PaletteCommand {
            id: "table.insert_column".to_string(),
            title: "Table: Insert Column".to_string(),
            category: CommandCategory::Table,
            keybinding: None,
            is_enabled: self.context.in_table,
            disabled_reason: if self.context.in_table {
                None
            } else {
                Some("Cursor is not inside a table".to_string())
            },
            required_capability: None,
        });
        list.push(PaletteCommand {
            id: "table.delete_column".to_string(),
            title: "Table: Delete Column".to_string(),
            category: CommandCategory::Table,
            keybinding: None,
            is_enabled: self.context.in_table,
            disabled_reason: if self.context.in_table {
                None
            } else {
                Some("Cursor is not inside a table".to_string())
            },
            required_capability: None,
        });

        // Agent commands (Scenario: Show disabled agent command)
        list.push(PaletteCommand {
            id: "agent.stop_all".to_string(),
            title: "Agent: Stop agent writes".to_string(),
            category: CommandCategory::Agent,
            keybinding: None,
            is_enabled: self.context.agent_permitted,
            disabled_reason: if self.context.agent_permitted {
                None
            } else {
                Some("Autonomous agent control not permitted".to_string())
            },
            required_capability: Some("agent_control".to_string()),
        });

        // F-026. Title avoids "agent", "doctor" and "audit" for the same
        // palette-filter reasons as the Help entries below. It sits before the Help rows so
        // the catalog's trailing rows (ending at help.audit) stay as F-040 pins them.
        // LIMIT: one fixed built-in row per catalog construction; runtime input cannot grow this vector.
        list.push(PaletteCommand {
            id: "proposals.review".to_string(),
            title: "Proposals: Review Pending".to_string(),
            category: CommandCategory::Help,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });

        // Help commands
        list.push(PaletteCommand {
            id: "help.doctor".to_string(),
            title: "Help: Integration Doctor".to_string(),
            category: CommandCategory::Help,
            keybinding: Some("f1".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        // F-047. Title deliberately avoids "doctor" and "agent": the
        // existing `f050_*` tests filter the palette on "doctor" expecting
        // exactly `help.doctor`, and `f047_a_denied_capability_is_recorded_as_a_security_audit`
        // filters on "agent" expecting exactly `agent.stop_all`. "Help: Audit
        // Trail" matches neither substring, so both stay unambiguous.
        list.push(PaletteCommand {
            id: "help.audit".to_string(),
            title: "Help: Audit Trail".to_string(),
            category: CommandCategory::Help,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });

        // Rebuilt fixed catalog: this entry has a cap of one per palette.
        list.push(PaletteCommand {
            id: "link.open".to_string(),
            title: "Open Link".to_string(),
            category: CommandCategory::Edit,
            keybinding: Some("ctrl+enter".to_string()),
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });

        list.push(PaletteCommand {
            id: "link.edit".to_string(),
            title: "Edit Existing Link".to_string(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });

        // R935 (#664): Bounded local PDF and DOCX export commands.
        // Appended after link.open so the 80x24 empty-query palette viewport (18 rows) is unchanged,
        // and registered with no default keybinding (R935-EXPORT-02).
        list.push(PaletteCommand {
            id: crate::export::ExportFormat::Pdf.command_id().to_string(),
            title: crate::export::ExportFormat::Pdf.title().to_string(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: Some("read_document".to_string()),
        });
        list.push(PaletteCommand {
            id: crate::export::ExportFormat::Docx.command_id().to_string(),
            title: crate::export::ExportFormat::Docx.title().to_string(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: Some("read_document".to_string()),
        });
        list.push(PaletteCommand {
            id: "edit.toggle_modal_subset".into(),
            title: "Edit: Toggle modal editing subset".into(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: self.raw_source,
            disabled_reason: (!self.raw_source)
                .then(|| "Switch to raw source (Ctrl+R) first".into()),
            required_capability: None,
        });
        // R935 (#666): read-only LSP definition preview. Appended last so the empty-query
        // palette viewport is unchanged; no default keybinding.
        list.push(PaletteCommand {
            id: "lsp.definition".into(),
            title: "LSP: Preview Definition".into(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: Some("read_document".into()),
        });
        // R935 (#662): read-only next/previous changed hunk navigation. Appended last so the
        // empty-query palette viewport is unchanged; no default keybinding.
        for (id, title) in [
            ("git.next_hunk", "Git: Next Changed Hunk"),
            ("git.prev_hunk", "Git: Previous Changed Hunk"),
        ] {
            list.push(PaletteCommand {
                id: id.into(),
                title: title.into(),
                category: CommandCategory::Edit,
                keybinding: None,
                is_enabled: self.git_hunks == GitHunkAdmission::Available,
                disabled_reason: self.git_hunks.disabled_reason().map(str::to_owned),
                required_capability: None,
            });
        }

        for (id, title, key) in [
            (
                "edit.toggle_emacs_subset",
                "Edit: Toggle Emacs-style subset",
                None,
            ),
            (
                "edit.emacs_set_mark",
                "Edit: Emacs subset Set mark",
                Some("ctrl+space"),
            ),
            (
                "edit.emacs_kill_line",
                "Edit: Emacs subset Kill line",
                Some("ctrl+k"),
            ),
            (
                "edit.emacs_kill_region",
                "Edit: Emacs subset Kill region",
                Some("ctrl+w"),
            ),
            ("edit.emacs_yank", "Edit: Emacs subset Yank", Some("alt+y")),
            (
                "edit.emacs_yank_pop",
                "Edit: Emacs subset Yank-pop",
                Some("alt+shift+y"),
            ),
            (
                "edit.emacs_isearch_forward",
                "Edit: Emacs subset Literal search forward",
                Some("alt+s"),
            ),
            (
                "edit.emacs_isearch_backward",
                "Edit: Emacs subset Literal search backward",
                Some("alt+r"),
            ),
        ] {
            list.push(PaletteCommand {
                id: id.into(),
                title: title.into(),
                category: CommandCategory::Edit,
                keybinding: key.map(str::to_owned),
                is_enabled: false,
                disabled_reason: Some("Enable the Emacs-style subset first".into()),
                required_capability: None,
            });
        }

        // R935 (#667): read-only single-line Git blame. Appended last so the empty-query
        // palette viewport is unchanged; no default keybinding.
        // LIMIT: one fixed built-in row per catalog construction; runtime input cannot grow this vector.
        list.push(PaletteCommand {
            id: "git.blame_line".into(),
            title: "Git: Blame Current Line".into(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        // Post-v1 (#660): bounded reverse literal occurrence selection sharing select-next admission.
        // LIMIT: one fixed built-in row per catalog construction; runtime input cannot grow this vector.
        list.push(PaletteCommand {
            id: "edit.select_previous_occurrence".into(),
            title: "Edit: Select Previous Occurrence".into(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: self.raw_source && !self.context.in_table,
            disabled_reason: Some("Requires ordinary raw source selection".into()),
            required_capability: Some("edit".into()),
        });
        // R935 (#661): read-only LSP document outline. Appended last so the empty-query
        // palette viewport is unchanged; no default keybinding.
        list.push(PaletteCommand {
            id: "lsp.document_symbols".into(),
            title: "LSP: Document Outline".into(),
            category: CommandCategory::Edit,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: Some("read_document".into()),
        });
        // R935 (#669): static sandboxed HTML snapshot. Appended after every existing built-in so
        // unfiltered visible entries keep their order; no default keybinding.
        // LIMIT: one fixed built-in row per catalog construction; runtime input cannot grow it.
        list.push(PaletteCommand {
            id: crate::html_preview::PREVIEW_COMMAND_ID.into(),
            title: crate::html_preview::PREVIEW_COMMAND_TITLE.into(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: Some("read_document".into()),
        });
        // R935 (#674): reopen the last closed tab from the in-memory history. Appended after
        // every existing built-in; no default keybinding. The app reports an empty history.
        // LIMIT: one fixed built-in row per catalog construction; runtime input cannot grow it.
        list.push(PaletteCommand {
            id: "file.reopen_closed_tab".into(),
            title: "File: Reopen Closed Tab".into(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        // F-027 (#419, scenario "Restart agent access explicitly"): explicit human-authorized
        // local IPC resume. Placed after historical prefix (ending at file.reopen_closed_tab)
        // and before the trailing tab-history/new-tab pair so historical indices, the 80x24
        // empty-query viewport, and trailing R1179/R1182 suffix invariants stay intact; title
        // and category avoid "agent", "doctor" and "audit" to keep single-hit filters exact.
        // LIMIT: one fixed built-in row per catalog construction; runtime input cannot grow it.
        list.push(PaletteCommand {
            id: RESUME_AGENT_WRITES_COMMAND_ID.into(),
            title: RESUME_AGENT_WRITES_COMMAND_TITLE.into(),
            category: CommandCategory::Help,
            keybinding: None,
            is_enabled: self.context.agent_permitted,
            disabled_reason: (!self.context.agent_permitted)
                .then(|| "Autonomous agent control not permitted".into()),
            required_capability: Some("agent_control".into()),
        });
        // R1179 (#659): clear only the bounded session history of closed file paths.
        list.push(PaletteCommand {
            id: "file.clear_closed_tab_history".into(),
            title: "File: Clear Closed Tab History".into(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        // R1182 (#659): create an independently editable untitled tab at the end of model order.
        list.push(PaletteCommand {
            id: "file.new_tab".into(),
            title: "File: New Tab".into(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: true,
            disabled_reason: None,
            required_capability: None,
        });
        // R1183 (#674): direct endpoint moves, appended after every existing built-in; no default
        // keybinding. Enabled with two or more tabs, like the adjacent moves.
        // LIMIT: two fixed built-in rows per catalog construction; runtime input cannot grow them.
        for (id, title) in [
            ("file.move_tab_first", "File: Move Tab First"),
            ("file.move_tab_last", "File: Move Tab Last"),
        ] {
            list.push(PaletteCommand {
                id: id.into(),
                title: title.into(),
                category: CommandCategory::File,
                keybinding: None,
                is_enabled: tabs_ok,
                disabled_reason: Some("Requires two or more open tabs".to_string()),
                required_capability: None,
            });
        }

        // R1180 (#659): appended so the existing catalogue order is retained.
        list.push(PaletteCommand {
            id: "file.close_tabs_to_right".into(),
            title: "File: Close Tabs to Right".into(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: self.context.tab_count >= 2,
            disabled_reason: Some("Requires two or more open tabs".into()),
            required_capability: None,
        });

        // find-replace1 (#1328): the Find prompt with its Replace field. Appended so the
        // existing catalogue order is retained; palette only, no default keybinding.
        // LIMIT: two fixed built-in rows per catalog construction; runtime input cannot grow them.
        for (id, title) in [
            ("find.replace", "Find and Replace"),
            ("find.replace_all", "Replace All"),
        ] {
            list.push(PaletteCommand {
                id: id.into(),
                title: title.into(),
                category: CommandCategory::Edit,
                keybinding: None,
                is_enabled: true,
                disabled_reason: None,
                required_capability: None,
            });
        }

        // R1181 (#659): appended so the existing catalogue order is retained.
        list.push(PaletteCommand {
            id: "file.close_tabs_to_left".into(),
            title: "File: Close Tabs to Left".into(),
            category: CommandCategory::File,
            keybinding: None,
            is_enabled: self.context.tab_count >= 2,
            disabled_reason: Some("Requires two or more open tabs".into()),
            required_capability: None,
        });

        // F-060 (#1248): opt-in browser editing commands are only present when `--web` is active
        // so `--web`-off catalogs and filters (e.g. `"link"`) stay byte-identical (F-060-OPT-01).
        if self.web_active {
            for (id, title) in [
                (WEB_SHOW_LINK_COMMAND_ID, "Web: Show browser link"),
                (WEB_COPY_LINK_COMMAND_ID, "Web: Copy browser link"),
                (WEB_END_SESSION_COMMAND_ID, "Web: End browser session"),
            ] {
                list.push(PaletteCommand {
                    id: id.into(),
                    title: title.into(),
                    category: CommandCategory::Help,
                    keybinding: None,
                    is_enabled: true,
                    disabled_reason: None,
                    required_capability: None,
                });
            }
        }

        list
    }
}

#[cfg(test)]
mod f10d_catalog_tests {
    use super::{CommandCategory, CommandPalette, PaletteContext};

    // traceability: untraced - #253 F10d discoverability; F-029-EVT-01 features.yaml row blocked (spec/** protected)
    // mutant: title the find.replace palette row "Replace" in build_commands; the query "Find" then has one hit, not Find followed by Find and Replace.
    #[test]
    fn palette_catalog_lists_find_undo_redo_and_quit() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext::default());
        let want = [
            ("Find", "find.open", Some("ctrl+f"), CommandCategory::Edit),
            (
                "Undo",
                "history.undo",
                Some("ctrl+z"),
                CommandCategory::Edit,
            ),
            (
                "Redo",
                "history.redo",
                Some("ctrl+y"),
                CommandCategory::Edit,
            ),
            ("Quit", "file.quit", Some("ctrl+q"), CommandCategory::File),
        ];
        for (title, id, key, category) in want {
            palette.set_query(title);
            let matches = palette.filtered_commands();
            // find-replace1 (#1328): "Find and Replace" also contains the word, after Find.
            let also: &[&str] = if title == "Find" {
                &["find.replace"]
            } else {
                &[]
            };
            assert_eq!(
                matches
                    .iter()
                    .skip(1)
                    .map(|c| c.id.as_str())
                    .collect::<Vec<_>>(),
                also,
                "{title} must be the first palette hit, got {matches:?}"
            );
            assert_eq!(matches[0].title, title);
            assert_eq!(matches[0].id, id);
            assert_eq!(matches[0].keybinding.as_deref(), key);
            assert_eq!(matches[0].category, category);
            assert!(matches[0].is_enabled);
        }
    }
}

#[cfg(test)]
mod round8_open_hint_tests {
    use super::{CommandPalette, PaletteContext};

    // traceability: F-029-UBI-02 - keyboard hints must describe a handled key
    #[test]
    fn palette_open_hint_does_not_advertise_an_unhandled_shortcut() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext {
            agent_permitted: true,
            active_capabilities: vec!["agent_control".to_string()],
            ..PaletteContext::default()
        });
        palette.set_query("open document");
        let matches = palette.filtered_commands();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, "file.open");
        assert!(matches[0].is_enabled);
        assert_eq!(matches[0].disabled_reason.as_deref(), None);
        assert_eq!(matches[0].keybinding, None);
        let dialog = palette.render_dialog(100, 10);
        assert!(!dialog.iter().any(|row| row.contains("[ctrl+o]")));
        assert_eq!(dialog[2].trim_end(), "> File: Open Document");
        palette.set_query("save document");
        assert_eq!(
            palette.selected_command().unwrap().keybinding.as_deref(),
            Some("ctrl+s")
        );
    }
}

#[cfg(test)]
mod round8_stop_hint_tests {
    use super::{CommandPalette, PaletteContext};

    // traceability: F-029-UBI-02 - keyboard hints must describe a handled key
    #[test]
    fn palette_stop_hint_does_not_advertise_an_unhandled_shortcut() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext {
            agent_permitted: true,
            active_capabilities: vec!["agent_control".to_string()],
            ..PaletteContext::default()
        });
        palette.set_query("stop agent writes");
        let matches = palette.filtered_commands();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, "agent.stop_all");
        assert_eq!(matches[0].title, "Agent: Stop agent writes");
        assert_eq!(matches[0].keybinding, None);
        assert!(!palette
            .render_dialog(100, 10)
            .iter()
            .any(|row| row.contains("[ctrl+shift+c]")));
        palette.set_query("save document");
        assert_eq!(
            palette.selected_command().unwrap().keybinding.as_deref(),
            Some("ctrl+s")
        );
    }
}

#[cfg(test)]
mod round9_query_tail_tests {
    use super::{CommandPalette, PaletteContext};
    use crate::markdown_projection::text_columns;

    // traceability: F-031-STA-02 - the query line keeps the caret and the newest input
    #[test]
    fn palette_query_line_keeps_the_caret_and_newest_input_visible() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext::default());
        let query = format!("{}save as", "x".repeat(80));
        palette.set_query(&query);
        for width in [20u16, 40, 70] {
            let line = palette.render_dialog(width, 4)[0].clone();
            assert_eq!(text_columns(&line), usize::from(width), "{line:?}");
            assert!(line.starts_with("> …"), "{width}: {line:?}");
            assert!(line.trim_end().ends_with("save as_"), "{width}: {line:?}");
        }
        palette.set_query(&"漢字".repeat(30));
        let line = palette.render_dialog(30, 4)[0].clone();
        assert_eq!(text_columns(&line), 30, "{line:?}");
        assert!(line.trim_end().ends_with("字_"), "{line:?}");
        palette.set_query("save");
        assert_eq!(palette.render_dialog(30, 4)[0].trim_end(), "> save_");
    }
}

#[cfg(test)]
mod front_matter_catalog_tests {
    use super::{
        CommandCategory, CommandPalette, PaletteCommand, PaletteContext, MAX_STANDARD_CATALOG_ROWS,
    };

    // traceability: untraced - R805-471-01 orchestration; protected manifest mapping is a separate slice.
    #[test]
    fn generate_image_is_an_explicit_palette_action() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext {
            active_capabilities: vec!["edit".into()],
            ..PaletteContext::default()
        });
        palette.set_query("Generate image");
        let matches = palette.filtered_commands();
        assert_eq!(matches.len(), 1, "Generate image must be discoverable");
        assert_eq!(matches[0].id, "image.generate");
        assert!(matches[0].is_enabled);
    }

    // traceability: untraced - F-040 palette Edit front matter; features.yaml row is slice 427b (spec/* protected here)
    #[test]
    fn palette_lists_edit_front_matter() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext::default());
        palette.set_query("Edit front matter");
        let matches = palette.filtered_commands();
        assert_eq!(
            matches.len(),
            1,
            "Edit front matter must be one enabled catalog row, got {matches:?}"
        );
        assert_eq!(matches[0].title, "Edit front matter");
        assert_eq!(matches[0].id, "edit.front_matter");
        assert!(matches[0].is_enabled);
        assert_eq!(matches[0].keybinding, None);
    }

    /// Required existing rows in their relative catalogue order:
    /// (id, title, category, keybinding, required capability).
    #[allow(clippy::type_complexity)]
    const REQUIRED_ROWS: &[(&str, &str, CommandCategory, Option<&str>, Option<&str>)] = &[
        (
            "file.save",
            "File: Save Document",
            CommandCategory::File,
            Some("ctrl+s"),
            None,
        ),
        (
            "file.save_as",
            "File: Save As",
            CommandCategory::File,
            Some("ctrl+shift+s"),
            None,
        ),
        (
            "file.open",
            "File: Open Document",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.switch_tab",
            "File: Switch Tab",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.move_tab_left",
            "File: Move Tab Left",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.move_tab_right",
            "File: Move Tab Right",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.close_other_tabs",
            "File: Close Other Tabs",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.quit",
            "Quit",
            CommandCategory::File,
            Some("ctrl+q"),
            None,
        ),
        (
            "image.insert_reference",
            "Insert Image Reference",
            CommandCategory::Edit,
            Some("ctrl+shift+i"),
            None,
        ),
        (
            "image.generate",
            "Generate image",
            CommandCategory::Edit,
            None,
            Some("edit"),
        ),
        (
            "edit.select_next_occurrence",
            "Edit: Select Next Occurrence",
            CommandCategory::Edit,
            None,
            Some("edit"),
        ),
        (
            "edit.select_all_occurrences",
            "Edit: Select All Occurrences",
            CommandCategory::Edit,
            None,
            Some("edit"),
        ),
        (
            "intent.dispatch",
            "Intent: Transform Selection with TypeSafe Jev",
            CommandCategory::Edit,
            Some("ctrl+i"),
            None,
        ),
        (
            "find.open",
            "Find",
            CommandCategory::Edit,
            Some("ctrl+f"),
            None,
        ),
        (
            "history.undo",
            "Undo",
            CommandCategory::Edit,
            Some("ctrl+z"),
            None,
        ),
        (
            "history.redo",
            "Redo",
            CommandCategory::Edit,
            Some("ctrl+y"),
            None,
        ),
        (
            "edit.front_matter",
            "Edit front matter",
            CommandCategory::Edit,
            None,
            None,
        ),
        (
            "table.insert_column",
            "Table: Insert Column",
            CommandCategory::Table,
            None,
            None,
        ),
        (
            "table.delete_column",
            "Table: Delete Column",
            CommandCategory::Table,
            None,
            None,
        ),
        (
            "agent.stop_all",
            "Agent: Stop agent writes",
            CommandCategory::Agent,
            None,
            Some("agent_control"),
        ),
        (
            "proposals.review",
            "Proposals: Review Pending",
            CommandCategory::Help,
            None,
            None,
        ),
        (
            "help.doctor",
            "Help: Integration Doctor",
            CommandCategory::Help,
            Some("f1"),
            None,
        ),
        (
            "help.audit",
            "Help: Audit Trail",
            CommandCategory::Help,
            None,
            None,
        ),
        (
            "link.open",
            "Open Link",
            CommandCategory::Edit,
            Some("ctrl+enter"),
            None,
        ),
        (
            "file.export_pdf",
            "Export current document to PDF",
            CommandCategory::File,
            None,
            Some("read_document"),
        ),
        (
            "file.export_docx",
            "Export current document to DOCX",
            CommandCategory::File,
            None,
            Some("read_document"),
        ),
        (
            "edit.toggle_modal_subset",
            "Edit: Toggle modal editing subset",
            CommandCategory::Edit,
            None,
            None,
        ),
        (
            "lsp.definition",
            "LSP: Preview Definition",
            CommandCategory::Edit,
            None,
            Some("read_document"),
        ),
        (
            "git.next_hunk",
            "Git: Next Changed Hunk",
            CommandCategory::Edit,
            None,
            None,
        ),
        (
            "git.prev_hunk",
            "Git: Previous Changed Hunk",
            CommandCategory::Edit,
            None,
            None,
        ),
        (
            "edit.toggle_emacs_subset",
            "Edit: Toggle Emacs-style subset",
            CommandCategory::Edit,
            None,
            None,
        ),
        (
            "edit.emacs_set_mark",
            "Edit: Emacs subset Set mark",
            CommandCategory::Edit,
            Some("ctrl+space"),
            None,
        ),
        (
            "edit.emacs_kill_line",
            "Edit: Emacs subset Kill line",
            CommandCategory::Edit,
            Some("ctrl+k"),
            None,
        ),
        (
            "edit.emacs_kill_region",
            "Edit: Emacs subset Kill region",
            CommandCategory::Edit,
            Some("ctrl+w"),
            None,
        ),
        (
            "edit.emacs_yank",
            "Edit: Emacs subset Yank",
            CommandCategory::Edit,
            Some("alt+y"),
            None,
        ),
        (
            "edit.emacs_yank_pop",
            "Edit: Emacs subset Yank-pop",
            CommandCategory::Edit,
            Some("alt+shift+y"),
            None,
        ),
        (
            "edit.emacs_isearch_forward",
            "Edit: Emacs subset Literal search forward",
            CommandCategory::Edit,
            Some("alt+s"),
            None,
        ),
        (
            "edit.emacs_isearch_backward",
            "Edit: Emacs subset Literal search backward",
            CommandCategory::Edit,
            Some("alt+r"),
            None,
        ),
        (
            "git.blame_line",
            "Git: Blame Current Line",
            CommandCategory::Edit,
            None,
            None,
        ),
        (
            "edit.select_previous_occurrence",
            "Edit: Select Previous Occurrence",
            CommandCategory::Edit,
            None,
            Some("edit"),
        ),
        (
            "lsp.document_symbols",
            "LSP: Document Outline",
            CommandCategory::Edit,
            None,
            Some("read_document"),
        ),
        (
            "preview.html",
            "Preview: HTML snapshot",
            CommandCategory::File,
            None,
            Some("read_document"),
        ),
        (
            "file.reopen_closed_tab",
            "File: Reopen Closed Tab",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "agent.resume_writes",
            "IPC: Resume stopped writes",
            CommandCategory::Help,
            None,
            Some("agent_control"),
        ),
        (
            "file.clear_closed_tab_history",
            "File: Clear Closed Tab History",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.new_tab",
            "File: New Tab",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.move_tab_first",
            "File: Move Tab First",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.move_tab_last",
            "File: Move Tab Last",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.close_tabs_to_right",
            "File: Close Tabs to Right",
            CommandCategory::File,
            None,
            None,
        ),
        (
            "file.close_tabs_to_left",
            "File: Close Tabs to Left",
            CommandCategory::File,
            None,
            None,
        ),
    ];

    /// Checks the catalogue invariants that survive appended rows: unique ids, bounded length,
    /// every required row present with its metadata, and required rows in relative order.
    /// Never asserts the total count or the exact tail.
    fn check_catalogue(commands: &[PaletteCommand]) -> Result<(), String> {
        if commands.len() > MAX_STANDARD_CATALOG_ROWS {
            return Err(format!("catalogue exceeds MAX {}", commands.len()));
        }
        let mut seen = std::collections::BTreeSet::new();
        for command in commands {
            if !seen.insert(command.id.as_str()) {
                return Err(format!("duplicate id {}", command.id));
            }
        }
        let mut last_position = None;
        for (id, title, category, key, capability) in REQUIRED_ROWS {
            let Some(position) = commands.iter().position(|c| c.id == *id) else {
                return Err(format!("missing required id {id}"));
            };
            if last_position.is_some_and(|last| position < last) {
                return Err(format!("required id {id} is out of order"));
            }
            last_position = Some(position);
            let c = &commands[position];
            if c.title != *title
                || c.category != *category
                || c.keybinding.as_deref() != *key
                || c.required_capability.as_deref() != *capability
            {
                return Err(format!("metadata changed for {id}: {c:?}"));
            }
        }
        Ok(())
    }

    // traceability: untraced - PAL1 (#662) derives catalogue checks from the catalogue so appended rows need no bump
    // mutant: remove a required row, swap two required rows, duplicate an id, change a capability or exceed the maximum
    #[test]
    fn standard_palette_catalog_keeps_required_rows_without_pinning_count() {
        let commands = CommandPalette::new().build_commands();
        assert_eq!(check_catalogue(&commands), Ok(()));
    }

    // traceability: untraced - PAL1 (#662) mutation proof that the derived checks still catch regressions
    #[test]
    fn standard_palette_catalog_checks_catch_regressions_and_ignore_appended_rows() {
        let base = CommandPalette::new().build_commands();
        let mut appended = base.clone();
        for n in 0..2 {
            let mut row = base[0].clone();
            row.id = format!("scratch.extra_{n}");
            appended.push(row);
        }
        assert_eq!(
            check_catalogue(&appended),
            Ok(()),
            "appended rows must pass"
        );

        let mut removed = base.clone();
        removed.remove(3);
        assert!(check_catalogue(&removed).unwrap_err().contains("missing"));

        let mut reordered = base.clone();
        reordered.swap(3, 4);
        assert!(check_catalogue(&reordered)
            .unwrap_err()
            .contains("out of order"));

        let mut duplicated = base.clone();
        duplicated.push(base[0].clone());
        assert!(check_catalogue(&duplicated)
            .unwrap_err()
            .contains("duplicate"));

        let mut capability = base.clone();
        let lsp = capability.iter_mut().find(|c| c.id == "lsp.definition");
        lsp.unwrap().required_capability = None;
        assert!(check_catalogue(&capability)
            .unwrap_err()
            .contains("metadata"));

        let mut over = base.clone();
        for n in 0..MAX_STANDARD_CATALOG_ROWS {
            let mut row = base[0].clone();
            row.id = format!("scratch.over_{n}");
            over.push(row);
        }
        assert!(check_catalogue(&over).unwrap_err().contains("exceeds MAX"));
    }

    // traceability: untraced - PAL1 (#662) golden rule: the 80x24 viewport shows the first 18 rows
    #[test]
    fn palette_golden_viewport_prefix_is_stable() {
        let commands = CommandPalette::new().build_commands();
        let ids: Vec<_> = commands.iter().map(|c| c.id.as_str()).collect();
        let want: Vec<_> = REQUIRED_ROWS.iter().take(18).map(|r| r.0).collect();
        assert_eq!(
            &ids[..18],
            &want[..],
            "append new rows after link.open to keep app_state_palette_80x24 stable"
        );
    }

    // traceability: untraced - R935-REOPEN-05 (#674); the row is appended after every other row
    // mutant: insert the row earlier, give it a keybinding or a capability
    #[test]
    fn palette_requires_reopen_closed_tab_row_appended_last() {
        let commands = CommandPalette::new().build_commands();
        let reopen_position = commands
            .iter()
            .position(|command| command.id == "file.reopen_closed_tab")
            .unwrap();
        let last = &commands[reopen_position];
        assert_eq!(last.id, "file.reopen_closed_tab");
        assert_eq!(last.title, "File: Reopen Closed Tab");
        assert_eq!(last.category, CommandCategory::File);
        assert_eq!(last.keybinding, None);
        assert_eq!(last.required_capability, None);
        assert!(last.is_enabled);
        assert_eq!(commands[reopen_position - 1].id, "preview.html");
        let mut conflict = CommandPalette::new();
        conflict.open(PaletteContext {
            in_conflict_modal: true,
            ..PaletteContext::default()
        });
        assert!(conflict
            .filtered_commands()
            .iter()
            .all(|c| c.id != "file.reopen_closed_tab"));
    }

    // traceability: untraced - post-v1 R935 HTML preview slice (#669, palette discoverability)
    // mutant: insert preview.html before an existing built-in, give it a keybinding, or drop read_document
    #[test]
    fn r935_preview_html_is_appended_last_without_keybinding_and_needs_read_document() {
        let mut palette = CommandPalette::new();
        let commands = palette.build_commands();
        // Later slices append after it, so the tail is not pinned: it follows the outline row.
        let at = commands
            .iter()
            .position(|c| c.id == "preview.html")
            .unwrap();
        let last = &commands[at];
        assert_eq!(last.title, "Preview: HTML snapshot");
        assert_eq!(last.keybinding, None);
        assert_eq!(last.required_capability.as_deref(), Some("read_document"));
        // Existing visible entries keep their order: everything before it is the old catalog.
        assert_eq!(commands[at - 1].id, "lsp.document_symbols");
        palette.open(PaletteContext::default());
        palette.set_query("Preview: HTML snapshot");
        assert_eq!(palette.filtered_commands().len(), 1);
        assert!(
            palette
                .execute_selected()
                .is_err_and(|e| e.contains("read_document")),
            "execution needs read_document"
        );
        let mut allowed = CommandPalette::new();
        allowed.open(PaletteContext {
            active_capabilities: vec!["read_document".to_string()],
            ..PaletteContext::default()
        });
        allowed.set_query("Preview: HTML snapshot");
        assert_eq!(allowed.execute_selected().as_deref(), Ok("preview.html"));
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-02 palette discoverability)
    // mutant: register export commands with a default keybinding or without read_document capability
    #[test]
    fn r935_palette_lists_export_pdf_and_docx_without_keybindings() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext {
            active_capabilities: vec!["read_document".to_string()],
            ..PaletteContext::default()
        });
        for (query, expected_id, expected_title) in [
            (
                "Export current document to PDF",
                "file.export_pdf",
                "Export current document to PDF",
            ),
            (
                "Export current document to DOCX",
                "file.export_docx",
                "Export current document to DOCX",
            ),
        ] {
            palette.set_query(query);
            let matches = palette.filtered_commands();
            assert_eq!(matches.len(), 1, "query {query:?} must match one command");
            assert_eq!(matches[0].id, expected_id);
            assert_eq!(matches[0].title, expected_title);
            assert_eq!(matches[0].category, super::CommandCategory::File);
            assert_eq!(matches[0].keybinding, None);
            assert!(matches[0].is_enabled);
            assert_eq!(
                matches[0].required_capability.as_deref(),
                Some("read_document")
            );
            assert_eq!(
                palette.execute_selected().as_deref(),
                Ok(expected_id),
                "read_document capability must authorize {expected_id}"
            );
        }

        let mut revoked = CommandPalette::new();
        revoked.open(PaletteContext::default());
        revoked.set_query("Export current document to PDF");
        assert!(
            revoked
                .execute_selected()
                .is_err_and(|e| e.contains("read_document")),
            "missing read_document capability must refuse execution"
        );
    }

    // mutant: M673-revoked-palette executes a disabled/revoked occurrence row.
    // traceability: untraced - R935-MCUR2-06 post-v1 occurrence command admission (#673), no manifest row (EX-673).
    #[test]
    fn occurrence_command_revalidates_raw_table_and_capability_context() {
        let mut palette = CommandPalette::new();
        palette.set_raw_source(true);
        let mut context = PaletteContext {
            active_capabilities: vec!["edit".into()],
            ..PaletteContext::default()
        };
        palette.open(context.clone());
        palette.set_query("Edit: Select Next Occurrence");
        assert_eq!(
            palette.execute_selected().unwrap(),
            "edit.select_next_occurrence"
        );
        palette.context.active_capabilities.clear();
        assert!(palette.execute_selected().is_err());
        palette.context = context.clone();
        palette.set_raw_source(false);
        assert!(palette.execute_selected().is_err());
        palette.set_raw_source(true);
        palette.context.in_table = true;
        assert!(palette.execute_selected().is_err());
        context.in_conflict_modal = true;
        palette.open(context);
        palette.set_query("Select Next Occurrence");
        assert!(palette.filtered_commands().is_empty());
    }

    // mutant: M660-misplace-catalog-row inserts edit.select_previous_occurrence among the first 18 rows or after preview.html.
    // mutant: M660-drop-table-or-raw-guard enables or executes edit.select_previous_occurrence in rendered or table context.
    // traceability: untraced - PV-SELPREV-07 post-v1 select previous occurrence palette placement and context guard (#660), no manifest row (EX-660).
    #[test]
    fn pv_selprev_07_palette_lists_select_previous_occurrence_after_git_blame_and_guards_context() {
        let mut palette = CommandPalette::new();
        let commands = palette.build_commands();
        assert!(commands.len() <= MAX_STANDARD_CATALOG_ROWS);
        let unique: std::collections::BTreeSet<_> =
            commands.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(unique.len(), commands.len());

        let positions: Vec<_> = commands
            .iter()
            .enumerate()
            .filter_map(|(i, c)| (c.id == "edit.select_previous_occurrence").then_some(i))
            .collect();
        assert_eq!(
            positions.len(),
            1,
            "edit.select_previous_occurrence must appear once"
        );
        let pos = positions[0];
        assert!(
            pos >= 18,
            "must not appear among the first 18 golden viewport rows: {pos}"
        );
        let first_18_ids: Vec<_> = commands.iter().take(18).map(|c| c.id.as_str()).collect();
        let want_18: Vec<_> = REQUIRED_ROWS.iter().take(18).map(|r| r.0).collect();
        assert_eq!(first_18_ids, want_18);
        assert_eq!(commands[pos - 1].id, "git.blame_line");
        assert_eq!(commands[pos + 1].id, "lsp.document_symbols");
        let outline_pos = commands
            .iter()
            .position(|command| command.id == "lsp.document_symbols")
            .unwrap();
        let preview_pos = commands
            .iter()
            .position(|command| command.id == "preview.html")
            .unwrap();
        let reopen_pos = commands
            .iter()
            .position(|command| command.id == "file.reopen_closed_tab")
            .unwrap();
        assert_eq!(outline_pos, pos + 1);
        assert_eq!(preview_pos, outline_pos + 1);
        assert_eq!(reopen_pos, preview_pos + 1);

        let row = &commands[pos];
        assert_eq!(row.id, "edit.select_previous_occurrence");
        assert_eq!(row.title, "Edit: Select Previous Occurrence");
        assert_eq!(row.category, CommandCategory::Edit);
        assert_eq!(row.keybinding, None);
        assert_eq!(row.required_capability.as_deref(), Some("edit"));
        assert!(!row.is_enabled);
        assert_eq!(
            row.disabled_reason.as_deref(),
            Some("Requires ordinary raw source selection")
        );

        palette.set_raw_source(true);
        let mut context = PaletteContext {
            active_capabilities: vec!["edit".into()],
            ..PaletteContext::default()
        };
        palette.open(context.clone());
        palette.set_query("Edit: Select Previous Occurrence");
        let matches = palette.filtered_commands();
        assert_eq!(matches.len(), 1);
        assert!(matches[0].is_enabled);
        assert_eq!(
            palette.execute_selected().as_deref(),
            Ok("edit.select_previous_occurrence")
        );

        palette.revoke_capability("edit");
        assert!(palette
            .execute_selected()
            .is_err_and(|e| e.contains("edit")));

        palette.context = context.clone();
        palette.set_raw_source(false);
        assert_eq!(
            palette.execute_selected().unwrap_err(),
            "Requires ordinary raw source selection"
        );
        palette.open(context.clone());
        palette.set_query("Edit: Select Previous Occurrence");
        assert!(!palette.filtered_commands()[0].is_enabled);
        assert_eq!(
            palette.execute_selected().unwrap_err(),
            "Requires ordinary raw source selection"
        );

        palette.set_raw_source(true);
        palette.context.in_table = true;
        palette.open(PaletteContext {
            in_table: true,
            active_capabilities: vec!["edit".into()],
            ..PaletteContext::default()
        });
        palette.set_query("Edit: Select Previous Occurrence");
        assert!(!palette.filtered_commands()[0].is_enabled);
        assert_eq!(
            palette.execute_selected().unwrap_err(),
            "Requires ordinary raw source selection"
        );

        context.in_conflict_modal = true;
        palette.open(context);
        palette.set_query("Select Previous Occurrence");
        assert!(palette.filtered_commands().is_empty());
    }
}

#[cfg(test)]
mod r935_git_blame_palette_tests {
    use super::{CommandCategory, CommandPalette, PaletteContext};

    // traceability: untraced - R935-GIT2-01 the ordinary palette lists Git: Blame Current Line without a keybinding or capability
    // mutant: bind a default key or require a capability for git.blame_line
    #[test]
    fn palette_lists_git_blame_current_line() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext::default());
        palette.set_query("Git: Blame Current Line");
        let matches = palette.filtered_commands();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, "git.blame_line");
        assert_eq!(matches[0].title, "Git: Blame Current Line");
        assert_eq!(matches[0].category, CommandCategory::Edit);
        assert_eq!(matches[0].keybinding, None);
        assert_eq!(matches[0].required_capability, None);
        assert!(matches[0].is_enabled);
        assert_eq!(palette.execute_selected().as_deref(), Ok("git.blame_line"));
    }
}

#[cfg(test)]
mod f027_resume_palette_tests {
    use super::{CommandCategory, CommandPalette, PaletteContext};

    // traceability: F-027 - explicit local IPC resume is discoverable in the command palette behind agent_control capability without widening existing agent/doctor/audit filters
    // mutant: omit agent.resume_writes from CommandPalette::build_commands or drop its agent_control capability revalidation
    #[test]
    fn f027_explicit_ipc_resume_palette_row_preserves_single_hit_filters_and_capability_guards() {
        let mut palette = CommandPalette::new();
        palette.open(PaletteContext {
            agent_permitted: true,
            active_capabilities: vec!["agent_control".into()],
            ..PaletteContext::default()
        });

        // Existing single-hit filters stay unambiguous.
        for (query, expected_id) in [
            ("agent", "agent.stop_all"),
            ("doctor", "help.doctor"),
            ("audit", "help.audit"),
        ] {
            palette.set_query(query);
            let matches = palette.filtered_commands();
            assert_eq!(
                matches.len(),
                1,
                "query {query:?} must remain single-hit, got {matches:?}"
            );
            assert_eq!(matches[0].id, expected_id);
        }

        palette.set_query("IPC: Resume stopped writes");
        let matches = palette.filtered_commands();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, "agent.resume_writes");
        assert_eq!(matches[0].title, "IPC: Resume stopped writes");
        assert_eq!(matches[0].category, CommandCategory::Help);
        assert_eq!(matches[0].keybinding, None);
        assert_eq!(
            matches[0].required_capability.as_deref(),
            Some("agent_control")
        );
        assert!(matches[0].is_enabled);
        assert_eq!(
            palette.execute_selected().as_deref(),
            Ok("agent.resume_writes")
        );

        // Capability revocation before execution refuses fail-closed (F-029-UNW-01).
        palette.revoke_capability("agent_control");
        assert_eq!(
            palette.execute_selected().unwrap_err(),
            "Capability 'agent_control' was revoked before execution"
        );

        // Disabled when agent_permitted is false.
        palette.open(PaletteContext {
            agent_permitted: false,
            active_capabilities: vec!["agent_control".into()],
            ..PaletteContext::default()
        });
        palette.set_query("IPC: Resume stopped writes");
        assert_eq!(palette.filtered_commands().len(), 1);
        assert!(!palette.filtered_commands()[0].is_enabled);
        assert_eq!(
            palette.execute_selected().unwrap_err(),
            "Autonomous agent control not permitted"
        );

        // Absent in conflict modal.
        palette.open(PaletteContext {
            in_conflict_modal: true,
            agent_permitted: true,
            active_capabilities: vec!["agent_control".into()],
            ..PaletteContext::default()
        });
        palette.set_query("IPC: Resume stopped writes");
        assert!(palette.filtered_commands().is_empty());
    }
}
