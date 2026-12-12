//! R1068 consent focus coverage for vertical and vim-style navigation.

use super::*;
use editxr_imagegen::worker::ConsentTerms;

fn notice() -> ConsentNotice {
    let terms = ConsentTerms::new("generativelanguage.googleapis.com", "m-1", "cost line");
    ConsentNotice {
        host: "generativelanguage.googleapis.com".to_owned(),
        model: "m-1".to_owned(),
        prompt: "a cat".to_owned(),
        cost_note: "cost line".to_owned(),
        token: terms.token(),
    }
}

// traceability: untraced - R1068-471-ICUD-01 and R1068-471-ICUD-03 post-v1 consent button focus coverage; F-059 manifest mapping is protected.
#[test]
fn r1068_471_icud_01_up_down_j_k_toggle_focus_without_deciding() {
    let mut dialog = ImageConsentDialog::new(notice());
    for (key, expected_focus) in [
        ("up", ConsentFocus::Allow),
        ("down", ConsentFocus::Deny),
        ("j", ConsentFocus::Allow),
        ("k", ConsentFocus::Deny),
    ] {
        assert_eq!(dialog.handle_key(key), ConsentOutcome::Pending, "{key}");
        assert_eq!(dialog.focus(), expected_focus, "{key}");
    }
    assert_eq!(dialog.handle_key("enter"), ConsentOutcome::Denied);

    let n = notice();
    let mut allow = ImageConsentDialog::new(n.clone());
    assert_eq!(allow.handle_key("j"), ConsentOutcome::Pending);
    assert_eq!(allow.focus(), ConsentFocus::Allow);
    assert_eq!(allow.handle_key("enter"), ConsentOutcome::Granted(n.token));
}

// traceability: untraced - R1068-471-ICUD-02 pre-input consent navigation stays inert until input is accepted; F-059 manifest mapping is protected.
#[test]
fn r1068_471_icud_02_pre_flush_up_down_j_k_are_ignored() {
    let mut dialog = ImageConsentDialog::open(notice());
    for key in ["up", "down", "j", "k"] {
        assert_eq!(dialog.handle_key(key), ConsentOutcome::Pending, "{key}");
        assert_eq!(
            dialog.focus(),
            ConsentFocus::Deny,
            "{key} before accept_input"
        );
    }
    assert_eq!(dialog.handle_key("enter"), ConsentOutcome::Pending);
    dialog.accept_input();
    assert_eq!(dialog.handle_key("enter"), ConsentOutcome::Denied);
}
