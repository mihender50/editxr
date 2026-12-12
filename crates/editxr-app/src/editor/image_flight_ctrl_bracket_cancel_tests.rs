//! R1209-851: decoded Ctrl+[ cancels image flights while preserving receipts.
use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_imagegen::{ImageError, ImageProvider};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);

struct Provider {
    entered: Option<mpsc::Sender<()>>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}
impl ImageProvider for Provider {
    fn generate(
        &self,
        _: &editxr_imagegen::ImageRequest,
        _: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        if let Some(entered) = &self.entered {
            entered.send(()).unwrap();
        }
        if let Some(wait) = self.release.lock().unwrap().take() {
            wait.recv_timeout(TIMEOUT).unwrap();
        }
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        let info = editxr_imagegen::image_check::inspect(&bytes).unwrap();
        Ok(GeneratedImage {
            bytes,
            info,
            model_version: None,
        })
    }
}
fn decoded(kind: KeyEventKind, modifiers: KeyModifiers) -> Option<String> {
    match editxr_terminal::decode_event(&Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('['),
        modifiers,
        kind,
    ))) {
        Some(InputEvent::Key(key)) => Some(key),
        None => None,
        other => panic!("unexpected event {other:?}"),
    }
}
fn poll_until(app: &mut EditorApp, predicate: impl Fn(&EditorApp) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !predicate(app) {
        assert!(
            Instant::now() < deadline,
            "flight did not settle: {:?}",
            app.notification
        );
        app.poll_image_generation();
        std::thread::yield_now();
    }
}
fn begin(app: &mut EditorApp) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    app.handle_key("enter");
    assert!(matches!(app.image_generation.phase, Phase::Prompt(_)));
    for key in ["c", "a", "t", "enter"] {
        app.handle_key(key);
    }
    assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
    let mut screen = super::super::Screen::default();
    super::super::paint_admitted_frame(app, &mut screen, (80, 24), true, &mut |_| Ok(())).unwrap();
    app.image_generation.arm();
    app.handle_key("tab");
    app.handle_key("enter");
    assert!(matches!(
        app.image_generation.phase,
        Phase::Flight(Flight {
            stage: Stage::Prepare,
            ..
        })
    ));
}
fn state(app: &EditorApp) -> (Vec<u8>, u64, u64, usize, usize, Option<String>) {
    (
        app.document_bytes(),
        app.editor_state.document.revision().get(),
        app.editor_state.document.saved_revision().get(),
        app.editor_state.document.history().applied().len(),
        app.editor_state.document.history().redoable().len(),
        app.clipboard.internal_buffer().map(str::to_owned),
    )
}
fn images(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
        .count()
}
fn held_app(
    prepare: bool,
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
) {
    let (mut app, dir) = super::super::tests::create_test_app("alpha 界 🚀\n");
    app.insert_char('!');
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (provider_entry, provider_wait, lookup) = if prepare {
        let wait = Mutex::new(release_rx);
        let entry = entered_tx;
        let lookup: Arc<dyn Fn() -> Result<StubCredential, ImageError> + Send + Sync> =
            Arc::new(move || {
                entry.send(()).unwrap();
                wait.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                Ok(StubCredential::Ready)
            });
        (None, None, lookup)
    } else {
        let lookup: Arc<dyn Fn() -> Result<StubCredential, ImageError> + Send + Sync> =
            Arc::new(|| Ok(StubCredential::Ready));
        (Some(entered_tx), Some(release_rx), lookup)
    };
    app.image_generation.worker = EditorImageWorker::recording_stub(
        Arc::new(Provider {
            entered: provider_entry,
            release: Mutex::new(provider_wait),
        }),
        lookup,
    );
    begin(&mut app);
    if !prepare {
        poll_until(&mut app, |a| {
            matches!(
                a.image_generation.phase,
                Phase::Flight(Flight {
                    stage: Stage::Generate,
                    ..
                })
            )
        });
    }
    entered_rx.recv_timeout(TIMEOUT).unwrap();
    (app, dir, entered_rx, release_tx)
}

// mutant: M1 remove ctrl+[ from the flight cancellation branch.
// traceability: untraced - R1209-851 IFC-01 held image flight cancellation; manifest mapping is separate.
#[test]
fn ifc_01_prepare_and_generate_flight_cancel_on_decoded_ctrl_bracket() {
    for prepare in [true, false] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let (mut app, dir, _entered, release) = held_app(prepare);
            let before = state(&app);
            let history = app.editor_state.document.history().clone();
            let key = decoded(kind, KeyModifiers::CONTROL).unwrap();
            assert_eq!(key, "ctrl+[");
            app.handle_key(&key);
            assert!(matches!(app.image_generation.phase, Phase::Idle));
            assert_eq!(
                app.notification.as_deref(),
                Some("Image cancelled; a blocked helper keeps its slot until it returns")
            );
            assert_eq!(state(&app), before);
            assert_eq!(app.editor_state.document.history(), &history);
            release.send(()).unwrap();
            let deadline = Instant::now() + TIMEOUT;
            while app.image_generation.worker.occupied() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            app.poll_image_generation();
            assert_eq!(images(dir.path()), 0);
            assert_eq!(state(&app), before);
            assert_eq!(app.editor_state.document.history(), &history);
        }
    }
}

// mutant: M2 discard the publication receipt by transitioning to Idle.
// traceability: untraced - R1209-851 IFC-02 cancellation retains the publication receipt; manifest mapping is separate.
#[test]
fn ifc_02_publish_flight_ctrl_bracket_suppresses_insertion_and_retains_path_receipt() {
    let (mut app, dir) = super::super::tests::create_test_app("alpha 界\n");
    app.insert_char('!');
    app.image_generation.worker = EditorImageWorker::recording_stub(
        Arc::new(Provider {
            entered: None,
            release: Mutex::new(None),
        }),
        Arc::new(|| Ok(StubCredential::Ready)),
    );
    let capture = app.generation_capture("cat").unwrap();
    let live = app.generation_live(&capture).unwrap();
    let cancel = CancelFlag::default();
    let mut ticket = app
        .image_generation
        .worker
        .confirmed(capture.binding.clone(), live, cancel.clone())
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let authorized = loop {
        assert!(Instant::now() < deadline);
        if let Some(Ok(EditorImageResult::Prepared(result, _))) = ticket.poll().unwrap() {
            break result;
        }
        std::thread::yield_now();
    };
    let mut ticket = app
        .image_generation
        .worker
        .generate(authorized, cancel.clone())
        .unwrap();
    let insertion = loop {
        assert!(Instant::now() < deadline);
        if let Some(Ok(EditorImageResult::Generated(result, _))) = ticket.poll().unwrap() {
            break result.into_insertion(&live).unwrap();
        }
        std::thread::yield_now();
    };
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let path = dir.path().join("published.png");
    let saved = path.clone();
    let slot = editxr_imagegen::LookupSlot::with_defaults();
    let ticket = slot
        .submit(move || {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(TIMEOUT).unwrap();
            std::fs::write(&saved, b"published fixture").unwrap();
            Ok(EditorImageResult::Saved(saved))
        })
        .unwrap();
    entered_rx.recv_timeout(TIMEOUT).unwrap();
    app.image_generation.phase = Phase::Flight(Flight {
        ticket,
        capture,
        cancel,
        stage: Stage::Publish {
            insertion: Some(insertion),
            cancelled: false,
        },
    });
    let before = state(&app);
    let history = app.editor_state.document.history().clone();
    app.handle_key(&decoded(KeyEventKind::Press, KeyModifiers::CONTROL).unwrap());
    assert!(app.image_generation.pending());
    assert!(matches!(
        app.image_generation.phase,
        Phase::Flight(Flight {
            stage: Stage::Publish {
                cancelled: true,
                ..
            },
            ..
        })
    ));
    assert_eq!(
        app.notification.as_deref(),
        Some("Asset publication may have begun; waiting for its path")
    );
    release_tx.send(()).unwrap();
    poll_until(&mut app, |a| !a.image_generation.pending());
    assert!(path.exists());
    assert!(app
        .notification
        .as_deref()
        .unwrap()
        .starts_with("Asset saved without insertion:"));
    assert_eq!(state(&app), before);
    assert_eq!(app.editor_state.document.history(), &history);
}

// mutant: M3 cancel the flight on printable '['.
// traceability: untraced - R1209-851 IFC-03 printable and release events and modal ownership retain existing routing; manifest mapping is separate.
#[test]
fn ifc_03_printable_bracket_release_and_higher_modal_precedence_preserved() {
    let (mut app, _dir, _entered, release) = held_app(false);
    assert_eq!(decoded(KeyEventKind::Release, KeyModifiers::CONTROL), None);
    app.handle_key(&decoded(KeyEventKind::Press, KeyModifiers::NONE).unwrap());
    assert!(app.image_generation.pending());
    assert!(String::from_utf8(app.document_bytes())
        .unwrap()
        .contains('['));
    app.find_query = Some(String::new());
    app.handle_key(&decoded(KeyEventKind::Press, KeyModifiers::CONTROL).unwrap());
    assert!(app.image_generation.pending());
    app.find_query = None;
    app.open_command_palette();
    app.handle_key(&decoded(KeyEventKind::Press, KeyModifiers::CONTROL).unwrap());
    assert!(app.image_generation.pending());
    release.send(()).unwrap();
    for key in ["ctrl+c", "ctrl+g"] {
        let (mut other, _dir, _entered, release) = held_app(false);
        let before = other.document_bytes();
        other.handle_key(key);
        assert!(
            other.image_generation.pending(),
            "{key} must not cancel flight"
        );
        if key == "ctrl+c" {
            assert_eq!(
                other.notification.as_deref(),
                Some("Nothing selected to copy")
            );
            assert_eq!(other.document_bytes(), before);
        } else {
            assert_ne!(other.document_bytes(), before);
            assert!(other.selected_image.is_some());
        }
        release.send(()).unwrap();
    }
}
