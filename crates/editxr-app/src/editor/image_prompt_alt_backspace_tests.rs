//! R1067-471-IPAB: Alt+Backspace deletes the last word of the open Generate Image prompt like Ctrl+W.
use super::super::tests::create_test_app;
use super::*;

fn open_prompt(app: &mut EditorApp) {
    super::enable_generation_for_test(app);
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    app.route_key("enter");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open with an empty typed prompt"
    );
}

fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.route_key("space");
        } else {
            app.route_key(&ch.to_string());
        }
    }
}

fn prompt(app: &EditorApp) -> String {
    match &app.image_generation.phase {
        Phase::Prompt(p) => p.clone(),
        _ => panic!("the Generate Image prompt is not open"),
    }
}

// traceability: untraced - R1067-471-IPAB-01/02 Alt+Backspace deletes the last word in the open Generate Image prompt without cancelling, submitting or touching the document.
// mutant: drop the alt+backspace pattern from the ctrl+w arm of generation_prompt_key, or make it clear the whole prompt or submit it.
#[test]
fn r1067_471_ipab_01_02_alt_backspace_deletes_last_word_like_ctrl_w() {
    let (mut app, _dir) = create_test_app("original\n");
    let revision = app.editor_state.document.revision();
    open_prompt(&mut app);
    type_text(&mut app, "a red   fox");

    app.route_key("alt+backspace");
    assert!(app.image_generation.modal(), "the prompt stays open");
    assert_eq!(prompt(&app), "a red   ");
    app.route_key("alt+backspace");
    assert_eq!(prompt(&app), "a ");
    assert!(
        !app.image_generation.worker.occupied(),
        "no request started"
    );

    // The same state Ctrl+W reaches.
    let mut twin = create_test_app("original\n");
    open_prompt(&mut twin.0);
    type_text(&mut twin.0, "a red   fox");
    twin.0.route_key("ctrl+w");
    twin.0.route_key("ctrl+w");
    assert_eq!(prompt(&twin.0), prompt(&app));

    // Single word and empty prompt keep the prompt open and empty.
    app.route_key("alt+backspace");
    assert_eq!(prompt(&app), "");
    app.route_key("alt+backspace");
    assert!(app.image_generation.modal());
    assert_eq!(prompt(&app), "");

    assert_eq!(
        String::from_utf8(app.document_bytes()).unwrap(),
        "original\n"
    );
    assert_eq!(app.editor_state.document.revision(), revision);
    app.route_key("esc");
}
