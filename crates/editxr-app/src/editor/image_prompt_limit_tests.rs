//! R1068-471 witnesses for boundary feedback on the Generate Image prompt.
use super::super::tests::create_test_app;
use super::*;
use editxr_imagegen::provider::MAX_PROMPT_CHARS;

fn prompt(app: &EditorApp) -> &str {
    match &app.image_generation.phase {
        Phase::Prompt(prompt) => prompt,
        _ => panic!("the Generate Image prompt is not open"),
    }
}

// traceability: untraced - R1068-471-IPL-01 specifies issue-specific prompt-limit feedback not yet covered by a F-059 contract (EX-471).
// mutant: accept the character after MAX_PROMPT_CHARS instead of setting the limit notice.
#[test]
fn r1068_471_ipl_01_typing_at_the_limit_keeps_the_prompt_and_shows_a_notice() {
    for key in ["z", "space", "界", "🦀"] {
        let (mut app, _dir) = create_test_app("original\n");
        let original = "界".repeat(MAX_PROMPT_CHARS);
        app.image_generation.phase = Phase::Prompt(original.clone());

        app.route_key(key);

        assert_eq!(prompt(&app), original, "key {key}");
        let notice = app.notification.as_deref().expect("limit notice");
        assert!(notice.contains("Generate Image prompt"), "{notice}");
        assert!(notice.contains("maximum length"), "{notice}");
    }
}

// traceability: untraced - R1068-471-IPL-02 specifies the issue-specific below-limit boundary (EX-471).
// mutant: show the maximum-length notice when accepting a character below the limit.
#[test]
fn r1068_471_ipl_02_one_below_the_limit_accepts_the_character_without_a_notice() {
    for (key, expected) in [("z", 'z'), ("space", ' '), ("界", '界'), ("🦀", '🦀')] {
        let (mut app, _dir) = create_test_app("original\n");
        app.image_generation.phase = Phase::Prompt("界".repeat(MAX_PROMPT_CHARS - 1));

        app.route_key(key);

        assert_eq!(prompt(&app).chars().count(), MAX_PROMPT_CHARS, "key {key}");
        assert!(prompt(&app).ends_with(expected), "key {key}");
        assert!(
            app.notification.is_none(),
            "no limit notice below the limit"
        );
    }
}

// traceability: untraced - R1068-471-IPL-03 pins existing deletion keys at the issue-specific prompt boundary (EX-471).
// mutant: reject deletion keys when the prompt is at MAX_PROMPT_CHARS.
#[test]
fn r1068_471_ipl_03_deletion_keys_work_at_the_limit() {
    let (mut app, _dir) = create_test_app("original\n");

    app.image_generation.phase = Phase::Prompt(format!("{}word", "x".repeat(MAX_PROMPT_CHARS - 4)));
    app.route_key("backspace");
    assert_eq!(prompt(&app).chars().count(), MAX_PROMPT_CHARS - 1);
    assert!(prompt(&app).ends_with("wor"));

    app.image_generation.phase =
        Phase::Prompt(format!("{} word", "x".repeat(MAX_PROMPT_CHARS - 5)));
    app.route_key("ctrl+w");
    assert_eq!(
        prompt(&app),
        format!("{} ", "x".repeat(MAX_PROMPT_CHARS - 5))
    );

    app.image_generation.phase =
        Phase::Prompt(format!("{} word", "x".repeat(MAX_PROMPT_CHARS - 5)));
    app.route_key("alt+backspace");
    assert_eq!(
        prompt(&app),
        format!("{} ", "x".repeat(MAX_PROMPT_CHARS - 5))
    );

    app.image_generation.phase = Phase::Prompt("x".repeat(MAX_PROMPT_CHARS));
    app.route_key("ctrl+u");
    assert_eq!(prompt(&app), "");
}

// traceability: untraced - R1068-471-IPL-02/03 and R1 P2-1 require below-cap recovery to retire its stale limit notice (EX-471).
// mutant: keep the maximum-length notice after a deletion or clear.
#[test]
fn r1068_471_ipl_02_deletion_and_clear_retire_the_limit_notice() {
    for key in ["backspace", "ctrl+u", "ctrl+a", "ctrl+w", "alt+backspace"] {
        let (mut app, _dir) = create_test_app("original\n");
        app.image_generation.phase =
            Phase::Prompt(format!("{} word", "界".repeat(MAX_PROMPT_CHARS - 5)));
        app.route_key("z");
        assert!(app
            .notification
            .as_deref()
            .unwrap()
            .contains("maximum length"));

        app.route_key(key);

        assert!(prompt(&app).chars().count() < MAX_PROMPT_CHARS, "key {key}");
        assert!(app.notification.is_none(), "stale limit notice after {key}");
        app.route_key("a");
        assert!(prompt(&app).ends_with('a'));
        assert!(
            app.notification.is_none(),
            "stale notice after resumed input"
        );
    }
}

// traceability: untraced - R1068-471-IPL-02 and R1 P2-1 require accepted input to retire a carried limit notice, including cap-minus-one (EX-471).
// mutant: clear the stale notice only when the resulting prompt is below the cap.
#[test]
fn r1068_471_ipl_02_accepted_input_retires_a_carried_limit_notice() {
    for key in ["a", "space", "界", "🦀"] {
        let (mut app, _dir) = create_test_app("original\n");
        app.image_generation.phase = Phase::Prompt("界".repeat(MAX_PROMPT_CHARS));
        app.route_key("z");
        assert!(app
            .notification
            .as_deref()
            .unwrap()
            .contains("maximum length"));
        // Carry the real rejected-key notice into a below-cap prompt fixture.
        app.image_generation.phase = Phase::Prompt("界".repeat(MAX_PROMPT_CHARS - 1));

        app.route_key(key);

        assert_eq!(prompt(&app).chars().count(), MAX_PROMPT_CHARS, "key {key}");
        assert!(app.notification.is_none(), "stale limit notice after {key}");
    }
}

// traceability: untraced - R1068-471-IPL-02 R1 repair must preserve unrelated notifications while retiring only the cap notice (EX-471).
// mutant: clear every notification after editing the prompt.
#[test]
fn r1068_471_ipl_02_recovery_preserves_unrelated_notifications() {
    for key in [
        "backspace",
        "ctrl+u",
        "ctrl+a",
        "ctrl+w",
        "alt+backspace",
        "a",
        "space",
    ] {
        let (mut app, _dir) = create_test_app("original\n");
        app.image_generation.phase = Phase::Prompt("界 word".into());
        app.notification = Some("Unrelated notification".into());

        app.route_key(key);

        assert_eq!(
            app.notification.as_deref(),
            Some("Unrelated notification"),
            "key {key}"
        );
    }
}

// traceability: untraced - R1068-471-IPL-02/03 resolution with #886 preserves caret-aware no-op keys and retires the limit notice only after shortening the prompt (EX-471).
// mutant: clear the cap notice on a no-op backspace/ctrl+k, or keep it after ctrl+k shortens a full prompt.
#[test]
fn r1068_471_ipl_03_caret_noops_keep_notice_and_ctrl_k_shortening_clears_it() {
    let (mut app, _dir) = create_test_app("original\n");
    let full = "界".repeat(MAX_PROMPT_CHARS);
    app.image_generation.phase = Phase::Prompt(full.clone());
    app.route_key("z");
    assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));

    app.route_key("home");
    app.route_key("backspace");
    assert_eq!(prompt(&app), full);
    assert_eq!(app.image_generation.prompt_caret, Some(0));
    assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));

    app.route_key("end");
    app.route_key("ctrl+k");
    assert_eq!(prompt(&app), full);
    assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));

    app.route_key("home");
    app.route_key("right");
    app.route_key("ctrl+k");
    assert_eq!(prompt(&app), "界");
    assert!(app.image_generation.prompt_caret.is_none());
    assert!(app.notification.is_none());
    app.route_key("a");
    assert_eq!(prompt(&app), "界a");
    assert!(app.notification.is_none());
}
