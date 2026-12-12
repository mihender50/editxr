//! Explicit paid smoke test for R471-LIVE-05. Ordinary CI always ignores it,
//! even when `EDITXR_IMAGE_API_KEY` is present. Manual invocation requires that
//! variable AND `cargo test -p editxr-imagegen --test live_opt_in
//! -- --ignored --exact r471_live_paid_smoke`. Running that command consents to
//! one Gemini request for the fixed prompt and terms below. Never run in
//! CI's offline recorded-only validation. No asset or document is written here.
use editxr_imagegen::worker::{EditorImageResult, EditorImageTicket, EditorImageWorker};
use editxr_imagegen::{
    CancelFlag, LiveDocumentState, PermitBinding, PermitOptions, ProviderSelection,
};

fn wait(ticket: &mut EditorImageTicket) -> EditorImageResult {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(140);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "live request deadline"
        );
        match ticket.poll() {
            Ok(Some(Ok(result))) => return result,
            Ok(Some(Err(error))) => panic!("live request failed: {error}"),
            Ok(None) | Err(editxr_imagegen::LookupError::CredentialLookupStalled) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("live worker stopped: {error:?}"),
        }
    }
}

// traceability: untraced - R471-LIVE-05 manually opted-in paid smoke; intentionally excluded from ordinary CI and factory runs.
#[test]
#[ignore = "paid Gemini request; explicit --ignored and EDITXR_IMAGE_API_KEY required"]
fn r471_live_paid_smoke() {
    if std::env::var_os(editxr_imagegen::ENV_VAR).is_none() {
        eprintln!("skipped: EDITXR_IMAGE_API_KEY is not set");
        return;
    }
    let mut worker = EditorImageWorker::configured(ProviderSelection::Gemini);
    let (host, model, terms) = worker.terms();
    let binding = PermitBinding {
        provider_host: host.into(),
        model: model.into(),
        cost_terms: terms.into(),
        prompt: "A blue circle on a white background".into(),
        options: PermitOptions {
            aspect: "16:9".into(),
            size: "1K".into(),
        },
        document_id: 1,
        revision: 0,
        anchor: 0,
        operation_id: 0,
    };
    let cancel = CancelFlag::default();
    let mut ticket = worker
        .confirmed(binding, LiveDocumentState::new(1, 0, 0), cancel.clone())
        .unwrap();
    let EditorImageResult::Prepared(prepared, _) = wait(&mut ticket) else {
        panic!("expected prepared request")
    };
    let mut ticket = worker.generate(prepared, cancel).unwrap();
    let EditorImageResult::Generated(_, image) = wait(&mut ticket) else {
        panic!("expected image")
    };
    assert!(!image.bytes.is_empty());
}
