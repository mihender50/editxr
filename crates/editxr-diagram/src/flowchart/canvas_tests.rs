use super::canvas::*;

#[test]
fn width_helpers_count_wide_and_zero_width_chars() {
    assert_eq!(display_width("abc"), 3);
    assert_eq!(display_width("用户"), 4);
    assert_eq!(char_width('\u{0301}'), 0);
    assert_eq!(display_width("a\u{0301}"), 1);
}

#[test]
fn fit_label_truncates_with_an_ellipsis_within_the_budget() {
    assert_eq!(fit_label("short", 10), "short");
    let cut = fit_label("abcdefghij", 6);
    assert_eq!(cut, "abcde…");
    assert_eq!(display_width(&cut), 6);
    let wide = fit_label("用户登录系统", 7);
    assert!(display_width(&wide) <= 7, "{wide}");
    assert!(wide.ends_with('…'));
    assert_eq!(fit_label("a\u{7}b", 5), "ab");
}

#[test]
fn canvas_writes_are_bounded_and_wide_glyphs_take_two_cells() {
    let mut cv = Canvas::new(6, 2);
    cv.put(-1, 0, 'x', CellRole::Edge);
    cv.put(0, 99, 'x', CellRole::Edge);
    assert_eq!(cv.cropped().width(), 0);
    let used = cv.put_str(0, 1, "用a", CellRole::NodeText);
    assert_eq!(used, 3);
    assert_eq!(cv.to_plain_text(), " 用a\n\n");
    assert_eq!(cv.role_at(0, 2), Some(CellRole::NodeText));
    cv.put(0, 2, '#', CellRole::Edge);
    assert_eq!(cv.to_plain_text(), "  #a\n\n");
}

#[test]
fn plain_text_trims_trailing_blanks_and_crop_is_tight() {
    let mut cv = Canvas::new(10, 5);
    cv.put(1, 2, 'a', CellRole::NodeBorder);
    let cropped = cv.cropped();
    assert_eq!((cropped.width(), cropped.height()), (3, 2));
    assert_eq!(cropped.to_plain_text(), "\n  a\n");
}
