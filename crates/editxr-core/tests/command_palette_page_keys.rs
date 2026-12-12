//! Command-palette page navigation contracts for post-v1 slice R1064-253.

use editxr_core::command_palette::{CommandPalette, PaletteContext};

fn palette() -> CommandPalette {
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext::default());
    palette
}

fn selected_id(palette: &CommandPalette) -> Option<&str> {
    palette
        .selected_command()
        .map(|command| command.id.as_str())
}

// traceability: untraced - post-v1 #253 R1064-253-CPPG-01/02: fixed eight-row pages clamp without wrapping.
// mutant: a page is seven rows, wraps, moves Page Up down, or clamps one row before the end.
#[test]
fn r1064_253_cppg_01_02_page_keys_move_by_eight_and_clamp() {
    let mut palette = palette();
    let ids: Vec<_> = palette
        .filtered_commands()
        .iter()
        .map(|command| command.id.clone())
        .collect();
    let count = ids.len();
    assert!(count > 17, "exercise full pages and both clamp boundaries");
    for index in [0, 1, 2, 7, 8, 9, count - 9, count - 8, count - 2, count - 1] {
        for down in [false, true] {
            palette.set_query("");
            for _ in 0..index {
                palette.select_next();
            }
            let expected = if down {
                (index + 8).min(count - 1)
            } else {
                index.saturating_sub(8)
            };
            palette.select_page(down);
            assert_eq!(selected_id(&palette), Some(ids[expected].as_str()));
            assert!(palette.is_open());
            assert_eq!(palette.query(), "");
        }
    }
}

// traceability: untraced - post-v1 #253 R1064-253-CPPG-01..04: pages use matching rows, including one and zero matches, and retain the query.
// mutant: Page Down clears the query or uses the unfiltered catalogue count.
#[test]
fn r1064_253_cppg_03_04_pages_preserve_filtered_and_empty_queries() {
    let mut palette = palette();
    for query in ["export", "quit", "zzzzqq"] {
        palette.set_query(query);
        let ids: Vec<_> = palette
            .filtered_commands()
            .iter()
            .map(|command| command.id.clone())
            .collect();
        match query {
            "export" => assert!((2..8).contains(&ids.len())),
            "quit" => assert_eq!(ids.len(), 1),
            _ => assert!(ids.is_empty()),
        }
        for _ in 0..2 {
            palette.select_page(true);
            assert_eq!(selected_id(&palette), ids.last().map(String::as_str));
            assert_eq!(palette.query(), query);
            assert!(palette.is_open());
            palette.select_page(false);
            assert_eq!(selected_id(&palette), ids.first().map(String::as_str));
            assert_eq!(palette.query(), query);
            assert!(palette.is_open());
        }
    }
}
