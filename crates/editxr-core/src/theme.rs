//! Chrome colour theme (editxr #298 / EX-THEME-CHARM S1–S2).
//!
//! Palette hex values are taken from Charm Crush's default **Charmtone Pantera**
//! theme (`charmbracelet/crush` → `internal/ui/styles/themes.go` →
//! `charmtoneOpts()`), which in turn sources `github.com/charmbracelet/x/exp/charmtone`.

use crate::frame::{CapabilitySet, Cell, CellPosition, CellTarget, Color, Frame, Modifiers};
use crate::link_editing::parse_links_in_line;
use crate::markdown_projection::{display_clusters, LineKind, ProjectedGlyph, LINK_FG};

/// Named chrome roles for the default Charm palette (S1 paints status row; S2+ consume the rest).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Title gradient start (Charmtone Dolly).
    pub title_gradient_start: Rgb,
    /// Title gradient end (Charmtone Charple).
    pub title_gradient_end: Rgb,
    /// Status row background (Charmtone Pepper).
    pub status_row_bg: Rgb,
    /// Gutter foreground (Charmtone Iron).
    pub gutter_fg: Rgb,
    /// Selection foreground (Charmtone Hazy).
    pub selection_fg: Rgb,
    /// Selection background (Charmtone Charcoal).
    pub selection_bg: Rgb,
    /// Info notice accent (Charmtone Malibu).
    pub notice_info: Rgb,
    /// Success / progress notice accent (Charmtone Julep).
    pub notice_success: Rgb,
    /// Error notice accent (Charmtone Coral).
    pub notice_error: Rgb,
    /// Caret foreground (Charmtone Butter).
    pub cursor_fg: Rgb,
    /// Modal and prompt gradient end, a lighter purple than the status-row end so a
    /// bold title stays legible on Pepper (Charmtone Hazy). Start is `title_gradient_start`.
    pub modal_gradient_end: Rgb,
    /// Prompt / modal / menu border foreground (Charmtone Hazy).
    pub modal_border_fg: Rgb,
    /// Prompt / modal title foreground, flat (Charmtone Butter).
    pub modal_title_fg: Rgb,
    /// Prompt / modal body text (Charmtone Smoke).
    pub modal_body_fg: Rgb,
    /// Prompt / modal hint line (Charmtone Squid).
    pub modal_hint_fg: Rgb,
    /// Option-row background, one step above Pepper (Charmtone BBQ).
    pub modal_option_bg: Rgb,
    /// Option key letter, drawn bold (Charmtone Zest).
    pub modal_option_key_fg: Rgb,
    /// Option label text (Charmtone Ash).
    pub modal_option_label_fg: Rgb,
    /// Destructive option accent (Charmtone Coral, the error role).
    pub modal_danger_fg: Rgb,
    /// Secondary option label such as Cancel (Charmtone Squid).
    pub modal_muted_fg: Rgb,
    /// Selected menu row foreground (Charmtone Butter).
    pub modal_selected_fg: Rgb,
    /// Selected menu row background (Charmtone Charple).
    pub modal_selected_bg: Rgb,
    /// ATX heading foregrounds, `#` level 1 through 6 (Charmtone Malibu … Squid).
    pub markdown_heading_fg: [Rgb; 6],
    /// Inline link label text (Charmtone Guac).
    pub markdown_link_text_fg: Rgb,
    /// Inline / fenced code foreground (Charmtone Coral).
    pub markdown_code_fg: Rgb,
    /// Inline / fenced code background (Charmtone Charcoal).
    pub markdown_code_bg: Rgb,
    /// Diagram node outline (Charmtone Guppy).
    pub diagram_node_border_fg: Rgb,
    /// Diagram node label text (Charmtone Butter).
    pub diagram_node_text_fg: Rgb,
    /// Diagram edge lines (Charmtone Squid).
    pub diagram_edge_fg: Rgb,
    /// Diagram edge labels (Charmtone Zest).
    pub diagram_edge_label_fg: Rgb,
    /// Diagram subgraph outline (Charmtone Hazy).
    pub diagram_subgraph_border_fg: Rgb,
    /// Diagram subgraph title (Charmtone Blush).
    pub diagram_subgraph_title_fg: Rgb,
    /// Diagram arrowheads (Charmtone Julep).
    pub diagram_arrow_fg: Rgb,
}

/// sRGB triplet for theme roles and gradient math.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl Rgb {
    /// Construct an sRGB colour.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// How foreground/background colours are encoded on the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// 24-bit foreground/background sequences.
    TrueColor,
    /// xterm 256-colour cube approximation.
    Indexed256,
    /// The terminal's own 16 colours: flat roles, no gradients.
    Indexed16,
    /// No colour attributes (`NO_COLOR` or policy).
    Disabled,
}

impl Theme {
    /// Resolve the configured visual theme to its rendering roles.
    #[must_use]
    pub const fn for_config(config: crate::config::Theme) -> Self {
        match config {
            crate::config::Theme::Dark => Self::charmtone_pantera(),
            crate::config::Theme::Light => Self {
                title_gradient_start: Rgb::new(0x80, 0x20, 0x90),
                title_gradient_end: Rgb::new(0x30, 0x40, 0xA0),
                status_row_bg: Rgb::new(0xF5, 0xF3, 0xF7),
                gutter_fg: Rgb::new(0x56, 0x54, 0x60),
                selection_fg: Rgb::new(0x21, 0x15, 0x4F),
                selection_bg: Rgb::new(0xD5, 0xCC, 0xF5),
                notice_info: Rgb::new(0x00, 0x50, 0x95),
                notice_success: Rgb::new(0x00, 0x68, 0x43),
                notice_error: Rgb::new(0xA0, 0x15, 0x35),
                cursor_fg: Rgb::new(0x1C, 0x1A, 0x22),
                modal_gradient_end: Rgb::new(0x30, 0x40, 0xA0),
                modal_border_fg: Rgb::new(0x5C, 0x37, 0xA0),
                modal_title_fg: Rgb::new(0x1C, 0x1A, 0x22),
                modal_body_fg: Rgb::new(0x30, 0x2D, 0x38),
                modal_hint_fg: Rgb::new(0x59, 0x56, 0x63),
                modal_option_bg: Rgb::new(0xE7, 0xE3, 0xEC),
                modal_option_key_fg: Rgb::new(0x50, 0x40, 0x00),
                modal_option_label_fg: Rgb::new(0x30, 0x2D, 0x38),
                modal_danger_fg: Rgb::new(0xA0, 0x15, 0x35),
                modal_muted_fg: Rgb::new(0x59, 0x56, 0x63),
                modal_selected_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                modal_selected_bg: Rgb::new(0x5C, 0x37, 0xA0),
                markdown_heading_fg: [
                    Rgb::new(0x00, 0x50, 0x95),
                    Rgb::new(0x42, 0x3E, 0xA0),
                    Rgb::new(0x00, 0x68, 0x43),
                    Rgb::new(0x70, 0x55, 0x00),
                    Rgb::new(0x92, 0x2A, 0x66),
                    Rgb::new(0x59, 0x56, 0x63),
                ],
                markdown_link_text_fg: Rgb::new(0x00, 0x68, 0x43),
                markdown_code_fg: Rgb::new(0xA0, 0x15, 0x35),
                markdown_code_bg: Rgb::new(0xE7, 0xE3, 0xEC),
                diagram_node_border_fg: Rgb::new(0x42, 0x3E, 0xA0),
                diagram_node_text_fg: Rgb::new(0x1C, 0x1A, 0x22),
                diagram_edge_fg: Rgb::new(0x59, 0x56, 0x63),
                diagram_edge_label_fg: Rgb::new(0x70, 0x55, 0x00),
                diagram_subgraph_border_fg: Rgb::new(0x5C, 0x37, 0xA0),
                diagram_subgraph_title_fg: Rgb::new(0x92, 0x2A, 0x66),
                diagram_arrow_fg: Rgb::new(0x00, 0x68, 0x43),
            },
            crate::config::Theme::HighContrast => Self {
                title_gradient_start: Rgb::new(0xFF, 0xFF, 0x00),
                title_gradient_end: Rgb::new(0xFF, 0xFF, 0xFF),
                status_row_bg: Rgb::new(0, 0, 0),
                gutter_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                selection_fg: Rgb::new(0, 0, 0),
                selection_bg: Rgb::new(0xFF, 0xFF, 0),
                notice_info: Rgb::new(0, 0xFF, 0xFF),
                notice_success: Rgb::new(0, 0xFF, 0),
                notice_error: Rgb::new(0xFF, 0x80, 0x80),
                cursor_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                modal_gradient_end: Rgb::new(0xFF, 0xFF, 0xFF),
                modal_border_fg: Rgb::new(0xFF, 0xFF, 0),
                modal_title_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                modal_body_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                modal_hint_fg: Rgb::new(0xFF, 0xFF, 0),
                modal_option_bg: Rgb::new(0, 0, 0),
                modal_option_key_fg: Rgb::new(0xFF, 0xFF, 0),
                modal_option_label_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                modal_danger_fg: Rgb::new(0xFF, 0x80, 0x80),
                modal_muted_fg: Rgb::new(0xFF, 0xFF, 0),
                modal_selected_fg: Rgb::new(0, 0, 0),
                modal_selected_bg: Rgb::new(0xFF, 0xFF, 0),
                markdown_heading_fg: [Rgb::new(0, 0xFF, 0xFF); 6],
                markdown_link_text_fg: Rgb::new(0, 0xFF, 0),
                markdown_code_fg: Rgb::new(0xFF, 0xFF, 0),
                markdown_code_bg: Rgb::new(0, 0, 0),
                diagram_node_border_fg: Rgb::new(0, 0xFF, 0xFF),
                diagram_node_text_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                diagram_edge_fg: Rgb::new(0xFF, 0xFF, 0xFF),
                diagram_edge_label_fg: Rgb::new(0xFF, 0xFF, 0),
                diagram_subgraph_border_fg: Rgb::new(0, 0xFF, 0xFF),
                diagram_subgraph_title_fg: Rgb::new(0xFF, 0xFF, 0),
                diagram_arrow_fg: Rgb::new(0, 0xFF, 0),
            },
        }
    }

    /// Crush **Charmtone Pantera** (`charmtoneOpts` in crush `themes.go`).
    #[must_use]
    pub const fn charmtone_pantera() -> Self {
        Self {
            // Header logo gradient: secondary (Dolly) → primary (Charple).
            title_gradient_start: Rgb::new(0xFF, 0x60, 0xFF), // charmtone.Dolly #FF60FF
            title_gradient_end: Rgb::new(0x6B, 0x50, 0xFF),   // charmtone.Charple #6B50FF
            status_row_bg: Rgb::new(0x20, 0x1F, 0x26),        // charmtone.Pepper #201F26
            gutter_fg: Rgb::new(0x4D, 0x4C, 0x57),            // charmtone.Iron #4D4C57
            selection_fg: Rgb::new(0x8B, 0x75, 0xFF),         // charmtone.Hazy #8B75FF
            selection_bg: Rgb::new(0x3A, 0x39, 0x43),         // charmtone.Charcoal #3A3943
            notice_info: Rgb::new(0x00, 0xA4, 0xFF),          // charmtone.Malibu #00A4FF
            notice_success: Rgb::new(0x00, 0xFF, 0xB2),       // charmtone.Julep #00FFB2
            notice_error: Rgb::new(0xFF, 0x57, 0x7D),         // charmtone.Coral #FF577D
            cursor_fg: Rgb::new(0xFF, 0xFA, 0xF1),            // charmtone.Butter #FFFAF1
            modal_gradient_end: Rgb::new(0x8B, 0x75, 0xFF),   // charmtone.Hazy #8B75FF
            modal_border_fg: Rgb::new(0x8B, 0x75, 0xFF),      // charmtone.Hazy #8B75FF
            modal_title_fg: Rgb::new(0xFF, 0xFA, 0xF1),       // charmtone.Butter #FFFAF1
            modal_body_fg: Rgb::new(0xBF, 0xBC, 0xC8),        // charmtone.Smoke #BFBCC8
            modal_hint_fg: Rgb::new(0x85, 0x83, 0x92),        // charmtone.Squid #858392
            modal_option_bg: Rgb::new(0x2D, 0x2C, 0x35),      // charmtone.BBQ #2D2C35
            modal_option_key_fg: Rgb::new(0xE8, 0xFE, 0x96),  // charmtone.Zest #E8FE96
            modal_option_label_fg: Rgb::new(0xDF, 0xDB, 0xDD), // charmtone.Ash #DFDBDD
            modal_danger_fg: Rgb::new(0xFF, 0x57, 0x7D),      // charmtone.Coral #FF577D
            modal_muted_fg: Rgb::new(0x85, 0x83, 0x92),       // charmtone.Squid #858392
            modal_selected_fg: Rgb::new(0xFF, 0xFA, 0xF1),    // charmtone.Butter #FFFAF1
            modal_selected_bg: Rgb::new(0x6B, 0x50, 0xFF),    // charmtone.Charple #6B50FF
            markdown_heading_fg: [
                Rgb::new(0x00, 0xA4, 0xFF), // Malibu
                Rgb::new(0x72, 0x72, 0xFF), // Guppy
                Rgb::new(0x00, 0xFF, 0xB2), // Julep
                Rgb::new(0xE8, 0xFE, 0x96), // Zest
                Rgb::new(0xFF, 0x87, 0xD7), // Blush
                Rgb::new(0x85, 0x83, 0x92), // Squid
            ],
            markdown_link_text_fg: Rgb::new(0x12, 0xC7, 0x8F), // Guac
            markdown_code_fg: Rgb::new(0xFF, 0x57, 0x7D),      // Coral (notice_error)
            markdown_code_bg: Rgb::new(0x3A, 0x39, 0x43),      // Charcoal
            diagram_node_border_fg: Rgb::new(0x72, 0x72, 0xFF), // Guppy
            diagram_node_text_fg: Rgb::new(0xFF, 0xFA, 0xF1),  // Butter
            diagram_edge_fg: Rgb::new(0x85, 0x83, 0x92),       // Squid
            diagram_edge_label_fg: Rgb::new(0xE8, 0xFE, 0x96), // Zest
            diagram_subgraph_border_fg: Rgb::new(0x8B, 0x75, 0xFF), // Hazy
            diagram_subgraph_title_fg: Rgb::new(0xFF, 0x87, 0xD7), // Blush
            diagram_arrow_fg: Rgb::new(0x00, 0xFF, 0xB2),      // Julep
        }
    }
}

/// Whether the process environment disables colour: `NO_COLOR` set to a
/// non-empty value (no-color.org; an empty value counts as unset).
#[must_use]
pub fn colors_disabled_by_env() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

/// Resolve colour mode: `NO_COLOR` wins, then truecolor capability, else 256-colour cube.
///
/// Reads only the frame's capability tokens and `NO_COLOR`; the interactive loop
/// uses [`detect_color_mode`] to also honour `COLORTERM` and `TERM`.
#[must_use]
pub fn color_mode(caps: &CapabilitySet) -> ColorMode {
    if colors_disabled_by_env() {
        return ColorMode::Disabled;
    }
    if caps.tokens().any(|token| token == "truecolor") {
        ColorMode::TrueColor
    } else {
        ColorMode::Indexed256
    }
}

/// The environment facts that decide how many colours a terminal gets.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColorEnv {
    /// `NO_COLOR` is set to a non-empty value.
    pub no_color: bool,
    /// The `COLORTERM` value, if set.
    pub colorterm: Option<String>,
    /// The `TERM` value, if set.
    pub term: Option<String>,
}

impl ColorEnv {
    /// The facts as this process sees them.
    #[must_use]
    pub fn from_process() -> Self {
        Self {
            no_color: colors_disabled_by_env(),
            colorterm: std::env::var("COLORTERM").ok(),
            term: std::env::var("TERM").ok(),
        }
    }
}

/// `TERM` values of terminals that really have 16 colours or fewer.
const SIXTEEN_COLOUR_TERMS: [&str; 8] = [
    "linux",
    "vt100",
    "vt102",
    "vt220",
    "ansi",
    "cons25",
    "rxvt",
    "xterm-color",
];

/// Resolve the colour tier (editxr #490): `NO_COLOR` (non-empty) and `TERM=dumb`
/// mean no colour; `COLORTERM=truecolor|24bit` or a `truecolor` capability token
/// is 24-bit; an unset `TERM` means no colour; a `TERM` that names a 16-colour
/// terminal is 16-colour; everything else (screen, tmux, xterm-256color, ...) is
/// the 256-colour cube.
#[must_use]
pub fn detect_color_mode(caps: &CapabilitySet, env: &ColorEnv) -> ColorMode {
    if env.no_color || env.term.as_deref() == Some("dumb") {
        return ColorMode::Disabled;
    }
    let colorterm = env.colorterm.as_deref().unwrap_or("").to_ascii_lowercase();
    if colorterm == "truecolor" || colorterm == "24bit" || caps.tokens().any(|t| t == "truecolor") {
        return ColorMode::TrueColor;
    }
    if env.term.is_none() {
        return ColorMode::Disabled;
    }
    if env
        .term
        .as_deref()
        .is_some_and(|term| SIXTEEN_COLOUR_TERMS.contains(&term))
    {
        return ColorMode::Indexed16;
    }
    ColorMode::Indexed256
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    let t = t.clamp(0.0, 1.0);
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8
}

/// Per-channel linear blend of `from` to `to` at cell `column` of a run `width`
/// cells wide: `from` at column 0, `to` at the last column, and `from` for a run
/// of one cell. A column past the end clamps to `to`. Pure, so the gradient is
/// the same for a title, a border and the status row.
#[must_use]
pub fn lerp_rgb(from: Rgb, to: Rgb, column: u16, width: u16) -> Rgb {
    if width <= 1 {
        return from;
    }
    let t = f32::from(column.min(width - 1)) / f32::from(width - 1);
    Rgb::new(
        lerp_u8(from.r, to.r, t),
        lerp_u8(from.g, to.g, t),
        lerp_u8(from.b, to.b, t),
    )
}

/// Linear RGB blend for column `column` across `width` using the theme title gradient endpoints.
#[must_use]
pub fn gradient_rgb(theme: &Theme, column: u16, width: u16) -> Rgb {
    lerp_rgb(
        theme.title_gradient_start,
        theme.title_gradient_end,
        column,
        width,
    )
}

fn ansi256_cube_level(channel: u8) -> u16 {
    ((u16::from(channel) * 5 + 127) / 255).min(5)
}

/// Map an sRGB triplet to the xterm 256-colour cube (6×6×6 + grey ramp).
#[must_use]
pub fn rgb_to_ansi256(rgb: Rgb) -> u8 {
    let Rgb { r, g, b } = rgb;
    if r == g && g == b {
        if r < 8 {
            return 16;
        }
        if r >= 248 {
            return 231;
        }
        let step = ((u16::from(r) - 8 + 5) / 10).min(23);
        #[allow(clippy::cast_possible_truncation)]
        return (232 + step) as u8;
    }
    let ri = ansi256_cube_level(r);
    let gi = ansi256_cube_level(g);
    let bi = ansi256_cube_level(b);
    #[allow(clippy::cast_possible_truncation)]
    let index = (16 + 36 * ri + 6 * gi + bi) as u8;
    index
}

/// Map an sRGB triplet to the xterm 256-colour grey ramp (232..=255) by its mean.
///
/// The 6x6x6 cube has no step between Pepper and Charmtone BBQ (both land on
/// cube index 59), so surfaces that need a dark step above Pepper use the ramp.
#[must_use]
pub fn rgb_to_ansi256_grey(rgb: Rgb) -> u8 {
    let mean = (u16::from(rgb.r) + u16::from(rgb.g) + u16::from(rgb.b)) / 3;
    if mean < 8 {
        return 16;
    }
    if mean >= 248 {
        return 231;
    }
    #[allow(clippy::cast_possible_truncation)]
    let step = ((mean - 8 + 5) / 10).min(23) as u8;
    232 + step
}

/// The standard xterm 16-colour palette, as `(r, g, b)` per slot.
const ANSI16_RGB: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (205, 0, 0),
    (0, 205, 0),
    (205, 205, 0),
    (0, 0, 238),
    (205, 0, 205),
    (0, 205, 205),
    (229, 229, 229),
    (127, 127, 127),
    (255, 0, 0),
    (0, 255, 0),
    (255, 255, 0),
    (92, 92, 255),
    (255, 0, 255),
    (0, 255, 255),
    (255, 255, 255),
];

/// Map an sRGB triplet to the nearest of the terminal's 16 colours.
#[must_use]
pub fn rgb_to_ansi16(rgb: Rgb) -> u8 {
    let dist = |(r, g, b): (u8, u8, u8)| {
        let d = |a: u8, b: u8| i32::from(a) - i32::from(b);
        d(rgb.r, r).pow(2) + d(rgb.g, g).pow(2) + d(rgb.b, b).pow(2)
    };
    let mut best = (0u8, i32::MAX);
    for (slot, entry) in (0u8..).zip(ANSI16_RGB) {
        let score = dist(entry);
        if score < best.1 {
            best = (slot, score);
        }
    }
    best.0
}

/// Map a theme RGB value to a terminal [`Color`] for the active [`ColorMode`].
#[must_use]
pub fn rgb_to_color(rgb: Rgb, mode: ColorMode) -> Color {
    match mode {
        ColorMode::Disabled => Color::Default,
        ColorMode::TrueColor => Color::Rgb(rgb.r, rgb.g, rgb.b),
        ColorMode::Indexed256 => Color::Indexed(rgb_to_ansi256(rgb)),
        ColorMode::Indexed16 => Color::Indexed(rgb_to_ansi16(rgb)),
    }
}

/// Char columns of `message` inside the bracketed notice inner region only.
fn notice_inner_from_message(
    rendered: &str,
    message: &str,
    notice_inner: (usize, usize),
) -> Option<(usize, usize)> {
    let (region_start, region_end) = notice_inner;
    if region_start >= region_end {
        return None;
    }
    let region: String = rendered
        .chars()
        .skip(region_start)
        .take(region_end - region_start)
        .collect();
    if let Some(rel_byte) = region.find(message) {
        let rel_char = region[..rel_byte].chars().count();
        let char_start = region_start + rel_char;
        return Some((char_start, char_start + message.chars().count()));
    }
    let msg_chars: Vec<char> = message.chars().collect();
    for skip in 1..msg_chars.len() {
        let suffix: String = msg_chars[skip..].iter().collect();
        if let Some(rel_byte) = region.find(&suffix) {
            let rel_char = region[..rel_byte].chars().count();
            let char_start = region_start + rel_char;
            return Some((char_start, char_start + suffix.chars().count()));
        }
    }
    None
}

fn is_dirty_plus_marker(chars: &[char], open: usize) -> bool {
    open + 2 < chars.len() && chars[open + 1] == '+' && chars[open + 2] == ']'
}

/// Balanced `[` … `]` inner columns when the pair closes before `max_close` (exclusive).
fn balanced_inner_through(chars: &[char], open: usize, max_close: usize) -> Option<(usize, usize)> {
    if open >= chars.len() || chars[open] != '[' {
        return None;
    }
    let inner_start = open + 1;
    let mut depth = 1usize;
    let end_bound = max_close.min(chars.len().saturating_sub(1));
    for (j, ch) in chars
        .iter()
        .enumerate()
        .take(end_bound + 1)
        .skip(inner_start)
    {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some((inner_start, j));
                }
            }
            _ => {}
        }
    }
    None
}

/// Bracketed notice inner columns: first notice `[` through its closing `]`, or through the
/// final `]` when the message contains unmatched brackets (filenames, etc.).
fn notice_char_span_fallback(text: &str) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let last_close = chars.iter().rposition(|&c| c == ']')?;
    let mut first_open = None;
    for (i, ch) in chars.iter().enumerate().take(last_close) {
        if *ch == '[' && !is_dirty_plus_marker(&chars, i) {
            first_open = Some(i);
            break;
        }
    }
    let open = first_open?;
    let inner_start = open + 1;
    if let Some((start, end)) = balanced_inner_through(&chars, open, last_close) {
        if end == last_close {
            return Some((start, end));
        }
    }
    Some((inner_start, last_close))
}

fn notice_char_span(
    text: &str,
    notice_severity: Option<crate::status_bar::NotificationSeverity>,
    notice_message: Option<&str>,
) -> Option<(usize, usize)> {
    notice_severity?;
    let notice_inner = notice_char_span_fallback(text)?;
    if let Some(message) = notice_message {
        if let Some(span) = notice_inner_from_message(text, message, notice_inner) {
            return Some(span);
        }
    }
    Some(notice_inner)
}

/// One line-number gutter cell (Charmtone Iron foreground).
#[must_use]
pub fn gutter_label_cell(ch: char, theme: &Theme, mode: ColorMode) -> Cell {
    let mut buf = [0u8; 4];
    let mut cell = Cell::source(ch.encode_utf8(&mut buf), 1);
    cell.target = CellTarget::Synthetic;
    cell.fg = rgb_to_color(theme.gutter_fg, mode);
    cell.modifiers.dim = mode != ColorMode::Disabled;
    cell
}

/// Paint gutter labels into overlay cells (terminal composition reads these).
pub fn paint_gutter_theme(frame: &mut Frame, theme: &Theme, mode: ColorMode) {
    let Some((gutter_width, label_count)) = frame
        .line_numbers()
        .map(|gutter| (gutter.width, gutter.labels.len()))
    else {
        return;
    };
    let offset = gutter_width.min(frame.width());
    for row_idx in 0..label_count {
        let Some(line_num) = frame
            .line_numbers()
            .and_then(|gutter| gutter.labels.get(row_idx).copied().flatten())
        else {
            continue;
        };
        #[allow(clippy::cast_possible_truncation)]
        let row = row_idx as u16;
        let label_text = format!(
            "{line_num:>digits$} ",
            digits = usize::from(gutter_width.saturating_sub(1))
        );
        for (col, ch) in label_text.chars().take(usize::from(offset)).enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let col = col as u16;
            let cell = gutter_label_cell(ch, theme, mode);
            let _ = frame.set_overlay_cell(CellPosition { row, col }, cell);
        }
    }
}

/// Apply the theme selection role to covered glyphs (Hazy on Charcoal, no reverse video).
pub fn apply_selection_style(glyph: &mut ProjectedGlyph, theme: &Theme, mode: ColorMode) {
    if mode == ColorMode::Disabled {
        glyph.fg = Color::Default;
        glyph.bg = Color::Default;
        glyph.modifiers.reverse = true;
        return;
    }
    glyph.modifiers.reverse = false;
    glyph.fg = rgb_to_color(theme.selection_fg, mode);
    glyph.bg = rgb_to_color(theme.selection_bg, mode);
}

/// Highlight the active Find needle on the caret line (Malibu when colour is enabled).
pub fn apply_find_match_style(glyph: &mut ProjectedGlyph, theme: &Theme, mode: ColorMode) {
    if mode == ColorMode::Disabled {
        glyph.fg = Color::Default;
        glyph.bg = Color::Default;
        glyph.modifiers.reverse = true;
        return;
    }
    glyph.fg = find_match_fg(theme, mode);
}

/// Style a modal / prompt overlay text cell with the title or body role.
///
/// Kept for callers that only know "title or not"; the prompt renderers use
/// [`crate::modal_theme::classify_modal_lines`] and [`crate::modal_theme::modal_style`]
/// to give every stretch of a line its own role (editxr #470).
pub fn style_modal_text_cell(cell: &mut Cell, theme: &Theme, mode: ColorMode, title_row: bool) {
    use crate::modal_theme::{modal_style, ModalRole};
    let role = if title_row {
        ModalRole::Title
    } else {
        ModalRole::Body
    };
    let style = modal_style(theme, mode, role);
    cell.fg = style.fg;
    cell.bg = style.bg;
    cell.modifiers = style.modifiers;
}

/// Foreground for the active Find match in the document (Charmtone Malibu).
#[must_use]
pub fn find_match_fg(theme: &Theme, mode: ColorMode) -> Color {
    rgb_to_color(theme.notice_info, mode)
}

/// Legacy 256-colour cube index used by markdown projection before S3 theming.
const LEGACY_CODE_BG_INDEX: u8 = 236;

fn glyph_has_legacy_code_bg(glyph: &ProjectedGlyph) -> bool {
    matches!(glyph.bg, Color::Indexed(LEGACY_CODE_BG_INDEX))
}

/// Re-colour projected markdown glyphs with Charmtone Pantera roles (#298 S3).
pub fn apply_markdown_accent_theme(
    glyphs: &mut [ProjectedGlyph],
    kind: LineKind,
    line: &str,
    theme: &Theme,
    mode: ColorMode,
) {
    // Colour is an additional cue, not the only hierarchy: these attributes
    // remain visible with NO_COLOR and preserve every source/glyph coordinate.
    if let Some(level) = kind.heading_level() {
        for glyph in glyphs.iter_mut() {
            glyph.modifiers.bold = level <= 3;
            glyph.modifiers.underline = matches!(level, 1 | 4 | 5);
            glyph.modifiers.italic = matches!(level, 3 | 5 | 6);
        }
    }
    if mode == ColorMode::Disabled {
        for glyph in glyphs.iter_mut() {
            glyph.fg = Color::Default;
            glyph.bg = Color::Default;
        }
        return;
    }
    let code_colours = (
        rgb_to_color(theme.markdown_code_fg, mode),
        rgb_to_color(theme.markdown_code_bg, mode),
    );
    match kind {
        LineKind::Heading(level) | LineKind::SetextHeading(level) => {
            let idx = usize::from(level.max(1) - 1).min(theme.markdown_heading_fg.len() - 1);
            let fg = rgb_to_color(theme.markdown_heading_fg[idx], mode);
            for glyph in glyphs.iter_mut() {
                glyph.fg = fg;
                glyph.bg = Color::Default;
            }
        }
        LineKind::FenceDelimiter | LineKind::CodeBody => {
            for glyph in glyphs.iter_mut() {
                glyph.fg = Color::Default;
                glyph.bg = code_colours.1;
            }
        }
        _ => {
            for glyph in glyphs.iter_mut() {
                if glyph_has_legacy_code_bg(glyph) {
                    glyph.fg = code_colours.0;
                    glyph.bg = code_colours.1;
                }
            }
            let link_fg = rgb_to_color(theme.markdown_link_text_fg, mode);
            // Reference links, bare URLs and inline images are marked by the
            // projection with `LINK_FG` (it knows the document's definitions).
            for glyph in glyphs.iter_mut() {
                if glyph.fg == Color::Indexed(LINK_FG) {
                    glyph.fg = link_fg;
                    glyph.modifiers.bold = true;
                }
            }
            for link in parse_links_in_line(line) {
                let label_start = link.span.start + 1;
                let label_end = label_start + link.text.len();
                for glyph in glyphs.iter_mut() {
                    if glyph.source_col >= label_start && glyph.source_col < label_end {
                        glyph.fg = link_fg;
                        glyph.modifiers.bold = true;
                    }
                }
            }
        }
    }
}

/// Paint the bottom status/title chrome row (#298 S1).
#[allow(clippy::too_many_arguments)]
pub fn paint_status_row(
    frame: &mut Frame,
    row: u16,
    width: u16,
    text: &str,
    notice_severity: Option<crate::status_bar::NotificationSeverity>,
    notice_message: Option<&str>,
    theme: &Theme,
    mode: ColorMode,
) {
    let notice_range = notice_char_span(text, notice_severity, notice_message);
    let bg = rgb_to_color(theme.status_row_bg, mode);
    // The notice span is in chars; columns follow display width (#279).
    let fg_at = |col: u16, char_idx: usize| -> Color {
        if mode == ColorMode::Disabled {
            return Color::Default;
        }
        if let Some((start, end)) = notice_range {
            if char_idx >= start && char_idx < end {
                let accent = match notice_severity {
                    Some(crate::status_bar::NotificationSeverity::Error) => theme.notice_error,
                    Some(crate::status_bar::NotificationSeverity::Progress) => theme.notice_success,
                    _ => theme.notice_info,
                };
                return rgb_to_color(accent, mode);
            }
        }
        if mode == ColorMode::Indexed16 {
            // Sixteen colours cannot hold a gradient: one flat accent.
            return rgb_to_color(theme.title_gradient_start, mode);
        }
        rgb_to_color(gradient_rgb(theme, col, width), mode)
    };
    let paint = |frame: &mut Frame, col: u16, glyph: &str, cols: u8, char_idx: usize| {
        let mut cell = if cols == 0 {
            let mut blank = Cell::blank();
            blank.width = 0;
            blank
        } else {
            Cell::source(glyph, cols)
        };
        cell.modifiers = Modifiers::default();
        cell.bg = bg;
        cell.fg = fg_at(col, char_idx);
        let _ = frame.set_cell(CellPosition { row, col }, cell);
    };
    // One cell per display cluster (#279): a wide cluster takes two columns, its second
    // a 0-column continuation; one whose second column would be off the row is a blank.
    let w = usize::from(width);
    let mut col = 0usize;
    let mut char_idx = 0usize;
    for (_, cluster, cols) in display_clusters(text) {
        if col >= w {
            break;
        }
        #[allow(clippy::cast_possible_truncation)]
        let c = col as u16;
        if cols >= 2 && col + 1 >= w {
            paint(frame, c, " ", 1, char_idx);
        } else {
            paint(frame, c, cluster, cols.max(1), char_idx);
            if cols >= 2 {
                paint(frame, c + 1, " ", 0, char_idx);
            }
        }
        col += usize::from(cols.max(1));
        char_idx += cluster.chars().count();
    }
    while col < w {
        #[allow(clippy::cast_possible_truncation)]
        paint(frame, col as u16, " ", 1, char_idx);
        col += 1;
        char_idx += 1;
    }
}
