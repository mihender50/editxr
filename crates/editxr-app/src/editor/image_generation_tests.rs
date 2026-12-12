//! R471-LIVE witnesses. All credentials and responses are synthetic.
use super::tests::{arm, confirm, open, source, until};
use super::*;
use editxr_imagegen::credential::{
    CredentialError, CredentialHelper, KeySource, KeyStore, StoreError,
};
use editxr_imagegen::transport::{Endpoint, HttpResponse, HttpTransport, TransportError};
use editxr_imagegen::{ApiKey, ProviderSelection};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const FIXTURE: &[u8] =
    include_bytes!("../../../editxr-imagegen/tests/fixtures/gemini_success.json");
const FAKE_KEY: &str = "r471-synthetic-test-key";

struct RecordedServer {
    calls: Arc<AtomicUsize>,
    status: u16,
    body: Vec<u8>,
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}
impl HttpTransport for RecordedServer {
    fn post_json(
        &self,
        endpoint: &Endpoint,
        key: &ApiKey,
        body: &[u8],
    ) -> Result<HttpResponse, TransportError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(endpoint.url(), Endpoint::gemini().url());
        assert!(
            key.expose() == FAKE_KEY,
            "synthetic credential must reach only the auth boundary"
        );
        let expected = editxr_imagegen::provider::build_request_body(
            &editxr_imagegen::provider::ImageRequest::new("a cat").unwrap(),
        )
        .unwrap();
        assert!(
            body == expected,
            "only the previewed prompt/options may be sent"
        );
        if let Some((entered, release)) = self.gate.lock().unwrap().take() {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        Ok(HttpResponse {
            status: self.status,
            body: self.body.clone(),
        })
    }
}

/// A recorded loopback server used only by this test module. Production
/// transport still receives the fixed HTTPS endpoint, never a URL override.
struct LocalRecordedServer {
    address: std::net::SocketAddr,
    calls: Arc<AtomicUsize>,
}
impl HttpTransport for LocalRecordedServer {
    fn post_json(
        &self,
        endpoint: &Endpoint,
        key: &ApiKey,
        body: &[u8],
    ) -> Result<HttpResponse, TransportError> {
        use std::io::{Read, Write};
        assert_eq!(endpoint, &Endpoint::gemini());
        let mut stream = std::net::TcpStream::connect(self.address).unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream, "POST {} HTTP/1.1\r\nHost: {}\r\nx-goog-api-key: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            editxr_imagegen::provider::generate_path(), endpoint.host(), key.expose(), body.len()).unwrap();
        stream.write_all(body).unwrap();
        let mut response = Vec::new();
        stream.take(1024 * 1024).read_to_end(&mut response).unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse {
            status: 200,
            body: response[split + 4..].to_vec(),
        })
    }
}
fn local_server(
    calls: Arc<AtomicUsize>,
) -> (Arc<LocalRecordedServer>, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            if let Ok((stream, _)) = listener.accept() {
                break stream;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "expected one consented request"
            );
            std::thread::yield_now();
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let expected = editxr_imagegen::provider::build_request_body(
            &editxr_imagegen::provider::ImageRequest::new("a cat").unwrap(),
        )
        .unwrap();
        let mut request = Vec::new();
        let mut byte = [0; 1];
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 4096);
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        let header = String::from_utf8(request).unwrap();
        assert!(header.starts_with(&format!(
            "POST {} HTTP/1.1\r\n",
            editxr_imagegen::provider::generate_path()
        )));
        assert!(header.contains(&format!(
            "Host: {}\r\n",
            editxr_imagegen::provider::GEMINI_HOST
        )));
        assert!(header.contains(&format!("x-goog-api-key: {FAKE_KEY}\r\n")));
        assert!(!header.lines().next().unwrap().contains(FAKE_KEY));
        let mut body = vec![0; expected.len()];
        stream.read_exact(&mut body).unwrap();
        assert!(
            body == expected,
            "server must receive exactly the approved request"
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            FIXTURE.len()
        )
        .unwrap();
        stream.write_all(FIXTURE).unwrap();
    });
    (Arc::new(LocalRecordedServer { address, calls }), handle)
}

struct FakeStore;
impl KeyStore for FakeStore {
    fn get(&self) -> Result<Option<ApiKey>, StoreError> {
        Ok(None)
    }
    fn set(&self, _: &ApiKey) -> Result<(), StoreError> {
        panic!("no credential writes")
    }
}

fn setup(
    status: u16,
    body: &[u8],
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let (mut app, dir) = super::super::tests::create_test_app("original\n");
    let calls = Arc::new(AtomicUsize::new(0));
    let lookups = Arc::new(AtomicUsize::new(0));
    let count = lookups.clone();
    let helper = CredentialHelper::with_parts(FakeStore, |_| Some(FAKE_KEY.into()));
    app.image_generation.worker = EditorImageWorker::with_gemini(
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            helper.lookup()
        }),
        Arc::new(RecordedServer {
            calls: calls.clone(),
            status,
            body: body.to_vec(),
            gate: Mutex::new(None),
        }),
    );
    (app, dir, calls, lookups)
}
fn prepared(app: &mut EditorApp) {
    confirm(app);
    until(app, |app| {
        matches!(app.image_generation.phase, Phase::Fallback { .. })
    });
}
fn finish(app: &mut EditorApp) {
    until(app, |app| matches!(app.image_generation.phase, Phase::Idle));
}

// mutant: omit assets/ from the inserted image destination.
// traceability: untraced - R471-LIVE-01/02/04/05 recorded Gemini request, publication and one semantic undoable edit.
#[test]
fn r471_live_recorded_response_inserts_one_undoable_asset_and_requires_fresh_consent() {
    let (mut app, dir, calls, lookups) = setup(200, FIXTURE);
    let (transport, server) = local_server(calls.clone());
    let count = lookups.clone();
    let helper = CredentialHelper::with_parts(FakeStore, |_| Some(FAKE_KEY.into()));
    app.image_generation.worker = EditorImageWorker::with_gemini(
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            helper.lookup()
        }),
        transport,
    );
    let revision = app.editor_state.document.revision();
    open(&mut app);
    let Phase::Consent { capture, .. } = &app.image_generation.phase else {
        panic!("preview")
    };
    let preview = notice(capture, false);
    assert_eq!(preview.host, editxr_imagegen::provider::GEMINI_HOST);
    assert_eq!(preview.model, editxr_imagegen::provider::GEMINI_MODEL);
    assert_eq!(preview.prompt, "a cat");
    for text in [
        "charge",
        "cancel",
        "Keychain",
        "16:9",
        "1K",
        "assets",
        "Attempts remaining: 5",
    ] {
        assert!(preview.cost_note.contains(text));
    }
    app.route_key("tab");
    app.route_key("enter"); // Unpainted input is not consent.
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    prepared(&mut app);
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let Phase::Fallback { capture, .. } = &app.image_generation.phase else {
        panic!("source disclosure")
    };
    let preview = notice(capture, true);
    assert!(preview.cost_note.contains("EDITXR_IMAGE_API_KEY"));
    assert!(!preview.cost_note.contains(FAKE_KEY));
    confirm(&mut app);
    finish(&mut app);
    server.join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(app.image_generation.worker.attempts_remaining(), 4);
    assert_eq!(
        app.editor_state.document.revision().get(),
        revision.get() + 1
    );
    let changed = source(&app);
    assert!(changed.starts_with("![Generated image](./assets/image-"));
    assert_eq!(changed.matches("![Generated image]").count(), 1);
    assert!(!changed.contains(FAKE_KEY));
    assert!(!changed.contains("a cat"));
    let files: Vec<_> = std::fs::read_dir(dir.path().join("assets"))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(files.len(), 1);
    let expected = editxr_imagegen::provider::parse_response(200, FIXTURE).unwrap();
    assert_eq!(std::fs::read(files[0].path()).unwrap(), expected.bytes);
    app.apply_history(super::super::HistoryIntent::Undo);
    assert_eq!(source(&app), "original\n");
    assert!(files[0].path().exists());
    app.apply_history(super::super::HistoryIntent::Redo);
    assert_eq!(source(&app), changed);
    open(&mut app);
    app.route_key("enter"); // New preview starts on Deny.
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    app.route_key("esc");
}

// mutant: remove the post-lookup target revalidation before dispatch.
// traceability: untraced - R471-LIVE-02/03/04 cancellation, stale target, default configuration and blocked lookup fail closed.
#[test]
fn r471_live_default_cancel_and_stale_lookup_leave_source_and_attempts_unchanged() {
    for action in [
        "default",
        "cancel-preview",
        "stale-preview",
        "cancel-source",
        "stale-lookup",
        "cancel-lookup",
    ] {
        let (mut app, dir, calls, lookups) = setup(200, FIXTURE);
        if action == "default" {
            // GEA1-01: the default configuration is disabled; the command says so at
            // once, opens neither the prompt nor the consent, and touches nothing.
            app.image_generation.worker =
                EditorImageWorker::configured(ProviderSelection::default());
            let before = source(&app);
            app.start_image_generation();
            assert!(matches!(app.image_generation.phase, Phase::Idle));
            assert_eq!(
                app.notification.as_deref(),
                Some("live generation is disabled")
            );
            assert_eq!(source(&app), before);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert_eq!(lookups.load(Ordering::SeqCst), 0);
            assert!(!dir.path().join("assets").exists());
            continue;
        }
        let (entered, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(Some(wait));
        if action.ends_with("lookup") {
            let count = lookups.clone();
            app.image_generation.worker = EditorImageWorker::with_gemini(
                Arc::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    entered.send(()).unwrap();
                    wait.lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                    Ok((ApiKey::new(FAKE_KEY.into()), KeySource::Keychain))
                }),
                Arc::new(RecordedServer {
                    calls: calls.clone(),
                    status: 200,
                    body: FIXTURE.to_vec(),
                    gate: Mutex::new(None),
                }),
            );
        }
        open(&mut app);
        if action == "stale-preview" {
            app.insert_char('x');
        }
        let before = source(&app);
        let revision = app.editor_state.document.revision();
        if action == "cancel-preview" {
            app.route_key("esc");
        } else if action == "cancel-source" {
            prepared(&mut app);
            app.route_key("esc");
        } else {
            confirm(&mut app);
            if action.ends_with("lookup") {
                ready.recv_timeout(Duration::from_secs(5)).unwrap();
                if action == "cancel-lookup" {
                    app.route_key("esc");
                    assert!(app.image_generation.worker.occupied());
                    app.start_image_generation();
                    assert!(matches!(app.image_generation.phase, Phase::Idle));
                } else {
                    app.insert_char('x');
                }
                release.send(()).unwrap();
            }
            finish(&mut app);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{action}");
        assert_eq!(app.image_generation.worker.attempts_remaining(), 5);
        assert!(!dir.path().join("assets").exists());
        if action == "stale-lookup" {
            assert_eq!(source(&app), format!("x{before}"));
            assert_eq!(
                app.editor_state.document.revision().get(),
                revision.get() + 1
            );
        } else {
            assert_eq!(source(&app), before);
            assert_eq!(app.editor_state.document.revision(), revision);
        }
        let expected = usize::from(matches!(
            action,
            "cancel-source" | "stale-lookup" | "cancel-lookup"
        ));
        assert_eq!(lookups.load(Ordering::SeqCst), expected);
    }
}

// mutant: return Ready after a missing or denied credential instead of failing preparation.
// traceability: untraced - R471-LIVE-03 missing credentials and failed preparation explain refusal without source mutation.
#[test]
fn r471_live_missing_or_denied_credentials_are_actionable_without_dispatch() {
    for (error, message) in [
        (CredentialError::Missing, "no image API key"),
        (
            CredentialError::KeychainUnavailable(StoreError::Locked),
            "OS keychain",
        ),
        (CredentialError::InvalidValue(KeySource::Env), "invalid"),
    ] {
        let (mut app, dir, calls, _) = setup(200, FIXTURE);
        app.image_generation.worker = EditorImageWorker::with_gemini(
            Arc::new(move || Err(error)),
            Arc::new(RecordedServer {
                calls: calls.clone(),
                status: 200,
                body: FIXTURE.to_vec(),
                gate: Mutex::new(None),
            }),
        );
        let revision = app.editor_state.document.revision();
        open(&mut app);
        confirm(&mut app);
        finish(&mut app);
        assert!(app.notification.as_ref().unwrap().contains(message));
        assert!(!app.notification.as_ref().unwrap().contains(FAKE_KEY));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(app.image_generation.worker.attempts_remaining(), 5);
        assert_eq!(source(&app), "original\n");
        assert_eq!(app.editor_state.document.revision(), revision);
        assert!(!dir.path().join("assets").exists());
    }
}

// mutant: allow publication errors to insert a reference anyway.
// traceability: untraced - R471-LIVE-03/04 provider validation and publication failures preserve bytes and revision.
#[test]
fn r471_live_invalid_response_or_unusable_assets_directory_cannot_insert() {
    for (status, body, block_directory) in [
        (200, b"invalid".as_slice(), false),
        (429, FIXTURE, false),
        (200, FIXTURE, true),
    ] {
        let (mut app, dir, calls, _) = setup(status, body);
        if block_directory {
            std::fs::write(dir.path().join("assets"), b"must not overwrite").unwrap();
        }
        let revision = app.editor_state.document.revision();
        open(&mut app);
        prepared(&mut app);
        confirm(&mut app);
        finish(&mut app);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(source(&app), "original\n");
        assert_eq!(app.editor_state.document.revision(), revision);
        assert_eq!(app.image_generation.worker.attempts_remaining(), 4);
        assert!(app.notification.is_some());
        if block_directory {
            assert_eq!(
                std::fs::read(dir.path().join("assets")).unwrap(),
                b"must not overwrite"
            );
        } else {
            assert!(!dir.path().join("assets").exists());
        }
    }
}

// mutant: authorize publication using captured state after the live target becomes stale.
// traceability: untraced - R471-LIVE-04 cancel or stale target during generation never inserts automatically.
#[test]
fn r471_live_late_cancel_or_stale_response_never_publishes_automatically() {
    for cancel in [true, false] {
        let (mut app, dir, calls, _) = setup(200, FIXTURE);
        let (entered, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        app.image_generation.worker = EditorImageWorker::with_gemini(
            Arc::new(|| Ok((ApiKey::new(FAKE_KEY.into()), KeySource::Keychain))),
            Arc::new(RecordedServer {
                calls: calls.clone(),
                status: 200,
                body: FIXTURE.to_vec(),
                gate: Mutex::new(Some((entered, wait))),
            }),
        );
        open(&mut app);
        prepared(&mut app);
        confirm(&mut app);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        if cancel {
            app.route_key("esc");
        } else {
            app.insert_char('x');
        }
        let revision = app.editor_state.document.revision();
        let before = source(&app);
        release.send(()).unwrap();
        until(&mut app, |app| {
            !app.image_generation.worker.occupied() && !app.image_generation.pending()
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(source(&app), before);
        assert_eq!(app.editor_state.document.revision(), revision);
        assert!(!dir.path().join("assets").exists());
        if !cancel {
            assert!(matches!(
                app.image_generation.phase,
                Phase::Disposition { .. }
            ));
            arm(&mut app);
            app.route_key("esc");
        }
    }
}

// mutant: trust a restricted workspace provider or retain a prior startup selection.
// traceability: untraced - R471-LIVE-01/03/05 config trust, unknown values, malformed layers and one-use startup snapshot.
#[test]
fn r471_live_startup_config_defaults_unknown_invalid_and_untrusted_to_stub() {
    for (user, workspace, trust, expected) in [
        (
            "",
            "",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Stub,
        ),
        (
            "provider = \"unknown\"",
            "",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Stub,
        ),
        (
            "provider = \"gemini\"",
            "provider = \"stub\"",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Stub,
        ),
        (
            "provider = \"gemini\"",
            "provider = \"stub\"",
            editxr_core::WorkspaceTrust::Restricted,
            ProviderSelection::Gemini,
        ),
        (
            "",
            "provider = \"gemini\"",
            editxr_core::WorkspaceTrust::Restricted,
            ProviderSelection::Stub,
        ),
        (
            "",
            "provider = \"gemini\"",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Gemini,
        ),
        (
            "provider = \"gemini\"\nunknown = true",
            "",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Stub,
        ),
        (
            "provider = \"gemini\"\nprovider = \"gemini\"",
            "",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Stub,
        ),
        (
            "provider = \"Gemini\"",
            "",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Stub,
        ),
        (
            "provider = true",
            "",
            editxr_core::WorkspaceTrust::Trusted,
            ProviderSelection::Stub,
        ),
    ] {
        let dir = crate::testutil::ScratchDir::new("live-config-matrix");
        for (path, content) in [(".config/editxr", user), ("workspace/.editxr", workspace)] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("config.toml"),
                format!("[image_generation]\n{content}\n"),
            )
            .unwrap();
        }
        let options = crate::OpenOptions {
            path: dir.path().join("workspace/doc.md"),
            readonly: false,
            line: None,
            workspace_root: Some(dir.path().join("workspace")),
        };
        let env = crate::config_loader::ConfigEnv {
            os: "linux".into(),
            home: Some(dir.path().to_path_buf()),
            xdg_config_home: None,
            appdata: None,
        };
        let _ = crate::config_loader::load_open_configuration(&options, trust, &env);
        let (app, _document) = super::super::tests::create_test_app("original\n");
        let host = app.image_generation.worker.terms().0;
        assert_eq!(
            host,
            if expected == ProviderSelection::Gemini {
                editxr_imagegen::provider::GEMINI_HOST
            } else {
                EDITOR_STUB_HOST
            }
        );
        let (next, _next_document) = super::super::tests::create_test_app("original\n");
        assert_eq!(next.image_generation.worker.terms().0, EDITOR_STUB_HOST);
    }
}

// mutant: do not reserve an attempt when dispatching Gemini.
// traceability: untraced - R471-LIVE-02/03/05 attempts at cap-1, cap and cap+1; failed responses count and pre-dispatch Esc does not.
#[test]
fn r471_live_session_cap_counts_failed_dispatches_and_refuses_sixth_lookup() {
    let (mut app, dir, calls, lookups) = setup(429, FIXTURE);
    for used in 0..editxr_imagegen::worker::DEFAULT_SESSION_CAP {
        open(&mut app);
        prepared(&mut app);
        confirm(&mut app);
        finish(&mut app);
        assert_eq!(app.image_generation.worker.attempts_remaining(), 4 - used);
    }
    open(&mut app);
    confirm(&mut app);
    finish(&mut app);
    assert!(app.notification.as_ref().unwrap().contains("session limit"));
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert_eq!(lookups.load(Ordering::SeqCst), 5);
    assert_eq!(source(&app), "original\n");
    assert!(!dir.path().join("assets").exists());
}

// mutant: arm a live consent dialog even when the full disclosure is clipped.
// traceability: untraced - R471-LIVE-02 exact prompt and terms must be painted before consent, including after narrow resize.
#[test]
fn r471_live_clipped_disclosure_requires_resize_before_confirmation() {
    let (mut app, _dir, calls, lookups) = setup(200, FIXTURE);
    app.start_image_generation();
    app.image_generation.phase = Phase::Prompt("猫e\u{301}👩‍💻".into());
    app.route_key("enter");
    arm(&mut app); // A later small frame must revoke an earlier presentation.
    for width in [1, 2, 3, 24, 80] {
        let mut screen = super::super::Screen::default();
        super::super::paint_admitted_frame(
            &mut app,
            &mut screen,
            (width, 3),
            true,
            &mut |_| Ok(()),
        )
        .unwrap();
        app.image_generation.arm();
        app.route_key("tab");
        app.route_key("enter");
        assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
    }
    prepared(&mut app);
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    app.route_key("esc");
}

// mutant: bypass the credential-source disclosure and dispatch immediately.
// traceability: untraced - R471-LIVE-02/03 explicit source and unavailable-keychain warnings require fresh Proceed before dispatch.
#[test]
fn r471_live_source_disclosure_warns_and_esc_burns_no_attempt() {
    for source_kind in [
        KeySource::Keychain,
        KeySource::Env,
        KeySource::EnvFallback(StoreError::Platform),
        KeySource::EnvFallback(StoreError::NotPersistent),
    ] {
        let (mut app, _dir, calls, lookups) = setup(200, FIXTURE);
        let count = lookups.clone();
        app.image_generation.worker = EditorImageWorker::with_gemini(
            Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Ok((ApiKey::new(FAKE_KEY.into()), source_kind))
            }),
            Arc::new(RecordedServer {
                calls: calls.clone(),
                status: 200,
                body: FIXTURE.to_vec(),
                gate: Mutex::new(None),
            }),
        );
        open(&mut app);
        prepared(&mut app);
        let Phase::Fallback { capture, .. } = &app.image_generation.phase else {
            panic!("source preview")
        };
        let text = notice(capture, true).cost_note;
        assert!(text.contains(&editxr_imagegen::KeyStatus::Configured(source_kind).to_string()));
        assert_eq!(
            text.contains("keychain unavailable"),
            matches!(source_kind, KeySource::EnvFallback(_))
        );
        assert!(!text.contains(FAKE_KEY));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        app.route_key("esc");
        assert_eq!(app.image_generation.worker.attempts_remaining(), 5);
        assert_eq!(source(&app), "original\n");
        open(&mut app);
        prepared(&mut app);
        confirm(&mut app);
        finish(&mut app);
        assert_eq!(lookups.load(Ordering::SeqCst), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(app.image_generation.worker.attempts_remaining(), 4);
    }
}

fn open_empty_image_prompt(app: &mut EditorApp) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    app.route_key("enter");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open with an empty typed prompt"
    );
}

fn type_into_image_prompt(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.route_key("space");
        } else {
            let key = ch.to_string();
            app.route_key(&key);
        }
    }
}

// mutant: generation_prompt_key pops only one character on ctrl+u instead of clearing prompt.
// traceability: untraced - R1058-471-IPCU-01/04 Ctrl+U clears a typed image prompt and keeps the prompt open without worker or document mutation.
#[test]
fn image_prompt_ctrl_u_clears_typed_prompt_and_keeps_prompt_open() {
    let (mut app, _dir, calls, lookups) = setup(200, FIXTURE);
    let revision = app.editor_state.document.revision();
    open_empty_image_prompt(&mut app);
    type_into_image_prompt(&mut app, "sunset over mountains");
    let before_lines = app.image_generation.lines(80).expect("prompt lines");
    assert_eq!(before_lines[1], "sunset over mountains");

    app.route_key("ctrl+u");

    assert!(app.image_generation.modal());
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must stay open with an empty typed prompt after ctrl+u"
    );
    let after_lines = app.image_generation.lines(80).expect("prompt lines");
    assert!(after_lines[0].starts_with("Generate image ("));
    assert_eq!(after_lines[1], "");
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(source(&app), "original\n");
    assert_eq!(app.editor_state.document.revision(), revision);
}

// mutant: generation_prompt_key cancels and returns early on ctrl+u instead of keeping Phase::Prompt open.
// traceability: untraced - R1058-471-IPCU-02/04 Ctrl+U on an empty image prompt neither cancels nor confirms.
#[test]
fn image_prompt_ctrl_u_on_empty_prompt_neither_cancels_nor_confirms() {
    let (mut app, _dir, calls, lookups) = setup(200, FIXTURE);
    let revision = app.editor_state.document.revision();
    open_empty_image_prompt(&mut app);
    let before_notification = app.notification.clone();

    app.route_key("ctrl+u");

    assert!(app.image_generation.modal());
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Ctrl+U on a freshly opened empty Generate Image prompt must keep Phase::Prompt open with an empty string"
    );
    assert_eq!(app.notification, before_notification);
    let lines = app.image_generation.lines(80).expect("prompt lines");
    assert!(lines[0].starts_with("Generate image ("));
    assert_eq!(lines[1], "");

    type_into_image_prompt(&mut app, "x");
    app.route_key("ctrl+u");
    app.route_key("ctrl+u");
    assert!(app.image_generation.modal());
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Repeated Ctrl+U after clearing to empty must keep Phase::Prompt open with an empty string"
    );
    assert_eq!(app.image_generation.lines(80).expect("prompt lines")[1], "");
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(source(&app), "original\n");
    assert_eq!(app.editor_state.document.revision(), revision);
}

// mutant: generation_prompt_key ignores ctrl+u and leaves the prior draft in the prompt.
// traceability: untraced - R1058-471-IPCU-03/04 typing after Ctrl+U submits only the new prompt text to consent.
#[test]
fn image_prompt_typing_after_ctrl_u_submits_only_new_prompt_to_consent() {
    let (mut app, _dir, calls, lookups) = setup(200, FIXTURE);
    let revision = app.editor_state.document.revision();
    open_empty_image_prompt(&mut app);
    type_into_image_prompt(&mut app, "old draft");
    assert_eq!(
        app.image_generation.lines(80).expect("prompt lines")[1],
        "old draft"
    );

    app.route_key("ctrl+u");
    type_into_image_prompt(&mut app, "new owl");
    app.route_key("enter");

    let Phase::Consent { capture, .. } = &app.image_generation.phase else {
        panic!("expected Phase::Consent after typing new description and pressing enter");
    };
    let preview = notice(capture, false);
    assert_eq!(preview.prompt, "new owl");
    assert!(!preview.prompt.contains("old draft"));
    let consent_lines = app.image_generation.lines(80).expect("consent lines");
    assert!(
        consent_lines.iter().any(|line| line == "Prompt: new owl"),
        "consent notice must display 'Prompt: new owl', got {consent_lines:?}"
    );
    assert!(
        !consent_lines.iter().any(|line| line.contains("old draft")),
        "consent notice must not contain cleared draft 'old draft', got {consent_lines:?}"
    );
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(source(&app), "original\n");
    assert_eq!(app.editor_state.document.revision(), revision);
    app.route_key("esc");
}

// mutant: generation_prompt_key clears the whole prompt on ctrl+w like ctrl+u, pops one character like backspace, or fails to skip trailing spaces before the last word.
// traceability: untraced - R1067-471-IPCW-01/03 Ctrl+W deletes the trailing word and trailing spaces in the open Generate Image prompt without document or worker effects.
#[test]
fn r1067_471_ipcw_01_03_ctrl_w_deletes_trailing_word_and_submits_updated_prompt() {
    let (mut app, _dir, calls, lookups) = setup(200, FIXTURE);
    let revision = app.editor_state.document.revision();
    open_empty_image_prompt(&mut app);
    type_into_image_prompt(&mut app, "sunset over mountains  ");
    assert_eq!(
        app.image_generation.lines(80).expect("prompt lines")[1],
        "sunset over mountains  "
    );

    app.route_key("ctrl+w");
    assert!(app.image_generation.modal());
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "sunset over "),
        "first Ctrl+W must strip trailing spaces and the last word"
    );
    assert_eq!(
        app.image_generation.lines(80).expect("prompt lines")[1],
        "sunset over "
    );

    app.route_key("ctrl+w");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "sunset "),
        "second Ctrl+W must strip the next word and keep the whitespace before it"
    );
    assert_eq!(
        app.image_generation.lines(80).expect("prompt lines")[1],
        "sunset "
    );
    assert!(!app.image_generation.worker.occupied());

    type_into_image_prompt(&mut app, "sea");
    app.route_key("enter");
    let Phase::Consent { capture, .. } = &app.image_generation.phase else {
        panic!("expected Phase::Consent after Ctrl+W, typing and enter");
    };
    assert_eq!(notice(capture, false).prompt, "sunset sea");
    let consent_lines = app.image_generation.lines(80).expect("consent lines");
    assert!(
        consent_lines
            .iter()
            .any(|line| line == "Prompt: sunset sea"),
        "consent notice must display 'Prompt: sunset sea', got {consent_lines:?}"
    );
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(source(&app), "original\n");
    assert_eq!(app.editor_state.document.revision(), revision);
    app.route_key("esc");
}

// mutant: generation_prompt_key cancels, confirms or leaves the prompt unchanged on ctrl+w for a single word or empty prompt.
// traceability: untraced - R1067-471-IPCW-02 Ctrl+W on a single word or empty Generate Image prompt leaves it open and empty.
#[test]
fn r1067_471_ipcw_02_ctrl_w_on_single_word_or_empty_keeps_prompt_open() {
    let (mut app, _dir, calls, lookups) = setup(200, FIXTURE);
    let revision = app.editor_state.document.revision();
    open_empty_image_prompt(&mut app);
    type_into_image_prompt(&mut app, "owl");

    app.route_key("ctrl+w");
    assert!(app.image_generation.modal());
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Ctrl+W on a single word must leave an empty typed prompt"
    );
    app.route_key("ctrl+w");
    assert!(app.image_generation.modal());
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Ctrl+W on an empty prompt must keep Phase::Prompt open and empty"
    );
    assert_eq!(app.image_generation.lines(80).expect("prompt lines")[1], "");

    type_into_image_prompt(&mut app, "  ");
    app.route_key("ctrl+w");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Ctrl+W on a whitespace-only prompt must leave an empty typed prompt"
    );
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(source(&app), "original\n");
    assert_eq!(app.editor_state.document.revision(), revision);
}
