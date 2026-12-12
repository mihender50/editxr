//! Status Bar and Notifications (F-028).
//!
//! Enforces:
//! - F-028-UBI-01: Canonical source, revision, capability, and single-writer invariants preserved.
//! - F-028-UBI-02: Consistent user-visible state with current buffer revision and workspace.
//! - F-028-EVT-01: Update compact status segment on state changes.
//! - F-028-EVT-02: Notification enqueue and coalescing by severity and key.
//! - F-028-STA-01: Degradation / segment hiding on narrow terminals.
//! - F-028-UNW-01: Coalescing repetitive agent progress to prevent spam.

use std::collections::HashMap;

use crate::markdown_projection::{display_clusters, text_columns};
use std::time::{Duration, Instant};

/// Notification severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotificationSeverity {
    /// Informational notice (ephemeral, expires quickly).
    Info,
    /// Agent progress update (coalesced, non-spamming).
    Progress,
    /// Warning notice (persists longer).
    Warning,
    /// Error notice (sticky, persists until acknowledged or replaced).
    Error,
}

/// A notification message for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// Distinct key for coalescing related notifications (e.g. "agent:task-1").
    pub key: String,
    /// Severity level.
    pub severity: NotificationSeverity,
    /// Notification message text.
    pub message: String,
    /// Progress percentage if applicable (0..=100).
    pub progress: Option<u8>,
    /// Whether this notification is sticky (requires explicit dismiss or replaces).
    pub sticky: bool,
    /// When notification was created.
    pub timestamp: Instant,
    /// Time-to-live before automatic expiration (None for sticky).
    pub ttl: Option<Duration>,
}

impl Notification {
    /// Creates a new info notification with a default 3s TTL.
    #[must_use]
    pub fn info(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            severity: NotificationSeverity::Info,
            message: message.into(),
            progress: None,
            sticky: false,
            timestamp: Instant::now(),
            ttl: Some(Duration::from_secs(3)),
        }
    }

    /// Creates an agent progress notification that will coalesce.
    #[must_use]
    pub fn progress(key: impl Into<String>, message: impl Into<String>, percent: u8) -> Self {
        Self {
            key: key.into(),
            severity: NotificationSeverity::Progress,
            message: message.into(),
            progress: Some(percent),
            sticky: false,
            timestamp: Instant::now(),
            ttl: Some(Duration::from_secs(5)),
        }
    }

    /// Creates an error notification that persists stickily (F-028 scenario: Error persists).
    #[must_use]
    pub fn error(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            severity: NotificationSeverity::Error,
            message: message.into(),
            progress: None,
            sticky: true,
            timestamp: Instant::now(),
            ttl: None,
        }
    }
}

/// Health / connection status of MCP or agent integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IntegrationHealth {
    /// Fully connected and operational.
    #[default]
    Healthy,
    /// Degraded connectivity or high latency.
    Degraded,
    /// Offline or failed.
    Offline,
}

/// Model of status bar contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarModel {
    /// File path or document name.
    pub file_name: String,
    /// Whether document has unsaved edits (`is_dirty`).
    pub is_dirty: bool,
    /// Cursor position (line, column).
    pub cursor: (usize, usize),
    /// Active revision number.
    pub revision: u64,
    /// Git branch or worktree status (e.g. "main [clean]").
    pub git_status: Option<String>,
    /// MCP integration health.
    pub mcp_health: IntegrationHealth,
    /// Active notification (if any).
    pub active_notification: Option<Notification>,
}

fn truncate_to_char_budget(s: &str, max_cols: usize) -> String {
    // Budgets are screen columns (#279): a wide cluster costs two, and only whole
    // clusters are kept, so the result never exceeds `max_cols`.
    if max_cols == 0 {
        return String::new();
    }
    if text_columns(s) <= max_cols {
        return s.to_string();
    }
    let clusters: Vec<(&str, usize)> = display_clusters(s)
        .map(|(_, cluster, cols)| (cluster, usize::from(cols)))
        .collect();
    if max_cols == 1 {
        return "…".to_owned();
    }
    if max_cols < 3 {
        let mut tail: Vec<&str> = Vec::new();
        let mut used = 0;
        for (cluster, cols) in clusters.iter().rev() {
            if used + cols > max_cols {
                break;
            }
            used += cols;
            tail.push(cluster);
        }
        tail.reverse();
        return tail.concat();
    }
    let mut tail: Vec<&str> = Vec::new();
    let mut used = 0;
    for (cluster, cols) in clusters.iter().rev() {
        if used + cols > max_cols - 1 {
            break;
        }
        used += cols;
        tail.push(cluster);
    }
    tail.reverse();
    format!("…{}", tail.concat())
}

fn truncate_end_to_budget(s: &str, max_cols: usize) -> String {
    // #309: keep the leading clusters within `max_cols` screen columns and mark
    // the cut with a trailing ellipsis.
    if text_columns(s) <= max_cols {
        return s.to_string();
    }
    if max_cols == 0 {
        return String::new();
    }
    if max_cols <= 1 {
        return String::new();
    }
    if max_cols < 3 {
        let mut head = String::new();
        let mut used = 0;
        for (_, cluster, cols) in display_clusters(s) {
            let cols = usize::from(cols);
            if used + cols > max_cols {
                break;
            }
            used += cols;
            head.push_str(cluster);
        }
        return head;
    }
    let mut head = String::new();
    let mut used = 0;
    for (_, cluster, cols) in display_clusters(s) {
        let cols = usize::from(cols);
        if used + cols > max_cols - 1 {
            break;
        }
        used += cols;
        head.push_str(cluster);
    }
    head.push('…');
    head
}

fn basename_with_dirty_marker(doc_segment: &str) -> String {
    let dirty = doc_segment.ends_with(" [+]");
    let path = doc_segment.trim_end_matches(" [+]");
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if dirty {
        format!("{base} [+]")
    } else {
        base.to_string()
    }
}

/// Compact row (`doc | notice`) when Git/MCP/revision are dropped: the notice must
/// stay visible (#289 / #368), and the document segment keeps its basename (#355 / AC-3).
fn fit_compact_doc_notice(doc_segment: &str, notice: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    let sep = " | ";
    let sep_cols = text_columns(sep);
    let doc_base = basename_with_dirty_marker(doc_segment);
    let notice_w = text_columns(notice);
    let doc_cols = text_columns(&doc_base);
    let mut notice_budget = budget.saturating_sub(sep_cols + doc_cols);
    if notice_budget == 0 && notice_w > 0 {
        let reserve_notice = notice_w.min(budget.saturating_sub(sep_cols));
        notice_budget = reserve_notice;
        if notice_budget > 0 && notice_budget < 2 && notice_w > notice_budget {
            notice_budget = 0;
        }
        let doc_allow = budget.saturating_sub(sep_cols + notice_budget);
        let doc = truncate_to_char_budget(&doc_base, doc_allow);
        let notice_fit = if notice_budget == 0 {
            String::new()
        } else if notice_w <= notice_budget {
            notice.to_string()
        } else {
            truncate_end_to_budget(notice, notice_budget)
        };
        if notice_fit.is_empty() {
            return truncate_to_char_budget(&doc_base, budget);
        }
        return truncate_to_char_budget(&format!("{doc}{sep}{notice_fit}"), budget);
    }
    let notice_fit = if notice_w <= notice_budget {
        notice.to_string()
    } else {
        truncate_end_to_budget(notice, notice_budget)
    };
    format!("{doc_base}{sep}{notice_fit}")
}

/// Mode prompts and their outcome lines (#438 AC-3): never use the long-path Info
/// compact row; selection refusals stay on the Error / Info+long-path policy.
fn is_mode_prompt_notification(notification: &Notification) -> bool {
    // Error lines on the status channel are refusals/outcomes, not interactive prompts (#438).
    if notification.severity == NotificationSeverity::Error {
        return false;
    }
    let message = notification.message.as_str();
    if notification.key == "status"
        && (message.starts_with("Command Palette") || message.starts_with("Visual Consent"))
    {
        return true;
    }
    message.starts_with("Save As")
        || message.starts_with("Quit cancelled")
        || message.starts_with("Intent prompt:")
        || message.starts_with("Find ")
        || message.starts_with("Search:")
}

/// Fits the full-width left segments into `budget` columns (#309). The document
/// segment comes first and is the floor: it stays whole when it fits, else keeps
/// its basename tail; the lower-priority segments after it are cut from the end.
fn fit_left_segments(parts: &[String], budget: usize) -> String {
    let joined = parts.join(" | ");
    if text_columns(&joined) <= budget {
        return joined;
    }
    let Some((doc, rest)) = parts.split_first() else {
        return joined;
    };
    let doc = truncate_to_char_budget(doc, budget);
    if rest.is_empty() || text_columns(&doc) + 3 >= budget {
        return doc;
    }
    truncate_end_to_budget(&format!("{doc} | {}", rest.join(" | ")), budget)
}

/// Full-width left segments for a mode prompt the row would cut: every segment after the
/// document stays whole and the document keeps its basename tail in what is left (#253 F2b).
fn fit_prompt_over_long_path(parts: &[String], budget: usize) -> String {
    let Some((doc, rest)) = parts.split_first() else {
        return String::new();
    };
    let rest_cols = text_columns(&rest.join(" | ")) + 3;
    // The basename tail and dirty marker are the document's floor (#355); below it the old cut stands.
    let floor = text_columns(doc.rsplit('/').next().unwrap_or(doc)) + 1;
    if rest.is_empty() || budget < rest_cols + floor {
        return fit_left_segments(parts, budget);
    }
    let doc = truncate_to_char_budget(doc, budget - rest_cols);
    format!("{doc} | {}", rest.join(" | "))
}

/// Left segment for the compact status row (#289 errors, #368 long-path Info/Progress).
fn fit_compact_status_left(
    long_path_info_compact: bool,
    doc_segment: &str,
    notice_segment: Option<&String>,
    budget: usize,
    width: u16,
    right: &str,
) -> String {
    if long_path_info_compact {
        if let Some(notice) = notice_segment {
            fit_compact_doc_notice(doc_segment, notice, budget)
        } else {
            truncate_to_char_budget(doc_segment, budget)
        }
    } else if let Some(notice) = notice_segment {
        let mut doc = doc_segment.to_owned();
        let mut left = format!("{doc} | {notice}");
        let need = text_columns(&left) + 1 + text_columns(right);
        if need > width as usize {
            let notice_budget =
                (width as usize).saturating_sub(text_columns(notice) + text_columns(right) + 4);
            if notice_budget > 0 && text_columns(&doc) > notice_budget {
                doc = truncate_to_char_budget(doc_segment, notice_budget);
                left = format!("{doc} | {notice}");
            }
        }
        truncate_to_char_budget(&left, budget)
    } else {
        truncate_to_char_budget(doc_segment, budget)
    }
}

impl StatusBarModel {
    /// Formats the status bar for a given terminal width (F-028-STA-01).
    ///
    /// When terminal width is small, low-priority segments (Git, MCP) are omitted
    /// to preserve essential document and dirty state without truncation.
    #[must_use]
    pub fn render_line(&self, width: u16) -> String {
        let dirty_marker = if self.is_dirty { " [+]" } else { "" };
        let doc_segment = format!("{}{dirty_marker}", self.file_name);
        let cursor_segment = format!("Ln {}, Col {}", self.cursor.0, self.cursor.1);
        let rev_segment = format!("r{}", self.revision);

        let notice_segment = self.active_notification.as_ref().map(|n| {
            if let Some(pct) = n.progress {
                format!("[{}: {pct}%]", n.message)
            } else {
                format!("[{}]", n.message)
            }
        });

        // Full-width left segments: document, revision, Git, MCP, then the notice.
        let mut left_parts = vec![doc_segment.clone(), rev_segment.clone()];
        if let Some(git) = &self.git_status {
            left_parts.push(format!("git:{git}"));
        }
        if self.mcp_health != IntegrationHealth::Healthy {
            let health_str = match self.mcp_health {
                IntegrationHealth::Degraded => "MCP:degraded",
                IntegrationHealth::Offline => "MCP:offline",
                IntegrationHealth::Healthy => "",
            };
            left_parts.push(health_str.to_string());
        }
        if let Some(notice) = &notice_segment {
            left_parts.push(notice.clone());
        }

        // Compact row when the full-width layout would drop an active notice (#289 / #368).
        // Mode prompts (palette, consent) stay full-width per #368 bounds (438-decision.md).
        let row_overflow = self.active_notification.is_some()
            && text_columns(&left_parts.join(" | ")) + 1 + text_columns(&cursor_segment)
                > width as usize;
        let compact_notice_row = row_overflow
            && self.active_notification.as_ref().is_some_and(|n| {
                if is_mode_prompt_notification(n) {
                    return false;
                }
                match n.severity {
                    NotificationSeverity::Error => true,
                    NotificationSeverity::Info | NotificationSeverity::Progress => {
                        text_columns(&self.file_name) >= 60
                    }
                    NotificationSeverity::Warning => false,
                }
            });
        // A mode prompt the full-width row would cut (long path) is the thing the user is typing
        // into: shorten the path to its tail and keep the prompt (editxr #253 F2b).
        // Only live typing prompts: outcome lines such as "Save As cancelled" keep the old cut.
        let mode_prompt_overflow = row_overflow
            && self.active_notification.as_ref().is_some_and(|n| {
                is_mode_prompt_notification(n)
                    && (n.message.starts_with("Intent prompt:") || n.message.starts_with("Search:"))
            });
        let long_path_info_compact = compact_notice_row
            && width >= 80
            && self.active_notification.as_ref().is_some_and(|n| {
                matches!(
                    n.severity,
                    NotificationSeverity::Info | NotificationSeverity::Progress
                ) && text_columns(&self.file_name) >= 60
            });

        if width < 45 {
            // Narrow terminal: Keep document + dirty marker, compact cursor if space
            if let Some(notice) = notice_segment {
                let compact = format!("{doc_segment} {notice}");
                if text_columns(&compact) <= width as usize {
                    return compact;
                }
            }
            // editxr #355: the basename tail and dirty marker stay when the path overflows.
            truncate_to_char_budget(&doc_segment, width as usize)
        } else if width < 80 || compact_notice_row {
            let right = cursor_segment;
            let budget = (width as usize).saturating_sub(text_columns(&right) + 1);
            let left = fit_compact_status_left(
                long_path_info_compact,
                &doc_segment,
                notice_segment.as_ref(),
                budget,
                width,
                &right,
            );
            let spacing =
                (width as usize).saturating_sub(text_columns(&left) + text_columns(&right));
            format!("{left}{}{right}", " ".repeat(spacing.max(1)))
        } else {
            // Full width terminal: Include Git and MCP status.
            let right = cursor_segment;
            let budget = (width as usize).saturating_sub(text_columns(&right) + 1);
            let left = if mode_prompt_overflow {
                fit_prompt_over_long_path(&left_parts, budget)
            } else {
                fit_left_segments(&left_parts, budget)
            };
            let spacing =
                (width as usize).saturating_sub(text_columns(&left) + text_columns(&right));
            format!("{left}{}{right}", " ".repeat(spacing.max(1)))
        }
    }
}

/// Notification queue and coalescer.
#[derive(Debug, Default)]
pub struct NotificationManager {
    /// Active notifications by key.
    notifications: HashMap<String, Notification>,
    /// Order of active notification keys (latest at the end).
    key_order: Vec<String>,
}

impl NotificationManager {
    /// Creates a new notification manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues or coalesces a notification by key (F-028-EVT-02, F-028-UNW-01).
    pub fn push(&mut self, notification: Notification) {
        let key = notification.key.clone();
        if !self.notifications.contains_key(&key) {
            self.key_order.push(key.clone());
        }
        self.notifications.insert(key, notification);
    }

    /// Returns the currently active (highest priority / most recent) notification.
    #[must_use]
    pub fn current(&self) -> Option<&Notification> {
        // Errors take priority, then latest notification
        if let Some(err) = self
            .notifications
            .values()
            .find(|n| n.severity == NotificationSeverity::Error)
        {
            return Some(err);
        }
        self.key_order
            .last()
            .and_then(|k| self.notifications.get(k))
    }

    /// Dismisses a notification by key.
    pub fn dismiss(&mut self, key: &str) -> bool {
        self.key_order.retain(|k| k != key);
        self.notifications.remove(key).is_some()
    }

    /// Number of active notifications.
    #[must_use]
    pub fn len(&self) -> usize {
        self.notifications.len()
    }

    /// Whether notification manager has no active notifications.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.notifications.is_empty()
    }
}

#[cfg(test)]
mod round9_status_row_tests {
    use super::{text_columns, IntegrationHealth, StatusBarModel};

    fn model(file_name: &str, git_status: Option<&str>) -> StatusBarModel {
        StatusBarModel {
            file_name: file_name.to_string(),
            is_dirty: true,
            cursor: (12, 34),
            revision: 7,
            git_status: git_status.map(str::to_string),
            mcp_health: IntegrationHealth::Healthy,
            active_notification: None,
        }
    }

    // traceability: F-028-STA-01 - a long left segment yields before the cursor segment
    #[test]
    fn status_row_keeps_cursor_segment_when_left_segment_overflows() {
        let ascii = format!("/{}/alpha.md", "a".repeat(90));
        let wide = format!("/{}/alpha.md", "報告".repeat(30));
        let temp =
            "/private/var/folders/zz/000000000000000000000000000000/T/tmp_synthetic_01/EN2.md";
        for (name, width, git) in [
            (ascii.as_str(), 60, None),
            (ascii.as_str(), 80, Some("main [clean]")),
            (ascii.as_str(), 100, Some("main [clean]")),
            (wide.as_str(), 60, None),
            (wide.as_str(), 100, Some("main [clean]")),
            (temp, 80, None),
        ] {
            let line = model(name, git).render_line(width);
            assert!(line.ends_with("Ln 12, Col 34"), "{width}: {line:?}");
            assert!(
                text_columns(&line) <= usize::from(width),
                "{width}: {line:?}"
            );
            // The file name and dirty marker always stay; directories yield first.
            let base = name.rsplit('/').next().unwrap();
            assert!(line.contains(&format!("{base} [+]")), "{width}: {line:?}");
        }
        let short = model("notes.md", Some("main")).render_line(100);
        assert!(
            short.starts_with("notes.md [+] | r7 | git:main"),
            "{short:?}"
        );
        assert!(short.ends_with("Ln 12, Col 34"), "{short:?}");
        assert_eq!(text_columns(&short), 100, "{short:?}");
    }
}

#[cfg(test)]
mod round9_narrow_status_tests {
    use super::{
        text_columns, truncate_to_char_budget, IntegrationHealth, Notification, StatusBarModel,
    };

    fn model(file_name: &str, notice: Option<Notification>) -> StatusBarModel {
        StatusBarModel {
            file_name: file_name.to_string(),
            is_dirty: true,
            cursor: (3, 4),
            revision: 2,
            git_status: Some("main".to_string()),
            mcp_health: IntegrationHealth::Degraded,
            active_notification: notice,
        }
    }

    // traceability: F-028-STA-01 - a narrow row keeps the file name and dirty marker
    #[test]
    fn narrow_status_row_keeps_the_file_name_and_dirty_marker() {
        let segment = "a".repeat(61);
        let ascii = format!("/{segment}/{segment}/alpha.md");
        let wide = format!("/{}/alpha.md", "報告".repeat(20));
        let refusal = || {
            Some(Notification::error(
                "save",
                "Cannot save: document is read-only",
            ))
        };
        for (name, width, notice) in [
            (ascii.as_str(), 20, None),
            (ascii.as_str(), 30, None),
            (ascii.as_str(), 44, refusal()),
            (wide.as_str(), 30, None),
            (wide.as_str(), 44, refusal()),
        ] {
            let line = model(name, notice).render_line(width);
            assert!(
                text_columns(&line) <= usize::from(width),
                "{width}: {line:?}"
            );
            assert!(line.ends_with("alpha.md [+]"), "{width}: {line:?}");
            assert!(line.starts_with('…'), "{width}: {line:?}");
        }
        assert_eq!(model("app.rs", None).render_line(30), "app.rs [+]");
        let fits =
            model("app.rs", Some(Notification::error("save", "Cannot save"))).render_line(44);
        assert_eq!(fits, "app.rs [+] [Cannot save]");

        // R1222: a one-column status indicates that text was truncated;
        // zero and two columns, fitting text and whole clusters stay intact.
        let dirty = model("app.rs", None);
        assert_eq!(dirty.render_line(0), "");
        assert_eq!(dirty.render_line(1), "…");
        assert_eq!(dirty.render_line(2), "+]");
        let mut clean = model("a", None);
        clean.is_dirty = false;
        assert_eq!(clean.render_line(1), "a");
        for text in ["ab", "界", "a\u{301}b"] {
            let actual = truncate_to_char_budget(text, 1);
            assert_eq!(actual, "…", "{text:?}");
            assert_eq!(text_columns(&actual), 1);
        }
        assert_eq!(truncate_to_char_budget("a\u{301}", 1), "a\u{301}");
        assert_eq!(truncate_to_char_budget("界x", 2), "x");
    }
}

#[cfg(test)]
mod round9_refusal_notice_tests {
    use super::{text_columns, IntegrationHealth, Notification, StatusBarModel};

    fn refused(file_name: &str, git_status: Option<&str>) -> StatusBarModel {
        StatusBarModel {
            file_name: file_name.to_string(),
            is_dirty: true,
            cursor: (1, 1),
            revision: 1,
            git_status: git_status.map(str::to_string),
            mcp_health: IntegrationHealth::Healthy,
            active_notification: Some(Notification::error(
                "save",
                "Cannot save: document is read-only",
            )),
        }
    }

    // traceability: F-028-STA-01 - an actionable refusal outranks directory-prefix text
    #[test]
    fn refused_save_notice_stays_visible_over_a_long_path_at_any_width() {
        let segment = "a".repeat(61);
        let long_path = format!("/{segment}/{segment}/{segment}/alpha.md");
        let mid_path = format!("/{}/alpha.md", "b".repeat(60));
        let branch = Some("feature/a-rather-long-branch-name [dirty]");
        for (name, width, git) in [
            (long_path.as_str(), 80, None),
            (long_path.as_str(), 81, None),
            (long_path.as_str(), 120, branch),
            (long_path.as_str(), 240, None),
            (mid_path.as_str(), 120, branch),
        ] {
            let line = refused(name, git).render_line(width);
            assert!(
                line.contains("[Cannot save: document is read-only]"),
                "{width}: {line:?}"
            );
            assert!(line.contains("alpha.md"), "{width}: {line:?}");
            assert!(line.ends_with("Ln 1, Col 1"), "{width}: {line:?}");
            assert!(
                text_columns(&line) <= usize::from(width),
                "{width}: {line:?}"
            );
        }
        let fits = refused("notes.md", Some("main")).render_line(120);
        assert!(
            fits.starts_with("notes.md [+] | r1 | git:main | [Cannot save: document is read-only]"),
            "{fits:?}"
        );
        assert_eq!(text_columns(&fits), 120, "{fits:?}");
    }
}

#[cfg(test)]
mod long_path_mode_prompt_tests {
    use super::{text_columns, IntegrationHealth, Notification, StatusBarModel};

    // traceability: untraced - #253 F2b a mode prompt outranks directory-prefix text on a long path (F-028-STA-01 context)
    // mutant: let the full-width row cut the prompt when the path is long.
    #[test]
    fn intent_prompt_stays_visible_over_a_long_path_at_80_columns() {
        let path = format!("/{}/{}/doc.md", "a".repeat(30), "b".repeat(30));
        let model = |note: &str| StatusBarModel {
            file_name: path.clone(),
            is_dirty: false,
            cursor: (1, 1),
            revision: 0,
            git_status: None,
            mcp_health: IntegrationHealth::Healthy,
            active_notification: Some(Notification::info("status", note)),
        };
        for note in ["Intent prompt: a+b█", "Search: a b"] {
            let line = model(note).render_line(80);
            assert!(line.contains(note), "{note}: {line:?}");
            assert!(line.contains("doc.md"), "{note}: {line:?}");
            assert!(line.ends_with("Ln 1, Col 1"), "{note}: {line:?}");
            assert!(text_columns(&line) <= 80, "{note}: {line:?}");
        }
    }
}

#[cfg(test)]
mod compact_row_tight_budget_regression {
    use super::{
        text_columns, IntegrationHealth, Notification, NotificationSeverity, StatusBarModel,
    };
    use std::time::{Duration, Instant};

    // traceability: F-028-STA-02 - compact doc|notice row stays within width when doc_allow < 2 (#454)
    #[test]
    fn compact_doc_notice_row_respects_budget_when_doc_allow_is_below_two() {
        let segment = "a".repeat(61);
        let long_path = format!("/{segment}/{segment}/alpha.md");
        let notice = Notification {
            key: "selection".into(),
            severity: NotificationSeverity::Info,
            message: "Nothing selected to cut".into(),
            progress: None,
            sticky: false,
            timestamp: Instant::now(),
            ttl: Some(Duration::from_secs(3)),
        };
        let model = StatusBarModel {
            file_name: long_path,
            is_dirty: true,
            cursor: (9, 8),
            revision: 1,
            git_status: Some("main".to_string()),
            mcp_health: IntegrationHealth::Healthy,
            active_notification: Some(notice),
        };
        for width in 80..=92u16 {
            let line = model.render_line(width);
            assert!(
                text_columns(&line) <= width as usize,
                "width={width}: {line:?}"
            );
        }
    }
}

#[cfg(test)]
mod status_bar_exhaustive_invariants {
    use super::{
        display_clusters, is_mode_prompt_notification, text_columns, IntegrationHealth,
        Notification, NotificationSeverity, StatusBarModel,
    };
    use std::time::{Duration, Instant};

    fn path_for_target_cols(target: usize, wide: bool) -> String {
        if wide {
            let seg = "報告";
            let mut p = String::new();
            while text_columns(&p) < target.saturating_sub(8) {
                p.push_str(seg);
                p.push('/');
            }
            p.push_str("doc.md");
            return p;
        }
        if target <= 1 {
            return "x".to_string();
        }
        if target <= 12 {
            return format!("{}/n.md", "a".repeat(target.saturating_sub(4).max(1)));
        }
        let base = "alpha.md";
        if text_columns(base) >= target {
            return base.to_string();
        }
        let pad = target.saturating_sub(text_columns(base) + 1);
        format!("/{}/{}", "d".repeat(pad.max(1)), base)
    }

    fn notice_for(kind: &str, severity: NotificationSeverity) -> Notification {
        let (key, message) = match kind {
            "info_notice" => ("selection", "Nothing selected to cut"),
            "palette" => (
                "status",
                "Command Palette (type to filter, Enter to run, Esc to close)",
            ),
            "consent" => (
                "status",
                "Visual Consent Preview: table_convert (confidence: 0.95). [Y] to commit, [N/Esc] to reject.",
            ),
            "save_as" => ("status", "Save As cancelled"),
            "quit_confirm" => ("status", "Quit cancelled; editing resumed"),
            "search" => ("status", "Search: needle"),
            "error_readonly" => ("save", "Cannot save: document is read-only"),
            "error_save_as" => ("status", "Save As failed: path not writable"),
            _ => unreachable!(),
        };
        let sticky = severity == NotificationSeverity::Error;
        Notification {
            key: key.into(),
            severity,
            message: message.into(),
            progress: None,
            sticky,
            timestamp: Instant::now(),
            ttl: if sticky {
                None
            } else {
                Some(Duration::from_secs(3))
            },
        }
    }

    fn ellipsis_invariant_holds(line: &str) -> bool {
        if !line.contains('…') {
            return true;
        }
        let visible: usize = display_clusters(line)
            .map(|(_, cluster, cols)| {
                if cluster == "…" {
                    0
                } else {
                    usize::from(cols)
                }
            })
            .sum();
        visible >= 2
    }

    fn basename_of(path: &str) -> &str {
        path.rsplit(['/', '\\']).next().unwrap_or(path)
    }

    // traceability: F-028-STA-01 - status row invariants across widths, notices, severities, and path shapes (#438).
    #[test]
    #[allow(clippy::too_many_lines)]
    fn status_bar_render_invariants_exhaustive_table() {
        let kinds = [
            "info_notice",
            "palette",
            "consent",
            "save_as",
            "quit_confirm",
            "search",
            "error_readonly",
            "error_save_as",
        ];
        let severities = [
            NotificationSeverity::Info,
            NotificationSeverity::Warning,
            NotificationSeverity::Error,
        ];
        let path_specs: [(usize, bool); 5] = [
            (1, false),
            (12, false),
            (60, false),
            (200, false),
            (60, true),
        ];

        for width in 1..=200u16 {
            for kind in kinds {
                for severity in severities {
                    for (target_cols, wide) in path_specs {
                        let path = path_for_target_cols(target_cols, wide);
                        let mut notice = notice_for(kind, severity);
                        if kind.starts_with("error_") && severity != NotificationSeverity::Error {
                            notice.message = format!("{} (warn)", notice.message);
                        } else if !kind.starts_with("error_")
                            && severity == NotificationSeverity::Error
                        {
                            notice.message = format!("{} failed", notice.message);
                        }
                        let model = StatusBarModel {
                            file_name: path.clone(),
                            is_dirty: true,
                            cursor: (9, 8),
                            revision: 3,
                            git_status: Some("main [clean]".to_string()),
                            mcp_health: IntegrationHealth::Healthy,
                            active_notification: Some(notice.clone()),
                        };
                        let line = model.render_line(width);
                        assert!(
                            text_columns(&line) <= width as usize,
                            "width={width} kind={kind} sev={severity:?} path~{target_cols} wide={wide}: {line:?}"
                        );
                        assert!(
                            (width == 1 && line == "…") || ellipsis_invariant_holds(&line),
                            "width={width} kind={kind}: {line:?}"
                        );

                        let base = basename_of(&path);
                        let base_marked = format!("{base} [+]");
                        let notice_cols = text_columns(&format!("[{}]", notice.message));
                        let cursor_part = text_columns(" Ln 9, Col 8");
                        let room_for_basename =
                            text_columns(&base_marked) + cursor_part + notice_cols + 6;
                        if width as usize >= room_for_basename
                            && text_columns(&base_marked) + cursor_part + 2 <= width as usize
                        {
                            assert!(
                                line.contains(base),
                                "width={width} kind={kind}: basename {base:?} missing in {line:?}"
                            );
                        }

                        if width >= 80
                            && text_columns(&path) >= 60
                            && kind == "info_notice"
                            && severity == NotificationSeverity::Info
                        {
                            assert!(
                                line.contains("Nothing selected to cut"),
                                "width={width}: info notice lost: {line:?}"
                            );
                        }

                        if width >= 120
                            && text_columns(&path) <= 40
                            && is_mode_prompt_notification(&notice)
                        {
                            assert!(
                                line.contains(&path) || line.contains(base),
                                "prompt should keep document segment when row fits: {line:?}"
                            );
                            assert!(
                                line.contains("git:main"),
                                "prompt should keep git when row fits: {line:?}"
                            );
                        }

                        if kind == "error_save_as"
                            && severity == NotificationSeverity::Error
                            && width >= 80
                        {
                            assert!(
                                !is_mode_prompt_notification(&notice),
                                "Save As failure must not be treated as mode prompt"
                            );
                        }

                        if (kind == "palette" || kind == "consent")
                            && severity == NotificationSeverity::Error
                        {
                            assert!(
                                !is_mode_prompt_notification(&notice),
                                "Command Palette / Visual Consent errors are not mode prompts"
                            );
                        }
                    }
                }
            }
        }
    }
}
