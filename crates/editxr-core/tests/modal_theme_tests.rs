//! Prompt / modal / menu theme roles (editxr #470): the role table, the strong
//! option-row contrast, the line classifier and the `NO_COLOR` distinctions.
//!
use editxr_core::frame::{Color, Modifiers};
use editxr_core::modal_theme::{
    classify_modal_lines, gradient_span, modal_style, ModalHints, ModalRole,
};
use editxr_core::theme::{ColorMode, Rgb, Theme};

const TIERS: [ColorMode; 3] = [
    ColorMode::TrueColor,
    ColorMode::Indexed256,
    ColorMode::Indexed16,
];

fn channel(c: u8) -> f64 {
    let v = f64::from(c) / 255.0;
    if v <= 0.03928 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(rgb: Rgb) -> f64 {
    0.2126 * channel(rgb.r) + 0.7152 * channel(rgb.g) + 0.0722 * channel(rgb.b)
}

fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn rgb_of(color: Color) -> Rgb {
    match color {
        Color::Rgb(r, g, b) => Rgb::new(r, g, b),
        other => panic!("expected a truecolor role, got {other:?}"),
    }
}

/// `(fg, bg, attributes)`; attributes count as a distinction only in the
/// 16-colour tier, where a dim slot 7 stands in for a missing grey.
fn pair(role: ModalRole, mode: ColorMode) -> (Color, Color, Modifiers) {
    let style = modal_style(&Theme::charmtone_pantera(), mode, role);
    let attrs = if mode == ColorMode::Indexed16 {
        style.modifiers
    } else {
        Modifiers::default()
    };
    (style.fg, style.bg, attrs)
}

// traceability: F-058 - configured modal roles retain their palette in the 16-colour tier.
#[test]
fn configured_modal_themes_use_their_own_ansi16_roles() {
    for config in [
        editxr_core::config::Theme::Light,
        editxr_core::config::Theme::HighContrast,
    ] {
        let theme = Theme::for_config(config);
        let style = modal_style(&theme, ColorMode::Indexed16, ModalRole::Body);
        assert_eq!(
            style.fg,
            editxr_core::theme::rgb_to_color(theme.modal_body_fg, ColorMode::Indexed16)
        );
        assert_eq!(
            style.bg,
            editxr_core::theme::rgb_to_color(theme.status_row_bg, ColorMode::Indexed16)
        );
    }
}

// traceability: F-058 - configured modal and status text remains legible against its surface.
#[test]
fn configured_theme_text_and_selection_have_accessible_contrast() {
    for config in [
        editxr_core::config::Theme::Light,
        editxr_core::config::Theme::HighContrast,
    ] {
        let theme = Theme::for_config(config);
        for (fg, bg) in [
            (theme.modal_body_fg, theme.status_row_bg),
            (theme.title_gradient_start, theme.status_row_bg),
            (theme.title_gradient_end, theme.status_row_bg),
            (theme.notice_success, theme.status_row_bg),
            (theme.notice_error, theme.status_row_bg),
            (theme.selection_fg, theme.selection_bg),
            (theme.modal_selected_fg, theme.modal_selected_bg),
        ] {
            assert!(contrast(fg, bg) >= 4.5, "{config:?}: {fg:?} on {bg:?}");
        }
    }
}

// traceability: untraced - #470 neighbouring prompt roles never share (fg, bg) in a colour tier.
#[test]
fn neighbouring_prompt_roles_differ_in_fg_or_bg_in_every_colour_tier() {
    use ModalRole::{
        Body, Border, BorderTop, DangerKey, DangerLabel, Hint, MutedKey, MutedLabel, OptionGap,
        OptionKey, OptionLabel, Selected, Title,
    };
    let neighbours = [
        (Title, Body),
        (Title, Border),
        (Title, BorderTop),
        (BorderTop, Body),
        (Body, Hint),
        (Body, Border),
        (Body, OptionLabel),
        (Body, OptionKey),
        (OptionKey, OptionLabel),
        (OptionKey, DangerKey),
        (OptionKey, MutedKey),
        (OptionLabel, DangerLabel),
        (OptionLabel, MutedLabel),
        (DangerKey, DangerLabel),
        (MutedKey, MutedLabel),
        (DangerLabel, MutedLabel),
        (OptionLabel, Selected),
        (OptionGap, Selected),
    ];
    for mode in TIERS {
        for (a, b) in neighbours {
            assert_ne!(
                pair(a, mode),
                pair(b, mode),
                "{a:?} and {b:?} share (fg, bg) in {mode:?}"
            );
        }
    }
}

// traceability: untraced - #470 every colour tier colours every role (nothing falls to the terminal default).
#[test]
fn every_role_is_coloured_in_every_colour_tier() {
    for mode in TIERS {
        for role in ModalRole::ALL {
            let (fg, bg, _) = pair(role, mode);
            assert_ne!(fg, Color::Default, "{role:?} fg in {mode:?}");
            assert_ne!(bg, Color::Default, "{role:?} bg in {mode:?}");
        }
    }
}

// traceability: untraced - #470 a clear luminance step between title, option row, body and hint.
#[test]
fn title_option_body_and_hint_step_down_in_luminance() {
    let t = |role| rgb_of(pair(role, ColorMode::TrueColor).0);
    let steps = [
        (ModalRole::Title, ModalRole::OptionLabel),
        (ModalRole::OptionLabel, ModalRole::Body),
        (ModalRole::Body, ModalRole::Hint),
    ];
    for (hi, lo) in steps {
        let (a, b) = (luminance(t(hi)), luminance(t(lo)));
        assert!(
            (a + 0.05) / (b + 0.05) >= 1.2,
            "{hi:?} ({a:.3}) must be clearly brighter than {lo:?} ({b:.3})"
        );
    }
}

// traceability: untraced - #470 the option row has strong contrast: bright key, normal label, danger and muted readable.
#[test]
fn option_row_has_strong_contrast_against_its_background() {
    let theme = Theme::charmtone_pantera();
    let bg = rgb_of(modal_style(&theme, ColorMode::TrueColor, ModalRole::OptionGap).bg);
    let pepper = rgb_of(modal_style(&theme, ColorMode::TrueColor, ModalRole::Body).bg);
    assert_ne!(bg, pepper, "the option row sits on a background step");
    let on_row = |role| {
        let s = modal_style(&theme, ColorMode::TrueColor, role);
        assert_eq!(
            rgb_of(s.bg),
            bg,
            "{role:?} sits on the option-row background"
        );
        contrast(rgb_of(s.fg), bg)
    };
    // A destructive key is a chip: dark letter on the error colour.
    let chip = modal_style(&theme, ColorMode::TrueColor, ModalRole::DangerKey);
    assert!(
        contrast(rgb_of(chip.fg), rgb_of(chip.bg)) >= 4.5,
        "danger key chip"
    );
    assert!(on_row(ModalRole::OptionKey) >= 7.0, "key letter");
    assert!(on_row(ModalRole::OptionLabel) >= 7.0, "label");
    assert!(on_row(ModalRole::DangerLabel) >= 4.4, "danger label");
    assert!(on_row(ModalRole::MutedLabel) >= 3.5, "muted label");
    let hint = modal_style(&theme, ColorMode::TrueColor, ModalRole::Hint);
    assert!(contrast(rgb_of(hint.fg), rgb_of(hint.bg)) >= 4.0, "hint");
    let body = modal_style(&theme, ColorMode::TrueColor, ModalRole::Body);
    assert!(contrast(rgb_of(body.fg), rgb_of(body.bg)) >= 7.0, "body");
}

// traceability: untraced - #470 option keys are bold, labels are not; destructive options use the error role.
#[test]
fn keys_are_bold_and_destructive_options_use_the_error_role() {
    let theme = Theme::charmtone_pantera();
    for mode in TIERS {
        assert!(
            modal_style(&theme, mode, ModalRole::OptionKey)
                .modifiers
                .bold
        );
        assert!(
            modal_style(&theme, mode, ModalRole::DangerKey)
                .modifiers
                .bold
        );
        assert!(
            !modal_style(&theme, mode, ModalRole::OptionLabel)
                .modifiers
                .bold
        );
        assert!(modal_style(&theme, mode, ModalRole::Title).modifiers.bold);
    }
    let danger = modal_style(&theme, ColorMode::TrueColor, ModalRole::DangerLabel);
    assert_eq!(
        danger.fg,
        Color::Rgb(0xFF, 0x57, 0x7D),
        "Coral, the error role"
    );
}

// traceability: untraced - #470 NO_COLOR emits no colour attributes yet keeps reverse, bold, underline and dim distinctions.
#[test]
fn no_color_roles_carry_no_colour_but_keep_attribute_distinctions() {
    let theme = Theme::charmtone_pantera();
    for role in ModalRole::ALL {
        let s = modal_style(&theme, ColorMode::Disabled, role);
        assert_eq!(s.fg, Color::Default, "{role:?} fg");
        assert_eq!(s.bg, Color::Default, "{role:?} bg");
    }
    let m = |role| modal_style(&theme, ColorMode::Disabled, role).modifiers;
    assert!(m(ModalRole::Selected).reverse && m(ModalRole::Selected).bold);
    assert!(m(ModalRole::Title).bold);
    assert!(m(ModalRole::OptionKey).bold);
    assert!(m(ModalRole::DangerKey).bold && m(ModalRole::DangerKey).underline);
    assert!(m(ModalRole::DangerLabel).underline);
    assert!(m(ModalRole::Hint).dim && m(ModalRole::MutedLabel).dim);
    assert_eq!(m(ModalRole::Body), editxr_core::frame::Modifiers::default());
    assert_eq!(
        m(ModalRole::OptionLabel),
        editxr_core::frame::Modifiers::default()
    );
    // Selected, danger, key and body are all told apart by attributes alone.
    assert_ne!(m(ModalRole::Selected), m(ModalRole::OptionKey));
    assert_ne!(m(ModalRole::DangerKey), m(ModalRole::OptionKey));
    assert_ne!(m(ModalRole::OptionKey), m(ModalRole::Body));
}

fn roles_hinted(lines: &[&str], hints: &ModalHints) -> Vec<Vec<ModalRole>> {
    let owned: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    classify_modal_lines(&owned, hints)
        .into_iter()
        .map(|l| l.roles)
        .collect()
}

fn roles_of(lines: &[&str], title_row: Option<usize>) -> Vec<Vec<ModalRole>> {
    roles_hinted(
        lines,
        &ModalHints {
            title_row,
            ..ModalHints::default()
        },
    )
}

fn role_at(roles: &[ModalRole], line: &str, needle: &str) -> ModalRole {
    roles[line.find(needle).expect("needle in line")]
}

// traceability: untraced - #470 the conflict modal option row: keys, labels, destructive and secondary options.
#[test]
fn conflict_option_row_classifies_keys_labels_danger_and_cancel() {
    let opts = "R Reload  K Keep local  D Diff  O Overwrite disk  Esc Cancel";
    let lines = [
        "File changed on disk while local edits are unsaved",
        "/tmp/a.md",
        "Local revision 3; disk bytes 9",
        opts,
    ];
    let roles = roles_of(&lines, Some(0));
    assert!(roles[0].iter().all(|r| *r == ModalRole::Title));
    assert_eq!(roles[1][0], ModalRole::Body);
    let row = &roles[3];
    assert_eq!(role_at(row, opts, "R Reload"), ModalRole::OptionKey);
    assert_eq!(role_at(row, opts, "Reload"), ModalRole::OptionLabel);
    assert_eq!(role_at(row, opts, "K Keep"), ModalRole::OptionKey);
    assert_eq!(role_at(row, opts, "O Overwrite"), ModalRole::DangerKey);
    assert_eq!(role_at(row, opts, "Overwrite"), ModalRole::DangerLabel);
    assert_eq!(role_at(row, opts, "Esc"), ModalRole::MutedKey);
    assert_eq!(role_at(row, opts, "Cancel"), ModalRole::MutedLabel);
    assert_eq!(row[opts.find("  K").unwrap()], ModalRole::OptionGap);
}

// traceability: untraced - #470 the dirty-exit prompt: Discard is destructive, Cancel is muted, the last line is the hint.
#[test]
fn dirty_exit_prompt_classifies_discard_cancel_and_hint() {
    let lines = editxr_core::exit::dirty_exit_prompt_lines(
        "notes.md",
        editxr_core::state::DirtyExit::Prompt,
    );
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let roles = roles_of(&refs, Some(0));
    let opts = refs[4];
    assert_eq!(role_at(&roles[4], opts, "[S]"), ModalRole::OptionKey);
    assert_eq!(role_at(&roles[4], opts, "Save"), ModalRole::OptionLabel);
    assert_eq!(role_at(&roles[4], opts, "[D]"), ModalRole::DangerKey);
    assert_eq!(role_at(&roles[4], opts, "Discard"), ModalRole::DangerLabel);
    assert_eq!(role_at(&roles[4], opts, "[C]"), ModalRole::MutedKey);
    assert_eq!(role_at(&roles[4], opts, "Cancel"), ModalRole::MutedLabel);
    assert_eq!(roles[6][3], ModalRole::Hint);
    assert_eq!(roles[2][3], ModalRole::Body);
    let confirm = editxr_core::exit::dirty_exit_prompt_lines(
        "notes.md",
        editxr_core::state::DirtyExit::DiscardConfirm,
    );
    let refs: Vec<&str> = confirm.iter().map(String::as_str).collect();
    let roles = roles_of(&refs, Some(0));
    assert_eq!(role_at(&roles[4], refs[4], "[Y]"), ModalRole::DangerKey);
    assert_eq!(role_at(&roles[4], refs[4], "Cancel"), ModalRole::MutedLabel);
}

// traceability: untraced - #470 Save As and Find keep their typed field as body text and the footer as the hint.
#[test]
fn save_as_and_find_fields_are_body_and_footers_are_hints() {
    let save = [
        "Save As",
        "",
        "Destination: a.md",
        "",
        "Enter to save, Esc to cancel.",
    ];
    let roles = roles_of(&save, Some(0));
    assert_eq!(roles[0][0], ModalRole::Title);
    assert_eq!(roles[2][0], ModalRole::Body);
    assert_eq!(roles[4][0], ModalRole::Hint);
    let find = ["Find", "", "Search: x", "", "Match 2 of 5"];
    let roles = roles_of(&find, Some(0));
    assert_eq!(
        roles[4][0],
        ModalRole::Body,
        "a result notice is not a hint"
    );
}

// traceability: untraced - #470 the command palette: header is the title role, ">" row is selected, key hints are menu keys.
#[test]
fn palette_header_selected_row_and_key_hints_are_classified() {
    let lines = [
        "> sav                  ",
        "──────────────────────",
        "> File: Save [Ctrl+S]  ",
        "  File: Save As        ",
        "  View: Raw [Ctrl+R]   ",
    ];
    let hints = ModalHints {
        palette: true,
        ..ModalHints::default()
    };
    let roles = roles_hinted(&lines, &hints);
    assert!(roles[0].iter().all(|r| *r == ModalRole::Title));
    assert!(roles[1].iter().all(|r| *r == ModalRole::Border));
    assert!(roles[2].iter().all(|r| *r == ModalRole::Selected));
    assert_eq!(roles[4][0], ModalRole::Body);
    assert_eq!(role_at(&roles[4], lines[4], "[Ctrl+R]"), ModalRole::MenuKey);
}

// traceability: untraced - #470 box-drawing glyphs are the border role, the top edge is the gradient edge (#490).
#[test]
fn box_drawing_glyphs_are_the_border_role_and_the_top_edge_the_gradient_one() {
    let lines = [
        "╔════╗",
        "║ ok ║",
        "╠════╣",
        "║ [Y] Approve   [N / Esc] Reject ║",
        "╚════╝",
    ];
    let roles = roles_of(&lines, Some(1));
    assert!(roles[0].iter().all(|r| *r == ModalRole::BorderTop));
    assert_eq!(roles[1][0], ModalRole::Border);
    assert_eq!(roles[2][0], ModalRole::Border);
    assert_eq!(roles[4][0], ModalRole::Border);
    let row = &roles[3];
    assert_eq!(role_at(row, lines[3], "[Y]"), ModalRole::OptionKey);
    assert_eq!(role_at(row, lines[3], "Reject"), ModalRole::MutedLabel);
    assert_eq!(row[0], ModalRole::Border);
}

// traceability: untraced - #470 recovery prompt options.
#[test]
fn recovery_prompt_options_mark_discard_as_destructive() {
    let opts = "R Recover  D Discard  V View Diff";
    let lines = ["Crash recovery found", "/tmp/a.md", "Disk: Same", opts];
    let roles = roles_of(&lines, Some(0));
    assert_eq!(role_at(&roles[3], opts, "R Recover"), ModalRole::OptionKey);
    assert_eq!(role_at(&roles[3], opts, "D Discard"), ModalRole::DangerKey);
    assert_eq!(role_at(&roles[3], opts, "View"), ModalRole::OptionLabel);
}

// traceability: untraced - #470 ordinary prose with double spaces is not an option row.
#[test]
fn plain_prose_is_never_mistaken_for_an_option_row() {
    let lines = ["Report", "total  count  of lines", "a  b"];
    let roles = roles_of(&lines, Some(0));
    assert!(roles[1].iter().all(|r| *r == ModalRole::Body));
    assert!(roles[2].iter().all(|r| *r == ModalRole::Body));
}

fn xterm_rgb(index: u8) -> Rgb {
    match index {
        16..=231 => {
            let n = index - 16;
            let level = |v: u8| [0u8, 95, 135, 175, 215, 255][usize::from(v)];
            Rgb::new(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        232..=255 => {
            let v = 8 + 10 * (index - 232);
            Rgb::new(v, v, v)
        }
        _ => panic!("not a cube or ramp index: {index}"),
    }
}

fn idx_of(color: Color) -> Rgb {
    match color {
        Color::Indexed(n) => xterm_rgb(n),
        other => panic!("expected an indexed colour, got {other:?}"),
    }
}

// traceability: untraced - #470 the 256-colour tier is legible too: hint 3:1 on the modal background, option row a step above the base.
#[test]
fn contrast_table_holds_in_the_256_colour_tier() {
    let theme = Theme::charmtone_pantera();
    let st = |role| modal_style(&theme, ColorMode::Indexed256, role);
    let base = idx_of(st(ModalRole::Body).bg);
    let row = idx_of(st(ModalRole::OptionGap).bg);
    assert!(
        luminance(row) > luminance(base),
        "the option row is a step above the base, not an inset below it"
    );
    let on = |role: ModalRole| {
        let s = st(role);
        contrast(idx_of(s.fg), idx_of(s.bg))
    };
    assert!(on(ModalRole::Hint) >= 3.0, "hint {}", on(ModalRole::Hint));
    assert!(on(ModalRole::Body) >= 7.0, "body {}", on(ModalRole::Body));
    assert!(on(ModalRole::Title) >= 7.0, "title");
    assert!(on(ModalRole::OptionKey) >= 7.0, "key");
    assert!(on(ModalRole::OptionLabel) >= 7.0, "label");
    assert!(on(ModalRole::DangerLabel) >= 3.5, "danger label");
    assert!(on(ModalRole::DangerKey) >= 3.5, "danger chip");
    assert!(on(ModalRole::MutedLabel) >= 3.0, "muted label");
    // Bold text on the cube's nearest Charple (#8787ff) lands near 3:1.
    assert!(on(ModalRole::Selected) >= 3.0, "selected");
}

// traceability: untraced - #470 the 16-colour tier never puts a role on an unreadable pair: no bright black on black, no fg equal to bg.
#[test]
fn sixteen_colour_pairs_are_legible() {
    let theme = Theme::charmtone_pantera();
    for role in ModalRole::ALL {
        let s = modal_style(&theme, ColorMode::Indexed16, role);
        let (Color::Indexed(fg), Color::Indexed(bg)) = (s.fg, s.bg) else {
            panic!("{role:?} is not indexed in 16 colours");
        };
        assert_ne!(fg, bg, "{role:?}");
        assert!(!(fg == 8 && bg == 0), "{role:?}: bright black on black");
        assert!(!(fg == 0 && bg == 8), "{role:?}");
    }
    let hint = modal_style(&theme, ColorMode::Indexed16, ModalRole::Hint);
    assert!(hint.modifiers.dim, "the 16-colour hint is dim slot 7");
}

// traceability: untraced - #470 an explicit selected row and a shape that looks like a palette: the caller's word wins.
#[test]
fn a_menu_with_a_separator_highlights_the_selected_row_not_a_title() {
    let lines = ["Cut", "────", "Copy"];
    let hints = ModalHints {
        selected: Some(0),
        ..ModalHints::default()
    };
    let roles = roles_hinted(&lines, &hints);
    assert!(roles[0].iter().all(|r| *r == ModalRole::Selected));
    assert!(roles[1].iter().all(|r| *r == ModalRole::Border));
    assert_eq!(roles[2][0], ModalRole::Body);
}

// traceability: untraced - #490 a scrolled report window starting with a line over a rule has no gradient title.
#[test]
fn a_scrolled_report_window_over_a_rule_gets_no_gradient_title() {
    let lines = [
        "Section",
        "───────",
        "row one",
        "[1-3 of 9: Up Down, Esc closes]",
    ];
    let roles = roles_of(&lines, None);
    assert!(roles[0].iter().all(|r| *r == ModalRole::Body));
    assert!(!roles.iter().flatten().any(|r| *r == ModalRole::Title));
}

// traceability: untraced - #470 destructive wording is matched as whole words, extended, and the call site can override it.
#[test]
fn destructive_labels_match_whole_words_and_the_call_site_wins() {
    let row = |opts: &str| {
        let lines = [opts];
        let roles = roles_hinted(&lines, &ModalHints::default());
        (
            roles[0][opts
                .find("Close")
                .or(opts.find("Replace"))
                .or(opts.find("Reset"))
                .unwrap_or(2)],
            roles,
        )
    };
    let (close, _) = row("C Close tab  Esc Cancel");
    assert_ne!(close, ModalRole::DangerLabel);
    assert_ne!(close, ModalRole::DangerKey);
    for opts in [
        "A Replace all  Esc Cancel",
        "R Reset  Esc Cancel",
        "X Remove  Esc Cancel",
        "V Revert  Esc Cancel",
        "L Clear  Esc Cancel",
        "F Force push  Esc Cancel",
        "Q Quit without saving  Esc Cancel",
        "L Lose changes  Esc Cancel",
    ] {
        let lines = [opts];
        let roles = roles_hinted(&lines, &ModalHints::default());
        assert_eq!(roles[0][0], ModalRole::DangerKey, "{opts}");
    }
    // The caller's explicit list replaces the word guess in both directions.
    let lines = ["R Reload  O Overwrite disk"];
    let none = ModalHints {
        destructive_keys: Some(vec![]),
        ..ModalHints::default()
    };
    assert_eq!(roles_hinted(&lines, &none)[0][10], ModalRole::OptionKey);
    let reload = ModalHints {
        destructive_keys: Some(vec!["r".to_owned()]),
        ..ModalHints::default()
    };
    let roles = roles_hinted(&lines, &reload);
    assert_eq!(roles[0][0], ModalRole::DangerKey);
    assert_eq!(roles[0][10], ModalRole::OptionKey);
}

// traceability: untraced - #470 user-typed field text and path-like lines are never restyled as hints or options.
#[test]
fn typed_text_is_not_mistaken_for_a_hint_or_an_option_row() {
    for last in ["Search: description", "Destination: center.md", "x y  z w"] {
        let lines = ["Find", last];
        let roles = roles_of(&lines, Some(0));
        assert!(roles[1].iter().all(|r| *r == ModalRole::Body), "{last}");
    }
}

// traceability: untraced - #490 the gradient runs over the title text only, not box glyphs or padding.
#[test]
fn gradient_span_covers_the_title_text_and_not_box_glyphs_or_padding() {
    let lines = [
        "╔════════════════╗",
        "║  VISUAL CONSENT  ║",
        "╚════════════════╝",
    ];
    let owned: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    let hints = ModalHints {
        title_row: Some(1),
        ..ModalHints::default()
    };
    let classes = classify_modal_lines(&owned, &hints);
    let (from, width) = gradient_span(lines[1], &classes[1].roles, ModalRole::Title, 80, false);
    assert_eq!((from, width), (3, 14), "from V to T");
    let (from, width) = gradient_span(lines[0], &classes[0].roles, ModalRole::BorderTop, 80, false);
    assert_eq!((from, width), (0, 18));
    // Clipped to a narrower box, the span ends at the clip.
    let (_, clipped) = gradient_span(lines[1], &classes[1].roles, ModalRole::Title, 10, false);
    assert_eq!(clipped, 6);
    // Padding-inclusive for the palette header.
    assert_eq!(
        gradient_span(
            "> a      ",
            &[ModalRole::Title; 9],
            ModalRole::Title,
            80,
            true
        ),
        (0, 9)
    );
}
