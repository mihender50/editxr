//! R1067-471 H/L focus movement without deciding consent.
use super::{ConsentFocus, ConsentOutcome, ImageConsentDialog};
use editxr_imagegen::worker::ConsentTerms;
use editxr_imagegen::ConsentNotice;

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

// traceability: untraced - R1067-471-01/02 one-increment witness; F-059 manifest mapping is deferred because the manifest is protected and outside this slice
#[test]
fn r1067_471_consent_01_02_h_and_l_toggle_focus_without_deciding() {
    let notice = notice();
    let mut dialog = ImageConsentDialog::new(notice.clone());
    assert_eq!(dialog.focus(), ConsentFocus::Deny);

    for (key, expected_focus) in [
        ("l", ConsentFocus::Allow),
        ("h", ConsentFocus::Deny),
        ("l", ConsentFocus::Allow),
    ] {
        assert_eq!(
            dialog.handle_key(key),
            ConsentOutcome::Pending,
            "{key} only moves focus; it must not decide consent"
        );
        assert_eq!(dialog.focus(), expected_focus, "after {key}");
        assert!(dialog.is_live(), "{key} must leave the dialog open");
    }

    assert_eq!(
        dialog.handle_key("enter"),
        ConsentOutcome::Granted(notice.token),
        "Enter still acts on the focused Allow button"
    );
}
