//! The Charm pink-to-purple gradient (editxr #490): the pure interpolation,
//! the capability tiers and the flat fallbacks.

use editxr_core::frame::{CapabilitySet, Color};
use editxr_core::modal_theme::{modal_cell_style, modal_style, ModalRole};
use editxr_core::theme::{
    detect_color_mode, lerp_rgb, rgb_to_ansi256, ColorEnv, ColorMode, Rgb, Theme,
};

const PINK: Rgb = Rgb::new(0xFF, 0x60, 0xFF);
const PURPLE: Rgb = Rgb::new(0x8B, 0x75, 0xFF);

// traceability: untraced - #490 the interpolation hits both stops exactly.
#[test]
fn lerp_hits_both_endpoints_and_the_midpoint() {
    assert_eq!(lerp_rgb(PINK, PURPLE, 0, 11), PINK);
    assert_eq!(lerp_rgb(PINK, PURPLE, 10, 11), PURPLE);
    let mid = lerp_rgb(PINK, PURPLE, 5, 11);
    assert_eq!(mid, Rgb::new(0xC5, 0x6B, 0xFF)); // (255+139)/2, (96+117)/2 rounded, 255
}

// traceability: untraced - #490 width 1 and width 2 are well defined.
#[test]
fn lerp_handles_width_one_and_two() {
    assert_eq!(lerp_rgb(PINK, PURPLE, 0, 1), PINK);
    assert_eq!(lerp_rgb(PINK, PURPLE, 0, 0), PINK);
    assert_eq!(lerp_rgb(PINK, PURPLE, 0, 2), PINK);
    assert_eq!(lerp_rgb(PINK, PURPLE, 1, 2), PURPLE);
    assert_eq!(lerp_rgb(PINK, PURPLE, 9, 2), PURPLE, "past the end clamps");
}

// traceability: untraced - #490 the red channel falls monotonically from pink to purple.
#[test]
fn lerp_is_monotone_per_channel() {
    let mut last = lerp_rgb(PINK, PURPLE, 0, 40);
    for col in 1..40 {
        let now = lerp_rgb(PINK, PURPLE, col, 40);
        assert!(now.r <= last.r && now.g >= last.g, "col {col}");
        last = now;
    }
}

// traceability: untraced - #490 truecolor draws a per-cell gradient on a title; the stops are theme roles.
#[test]
fn truecolor_title_cells_interpolate_between_the_theme_stops() {
    let theme = Theme::charmtone_pantera();
    let first = modal_cell_style(&theme, ColorMode::TrueColor, ModalRole::Title, 0, 20);
    let last = modal_cell_style(&theme, ColorMode::TrueColor, ModalRole::Title, 19, 20);
    let mid = modal_cell_style(&theme, ColorMode::TrueColor, ModalRole::Title, 10, 20);
    let rgb = |c: Color| match c {
        Color::Rgb(r, g, b) => Rgb::new(r, g, b),
        o => panic!("{o:?}"),
    };
    assert_eq!(rgb(first.fg), theme.title_gradient_start);
    assert_eq!(rgb(last.fg), theme.modal_gradient_end);
    assert_ne!(first.fg, mid.fg);
    assert_ne!(mid.fg, last.fg);
    assert!(first.modifiers.bold);
    assert_eq!(first.bg, last.bg, "only the foreground runs the gradient");
}

// traceability: untraced - #490 the top border carries the gradient, side borders stay flat.
#[test]
fn only_the_top_border_runs_the_gradient() {
    let theme = Theme::charmtone_pantera();
    let a = modal_cell_style(&theme, ColorMode::TrueColor, ModalRole::BorderTop, 0, 30);
    let b = modal_cell_style(&theme, ColorMode::TrueColor, ModalRole::BorderTop, 29, 30);
    assert_ne!(a.fg, b.fg);
    let c = modal_cell_style(&theme, ColorMode::TrueColor, ModalRole::Border, 0, 30);
    let d = modal_cell_style(&theme, ColorMode::TrueColor, ModalRole::Border, 29, 30);
    assert_eq!(c.fg, d.fg);
}

// traceability: untraced - #490 a 256-colour terminal gets the cube index nearest each interpolated cell.
#[test]
fn indexed256_uses_the_nearest_cube_index_per_cell() {
    let theme = Theme::charmtone_pantera();
    let width = 24u16;
    let mut seen = std::collections::BTreeSet::new();
    for col in 0..width {
        let got = modal_cell_style(&theme, ColorMode::Indexed256, ModalRole::Title, col, width);
        let want = rgb_to_ansi256(lerp_rgb(
            theme.title_gradient_start,
            theme.modal_gradient_end,
            col,
            width,
        ));
        assert_eq!(got.fg, Color::Indexed(want), "col {col}");
        seen.insert(want);
    }
    assert!(
        seen.len() >= 2,
        "the approximation still moves between stops"
    );
    let first = modal_cell_style(&theme, ColorMode::Indexed256, ModalRole::Title, 0, width);
    assert_eq!(
        first.fg,
        Color::Indexed(rgb_to_ansi256(theme.title_gradient_start))
    );
}

// traceability: untraced - #490 16-colour and NO_COLOR keep one flat role per cell.
#[test]
fn sixteen_colour_and_no_color_are_flat() {
    let theme = Theme::charmtone_pantera();
    for role in [ModalRole::Title, ModalRole::BorderTop] {
        for mode in [ColorMode::Indexed16, ColorMode::Disabled] {
            let a = modal_cell_style(&theme, mode, role, 0, 30);
            let b = modal_cell_style(&theme, mode, role, 29, 30);
            assert_eq!(a, b, "{role:?} {mode:?} must not vary by column");
            assert_eq!(a, modal_style(&theme, mode, role));
        }
    }
    let flat = modal_style(&theme, ColorMode::Disabled, ModalRole::Title);
    assert_eq!((flat.fg, flat.bg), (Color::Default, Color::Default));
    assert!(flat.modifiers.bold);
    assert!(matches!(
        modal_style(&theme, ColorMode::Indexed16, ModalRole::Title).fg,
        Color::Indexed(n) if n < 16
    ));
}

fn env(no_color: bool, colorterm: Option<&str>, term: Option<&str>) -> ColorEnv {
    ColorEnv {
        no_color,
        colorterm: colorterm.map(str::to_owned),
        term: term.map(str::to_owned),
    }
}

// traceability: untraced - #490 capability detection: COLORTERM, TERM, NO_COLOR and the capability token.
#[test]
fn colour_mode_detection_follows_colorterm_term_and_no_color() {
    let none = CapabilitySet::none();
    let tc = CapabilitySet::from_tokens(["truecolor"]);
    assert_eq!(
        detect_color_mode(&none, &env(false, Some("truecolor"), None)),
        ColorMode::TrueColor
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, Some("24bit"), Some("xterm-256color"))),
        ColorMode::TrueColor
    );
    assert_eq!(
        detect_color_mode(&tc, &env(false, None, None)),
        ColorMode::TrueColor
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, None, Some("xterm-256color"))),
        ColorMode::Indexed256
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, None, None)),
        ColorMode::Disabled,
        "an unset TERM gets no colour escapes"
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, None, Some("dumb"))),
        ColorMode::Disabled
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, None, Some("screen"))),
        ColorMode::Indexed256
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, None, Some("tmux-256color"))),
        ColorMode::Indexed256
    );
    assert_eq!(
        detect_color_mode(&tc, &env(false, Some("truecolor"), Some("dumb"))),
        ColorMode::Disabled
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, None, Some("xterm-kitty"))),
        ColorMode::Indexed256
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, None, Some("linux"))),
        ColorMode::Indexed16
    );
    assert_eq!(
        detect_color_mode(&none, &env(false, Some("yes"), Some("vt100"))),
        ColorMode::Indexed16
    );
    assert_eq!(
        detect_color_mode(&tc, &env(true, Some("truecolor"), Some("xterm-256color"))),
        ColorMode::Disabled
    );
}
