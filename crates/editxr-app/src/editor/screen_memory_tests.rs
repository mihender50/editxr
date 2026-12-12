use super::tests::create_test_app;
use super::*;

type CellChange = (&'static str, fn(&mut Cell));

// traceability: untraced - #386 physical-backing regression; feature mapping deferred to #471 closeout
#[test]
fn screen_retains_no_frame_backing_after_repaints() {
    let (mut app, dir) = create_test_app("hello\n");
    let mut screen = Screen::default();
    let mut paints = 0;
    let mut next_event = |_: Duration| Ok(None);
    for _ in 0..6 {
        app.handle_key("x");
        loop_step(
            &mut app,
            &mut screen,
            (80, 24),
            &mut |_: &Frame| {
                paints += 1;
                Ok(())
            },
            &mut next_event,
        )
        .expect("repaint");
        assert!(app.frame_slots.snapshot().live_backings <= 2);
    }
    assert_eq!(paints, 6, "changed source must paint on each pass");
    drop(app);
    drop(dir);
    assert!(
        !std::mem::needs_drop::<Screen>(),
        "Screen must not retain an owned Frame backing outside the charged slots"
    );
    assert!(
        std::mem::size_of::<Screen>() <= 64,
        "Screen must retain fixed-size metadata only"
    );
}

fn assert_fingerprint_change(before: &Frame, after: &Frame, label: &str) {
    assert_ne!(before, after, "{label}: fixture must change Frame equality");
    assert!(
        should_render(Some(&FrameFingerprint::new(before)), after, false),
        "{label}"
    );
    assert!(
        !should_render(Some(&FrameFingerprint::new(after)), after, false),
        "{label}: idle"
    );
}

// traceability: untraced - #386 repaint fingerprint regression; feature mapping deferred to #471 closeout
#[test]
fn screen_fingerprint_preserves_frame_equality_inputs() {
    let base = Frame::blank(24, 4, AmbiguousWidth::Narrow);
    assert_fingerprint_change(
        &base,
        &Frame::blank(23, 4, AmbiguousWidth::Narrow),
        "columns",
    );
    assert_fingerprint_change(&base, &Frame::blank(24, 3, AmbiguousWidth::Narrow), "rows");
    assert_fingerprint_change(
        &base,
        &Frame::blank(24, 4, AmbiguousWidth::Wide),
        "width policy",
    );
    let mut changed = base.clone();
    changed.set_cursor(Some(CellPosition { row: 0, col: 0 }));
    assert_fingerprint_change(&base, &changed, "cursor");
    changed = base.clone();
    changed.set_capabilities(editxr_core::frame::CapabilitySet::from_tokens([
        "osc66", "sgr",
    ]));
    assert_fingerprint_change(&base, &changed, "capabilities");
    let mut reordered = base.clone();
    reordered.set_capabilities(editxr_core::frame::CapabilitySet::from_tokens([
        "sgr", "osc66",
    ]));
    assert_eq!(
        FrameFingerprint::new(&changed),
        FrameFingerprint::new(&reordered)
    );
    for glyph in ["x", "漢", "e\u{301}", "👨‍👩‍👧‍👦"] {
        let mut changed = base.clone();
        let cell = Cell {
            glyph: glyph.to_owned(),
            ..Cell::blank()
        };
        changed
            .set_cell(CellPosition { row: 0, col: 0 }, cell)
            .unwrap();
        assert_fingerprint_change(&base, &changed, glyph);
    }
    let cell_edits: [CellChange; 12] = [
        ("cell width", |cell| cell.width = 2),
        ("foreground", |cell| cell.fg = Color::Rgb(1, 2, 3)),
        ("background", |cell| cell.bg = Color::Indexed(4)),
        ("bold", |cell| cell.modifiers.bold = true),
        ("dim", |cell| cell.modifiers.dim = true),
        ("italic", |cell| cell.modifiers.italic = true),
        ("underline", |cell| cell.modifiers.underline = true),
        ("blink", |cell| cell.modifiers.blink = true),
        ("reverse", |cell| cell.modifiers.reverse = true),
        ("hidden", |cell| cell.modifiers.hidden = true),
        ("strikethrough", |cell| cell.modifiers.strikethrough = true),
        ("target", |cell| cell.target = CellTarget::Synthetic),
    ];
    for (label, change) in cell_edits {
        let mut changed = base.clone();
        let mut cell = Cell::blank();
        change(&mut cell);
        changed
            .set_cell(CellPosition { row: 0, col: 0 }, cell)
            .unwrap();
        assert_fingerprint_change(&base, &changed, label);
    }
    assert_gutter_fingerprint_inputs(&base);
}

fn assert_gutter_fingerprint_inputs(base: &Frame) {
    let labels = vec![Some(1), None, Some(9)];
    let mut gutter = base.clone();
    gutter.set_line_numbers(2, labels.clone());
    assert_fingerprint_change(base, &gutter, "gutter presence");
    let mut changed = base.clone();
    changed.set_line_numbers(3, labels);
    assert_fingerprint_change(&gutter, &changed, "gutter width");
    changed = base.clone();
    changed.set_line_numbers(2, vec![Some(2), None, Some(9)]);
    assert_fingerprint_change(&gutter, &changed, "gutter labels");
    let mut overlay = gutter.clone();
    overlay
        .set_overlay_cell(CellPosition { row: 0, col: 0 }, Cell::source("x", 1))
        .unwrap();
    assert_fingerprint_change(&gutter, &overlay, "overlay presence");
    changed = gutter.clone();
    changed
        .set_overlay_cell(CellPosition { row: 0, col: 1 }, Cell::source("x", 1))
        .unwrap();
    assert_fingerprint_change(&overlay, &changed, "overlay position");
    changed = gutter.clone();
    changed
        .set_overlay_cell(CellPosition { row: 0, col: 0 }, Cell::source("y", 1))
        .unwrap();
    assert_fingerprint_change(&overlay, &changed, "overlay cell");
}
