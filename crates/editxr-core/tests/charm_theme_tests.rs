//! RED/GREEN for editxr #298 S1–S2 — Charm chrome theme roles and `NO_COLOR`.

use std::sync::Mutex;

use editxr_core::frame::{
    AmbiguousWidth, CapabilitySet, Cell, CellPosition, Color, Frame, Modifiers,
};
use editxr_core::markdown_projection::{MarkdownProjection, ProjectedGlyph};
use editxr_core::status_bar::{Notification, NotificationSeverity, StatusBarModel};
use editxr_core::theme::{
    apply_find_match_style, apply_markdown_accent_theme, apply_selection_style, color_mode,
    find_match_fg, gradient_rgb, gutter_label_cell, paint_gutter_theme, paint_status_row,
    rgb_to_ansi256, style_modal_text_cell, ColorMode, Rgb, Theme,
};

fn assert_no_colour_attributes(cell: &Cell) {
    assert_eq!(cell.fg, Color::Default);
    assert_eq!(cell.bg, Color::Default);
}

static NO_COLOR_ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn status_row_gradient_endpoints_and_midpoint_match_charmtone_pantera() {
    let theme = Theme::charmtone_pantera();
    let width = 21u16;
    let model = StatusBarModel {
        file_name: "demo.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: editxr_core::status_bar::IntegrationHealth::Healthy,
        active_notification: None,
    };
    let text = model.render_line(width);
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    frame.set_capabilities(CapabilitySet::from_tokens(["truecolor"]));
    paint_status_row(
        &mut frame,
        0,
        width,
        &text,
        None,
        None,
        &theme,
        ColorMode::TrueColor,
    );

    let left = frame.cell(CellPosition { row: 0, col: 0 }).unwrap();
    assert_eq!(
        left.fg,
        Color::Rgb(0xFF, 0x60, 0xFF),
        "column 0 must be gradient start (charmtone.Dolly)"
    );
    let mid_col = width / 2; // full row width, not only text length
    let mid = frame
        .cell(CellPosition {
            row: 0,
            col: mid_col,
        })
        .unwrap();
    let expect_mid = gradient_rgb(&theme, mid_col, width);
    assert_eq!(
        mid.fg,
        Color::Rgb(expect_mid.r, expect_mid.g, expect_mid.b),
        "midpoint column must match linear gradient"
    );
    let right = frame
        .cell(CellPosition {
            row: 0,
            col: width - 1,
        })
        .unwrap();
    assert_eq!(
        right.fg,
        Color::Rgb(0x6B, 0x50, 0xFF),
        "last column must be gradient end (charmtone.Charple)"
    );
    assert_eq!(
        left.bg,
        Color::Rgb(0x20, 0x1F, 0x26),
        "status row background is charmtone.Pepper"
    );
}

#[test]
fn status_row_error_notice_uses_charmtone_coral() {
    let theme = Theme::charmtone_pantera();
    let width = 80u16;
    let model = StatusBarModel {
        file_name: "x.md".to_string(),
        is_dirty: true,
        cursor: (1, 1),
        revision: 2,
        git_status: None,
        mcp_health: editxr_core::status_bar::IntegrationHealth::Healthy,
        active_notification: Some(Notification::error("e", "disk full")),
    };
    let text = model.render_line(width);
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    paint_status_row(
        &mut frame,
        0,
        width,
        &text,
        Some(NotificationSeverity::Error),
        Some("disk full"),
        &theme,
        ColorMode::TrueColor,
    );
    let plus_col = u16::try_from(
        text.char_indices()
            .position(|(_, c)| c == '+')
            .expect("dirty marker"),
    )
    .unwrap();
    let plus_cell = frame
        .cell(CellPosition {
            row: 0,
            col: plus_col,
        })
        .unwrap();
    assert_ne!(
        plus_cell.fg,
        Color::Rgb(0xFF, 0x57, 0x7D),
        "dirty [+] marker must not receive error notice styling"
    );
    let disk_byte = text.find("disk").expect("error notice text (disk full)");
    let err_col = u16::try_from(text[..disk_byte].chars().count()).unwrap();
    let inside = frame
        .cell(CellPosition {
            row: 0,
            col: err_col,
        })
        .unwrap();
    assert_eq!(inside.fg, Color::Rgb(0xFF, 0x57, 0x7D));
}

#[test]
fn rgb_to_ansi256_grayscale_248_is_white_grey_index() {
    assert_eq!(rgb_to_ansi256(Rgb::new(248, 248, 248)), 231);
}

#[test]
fn no_color_yields_no_colour_attributes_on_status_row() {
    let theme = Theme::charmtone_pantera();
    let width = 16u16;
    let text = "hello status row";
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    paint_status_row(
        &mut frame,
        0,
        width,
        text,
        None,
        None,
        &theme,
        ColorMode::Disabled,
    );
    for col in 0..width {
        let cell = frame.cell(CellPosition { row: 0, col }).unwrap();
        assert_eq!(cell.fg, Color::Default, "NO_COLOR: fg at col {col}");
        assert_eq!(cell.bg, Color::Default, "NO_COLOR: bg at col {col}");
        assert_eq!(cell.modifiers, Modifiers::default());
    }
}

#[test]
fn indexed256_fallback_uses_indexed_colours_and_endpoints_differ() {
    let theme = Theme::charmtone_pantera();
    let width = 10u16;
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    paint_status_row(
        &mut frame,
        0,
        width,
        "0123456789",
        None,
        None,
        &theme,
        ColorMode::Indexed256,
    );
    let left = frame.cell(CellPosition { row: 0, col: 0 }).unwrap();
    let right = frame
        .cell(CellPosition {
            row: 0,
            col: width - 1,
        })
        .unwrap();
    assert!(matches!(left.fg, Color::Indexed(_)));
    assert!(matches!(right.fg, Color::Indexed(_)));
    assert_ne!(
        left.fg, right.fg,
        "256-colour gradient must differ at endpoints"
    );
}

#[test]
fn color_mode_respects_no_color_environment_values() {
    let _guard = NO_COLOR_ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let prev = std::env::var_os("NO_COLOR");
    let caps = CapabilitySet::from_tokens(["truecolor"]);

    std::env::set_var("NO_COLOR", "1");
    assert_eq!(color_mode(&caps), ColorMode::Disabled);

    // no-color.org: only a non-empty value counts.
    std::env::set_var("NO_COLOR", "");
    assert_eq!(color_mode(&caps), ColorMode::TrueColor);

    match prev {
        Some(v) => std::env::set_var("NO_COLOR", v),
        None => std::env::remove_var("NO_COLOR"),
    }
}

#[test]
fn rgb_to_ansi256_pepper_background_is_not_black() {
    let pepper = Rgb::new(0x20, 0x1F, 0x26);
    assert_ne!(
        rgb_to_ansi256(pepper),
        16,
        "Charmtone Pepper must not collapse to palette black in 256-colour mode"
    );
}

#[test]
fn status_row_progress_notice_uses_charmtone_julep() {
    let theme = Theme::charmtone_pantera();
    let width = 60u16;
    let model = StatusBarModel {
        file_name: "demo.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: editxr_core::status_bar::IntegrationHealth::Healthy,
        active_notification: Some(Notification::progress("agent", "Indexing", 42)),
    };
    let text = model.render_line(width);
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    paint_status_row(
        &mut frame,
        0,
        width,
        &text,
        Some(NotificationSeverity::Progress),
        Some("Indexing"),
        &theme,
        ColorMode::TrueColor,
    );
    let idx_byte = text.find("Indexing").expect("progress notice");
    let col = u16::try_from(text[..idx_byte].chars().count()).unwrap();
    let cell = frame.cell(CellPosition { row: 0, col }).unwrap();
    assert_eq!(cell.fg, Color::Rgb(0x00, 0xFF, 0xB2));
}

#[test]
fn status_row_error_notice_with_nested_brackets_uses_coral_throughout() {
    let theme = Theme::charmtone_pantera();
    let width = 80u16;
    let message = "Failed to open [draft].md";
    let model = StatusBarModel {
        file_name: "demo.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: editxr_core::status_bar::IntegrationHealth::Healthy,
        active_notification: Some(Notification::error("open", message)),
    };
    let text = model.render_line(width);
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    paint_status_row(
        &mut frame,
        0,
        width,
        &text,
        Some(NotificationSeverity::Error),
        Some(message),
        &theme,
        ColorMode::TrueColor,
    );
    for ch in ['F', 'd', 'r', 'a', 'f', 't', 'm'] {
        let byte = text
            .find(message)
            .and_then(|start| text[start..].find(ch).map(|off| start + off))
            .expect("notice text");
        let col = u16::try_from(text[..byte].chars().count()).unwrap();
        let cell = frame.cell(CellPosition { row: 0, col }).unwrap();
        assert_eq!(
            cell.fg,
            Color::Rgb(0xFF, 0x57, 0x7D),
            "column with {ch:?} must use Coral"
        );
    }
}

#[test]
fn status_row_error_notice_does_not_style_filename_matching_notice_text() {
    let theme = Theme::charmtone_pantera();
    let width = 80u16;
    let message = "disk full";
    let model = StatusBarModel {
        file_name: "disk full.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: editxr_core::status_bar::IntegrationHealth::Healthy,
        active_notification: Some(Notification::error("save", message)),
    };
    let text = model.render_line(width);
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    paint_status_row(
        &mut frame,
        0,
        width,
        &text,
        Some(NotificationSeverity::Error),
        Some(message),
        &theme,
        ColorMode::TrueColor,
    );
    let path_byte = text.find("disk full.md").expect("file name in row");
    let path_col = u16::try_from(text[..path_byte].chars().count()).unwrap();
    let path_cell = frame
        .cell(CellPosition {
            row: 0,
            col: path_col,
        })
        .unwrap();
    assert_ne!(
        path_cell.fg,
        Color::Rgb(0xFF, 0x57, 0x7D),
        "filename must not receive notice accent when it shares text with the notice"
    );
    let notice_byte = text.rfind(message).expect("notice in bracketed segment");
    let notice_col = u16::try_from(text[..notice_byte].chars().count()).unwrap();
    let notice_cell = frame
        .cell(CellPosition {
            row: 0,
            col: notice_col,
        })
        .unwrap();
    assert_eq!(notice_cell.fg, Color::Rgb(0xFF, 0x57, 0x7D));
}

#[test]
fn status_row_error_notice_with_unbalanced_brackets_uses_coral_throughout() {
    let theme = Theme::charmtone_pantera();
    let width = 80u16;
    let message = "Failed to open draft].md";
    let model = StatusBarModel {
        file_name: "demo.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: editxr_core::status_bar::IntegrationHealth::Healthy,
        active_notification: Some(Notification::error("open", message)),
    };
    let text = model.render_line(width);
    let mut frame = Frame::blank(width, 1, AmbiguousWidth::Wide);
    paint_status_row(
        &mut frame,
        0,
        width,
        &text,
        Some(NotificationSeverity::Error),
        Some(message),
        &theme,
        ColorMode::TrueColor,
    );
    for ch in ['d', 'r', 'a', 'f', 't', '.', 'm', 'd'] {
        let byte = text
            .find(message)
            .and_then(|start| text[start..].find(ch).map(|off| start + off))
            .expect("notice text");
        let col = u16::try_from(text[..byte].chars().count()).unwrap();
        let cell = frame.cell(CellPosition { row: 0, col }).unwrap();
        assert_eq!(
            cell.fg,
            Color::Rgb(0xFF, 0x57, 0x7D),
            "column with {ch:?} must use Coral"
        );
    }
}

#[test]
fn gutter_label_uses_charmtone_iron() {
    let theme = Theme::charmtone_pantera();
    let cell = gutter_label_cell('1', &theme, ColorMode::TrueColor);
    assert_eq!(cell.fg, Color::Rgb(0x4D, 0x4C, 0x57));
}

#[test]
fn gutter_theme_paints_overlay_cells_on_frame() {
    let theme = Theme::charmtone_pantera();
    let mut frame = Frame::blank(8, 3, AmbiguousWidth::Wide);
    frame.set_line_numbers(3, vec![Some(1), Some(2), None]);
    paint_gutter_theme(&mut frame, &theme, ColorMode::TrueColor);
    let cell = frame
        .line_numbers()
        .unwrap()
        .overlays
        .iter()
        .find(|(pos, _)| pos.col == 2 && pos.row == 0)
        .map(|(_, c)| c.fg)
        .expect("line 1 label digit");
    assert_eq!(cell, Color::Rgb(0x4D, 0x4C, 0x57));
}

#[test]
fn selection_style_uses_charmtone_hazy_not_reverse() {
    let theme = Theme::charmtone_pantera();
    let mut glyph = ProjectedGlyph {
        ch: 'x',
        source_col: 0,
        source_len: 1,
        fg: Color::Default,
        bg: Color::Default,
        modifiers: Modifiers {
            reverse: true,
            ..Modifiers::default()
        },
        tail: None,
        columns: 1,
    };
    apply_selection_style(&mut glyph, &theme, ColorMode::TrueColor);
    assert!(!glyph.modifiers.reverse);
    assert_eq!(glyph.fg, Color::Rgb(0x8B, 0x75, 0xFF));
    assert_eq!(glyph.bg, Color::Rgb(0x3A, 0x39, 0x43));
}

#[test]
fn selection_style_sets_background_on_whitespace() {
    let theme = Theme::charmtone_pantera();
    let mut glyph = ProjectedGlyph {
        ch: ' ',
        source_col: 0,
        source_len: 1,
        fg: Color::Default,
        bg: Color::Default,
        modifiers: Modifiers::default(),
        tail: None,
        columns: 1,
    };
    apply_selection_style(&mut glyph, &theme, ColorMode::TrueColor);
    assert_eq!(glyph.bg, Color::Rgb(0x3A, 0x39, 0x43));
}

#[test]
fn modal_overlay_uses_pepper_background_with_smoke_body_and_butter_title() {
    let theme = Theme::charmtone_pantera();
    let mut body = Cell::source("x", 1);
    style_modal_text_cell(&mut body, &theme, ColorMode::TrueColor, false);
    assert_eq!(body.bg, Color::Rgb(0x20, 0x1F, 0x26));
    assert_eq!(
        body.fg,
        Color::Rgb(0xBF, 0xBC, 0xC8),
        "Smoke body, not the terminal default"
    );
    let mut title = Cell::source("F", 1);
    style_modal_text_cell(&mut title, &theme, ColorMode::TrueColor, true);
    assert_eq!(title.fg, Color::Rgb(0xFF, 0xFA, 0xF1));
    assert!(title.modifiers.bold);
}

#[test]
fn find_match_highlight_uses_charmtone_malibu() {
    let theme = Theme::charmtone_pantera();
    assert_eq!(
        find_match_fg(&theme, ColorMode::TrueColor),
        Color::Rgb(0x00, 0xA4, 0xFF)
    );
}

#[test]
fn no_color_selection_keeps_reverse_without_colour() {
    let theme = Theme::charmtone_pantera();
    let mut glyph = ProjectedGlyph {
        ch: 'x',
        source_col: 0,
        source_len: 1,
        fg: Color::Rgb(1, 2, 3),
        bg: Color::Rgb(4, 5, 6),
        modifiers: Modifiers::default(),
        tail: None,
        columns: 1,
    };
    apply_selection_style(&mut glyph, &theme, ColorMode::Disabled);
    assert_eq!(glyph.fg, Color::Default);
    assert_eq!(glyph.bg, Color::Default);
    assert!(
        glyph.modifiers.reverse,
        "NO_COLOR selection must stay visible"
    );
}

#[test]
fn no_color_gutter_label_emits_no_colour_attributes() {
    let theme = Theme::charmtone_pantera();
    let cell = gutter_label_cell('1', &theme, ColorMode::Disabled);
    assert_no_colour_attributes(&cell);
    assert!(!cell.modifiers.dim);
}

#[test]
fn no_color_modal_text_cell_emits_no_colour_attributes() {
    let theme = Theme::charmtone_pantera();
    let mut title = Cell::source("Find", 4);
    title.fg = Color::Rgb(9, 9, 9);
    title.bg = Color::Rgb(8, 8, 8);
    style_modal_text_cell(&mut title, &theme, ColorMode::Disabled, true);
    assert_no_colour_attributes(&title);
}

#[test]
fn no_color_find_match_keeps_reverse_without_colour() {
    let theme = Theme::charmtone_pantera();
    let mut glyph = ProjectedGlyph {
        ch: 'f',
        source_col: 0,
        source_len: 1,
        fg: Color::Rgb(0xFF, 0x00, 0x00),
        bg: Color::Default,
        modifiers: Modifiers::default(),
        tail: None,
        columns: 1,
    };
    apply_find_match_style(&mut glyph, &theme, ColorMode::Disabled);
    assert_eq!(glyph.fg, Color::Default);
    assert_eq!(glyph.bg, Color::Default);
    assert!(glyph.modifiers.reverse);
}

#[test]
fn markdown_heading_accent_uses_charmtone_malibu() {
    let theme = Theme::charmtone_pantera();
    let line = "# Title";
    let projection = MarkdownProjection::scan(&format!("{line}\n"));
    let mut glyphs = projection.project_line(0, line, None);
    apply_markdown_accent_theme(
        &mut glyphs,
        projection.kind(0),
        line,
        &theme,
        ColorMode::TrueColor,
    );
    let title = glyphs
        .iter()
        .find(|g| g.ch == 'T')
        .expect("heading text glyph");
    assert_eq!(title.fg, Color::Rgb(0x00, 0xA4, 0xFF));
    assert!(title.modifiers.bold);
}

#[test]
fn markdown_inline_code_uses_coral_on_charcoal() {
    let theme = Theme::charmtone_pantera();
    let line = "use `cargo` here";
    let projection = MarkdownProjection::scan(&format!("{line}\n"));
    let mut glyphs = projection.project_line(0, line, None);
    apply_markdown_accent_theme(
        &mut glyphs,
        projection.kind(0),
        line,
        &theme,
        ColorMode::TrueColor,
    );
    let code = glyphs
        .iter()
        .find(|g| g.ch == 'c')
        .expect("code span glyph");
    assert_eq!(code.fg, Color::Rgb(0xFF, 0x57, 0x7D));
    assert_eq!(code.bg, Color::Rgb(0x3A, 0x39, 0x43));
}

#[test]
fn markdown_link_label_uses_charmtone_guac() {
    let theme = Theme::charmtone_pantera();
    let line = "see [Docs](https://example.com) now";
    let projection = MarkdownProjection::scan(&format!("{line}\n"));
    let mut glyphs = projection.project_line(0, line, None);
    apply_markdown_accent_theme(
        &mut glyphs,
        projection.kind(0),
        line,
        &theme,
        ColorMode::TrueColor,
    );
    let label = glyphs
        .iter()
        .find(|g| g.ch == 'D')
        .expect("link label glyph");
    assert_eq!(label.fg, Color::Rgb(0x12, 0xC7, 0x8F));
    assert!(label.modifiers.bold);
}

// traceability: untraced - #542 #548 #549 theme roles for setext titles, reference links, bare URLs and inline images
#[test]
fn setext_titles_reference_links_bare_urls_and_inline_images_take_their_theme_roles() {
    let theme = Theme::charmtone_pantera();
    let guac = Color::Rgb(0x12, 0xC7, 0x8F);
    let styled = |source: &str, line: usize| {
        let projection = MarkdownProjection::scan(source);
        let text = source.lines().nth(line).expect("line");
        let mut glyphs = projection.project_line(line, text, None);
        apply_markdown_accent_theme(
            &mut glyphs,
            projection.kind(line),
            text,
            &theme,
            ColorMode::TrueColor,
        );
        glyphs
    };
    let title = styled("Title\n=====", 0);
    assert_eq!(title[0].fg, Color::Rgb(0x00, 0xA4, 0xFF), "level 1 colour");
    assert!(title[0].modifiers.bold && title[0].modifiers.underline);
    for (source, line, ch) in [
        ("[Ref][1] x\n\n[1]: /z", 0, 'R'),
        ("see https://a.example now", 0, 'h'),
        ("pic ![Alt](p.png) x", 0, 'A'),
    ] {
        let glyphs = styled(source, line);
        let label = glyphs.iter().find(|g| g.ch == ch).expect("label glyph");
        assert_eq!(label.fg, guac, "{source:?}");
        assert!(label.modifiers.bold, "{source:?}");
    }
    let plain = styled("see https://a.example now", 0);
    assert_eq!(
        plain[0].fg,
        Color::Default,
        "text beside the URL keeps its colour"
    );
}

#[test]
fn markdown_accent_no_color_strips_colour_attributes() {
    let theme = Theme::charmtone_pantera();
    let line = "# Title";
    let projection = MarkdownProjection::scan(&format!("{line}\n"));
    let mut glyphs = projection.project_line(0, line, None);
    apply_markdown_accent_theme(
        &mut glyphs,
        projection.kind(0),
        line,
        &theme,
        ColorMode::Disabled,
    );
    assert!(glyphs
        .iter()
        .all(|g| g.fg == Color::Default && g.bg == Color::Default));
}

// traceability: F-003 - all six heading levels retain distinct visual attributes in every colour mode (#473).
#[test]
fn headings_keep_a_visible_hierarchy_when_colour_is_disabled() {
    let theme = Theme::charmtone_pantera();
    for mode in [
        ColorMode::TrueColor,
        ColorMode::Indexed256,
        ColorMode::Disabled,
    ] {
        let mut styles = std::collections::BTreeSet::new();
        for level in 1_u8..=6 {
            let text = format!("{} Title", "#".repeat(usize::from(level)));
            let projection = MarkdownProjection::scan(&format!("{text}\n"));
            let mut glyphs = projection.project_line(0, &text, None);
            let mapping: Vec<_> = glyphs
                .iter()
                .map(|g| (g.ch, g.source_col, g.source_len, g.columns))
                .collect();
            apply_markdown_accent_theme(&mut glyphs, projection.kind(0), &text, &theme, mode);
            let title = glyphs.iter().find(|g| g.ch == 'T').expect("title glyph");
            assert_eq!(
                title.fg,
                editxr_core::theme::rgb_to_color(
                    theme.markdown_heading_fg[usize::from(level - 1)],
                    mode
                )
            );
            assert_eq!(title.bg, Color::Default);
            assert!(
                styles.insert(title.modifiers.to_slots()),
                "H{level} repeats an earlier style in {mode:?}"
            );
            assert_eq!(
                mapping,
                glyphs
                    .iter()
                    .map(|g| (g.ch, g.source_col, g.source_len, g.columns))
                    .collect::<Vec<_>>(),
                "styling must preserve source mapping"
            );
        }
        assert_eq!(styles.len(), 6);
    }
}
