//! Theme roles for prompts, modals and menus (editxr #470).
//!
//! Every line a prompt, modal, palette or menu draws is classified into a
//! [`ModalRole`], and every role resolves to colours and attributes through
//! [`modal_style`], which reads the [`Theme`] and nothing else. App code never
//! names a colour: it asks for the role of a byte in a line and paints the
//! [`ModalStyle`] it gets back.
//!
//! The classifier is presentation only. It reads the prompt text the way a
//! person scanning it would (a title, some body, a row of `K Label` options, a
//! hint) and never changes the text, the keys or what a key does.

use crate::frame::{Color, Modifiers};
use crate::markdown_projection::{display_clusters, text_columns};
use crate::theme::{lerp_rgb, rgb_to_ansi256_grey, rgb_to_color, ColorMode, Rgb, Theme};

/// What a stretch of a prompt, modal or menu line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModalRole {
    /// The heading row.
    Title,
    /// Box-drawing glyphs and rule lines.
    Border,
    /// The top edge of a box, where the pink-to-purple gradient runs (#490).
    BorderTop,
    /// Ordinary prompt text and typed fields.
    Body,
    /// The footer that says which keys answer the prompt.
    Hint,
    /// A key hint inside a menu row, such as `[Ctrl+S]`.
    MenuKey,
    /// The space an option row sits on, between and around its options.
    OptionGap,
    /// The key letter of an ordinary option.
    OptionKey,
    /// The label of an ordinary option.
    OptionLabel,
    /// The key letter of a destructive option (Overwrite, Discard).
    DangerKey,
    /// The label of a destructive option.
    DangerLabel,
    /// The key of a secondary option (Cancel, Reject).
    MutedKey,
    /// The label of a secondary option.
    MutedLabel,
    /// The chosen row of a menu or palette.
    Selected,
}

impl ModalRole {
    /// Every role, for tables and tests.
    pub const ALL: [ModalRole; 14] = [
        ModalRole::Title,
        ModalRole::Border,
        ModalRole::BorderTop,
        ModalRole::Body,
        ModalRole::Hint,
        ModalRole::MenuKey,
        ModalRole::OptionGap,
        ModalRole::OptionKey,
        ModalRole::OptionLabel,
        ModalRole::DangerKey,
        ModalRole::DangerLabel,
        ModalRole::MutedKey,
        ModalRole::MutedLabel,
        ModalRole::Selected,
    ];
}

/// The colours and attributes one role resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModalStyle {
    /// Foreground.
    pub fg: Color,
    /// Background.
    pub bg: Color,
    /// Bold, dim, underline, reverse.
    pub modifiers: Modifiers,
}

/// Theme colours of a role as `(fg, bg)`.
fn role_rgb(theme: &Theme, role: ModalRole) -> (Rgb, Rgb) {
    let base = theme.status_row_bg;
    let row = theme.modal_option_bg;
    match role {
        ModalRole::Title => (theme.modal_title_fg, base),
        ModalRole::Border | ModalRole::BorderTop => (theme.modal_border_fg, base),
        ModalRole::Body => (theme.modal_body_fg, base),
        ModalRole::Hint => (theme.modal_hint_fg, base),
        ModalRole::MenuKey => (theme.modal_option_key_fg, base),
        ModalRole::OptionKey => (theme.modal_option_key_fg, row),
        ModalRole::OptionGap | ModalRole::OptionLabel => (theme.modal_option_label_fg, row),
        ModalRole::DangerKey => (base, theme.modal_danger_fg),
        ModalRole::DangerLabel => (theme.modal_danger_fg, row),
        ModalRole::MutedKey => (theme.modal_body_fg, row),
        ModalRole::MutedLabel => (theme.modal_muted_fg, row),
        ModalRole::Selected => (theme.modal_selected_fg, theme.modal_selected_bg),
    }
}

/// Slots of the terminal's own 16-colour palette for a role, `(fg, bg)`.
///
/// Sixteen-colour terminals let the user's palette decide what each slot looks
/// like, so roles pick slots rather than nearest RGB (which would collapse Pepper
/// and the option-row background onto the same black). Roles stay flat there.
fn role_ansi16(role: ModalRole) -> (u8, u8) {
    match role {
        ModalRole::Title => (13, 0),
        ModalRole::Border | ModalRole::BorderTop => (5, 0),
        ModalRole::Body
        | ModalRole::OptionGap
        | ModalRole::Hint
        | ModalRole::MutedKey
        | ModalRole::MutedLabel => (7, 0),
        ModalRole::MenuKey | ModalRole::OptionKey => (11, 0),
        ModalRole::OptionLabel => (15, 0),
        ModalRole::DangerKey => (15, 1),
        ModalRole::DangerLabel => (9, 0),
        ModalRole::Selected => (15, 4),
    }
}

/// Attributes of a role. With colour they underline the colour; under `NO_COLOR`
/// they are the whole distinction.
fn role_modifiers(role: ModalRole, mode: ColorMode) -> Modifiers {
    let plain = mode == ColorMode::Disabled;
    // Slot 8 on black is unreadable in many palettes, so the 16-colour tier
    // dims slot 7 instead of reaching for bright black.
    let dim = plain || mode == ColorMode::Indexed16;
    let base = Modifiers::default();
    let bold = Modifiers { bold: true, ..base };
    match role {
        ModalRole::Title
        | ModalRole::BorderTop
        | ModalRole::MenuKey
        | ModalRole::OptionKey
        | ModalRole::MutedKey => bold,
        ModalRole::DangerKey => Modifiers {
            underline: plain,
            ..bold
        },
        ModalRole::DangerLabel => Modifiers {
            underline: plain,
            ..base
        },
        ModalRole::Hint | ModalRole::MutedLabel => Modifiers { dim, ..base },
        ModalRole::Selected => Modifiers {
            reverse: plain,
            ..bold
        },
        ModalRole::Border | ModalRole::Body | ModalRole::OptionGap | ModalRole::OptionLabel => base,
    }
}

/// The flat style of `role` in `mode`.
#[must_use]
pub fn modal_style(theme: &Theme, mode: ColorMode, role: ModalRole) -> ModalStyle {
    let (fg, bg) = match mode {
        ColorMode::Disabled => (Color::Default, Color::Default),
        ColorMode::Indexed16 if *theme == Theme::charmtone_pantera() => {
            let (fg, bg) = role_ansi16(role);
            (Color::Indexed(fg), Color::Indexed(bg))
        }
        ColorMode::TrueColor | ColorMode::Indexed256 | ColorMode::Indexed16 => {
            let (fg, bg) = role_rgb(theme, role);
            // The cube has no step between Pepper and BBQ (both land on 59, a
            // light grey), so the two surfaces use the dark end of the grey ramp.
            let paint = |rgb: Rgb| {
                if mode == ColorMode::Indexed256
                    && (rgb == theme.status_row_bg || rgb == theme.modal_option_bg)
                {
                    Color::Indexed(rgb_to_ansi256_grey(rgb))
                } else {
                    rgb_to_color(rgb, mode)
                }
            };
            (paint(fg), paint(bg))
        }
    };
    ModalStyle {
        fg,
        bg,
        modifiers: role_modifiers(role, mode),
    }
}

/// The style of `role` for the cell at `column` of a run `width` cells wide.
///
/// Title and top-border cells run the Charm pink-to-purple gradient on their
/// foreground in the 24-bit tier, and the nearest xterm-256 cube colour of each
/// interpolated cell in the 256-colour tier (editxr #490). Sixteen colours and
/// `NO_COLOR` keep the flat role, so a gradient never costs a distinction that
/// bold, underline and reverse carry. Every other role ignores the position.
#[must_use]
pub fn modal_cell_style(
    theme: &Theme,
    mode: ColorMode,
    role: ModalRole,
    column: u16,
    width: u16,
) -> ModalStyle {
    let mut style = modal_style(theme, mode, role);
    let gradient = matches!(role, ModalRole::Title | ModalRole::BorderTop);
    if gradient && matches!(mode, ColorMode::TrueColor | ColorMode::Indexed256) {
        let rgb = lerp_rgb(
            theme.title_gradient_start,
            theme.modal_gradient_end,
            column,
            width,
        );
        style.fg = rgb_to_color(rgb, mode);
    }
    style
}

/// One classified line: a role for every byte, and the role its padding takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModalLine {
    /// A role per byte of the line (a multi-byte character repeats its role).
    pub roles: Vec<ModalRole>,
    /// The role of the blank cells after the text, out to the edge of the box.
    pub pad: ModalRole,
}

fn is_box_glyph(ch: char) -> bool {
    ('\u{2500}'..='\u{257f}').contains(&ch)
}

fn is_rule_line(line: &str) -> bool {
    !line.is_empty() && line.chars().all(|c| c == '─')
}

const KEY_NAMES: [&str; 5] = ["Esc", "Enter", "Tab", "Del", "Space"];
/// Whole words that mark a destructive option when the call site gave no explicit risk.
const DANGER_WORDS: [&str; 9] = [
    "overwrite",
    "discard",
    "delete",
    "replace",
    "reset",
    "remove",
    "revert",
    "clear",
    "force",
];
const MUTED_WORDS: [&str; 5] = ["cancel", "close", "reject", "dismiss", "back"];

/// One `K Label` or `[K] Label` option inside an option row.
struct OptionSpan {
    key: (usize, usize),
    label: (usize, usize),
}

fn parse_option(text: &str, start: usize) -> Option<(OptionSpan, bool)> {
    let bracketed = text.starts_with('[');
    let key_len = if bracketed {
        let close = text.find(']')?;
        if close > 14 {
            return None;
        }
        close + 1
    } else {
        let first = text.split(' ').next()?;
        let single = first.chars().count() == 1
            && first
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        if !single && !KEY_NAMES.contains(&first) {
            return None;
        }
        first.len()
    };
    let rest = &text[key_len..];
    let label = rest.trim_start();
    if label.is_empty() || (!bracketed && rest.len() == label.len()) {
        return None;
    }
    let label_at = key_len + (rest.len() - label.len());
    Some((
        OptionSpan {
            key: (start, start + key_len),
            label: (start + label_at, start + label_at + label.len()),
        },
        bracketed,
    ))
}

/// Splits `inner` into option segments, or `None` when it is not an option row.
fn parse_option_row(inner: &str, offset: usize) -> Option<Vec<OptionSpan>> {
    let mut spans = Vec::new();
    let mut any_bracket = false;
    let bytes = inner.as_bytes();
    let (mut seg_start, mut i) = (None::<usize>, 0usize);
    let mut segments: Vec<(usize, usize)> = Vec::new();
    while i < bytes.len() {
        if bytes[i] == b' ' && bytes.get(i + 1) == Some(&b' ') {
            if let Some(s) = seg_start.take() {
                segments.push((s, i));
            }
            while bytes.get(i) == Some(&b' ') {
                i += 1;
            }
            continue;
        }
        if bytes[i] != b' ' && seg_start.is_none() {
            seg_start = Some(i);
        }
        i += 1;
    }
    if let Some(s) = seg_start {
        segments.push((s, inner.trim_end().len()));
    }
    if segments.is_empty() {
        return None;
    }
    for (s, e) in &segments {
        let (span, bracketed) = parse_option(&inner[*s..*e], offset + s)?;
        any_bracket |= bracketed;
        spans.push(span);
    }
    (spans.len() >= 2 || any_bracket).then_some(spans)
}

/// Lowercase alphanumeric words of `text`.
fn words_of(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a label reads as destructive: a whole danger word, "without saving"
/// or "lose changes". Whole words, so "Close tab" is not "lose". This is the
/// fallback; a call site that knows its risk passes it in [`ModalHints`].
fn label_is_destructive(label: &str) -> bool {
    let words = words_of(label);
    words.iter().any(|w| DANGER_WORDS.contains(&w.as_str()))
        || words.windows(2).any(|p| {
            (p[0] == "without" && p[1] == "saving") || (p[0] == "lose" && p[1] == "changes")
        })
}

/// A key as the call site names it: no brackets or spaces, lowercase.
fn normal_key(key: &str) -> String {
    key.chars()
        .filter(|c| !matches!(c, '[' | ']' | ' '))
        .collect::<String>()
        .to_lowercase()
}

fn is_hint_text(text: &str) -> bool {
    // A "Label: typed text" field line is user content, never a hint.
    let first = text.split_whitespace().next().unwrap_or("");
    if first.ends_with(':') && !text.starts_with('[') {
        return false;
    }
    let lower = text.to_lowercase();
    let words = words_of(text);
    words.iter().any(|w| w == "esc" || w == "enter")
        || lower.contains("press a key")
        || lower.contains("press any key")
        || lower.contains("up down")
}

fn fill(roles: &mut [ModalRole], range: (usize, usize), role: ModalRole) {
    let end = range.1.min(roles.len());
    for slot in &mut roles[range.0.min(end)..end] {
        *slot = role;
    }
}

fn classify_option_row(
    line: &str,
    roles: &mut [ModalRole],
    inner: (usize, usize),
    risk: Option<&[String]>,
) -> bool {
    let Some(spans) = parse_option_row(&line[inner.0..inner.1], inner.0) else {
        return false;
    };
    fill(roles, inner, ModalRole::OptionGap);
    for span in spans {
        let label = &line[span.label.0..span.label.1];
        let key = &line[span.key.0..span.key.1];
        let danger = match risk {
            Some(keys) => keys.iter().any(|k| *k == normal_key(key)),
            None => label_is_destructive(label),
        };
        let muted = !danger
            && (key.contains("Esc")
                || MUTED_WORDS
                    .iter()
                    .any(|w| label.to_lowercase().starts_with(w)));
        let (key_role, label_role) = if danger {
            (ModalRole::DangerKey, ModalRole::DangerLabel)
        } else if muted {
            (ModalRole::MutedKey, ModalRole::MutedLabel)
        } else {
            (ModalRole::OptionKey, ModalRole::OptionLabel)
        };
        fill(roles, span.key, key_role);
        fill(roles, span.label, label_role);
    }
    true
}

/// The byte range of `line` between its leading and trailing box-drawing glyphs.
fn inner_range(line: &str) -> (usize, usize) {
    let start = line
        .char_indices()
        .find(|(_, c)| !is_box_glyph(*c))
        .map_or(line.len(), |(i, _)| i);
    let end = line
        .char_indices()
        .rev()
        .find(|(_, c)| !is_box_glyph(*c))
        .map_or(start, |(i, c)| i + c.len_utf8());
    (start, end.max(start))
}

fn classify_one(
    line: &str,
    base: ModalRole,
    palette_row: bool,
    hint_candidate: bool,
    top_edge: bool,
    risk: Option<&[String]>,
) -> ModalLine {
    let mut roles = vec![base; line.len()];
    let inner = inner_range(line);
    let mut pad = if base == ModalRole::Selected {
        ModalRole::Selected
    } else {
        ModalRole::Body
    };
    if base == ModalRole::Body {
        if palette_row {
            let trimmed = line.trim_end();
            if trimmed.ends_with(']') {
                if let Some(open) = trimmed.rfind('[') {
                    fill(&mut roles, (open, trimmed.len()), ModalRole::MenuKey);
                }
            }
        } else if classify_option_row(line, &mut roles, inner, risk) {
            pad = ModalRole::OptionGap;
        } else if hint_candidate && is_hint_text(&line[inner.0..inner.1]) {
            fill(&mut roles, inner, ModalRole::Hint);
        }
    }
    let edge = if top_edge {
        ModalRole::BorderTop
    } else {
        ModalRole::Border
    };
    for (offset, ch) in line.char_indices() {
        if is_box_glyph(ch) {
            fill(&mut roles, (offset, offset + ch.len_utf8()), edge);
        }
    }
    ModalLine { roles, pad }
}

/// What the call site knows about the lines it hands over. Anything given here
/// wins over guessing from the text's shape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModalHints {
    /// Index of the heading line.
    pub title_row: Option<usize>,
    /// Index of the chosen row of a menu.
    pub selected: Option<usize>,
    /// The lines are a command palette: a query line, a `─` rule, then rows of
    /// which the one starting `> ` is chosen.
    pub palette: bool,
    /// Keys (`"o"`, `"d"`, brackets and case ignored) of the destructive options.
    /// `None` leaves it to the label's words; `Some(&[])` says none is.
    pub destructive_keys: Option<Vec<String>>,
}

/// Classifies every byte of `lines` according to `hints`.
#[must_use]
pub fn classify_modal_lines(lines: &[String], hints: &ModalHints) -> Vec<ModalLine> {
    let (title_row, selected, palette) = (hints.title_row, hints.selected, hints.palette);
    let risk: Option<Vec<String>> = hints
        .destructive_keys
        .as_ref()
        .map(|keys| keys.iter().map(|k| normal_key(k)).collect());
    let last_content = lines
        .iter()
        .rposition(|l| {
            let (a, b) = inner_range(l);
            !l[a..b].trim().is_empty() && !is_rule_line(l)
        })
        .unwrap_or(0);
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let top_edge = i == 0 && (line.starts_with('╔') || line.starts_with('┌'));
            let (base, palette_row) = if title_row == Some(i) || (palette && i == 0) {
                (ModalRole::Title, false)
            } else if palette && i == 1 {
                (ModalRole::Border, false)
            } else if selected == Some(i) || (palette && i >= 2 && line.starts_with("> ")) {
                (ModalRole::Selected, false)
            } else if is_rule_line(line) {
                (ModalRole::Border, false)
            } else {
                (ModalRole::Body, palette && i >= 2)
            };
            classify_one(
                line,
                base,
                palette_row,
                i == last_content,
                top_edge,
                risk.as_deref(),
            )
        })
        .collect()
}

/// The columns a gradient role runs over in `line`: where its visible glyphs
/// start and how many columns they span, clipped to `max_columns`.
///
/// Box glyphs, padding and blanks at either end do not count, so a title's
/// gradient reaches its end stop on the last letter of the title itself. With
/// `include_padding` the run is the whole line width instead (the palette
/// header, whose text changes as the user types).
#[must_use]
pub fn gradient_span(
    line: &str,
    roles: &[ModalRole],
    role: ModalRole,
    max_columns: usize,
    include_padding: bool,
) -> (u16, u16) {
    let to_u16 = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    if include_padding {
        return (0, to_u16(text_columns(line).min(max_columns).max(1)));
    }
    let (mut first, mut last, mut col) = (None::<usize>, 0usize, 0usize);
    for (offset, cluster, columns) in display_clusters(line) {
        let columns = usize::from(columns.max(1));
        if col + columns > max_columns {
            break;
        }
        let blank = cluster.trim().is_empty();
        if roles.get(offset) == Some(&role) && !blank {
            first.get_or_insert(col);
            last = col + columns;
        }
        col += columns;
    }
    first.map_or((0, 1), |f| (to_u16(f), to_u16((last - f).max(1))))
}
