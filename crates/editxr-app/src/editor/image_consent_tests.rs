//! Tests for the image consent dialog button focus keys (Refs #471,
//! r1067-471-image-consent-home-end-backtab). The dialog is driven through
//! `open`, `accept_input` and `handle_key`: no clock, no terminal, no network.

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

// traceability: untraced - R1067-471-ICHE-01 R1067-471-ICHE-02 (F-059 dialog keyboard focus; manifest row needs a protected-path edit)
#[test]
fn r1067_471_iche_01_02_backtab_toggles_and_home_end_clamp_button_focus() {
    let mut d = ImageConsentDialog::new(notice());
    assert_eq!(d.focus(), ConsentFocus::Deny);
    assert_eq!(d.handle_key("backtab"), ConsentOutcome::Pending);
    assert_eq!(d.focus(), ConsentFocus::Allow);
    assert_eq!(d.handle_key("BackTab"), ConsentOutcome::Pending);
    assert_eq!(d.focus(), ConsentFocus::Deny);
    for _ in 0..2 {
        assert_eq!(d.handle_key("end"), ConsentOutcome::Pending);
        assert_eq!(d.focus(), ConsentFocus::Allow, "end clamps, never wraps");
    }
    for _ in 0..2 {
        assert_eq!(d.handle_key("home"), ConsentOutcome::Pending);
        assert_eq!(d.focus(), ConsentFocus::Deny, "home clamps, never wraps");
    }
    assert_eq!(d.handle_key("end"), ConsentOutcome::Pending);
    assert_eq!(d.focus(), ConsentFocus::Allow);
    let n = notice();
    assert_eq!(d.handle_key("enter"), ConsentOutcome::Granted(n.token));
}

// traceability: untraced - R1067-471-ICHE-03 (F-059 dialog pre-flush guard; manifest row needs a protected-path edit)
#[test]
fn r1067_471_iche_03_pre_flush_backtab_home_end_ignored_until_accept_input() {
    let mut d = ImageConsentDialog::open(notice());
    for key in ["end", "backtab", "home", "end"] {
        assert_eq!(d.handle_key(key), ConsentOutcome::Pending, "{key}");
        assert_eq!(d.focus(), ConsentFocus::Deny, "{key} before accept_input");
    }
    assert_eq!(d.handle_key("enter"), ConsentOutcome::Pending);
    d.accept_input();
    assert_eq!(d.focus(), ConsentFocus::Deny);
    assert_eq!(d.handle_key("enter"), ConsentOutcome::Denied);
}
