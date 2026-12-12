//! Per-request image consent (ADR-039, #471).
//!
//! The Generate command owns this dialog through `image_generation`. It does
//! no IO and holds no key; the editor flushes buffered input before arming it.
//!
//! # The rule
//!
//! Nothing leaves the machine unless the user said so for exactly the terms on
//! screen. So:
//!
//! * the dialog opens with **Deny** focused and **not** live for input
//!   ([`ImageConsentDialog::open`]); keys only count after
//!   [`ImageConsentDialog::accept_input`]. The editor discards input already
//!   queued using `flush_input_before_read`, then calls `accept_input`.
//!   A buffered Tab+Enter typed before
//!   the dialog drew must not move focus or grant;
//! * the only way to [`ConsentOutcome::Granted`] is `enter` while **Allow**
//!   has been focused on purpose with tab or an arrow after input was
//!   accepted. There is no one-key grant: a `y` typed ahead must not consent;
//! * every other key (including unknown ones, `enter` on the default focus,
//!   `esc` and `n`) either keeps the dialog open without granting, or denies;
//! * a grant carries the [`ConsentToken`] of the notice that was shown, so the
//!   editor checks the current notice before the worker binds a fresh request permit.

use editxr_imagegen::{sanitize_display, ConsentNotice, ConsentToken};

use editxr_core::markdown_projection::{display_clusters, prefix_within_columns};

use super::overlay_text::truncate_with_ellipsis;

/// Most rows of the prompt the dialog draws. The prompt is wrapped over these;
/// what does not fit is counted in a "more characters not shown" row.
const PROMPT_MAX_ROWS: usize = 6;

/// Limit service-host rows so long values cannot grow the dialog without bound.
/// Any omitted host suffix is disclosed with the identifying tail still shown.
const SERVICE_HOST_MAX_ROWS: usize = 4;

/// Indent of the prompt rows.
const PROMPT_INDENT: &str = "  ";

/// The label of the cost row and the indent of its continuation rows, so the
/// cost, its options and the directory the file lands in wrap under the label.
const COST_LABEL: &str = "Cost:    ";
const COST_INDENT: &str = "         ";

/// Most rows the cost line wraps over (GEA1-04: wrapped, not cut). The most
/// characters of it that are kept stay at 300 as before. What is beyond either
/// is disclosed by the "full terms apply" row.
const COST_MAX_ROWS: usize = 12;
/// Narrowest room, beside the label, at which the cost line is wrapped.
const COST_MIN_WRAP_COLUMNS: usize = 8;
const COST_MAX_CHARS: usize = 300;

/// Splits `text` into rows of at most `width` screen columns (by grapheme
/// cluster, so a wide character is never cut), at most `max_rows` of them.
/// Returns the rows and how many grapheme clusters of `text` they did not take.
/// A cluster wider than `width` is skipped (it would be cut by downstream
/// truncation) and counted as unshown; we then continue with the rest.
fn wrap_columns(text: &str, width: usize, max_rows: usize) -> (Vec<String>, usize) {
    let mut rows = Vec::new();
    let mut rest = text;
    // Total grapheme clusters in input
    let total_clusters = display_clusters(text).count();
    let mut shown_clusters = 0usize;
    while !rest.is_empty() && rows.len() < max_rows {
        let take = prefix_within_columns(rest, width);
        if take.is_empty() {
            // First cluster is wider than width. Skip the entire grapheme cluster
            // and continue - it would be cut by truncate_with_ellipsis and not counted.
            let (_, cluster, _) = display_clusters(rest).next().expect("non-empty rest");
            let cluster_byte_len = cluster.len();
            rest = &rest[cluster_byte_len..];
            continue;
        }
        rows.push(take.to_owned());
        shown_clusters += display_clusters(take).count();
        rest = &rest[take.len()..];
    }
    // Unshown = total - shown
    let unshown = total_clusters.saturating_sub(shown_clusters);
    (rows, unshown)
}

/// The longest grapheme-safe suffix that fits within `max_columns`.
fn suffix_within_columns(text: &str, max_columns: usize) -> String {
    let clusters: Vec<_> = display_clusters(text).collect();
    let mut start = text.len();
    let mut used = 0usize;
    for (offset, _, width) in clusters.into_iter().rev() {
        let width = usize::from(width);
        if used + width > max_columns {
            break;
        }
        start = offset;
        used += width;
    }
    text[start..].to_owned()
}

/// A short, explicit disclosure for service-host suffixes hidden by a narrow
/// dialog. Keep the wording within the available width where possible.
fn service_host_hidden_notice(max_columns: usize) -> String {
    if max_columns >= 18 {
        "  … host shortened".to_owned()
    } else if max_columns >= 16 {
        "… host shortened".to_owned()
    } else if max_columns >= 10 {
        "… host cut".to_owned()
    } else if max_columns >= 8 {
        "host cut".to_owned()
    } else {
        "…".to_owned()
    }
}

/// Build width-bounded service rows and report whether sanitization or row
/// limits hid any host text.
fn service_host_lines(host: &str, max_columns: usize) -> (Vec<String>, bool, bool) {
    let host_clean = sanitize_display(host, usize::MAX);
    let host_altered = host_clean != host;
    let service_prefix = "Service: ";
    let service_width = max_columns.saturating_sub(service_prefix.len()).max(1);
    let (host_rows, host_unshown) = if max_columns > service_prefix.len() {
        wrap_columns(&host_clean, service_width, SERVICE_HOST_MAX_ROWS)
    } else {
        // At unusably narrow widths, preserve the compact fallback and
        // disclose that the service row cannot show its full value.
        let shown = sanitize_display(&host_clean, 120);
        (
            vec![shown],
            usize::from(
                editxr_core::markdown_projection::text_columns(&format!(
                    "{service_prefix}{host_clean}"
                )) > max_columns,
            ),
        )
    };
    let mut host_rows = host_rows;
    if host_unshown > 0 {
        let tail = suffix_within_columns(&host_clean, service_width.saturating_sub(1));
        let tail_row = format!("…{tail}");
        if let Some(last) = host_rows.last_mut() {
            *last = tail_row;
        } else {
            host_rows.push(tail_row);
        }
    }
    // Bounded to at most SERVICE_HOST_MAX_ROWS (4) rows.
    let mut service_lines = Vec::with_capacity(host_rows.len().max(1));
    if let Some((first, rest)) = host_rows.split_first() {
        service_lines.push(format!("{service_prefix}{first}"));
        service_lines.extend(rest.iter().map(|row| format!("         {row}")));
    } else {
        service_lines.push(service_prefix.to_owned());
    }
    (service_lines, host_altered, host_unshown > 0)
}

/// Which button has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConsentFocus {
    /// Do not send anything. The default.
    Deny,
    /// Send the prompt to the provider.
    Allow,
}

/// What a key did to the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ConsentOutcome {
    /// The dialog stays open.
    Pending,
    /// The user declined. Nothing is sent.
    Denied,
    /// The user agreed to exactly the notice that was shown.
    Granted(ConsentToken),
}

/// The open consent dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ImageConsentDialog {
    notice: ConsentNotice,
    focus: ConsentFocus,
    /// When false, [`Self::handle_key`] discards keys without moving focus or
    /// granting. Set by [`Self::accept_input`]. Generate wiring must flush
    /// queued input first, then call `accept_input` (Refs #471).
    live: bool,
}

#[allow(dead_code)] // Focus/introspection helpers also support the dialog fixture tests.
impl ImageConsentDialog {
    /// Opens the dialog for `notice`, focused on Deny, not yet accepting keys.
    ///
    /// The Generate caller discards queued input using the editor loop flush,
    /// then calls [`Self::accept_input`]. Production never uses [`Self::new`].
    pub(super) fn open(notice: ConsentNotice) -> Self {
        Self {
            notice,
            focus: ConsentFocus::Deny,
            live: false,
        }
    }

    /// Test helper: opens already accepting keys. Production Generate wiring
    /// must use [`Self::open`] + flush + [`Self::accept_input`] instead, so it
    /// cannot arm by the natural name `new` (Refs #471 API review).
    #[cfg(test)]
    pub(super) fn new(notice: ConsentNotice) -> Self {
        let mut dialog = Self::open(notice);
        dialog.accept_input();
        dialog
    }

    /// Allows keys to change focus and grant. Generate wiring must call this
    /// only after pending pre-open input has been flushed.
    pub(super) fn accept_input(&mut self) {
        self.live = true;
    }

    /// A suspended/refused frame has not presented the current notice. Return
    /// to default Deny and require a fresh flush after it becomes visible.
    pub(super) fn pause_input(&mut self) {
        self.live = false;
        self.focus = ConsentFocus::Deny;
    }

    /// Whether keys are accepted (after [`Self::accept_input`]).
    pub(super) fn is_live(&self) -> bool {
        self.live
    }

    /// The button with focus.
    pub(super) fn focus(&self) -> ConsentFocus {
        self.focus
    }

    /// Applies one key. Key names match the rest of the editor ("enter",
    /// "esc", "tab", "shift+tab", "backtab", "left", "right", "up",
    /// "down", "h", "j", "k", "l", "home", "end").
    pub(super) fn handle_key(&mut self, key: &str) -> ConsentOutcome {
        if !self.live {
            return ConsentOutcome::Pending;
        }
        match key.to_ascii_lowercase().as_str() {
            "n" | "esc" | "ctrl+g" | "ctrl+c" | "ctrl+[" => ConsentOutcome::Denied,
            "tab" | "shift+tab" | "backtab" | "left" | "right" | "up" | "down" | "h" | "j"
            | "k" | "l" => {
                self.focus = match self.focus {
                    ConsentFocus::Deny => ConsentFocus::Allow,
                    ConsentFocus::Allow => ConsentFocus::Deny,
                };
                ConsentOutcome::Pending
            }
            "home" | "ctrl+home" => {
                self.focus = ConsentFocus::Deny;
                ConsentOutcome::Pending
            }
            "end" | "ctrl+end" => {
                self.focus = ConsentFocus::Allow;
                ConsentOutcome::Pending
            }
            "enter" => match self.focus {
                ConsentFocus::Allow => ConsentOutcome::Granted(self.notice.token.clone()),
                ConsentFocus::Deny => ConsentOutcome::Denied,
            },
            _ => ConsentOutcome::Pending,
        }
    }

    /// The dialog text, one string per row, each at most `max_columns` screen
    /// columns. Every value that came from outside (host, model, prompt, cost
    /// line) is stripped of control and bidi characters first.
    pub(super) fn lines(&self, max_columns: usize) -> Vec<String> {
        let clean = |s: &str, n: usize| sanitize_display(s, n);
        let raw = &self.notice.prompt;
        let prompt = clean(raw, raw.chars().count());
        // True whenever any character was replaced, however long the prompt.
        let altered = prompt != *raw;
        let display_term = |value: &str, limit: usize| {
            let sanitized = clean(value, usize::MAX);
            let truncated = sanitized.chars().count() > limit;
            let mut shown = clean(value, limit);
            let altered = sanitized != value;
            // sanitize_display marks a length cut. Add a marker for replaced
            // characters only when the clean value itself was not cut.
            if altered && !truncated {
                shown.push('…');
            }
            (shown, altered || truncated)
        };
        // A clipped host can conceal the very server the user is authorizing.
        // Show bounded rows, retaining a tail and a host-specific disclosure.
        let (service_lines, host_altered, host_unshown) =
            service_host_lines(&self.notice.host, max_columns);
        let (model_shown, model_changed) = display_term(&self.notice.model, 120);
        let (cost_shown, cost_changed) = display_term(&self.notice.cost_note, COST_MAX_CHARS);
        let cost_width = max_columns.saturating_sub(COST_LABEL.len());
        let (cost_rows, cost_unshown) = if cost_width >= COST_MIN_WRAP_COLUMNS {
            wrap_columns(&cost_shown, cost_width, COST_MAX_ROWS)
        } else {
            // Too narrow to wrap under the label: one row, cut by the width, which
            // the "full terms apply" row then discloses, as it always has.
            let clipped = editxr_core::markdown_projection::text_columns(&format!(
                "{COST_LABEL}{cost_shown}"
            )) > max_columns;
            (vec![cost_shown.clone()], usize::from(clipped))
        };
        // The granted token remains bound to the complete notice values.
        let other_terms_shortened_or_altered = host_altered
            || model_changed
            || cost_changed
            || cost_unshown > 0
            || editxr_core::markdown_projection::text_columns(&format!("Model:   {model_shown}"))
                > max_columns;
        let full_terms_notice = if max_columns
            < editxr_core::markdown_projection::text_columns("  … full terms apply")
        {
            "… full terms apply".to_owned()
        } else {
            "  … full terms apply".to_owned()
        };
        let notice_lines = if host_unshown && other_terms_shortened_or_altered {
            vec![service_host_hidden_notice(max_columns), full_terms_notice]
        } else if host_unshown {
            vec![service_host_hidden_notice(max_columns)]
        } else if other_terms_shortened_or_altered {
            vec![full_terms_notice]
        } else {
            vec![String::new()]
        };
        let indent = PROMPT_INDENT.len();
        let (rows, unshown) = wrap_columns(
            &prompt,
            max_columns.saturating_sub(indent).max(1),
            PROMPT_MAX_ROWS,
        );
        let mut out = vec![
            "Send this prompt to an image service?".to_owned(),
            String::new(),
            // Replaced below with complete, width-bounded host rows.
            String::new(),
            format!("Model:   {model_shown}"),
            // Replaced below with the wrapped cost rows.
            String::new(),
            // Replaced below with host and/or full-terms disclosure row(s).
            String::new(),
            "Sent (your prompt only, nothing from the document):".to_owned(),
        ];
        let cost_lines: Vec<String> = cost_rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                format!("{}{row}", if index == 0 { COST_LABEL } else { COST_INDENT })
            })
            .collect();
        let cost_lines = if cost_lines.is_empty() {
            vec![COST_LABEL.trim_end().to_owned()]
        } else {
            cost_lines
        };
        let notice_slot = 3 + service_lines.len() + cost_lines.len();
        out.splice(4..5, cost_lines);
        out.splice(2..3, service_lines);
        out.splice(notice_slot..=notice_slot, notice_lines);
        out.extend(rows.into_iter().map(|r| format!("{PROMPT_INDENT}{r}")));
        if unshown > 0 {
            out.push(format!(
                "  ... {unshown} more characters not shown here; the whole prompt is sent"
            ));
        }
        if altered {
            out.push("  (hidden characters shown as spaces; the exact text is sent)".to_owned());
        }
        out.push(String::new());
        let (deny, allow) = match self.focus {
            ConsentFocus::Deny => ("[ Deny ]", "  Allow  "),
            ConsentFocus::Allow => ("  Deny  ", "[ Allow ]"),
        };
        out.push(format!("{deny} {allow}"));
        out.push("tab then enter allow this request   n or esc deny".to_owned());
        out.into_iter()
            .map(|l| truncate_with_ellipsis(&l, max_columns))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editxr_imagegen::worker::ConsentTerms;

    fn notice(prompt: &str) -> ConsentNotice {
        let terms = ConsentTerms::new("generativelanguage.googleapis.com", "m-1", "cost line");
        ConsentNotice {
            host: "generativelanguage.googleapis.com".to_owned(),
            model: "m-1".to_owned(),
            prompt: prompt.to_owned(),
            cost_note: "cost line".to_owned(),
            token: terms.token(),
        }
    }

    fn visible_service_host(lines: &[String]) -> String {
        let mut host = String::new();
        let mut in_service = false;
        for line in lines {
            if let Some(first) = line.strip_prefix("Service: ") {
                host.push_str(first);
                in_service = true;
            } else if in_service && line.starts_with("         ") {
                host.push_str(line.strip_prefix("         ").unwrap_or(line));
            } else if in_service {
                break;
            }
        }
        host
    }

    // traceability: untraced - test-only host reconstruction preserves a sanitized leading space after the continuation indent (EX-471-P3)
    #[test]
    fn visible_service_host_preserves_continuation_content_spaces() {
        let lines = vec!["Service: abc".to_owned(), "          123".to_owned()];
        assert_eq!(visible_service_host(&lines), "abc 123");

        let mut n = notice("prompt");
        n.host = "abcdefghijk\u{7}xyz".to_owned();
        let rendered = ImageConsentDialog::new(n).lines(20);
        assert_eq!(visible_service_host(&rendered), "abcdefghijk xyz");
        assert!(rendered.iter().any(|line| line == "  … full terms apply"));
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): the dialog opens focused on Deny
    #[test]
    fn the_dialog_opens_on_deny() {
        assert_eq!(
            ImageConsentDialog::new(notice("a cat")).focus(),
            ConsentFocus::Deny
        );
    }

    // traceability: untraced - Refs #471 dialog flush: buffered Tab+Enter before accept_input must not grant (F-059-UNW-03 open race)
    #[test]
    fn buffered_tab_then_enter_before_accept_input_cannot_grant() {
        let n = notice("a cat");
        let mut d = ImageConsentDialog::open(n.clone());
        assert!(!d.is_live(), "open must leave the dialog not live for keys");
        assert_eq!(d.handle_key("tab"), ConsentOutcome::Pending);
        assert_eq!(d.handle_key("enter"), ConsentOutcome::Pending);
        assert_eq!(
            d.focus(),
            ConsentFocus::Deny,
            "buffered Tab+Enter must not move focus before accept_input"
        );
        d.accept_input();
        assert!(d.is_live());
        assert_eq!(d.handle_key("tab"), ConsentOutcome::Pending);
        assert_eq!(d.focus(), ConsentFocus::Allow);
        assert_eq!(
            d.handle_key("enter"),
            ConsentOutcome::Granted(n.token),
            "after accept_input, Tab then Enter still grants on purpose"
        );
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): enter on the default focus denies, keys that mean nothing grant nothing
    #[test]
    fn enter_on_the_default_and_stray_keys_never_grant() {
        let mut d = ImageConsentDialog::new(notice("a cat"));
        assert_eq!(d.handle_key("enter"), ConsentOutcome::Denied);
        for key in [
            "a", "space", "ctrl+y", "alt+y", "", "yes", "f1", "up", "down",
        ] {
            assert_eq!(d.handle_key(key), ConsentOutcome::Pending, "key {key:?}");
        }
        assert_eq!(d.focus(), ConsentFocus::Deny);
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): esc and n deny
    #[test]
    fn esc_and_n_deny() {
        for key in ["esc", "n", "N"] {
            let mut d = ImageConsentDialog::new(notice("a cat"));
            assert_eq!(d.handle_key(key), ConsentOutcome::Denied, "key {key:?}");
        }
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): a grant needs enter after moving focus to Allow on purpose; a lone y never grants
    #[test]
    fn a_grant_carries_the_token_of_the_notice_shown() {
        let n = notice("a cat");
        for key in ["y", "Y"] {
            let mut d = ImageConsentDialog::new(n.clone());
            assert_eq!(d.handle_key(key), ConsentOutcome::Pending, "key {key:?}");
        }
        let mut d = ImageConsentDialog::new(n.clone());
        assert_eq!(d.handle_key("tab"), ConsentOutcome::Pending);
        assert_eq!(d.focus(), ConsentFocus::Allow);
        assert_eq!(d.handle_key("enter"), ConsentOutcome::Granted(n.token));
        // Tabbing back restores Deny.
        let mut d = ImageConsentDialog::new(notice("a cat"));
        d.handle_key("right");
        d.handle_key("shift+tab");
        assert_eq!(d.handle_key("enter"), ConsentOutcome::Denied);
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): host, model, cost and prompt are shown with control and bidi characters replaced
    #[test]
    fn the_text_shows_each_value_with_control_characters_replaced() {
        let mut n = notice("red\u{1b}[2Jcat\u{202e}x");
        n.host = "HOST\u{1b}VAL".to_owned();
        n.model = "MODEL\u{202e}VAL".to_owned();
        n.cost_note = "COST\u{7}VAL".to_owned();
        let lines = ImageConsentDialog::new(n).lines(80);
        for want in [
            "Service: HOST VAL",
            "Model:   MODEL VAL…",
            "Cost:    COST VAL…",
            "  red [2Jcat x",
            "  … full terms apply",
        ] {
            assert!(
                lines.iter().any(|l| l == want),
                "missing {want:?} in {lines:?}"
            );
        }
        let text = lines.join("\n");
        for bad in ['\u{1b}', '\u{202e}', '\u{7}'] {
            assert!(!text.contains(bad), "{bad:?} leaked");
        }
        assert!(text.contains("[ Deny ]"));
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): the hidden-character note shows whenever characters were replaced, with or without a long prompt
    #[test]
    fn the_hidden_character_note_does_not_depend_on_length() {
        let has = |p: &str| {
            ImageConsentDialog::new(notice(p))
                .lines(60)
                .iter()
                .any(|l| l.contains("hidden characters"))
        };
        assert!(!has("plain"));
        assert!(has("a\u{1b}b"));
        let long = format!("{}\u{202e}{}", "x".repeat(300), "y".repeat(300));
        assert!(has(&long));
        assert!(!has(&"x".repeat(600)));
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): a long prompt wraps over several rows and the unseen remainder is counted
    #[test]
    fn a_long_prompt_wraps_and_counts_what_is_not_shown() {
        use editxr_core::markdown_projection::text_columns;
        let prompt: String = ('a'..='z').cycle().take(300).collect();
        let lines = ImageConsentDialog::new(notice(&prompt)).lines(40);
        assert!(lines.iter().all(|l| text_columns(l) <= 40), "{lines:?}");
        // 38 columns per row after the indent, 6 rows.
        let rows: Vec<&str> = lines
            .iter()
            .filter(|l| l.starts_with("  ") && !l.starts_with("  ..."))
            .filter(|l| !l.starts_with("         "))
            .filter(|l| l.trim().chars().all(|c| c.is_ascii_lowercase()))
            .map(String::as_str)
            .collect();
        assert_eq!(rows.len(), PROMPT_MAX_ROWS);
        // Width 40: indent 2 + 38 prompt columns on every prompt row.
        for row in &rows {
            assert_eq!(text_columns(row), 40, "prompt row width {row:?}");
            assert_eq!(row.trim().chars().count(), 38, "prompt row {row:?}");
        }
        let shown: String = rows.iter().map(|r| r.trim()).collect();
        assert_eq!(shown.len(), 6 * 38);
        assert_eq!(shown, prompt[..shown.len()]);
        // 300 - 6*38 = 72, not derived from the rendered "more" row.
        assert!(
            lines
                .iter()
                .any(|l| l.contains("72 more characters not shown")),
            "{lines:?}"
        );
        // A prompt that fits shows no count.
        let short = ImageConsentDialog::new(notice(&prompt[..100])).lines(40);
        assert!(!short.iter().any(|l| l.contains("not shown")));
    }

    // traceability: untraced - F-059-UNW-03 dialog (manifest row needs a protected-path edit): wrapping is by display columns, so wide characters are never cut and always make progress
    #[test]
    fn wrapping_counts_display_columns_for_wide_characters() {
        use editxr_core::markdown_projection::text_columns;
        let prompt = "\u{6f22}".repeat(30); // 60 columns
        let lines = ImageConsentDialog::new(notice(&prompt)).lines(22);
        assert!(lines.iter().all(|l| text_columns(l) <= 22), "{lines:?}");
        let cjk: Vec<&String> = lines.iter().filter(|l| l.contains('\u{6f22}')).collect();
        // 20 columns of text per row = 10 characters per row, 3 rows.
        assert_eq!(cjk.len(), 3, "{lines:?}");
        assert!(cjk.iter().all(|l| l.trim().chars().count() == 10));
        assert!(!lines.iter().any(|l| l.contains("not shown")));
        // Room for exactly one wide character per row: terminates, 6 rows,
        // the other 24 characters are counted in the notice.
        let narrow = ImageConsentDialog::new(notice(&prompt)).lines(4);
        let rows = narrow.iter().filter(|l| l.contains('\u{6f22}')).count();
        assert_eq!(rows, PROMPT_MAX_ROWS, "{narrow:?}");
        let counted = ImageConsentDialog::new(notice(&prompt));
        let (_, unshown) = wrap_columns(&prompt, 2, PROMPT_MAX_ROWS);
        assert_eq!(unshown, 24);
        assert!(counted.lines(80).iter().all(|l| !l.contains("not shown")));
    }

    // traceability: untraced - F-059-UNW-03 dialog (Refs #471 P3a): at 3 columns a wide character is cut by the final ellipsis without being counted in "N more"
    #[test]
    fn wide_character_at_three_columns_is_not_lost_in_ellipsis() {
        let prompt = "漢";
        // Test wrap_columns directly - this is what determines the unshown count
        let (rows, unshown) = wrap_columns(prompt, 1, PROMPT_MAX_ROWS);
        // At width=1, the wide char (2 cols) doesn't fit, so rows should be empty and unshown=1
        assert!(
            rows.is_empty(),
            "rows should be empty for wide char at width=1: {rows:?}"
        );
        assert_eq!(
            unshown, 1,
            "unshown should be 1 for the wide character, got {unshown}"
        );

        // Also test at width=2 (max_columns=4, indent=2)
        let (rows2, unshown2) = wrap_columns(prompt, 2, PROMPT_MAX_ROWS);
        assert_eq!(
            rows2.len(),
            1,
            "rows should have 1 row for wide char at width=2: {rows2:?}"
        );
        assert_eq!(rows2[0], "漢");
        assert_eq!(unshown2, 0, "unshown should be 0 when wide char fits");
    }

    // traceability: untraced - F-059-UNW-03 dialog (Refs #471 P2): the real dialog lines for a wide character at 3 and 20 columns, exact, with the "more" row and its count
    #[test]
    fn dialog_lines_for_wide_character_at_three_and_twenty_columns() {
        // At 3 columns the prompt width is 1, so the 2-column character is not
        // shown and is counted. Every non-empty row is cut to "..." at 3 columns,
        // so the "more" row is present but its count is not readable here.
        let at_3 = ImageConsentDialog::new(notice("\u{6f22}")).lines(3);
        let want_3: Vec<&str> = vec![
            "...", "", "...", "...", "...", "…", "...", "...", // header through "Sent" label
            "...", // the "more characters not shown" row (no prompt row before it)
            "", "...", "...",
        ];
        assert_eq!(at_3, want_3);
        // At 20 columns the character fits: one prompt row, no "more" row.
        let at_20 = ImageConsentDialog::new(notice("\u{6f22}")).lines(20);
        let want_20: Vec<&str> = vec![
            "Send this prompt ...",
            "",
            "Service: generativel",
            "         anguage.goo",
            "         gleapis.com",
            "Model:   m-1",
            "Cost:    cost line",
            "",
            "Sent (your prompt...",
            "  \u{6f22}",
            "",
            "[ Deny ]   Allow  ",
            "tab then enter al...",
        ];
        assert_eq!(at_20, want_20);
    }

    // traceability: untraced - F-059-UNW-03 dialog (Refs #471 P2): hidden multi-scalar clusters are counted as clusters in the readable "more" row
    #[test]
    fn dialog_more_row_counts_multi_scalar_clusters_once() {
        // 300 ASCII characters fill 6 rows of 38 columns (228) and leave 72;
        // then a flag (two regional indicators, 1 cluster) and e + combining
        // acute (1 cluster, 2 scalars). Hidden clusters: 72 + 1 + 1 = 74 (by
        // scalars it would be 72 + 2 + 2 = 76). A ZWJ sequence is not used: the
        // dialog replaces U+200D with a space before wrapping.
        let prompt = format!("{}\u{1f1ef}\u{1f1f5}e\u{301}", "x".repeat(300));
        let lines = ImageConsentDialog::new(notice(&prompt)).lines(40);
        let more: Vec<&String> = lines.iter().filter(|l| l.contains("not shown")).collect();
        assert_eq!(more, vec!["  ... 74 more characters not shown he..."]);
        // The same two clusters in a short prompt are shown whole, none counted.
        let fits = ImageConsentDialog::new(notice("\u{1f1ef}\u{1f1f5}e\u{301}")).lines(40);
        assert!(
            fits.contains(&"  \u{1f1ef}\u{1f1f5}e\u{301}".to_owned()),
            "{fits:?}"
        );
        assert!(!fits.iter().any(|l| l.contains("not shown")));
    }

    // traceability: untraced - F-059-UNW-03 dialog (Refs #471 P2): mid-text wide char is skipped and counted
    #[test]
    fn mid_text_wide_char_is_skipped_and_counted() {
        // "a漢b" at width=1: 'a' fits (1 col), '漢' skipped (2 cols > 1), 'b' fits (1 col)
        let (rows, unshown) = wrap_columns("a漢b", 1, PROMPT_MAX_ROWS);
        assert_eq!(rows, vec!["a", "b"], "rows should be ['a', 'b']: {rows:?}");
        assert_eq!(
            unshown, 1,
            "unshown should be 1 for the wide char, got {unshown}"
        );

        // At width=2: 'a' fits, '漢' fits (2 cols), 'b' fits
        let (rows2, unshown2) = wrap_columns("a漢b", 2, PROMPT_MAX_ROWS);
        assert_eq!(
            rows2,
            vec!["a", "漢", "b"],
            "rows2 should be ['a', '漢', 'b']: {rows2:?}"
        );
        assert_eq!(
            unshown2, 0,
            "unshown2 should be 0 when all fit, got {unshown2}"
        );
    }

    // traceability: untraced - F-059-UNW-03 dialog (Refs #471 P2): multi-scalar grapheme cluster at cut
    #[test]
    fn multi_scalar_grapheme_at_cut_is_skipped_whole() {
        // "👨‍👩‍👧" (family emoji ZWJ sequence) is one grapheme cluster of 3 scalars
        // At width=1, it should be skipped as a whole cluster (not split into scalars)
        let family = "👨‍👩‍👧"; // U+1F468 U+200D U+1F469 U+200D U+1F467
        let (rows, unshown) = wrap_columns(family, 1, PROMPT_MAX_ROWS);
        // The entire ZWJ sequence is one cluster, 2 columns wide, so it's skipped
        assert!(
            rows.is_empty(),
            "rows should be empty for ZWJ sequence at width=1: {rows:?}"
        );
        // unshown should count the whole cluster as 1 grapheme (not 5 scalars)
        assert_eq!(
            unshown, 1,
            "unshown should be 1 for the ZWJ cluster, got {unshown}"
        );

        // "❤️" (heart + variation selector) is one grapheme cluster of 2 scalars
        let heart = "❤️"; // U+2764 U+FE0F
        let (rows2, unshown2) = wrap_columns(heart, 1, PROMPT_MAX_ROWS);
        assert!(
            rows2.is_empty(),
            "rows2 should be empty for heart+VS at width=1: {rows2:?}"
        );
        assert_eq!(
            unshown2, 1,
            "unshown2 should be 1 for heart+VS cluster, got {unshown2}"
        );

        // Test mid-text: "a👨‍👩‍👧b" at width=1
        let (rows3, unshown3) = wrap_columns("a👨‍👩‍👧b", 1, PROMPT_MAX_ROWS);
        assert_eq!(
            rows3,
            vec!["a", "b"],
            "rows3 should be ['a', 'b']: {rows3:?}"
        );
        assert_eq!(
            unshown3, 1,
            "unshown3 should be 1 for ZWJ cluster, got {unshown3}"
        );
    }

    // traceability: untraced - F-059-UNW-03 dialog (Refs #471 P3b): long prompt test derives hidden from shown, not independently
    #[test]
    fn long_prompt_hidden_count_computed_independently_of_wrap() {
        let prompt: String = ('a'..='z').cycle().take(300).collect();
        let max_columns: usize = 40;
        let indent = PROMPT_INDENT.len();
        let wrap_width = max_columns.saturating_sub(indent).max(1); // 38
        let (rows, unshown) = wrap_columns(&prompt, wrap_width, PROMPT_MAX_ROWS);
        let shown: String = rows.iter().map(String::as_str).collect();
        let expected_shown = prompt[..shown.len()].to_string();
        assert_eq!(shown, expected_shown);
        // Expected hidden is independently computed: 300 chars - 6 rows * 38 cols = 300 - 228 = 72
        // (Using chars() count since all ASCII)
        let expected_hidden = 300 - PROMPT_MAX_ROWS * wrap_width;
        assert_eq!(
            unshown, expected_hidden,
            "wrap_columns should return correct unshown count: got {unshown}, expected {expected_hidden}"
        );

        let lines = ImageConsentDialog::new(notice(&prompt)).lines(max_columns);
        let more_row = lines
            .iter()
            .find(|l| l.contains("more characters not shown"));
        assert!(
            more_row.is_some(),
            "should have 'more characters not shown' row: {lines:?}"
        );
        let more_text = more_row.unwrap();
        let count_str = more_text
            .split("more characters")
            .next()
            .unwrap()
            .split_whitespace()
            .last()
            .unwrap();
        let displayed_hidden: usize = count_str.parse().unwrap();
        assert_eq!(displayed_hidden, unshown, "displayed hidden count should match wrap_columns result: displayed={displayed_hidden}, wrap_columns={unshown}");
    }

    // traceability: untraced - F-059-UNW-03 dialog consent terms can be shortened for display without changing the values bound by its token (mapping deferred to #471 closeout)
    #[test]
    fn host_and_model_alterations_are_independently_marked() {
        let expected_notice = "  … full terms apply";
        let cases = [
            ("h".repeat(121), "short".to_owned(), false, false),
            ("short".to_owned(), "m".repeat(121), false, true),
            (
                "short".to_owned(),
                format!("{}\u{202e}", "m".repeat(120)),
                false,
                true,
            ),
            ("evil\u{7}.com".to_owned(), "short".to_owned(), true, false),
            (
                "short".to_owned(),
                "evil\u{202e}.model".to_owned(),
                false,
                true,
            ),
        ];
        for (host, model, host_changed, model_changed) in cases {
            let mut n = notice("prompt");
            n.host = host;
            n.model = model;
            let lines = ImageConsentDialog::new(n).lines(200);
            assert_eq!(
                lines.iter().any(|line| line == expected_notice),
                host_changed || model_changed,
                "only changed or shortened terms need a notice; lines={lines:?}"
            );
            let model_line = lines
                .iter()
                .find(|line| line.starts_with("Model:"))
                .unwrap();
            assert_eq!(model_line.ends_with('…'), model_changed, "{model_line:?}");
        }
    }

    // traceability: untraced - F-059-UNW-03 the complete host identifies the server covered by consent (mapping deferred to #471 closeout)
    #[test]
    fn long_service_host_keeps_the_complete_server_identity_visible() {
        let host = format!(
            "generativelanguage.googleapis.com.{}{}",
            "a".repeat(90),
            ".evil.example"
        );
        let mut n = notice("prompt");
        n.host = host.clone();

        let lines = ImageConsentDialog::new(n).lines(200);

        assert!(
            lines.iter().any(|line| line == &format!("Service: {host}")),
            "the complete server identity bound by consent must be visible: {lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 altered cost terms are visibly marked while consent remains bound to the full value (mapping deferred to #471 closeout)
    #[test]
    fn changed_cost_note_is_marked_as_not_fully_shown() {
        let cases = [
            (
                "price\u{7} note".to_owned(),
                "Cost:    price  note…".to_owned(),
            ),
            (
                format!("{}\u{7}", "p".repeat(299)),
                format!("Cost:    {} …", "p".repeat(299)),
            ),
            ("c".repeat(301), format!("Cost:    {}…", "c".repeat(300))),
        ];
        for (cost_note, expected_cost) in cases {
            let mut n = notice("prompt");
            n.cost_note = cost_note;
            let lines = ImageConsentDialog::new(n).lines(400);
            assert!(
                lines.iter().any(|line| line == &expected_cost),
                "changed cost display needs an ellipsis: expected {expected_cost:?}, got {lines:?}"
            );
            assert!(
                lines.iter().any(|line| line == "  … full terms apply"),
                "changed cost display needs the full-terms notice: {lines:?}"
            );
        }
    }

    // traceability: untraced - F-059-UNW-03 model display marker boundary at 120 characters (mapping deferred to #471 closeout)
    #[test]
    fn model_display_cap_is_exactly_120_characters() {
        for length in [119, 120, 121] {
            let mut n = notice("prompt");
            n.model = "m".repeat(length);
            let lines = ImageConsentDialog::new(n).lines(500);
            let model_line = lines
                .iter()
                .find(|line| line.starts_with("Model:"))
                .unwrap();
            let shown_is_shortened = length > 120;
            assert_eq!(
                model_line.ends_with('…'),
                shown_is_shortened,
                "model display boundary at {length}: {model_line:?}"
            );
            assert_eq!(
                lines.iter().any(|line| line == "  … full terms apply"),
                shown_is_shortened,
                "model notice boundary at {length}: {lines:?}"
            );
        }
    }

    // traceability: untraced - F-059-UNW-03 cost display marker boundary at 300 characters (mapping deferred to #471 closeout)
    #[test]
    fn cost_display_cap_is_exactly_300_characters() {
        for length in [299, 300, 301] {
            let mut n = notice("prompt");
            n.cost_note = "c".repeat(length);
            let lines = ImageConsentDialog::new(n).lines(500);
            let cost_line = lines.iter().find(|line| line.starts_with("Cost:")).unwrap();
            let shown_is_shortened = length > 300;
            let expected_cost = if shown_is_shortened {
                format!("Cost:    {}…", "c".repeat(300))
            } else {
                format!("Cost:    {}", "c".repeat(length))
            };
            assert_eq!(cost_line, &expected_cost, "cost boundary at {length}");
            assert_eq!(
                lines.iter().any(|line| line == "  … full terms apply"),
                shown_is_shortened,
                "cost notice boundary at {length}: {lines:?}"
            );
        }
    }

    // traceability: untraced - F-059-UNW-03 dialog display alteration boundary at the 120-character host/model cap (mapping deferred to #471 closeout)
    #[test]
    fn complete_service_host_remains_visible_across_the_old_display_cap() {
        const HOST_DISPLAY_LIMIT: usize = 120;
        let mut below_limit = notice("prompt");
        below_limit.host = "h".repeat(HOST_DISPLAY_LIMIT - 1);
        let below_limit_host = below_limit.host.clone();
        let below_limit_lines = ImageConsentDialog::new(below_limit).lines(200);
        assert_eq!(visible_service_host(&below_limit_lines), below_limit_host);

        let mut at_limit = notice("prompt");
        at_limit.host = "h".repeat(HOST_DISPLAY_LIMIT);
        let at_limit_host = at_limit.host.clone();
        let at_limit_lines = ImageConsentDialog::new(at_limit).lines(200);
        assert_eq!(visible_service_host(&at_limit_lines), at_limit_host);

        let mut over_limit = notice("prompt");
        over_limit.host = format!("{}images.example.test", "h".repeat(HOST_DISPLAY_LIMIT));
        let over_limit_host = over_limit.host.clone();
        let over_limit_lines = ImageConsentDialog::new(over_limit).lines(200);
        assert_eq!(visible_service_host(&over_limit_lines), over_limit_host);
        assert!(
            !over_limit_lines
                .iter()
                .any(|line| line == "  … full terms apply"),
            "a fully visible host does not need a shortened-display notice: {over_limit_lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 notice stays in its spacer row after the complete host wraps (mapping deferred to #471 closeout)
    #[test]
    fn shortened_terms_notice_fits_narrow_dialog_while_service_host_wraps_fully() {
        for width in [30, 40] {
            let plain_lines = ImageConsentDialog::new(notice("prompt")).lines(width);
            let mut n = notice("prompt");
            n.host = format!("{}images.example.test", "h".repeat(40));
            let host = n.host.clone();
            let host_only_lines = ImageConsentDialog::new(n.clone()).lines(width);
            n.model = "m".repeat(121);
            let shortened_lines = ImageConsentDialog::new(n).lines(width);

            let service_row_count = |lines: &[String]| {
                lines
                    .iter()
                    .filter(|line| line.starts_with("Service: ") || line.starts_with("         "))
                    .count()
            };
            assert!(service_row_count(&host_only_lines) >= service_row_count(&plain_lines));
            if width == 30 {
                assert!(service_row_count(&host_only_lines) > service_row_count(&plain_lines));
            }
            assert_eq!(shortened_lines.len(), host_only_lines.len());
            assert_eq!(visible_service_host(&shortened_lines), host);
            assert!(
                shortened_lines
                    .iter()
                    .all(|line| { editxr_core::markdown_projection::text_columns(line) <= width }),
                "dialog row exceeded {width} columns: {shortened_lines:?}"
            );
            assert!(
                shortened_lines.iter().any(|line| line == "  … full terms apply"),
                "narrow dialog must retain the consent scope notice at {width}: {shortened_lines:?}"
            );
        }
    }

    // traceability: untraced - F-059-UNW-03 terms clipped by the terminal row width are visibly disclosed (mapping deferred to #471 closeout)
    // mutant: drop `|| cost_unshown > 0` from other_terms_shortened_or_altered (cost rows cut without a disclosure)
    #[test]
    fn terms_beyond_the_wrapped_cost_rows_show_the_full_terms_notice() {
        let mut n = notice("prompt");
        n.host = "h".to_owned();
        n.model = "m".to_owned();
        // GEA1-04: a cost line wraps under its label instead of being cut.
        n.cost_note = "12345678901".to_owned();
        let wrapped = ImageConsentDialog::new(n.clone()).lines(19);
        assert!(
            wrapped.contains(&"Cost:    1234567890".to_owned())
                && wrapped.contains(&"         1".to_owned()),
            "the cost wraps under its label: {wrapped:?}"
        );
        assert!(
            !wrapped.iter().any(|line| line.contains("full terms apply")),
            "a cost that wraps completely needs no disclosure: {wrapped:?}"
        );
        // More cost than the wrapped rows can hold is still disclosed, readably.
        n.cost_note = "1234567890".repeat(13);
        let lines = ImageConsentDialog::new(n).lines(19);
        assert!(
            lines.iter().any(|line| line == "… full terms apply"),
            "terms beyond the wrapped rows must be disclosed: {lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 a clipped model row alone triggers consent-terms disclosure (mapping deferred to #471 closeout)
    #[test]
    fn model_row_clipping_is_disclosed_at_the_width_boundary() {
        let mut n = notice("prompt");
        n.host = "h".to_owned();
        n.model = "m".repeat(10);
        n.cost_note = "c".to_owned();

        let fits = ImageConsentDialog::new(n.clone()).lines(19);
        assert!(
            !fits.iter().any(|line| line.contains("full terms apply")),
            "the model row fits exactly at 19 columns: {fits:?}"
        );
        let clipped = ImageConsentDialog::new(n).lines(18);
        assert!(
            clipped.iter().any(|line| line == "… full terms apply"),
            "the model row clipped at 18 columns must be disclosed: {clipped:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 a narrow wide-character service host is omitted with an explicit host notice (mapping deferred to #471 closeout)
    #[test]
    fn narrow_wide_service_host_is_visible_or_explicitly_marked_cut() {
        use editxr_core::markdown_projection::text_columns;

        let mut n = notice("prompt");
        n.host = "漢漢".to_owned();
        let at_ten = ImageConsentDialog::new(n.clone()).lines(10);
        assert!(
            at_ten.iter().any(|line| line == "… host cut"),
            "a one-column service budget cannot show a wide glyph and must mark the host cut: {at_ten:?}"
        );
        assert!(at_ten.iter().all(|line| text_columns(line) <= 10));

        let at_eleven = ImageConsentDialog::new(n).lines(11);
        assert_eq!(visible_service_host(&at_eleven), "漢漢");
        assert!(at_eleven.iter().all(|line| text_columns(line) <= 11));
    }

    // traceability: untraced - F-059-UNW-03 a bounded host display retains the identifying server suffix (mapping deferred to #471 closeout)
    #[test]
    fn narrow_long_service_host_shows_its_identifying_suffix() {
        let host = format!(
            "generativelanguage.googleapis.com.{}{}",
            "a".repeat(90),
            ".evil.example"
        );
        let mut n = notice("prompt");
        n.host = host;
        let lines = ImageConsentDialog::new(n).lines(24);
        let visible = visible_service_host(&lines);

        assert!(
            visible.contains('…') && visible.ends_with("evil.example"),
            "a bounded service display must retain the identifying host suffix: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line == "  … host shortened"),
            "hidden host characters need a host-specific notice: {lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 wrapped wide service hosts disclose omitted suffixes without overflowing terminal rows (mapping deferred to #471 closeout)
    #[test]
    fn wide_wrapped_service_host_omission_is_disclosed() {
        use editxr_core::markdown_projection::text_columns;

        let mut n = notice("prompt");
        n.host = "漢".repeat(41);
        let lines = ImageConsentDialog::new(n).lines(25);

        assert!(
            lines.iter().any(|line| line == "  … host shortened"),
            "an omitted wide-character host suffix needs a host-specific notice: {lines:?}"
        );
        assert!(
            lines.iter().all(|line| text_columns(line) <= 25),
            "a wrapped wide host must not overflow the terminal row: {lines:?}"
        );
        assert_eq!(SERVICE_HOST_MAX_ROWS, 4);
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("Service: ") || line.starts_with("         "))
                .count(),
            SERVICE_HOST_MAX_ROWS,
            "wide host output must respect its row cap: {lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 wide host wrapping preserves every grapheme across service rows (mapping deferred to #471 closeout)
    #[test]
    fn wide_service_host_is_reconstructed_without_truncation() {
        use editxr_core::markdown_projection::text_columns;

        let mut n = notice("prompt");
        n.host = "漢".repeat(9);
        let host = n.host.clone();
        let lines = ImageConsentDialog::new(n).lines(25);
        let visible = visible_service_host(&lines);

        assert_eq!(
            visible, host,
            "wide host graphemes must remain visible: {lines:?}"
        );
        assert!(
            lines.iter().all(|line| text_columns(line) <= 25),
            "a service row must not overflow the terminal width: {lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 very long service hosts are capped at four rows and their omitted suffixes are disclosed (mapping deferred to #471 closeout)
    #[test]
    fn very_long_service_host_is_bounded_and_disclosed() {
        let mut n = notice("prompt");
        n.host = "h".repeat(1_000);
        let lines = ImageConsentDialog::new(n).lines(24);
        let service_rows = lines
            .iter()
            .filter(|line| line.starts_with("Service: ") || line.starts_with("         "));
        assert_eq!(SERVICE_HOST_MAX_ROWS, 4);
        assert_eq!(service_rows.count(), SERVICE_HOST_MAX_ROWS);
        assert!(
            lines.iter().any(|line| line == "  … host shortened"),
            "an omitted service-host suffix needs a host-specific notice: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .all(|line| editxr_core::markdown_projection::text_columns(line) <= 24),
            "dialog row exceeded 24 columns: {lines:?}"
        );
        assert!(lines.iter().any(|line| line.starts_with("Sent (")));
        assert!(lines.iter().any(|line| line.starts_with("[ Deny ]")));
    }

    // traceability: untraced - F-059-UNW-03 exact 4-row host cap boundary at 60 and 61 columns for width 24 (mapping deferred to #471 closeout)
    #[test]
    fn service_host_four_row_cap_boundary_at_sixty_and_sixty_one_columns() {
        // Kills two boundary mutants at width 24 (15-column host budget across 4 rows = 60 columns):
        // - `unshown = 1` on an exact fill (60 columns would falsely replace the 4th row with `…` + tail and emit `  … host shortened`).
        // - `unshown = 0` at 61 (61 columns would silently drop the 61st character without a `…` tail row or `  … host shortened`).
        let exact_host = "h".repeat(60);
        let mut at_cap = notice("prompt");
        at_cap.host = exact_host.clone();
        let at_cap_lines = ImageConsentDialog::new(at_cap).lines(24);
        let at_cap_service_rows: Vec<&String> = at_cap_lines
            .iter()
            .filter(|line| line.starts_with("Service: ") || line.starts_with("         "))
            .collect();
        assert_eq!(at_cap_service_rows.len(), 4);
        assert_eq!(visible_service_host(&at_cap_lines), exact_host);
        assert!(
            !at_cap_lines.iter().any(|line| {
                line.contains("host shortened")
                    || line.contains("host cut")
                    || line.contains("full terms apply")
            }),
            "exact 4-row host fill must not emit a notice line: {at_cap_lines:?}"
        );

        let over_host = "h".repeat(61);
        let expected_tail = &over_host[over_host.len() - 14..];
        let mut over_cap = notice("prompt");
        over_cap.host = over_host.clone();
        let over_cap_lines = ImageConsentDialog::new(over_cap).lines(24);
        let over_cap_service_rows: Vec<&String> = over_cap_lines
            .iter()
            .filter(|line| line.starts_with("Service: ") || line.starts_with("         "))
            .collect();
        assert_eq!(over_cap_service_rows.len(), 4);
        let last_service_row = over_cap_service_rows[3]
            .strip_prefix("         ")
            .expect("fourth service row must use continuation indent");
        assert!(
            last_service_row.starts_with('…'),
            "last service row at 61 columns must start with ellipsis: {last_service_row:?}"
        );
        let visible = visible_service_host(&over_cap_lines);
        assert!(
            visible.ends_with(expected_tail),
            "visible host must end with the 14-column tail {expected_tail:?}, got {visible:?}"
        );
        assert!(
            over_cap_lines
                .iter()
                .any(|line| line == "  … host shortened"),
            "61-column host at width 24 must emit `  … host shortened`: {over_cap_lines:?}"
        );

        let distinct_61 = format!("{}tail.example.z", "h".repeat(47));
        assert_eq!(distinct_61.len(), 61);
        let mut distinct_cap = notice("prompt");
        distinct_cap.host = distinct_61;
        let distinct_lines = ImageConsentDialog::new(distinct_cap).lines(24);
        assert!(
            visible_service_host(&distinct_lines).ends_with("…tail.example.z"),
            "61-column host must retain its distinct 14-column suffix: {distinct_lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 host shortening never hides the full-terms disclosure when other terms are clipped or altered (mapping deferred to #471 closeout)
    #[test]
    fn shortened_service_host_preserves_full_terms_disclosure() {
        use editxr_core::markdown_projection::text_columns;

        // Reviewer failing input: width 24, host "h".repeat(1000), cost_note "$0.04 per image billed to account".
        // Kills the mutant where the `if host_unshown` branch returns only `service_host_hidden_notice` and suppresses `  … full terms apply`.
        let mut clipped_cost = notice("prompt");
        clipped_cost.host = "h".repeat(1000);
        // Longer than the wrapped cost rows hold at 24 columns, so the cost is cut and disclosed.
        clipped_cost.cost_note = "$0.04 per image billed to account ".repeat(6);
        let lines = ImageConsentDialog::new(clipped_cost).lines(24);
        assert!(
            lines.iter().any(|line| line == "  … host shortened"),
            "shortened host must still disclose host truncation: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line == "  … full terms apply"),
            "clipped cost row alongside a shortened host must still disclose `  … full terms apply`: {lines:?}"
        );
        assert!(
            lines.iter().all(|line| text_columns(line) <= 24),
            "every dialog row must fit within 24 columns: {lines:?}"
        );

        // Also verify when the host itself is both sanitized (control char) and shortened past 4 rows while Model and Cost fit.
        let mut sanitized_and_shortened_host = notice("prompt");
        sanitized_and_shortened_host.host = format!("{}evil\u{7}.example", "h".repeat(60));
        let host_lines = ImageConsentDialog::new(sanitized_and_shortened_host).lines(24);
        assert!(
            host_lines.iter().any(|line| line == "  … host shortened"),
            "shortened sanitized host must emit `  … host shortened`: {host_lines:?}"
        );
        assert!(
            host_lines.iter().any(|line| line == "  … full terms apply"),
            "sanitized host must still emit `  … full terms apply` even when also shortened: {host_lines:?}"
        );
    }

    // traceability: untraced - F-059-UNW-03 long host stays complete while a truncated model is marked (mapping deferred to #471 closeout)
    #[test]
    fn full_host_and_truncated_model_keep_their_distinct_display_behaviour() {
        let long_host = "a".repeat(150);
        let long_model = "b".repeat(150);
        let mut n = notice("test prompt");
        n.host = long_host.clone();
        n.model = long_model.clone();
        let lines = ImageConsentDialog::new(n).lines(200);
        let model_line = lines.iter().find(|l| l.starts_with("Model:")).unwrap();
        assert_eq!(visible_service_host(&lines), long_host);
        assert!(
            model_line.contains('…'),
            "Model line should show U+2026 marker: {model_line}"
        );
        assert_eq!(*model_line, format!("Model:   {}\u{2026}", "b".repeat(120)));
        let notice_line = "  … full terms apply";
        assert!(
            lines.iter().any(|l| l == notice_line),
            "missing truncation notice in {lines:?}"
        );
        // A host that fits with no forbidden characters has no notice.
        let plain = ImageConsentDialog::new(notice("test prompt")).lines(200);
        assert!(plain
            .iter()
            .any(|l| l == "Service: generativelanguage.googleapis.com"));
        assert!(plain.iter().any(|l| l == "Model:   m-1"));
        assert!(plain.iter().any(|l| l == "Cost:    cost line"));
        assert!(
            !plain.iter().any(|l| l == "  … full terms apply"),
            "unchanged terms must not show an altered-terms notice: {plain:?}"
        );
    }
}

#[cfg(test)]
#[path = "image_consent_h_l_tests.rs"]
mod image_consent_h_l_tests;

#[cfg(test)]
#[path = "image_consent_tests.rs"]
mod image_consent_tests;

#[cfg(test)]
#[path = "image_consent_updown_tests.rs"]
mod image_consent_updown_tests;

#[cfg(test)]
#[path = "image_consent_ctrl_g_tests.rs"]
mod image_consent_ctrl_g_tests;

#[cfg(test)]
#[path = "image_consent_ctrl_home_end_tests.rs"]
mod image_consent_ctrl_home_end_tests;

#[cfg(test)]
#[path = "image_consent_ctrl_c_deny_tests.rs"]
mod image_consent_ctrl_c_deny_tests;

#[cfg(test)]
#[path = "image_consent_ctrl_bracket_deny_tests.rs"]
mod image_consent_ctrl_bracket_deny_tests;
