//! B12-04 transport session failure boundary; no socket or editor mutation.
use std::sync::{Arc, Mutex};

use editxr_ipc::frame::{self, FrameError};
use editxr_ipc::limits::Limits;
use editxr_ipc::transport::{LocalTransport, McpHandler, McpTransport, TransportError};

#[derive(Default)]
struct Observed {
    requests: Vec<String>,
    drops: usize,
}
struct Spy(Arc<Mutex<Observed>>);
impl McpHandler for Spy {
    fn handle(&mut self, request: &str) -> Option<String> {
        self.0.lock().unwrap().requests.push(request.to_owned());
        match request {
            "notify" => None,
            "loud" => Some("x".repeat(17)),
            _ => Some(request.to_owned()),
        }
    }
}
impl Drop for Spy {
    fn drop(&mut self) {
        self.0.lock().unwrap().drops += 1;
    }
}
fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_request_bytes = 32;
    limits.max_response_bytes = 16;
    limits
}
fn wire(text: &str) -> Vec<u8> {
    frame::encode(text, Limits::default()).unwrap()
}
fn start() -> (LocalTransport<Spy>, Arc<Mutex<Observed>>) {
    let seen = Arc::new(Mutex::new(Observed::default()));
    let mut transport = LocalTransport::new(limits());
    transport.start(Spy(Arc::clone(&seen))).unwrap();
    (transport, seen)
}

// traceability: untraced - B12-04-01/02/03 fatal UTF-8 session latch and explicit restart (EX-253).
// mutant: omit fatal check, clear on feed, or retain fatal state across shutdown.
#[test]
fn fatal_utf8_latches_before_any_later_handler_call_and_shutdown_resets() {
    let (mut transport, seen) = start();
    let error = transport.feed(&[0, 0, 0, 1, 255]).unwrap_err();
    assert_eq!(
        error,
        TransportError::Frame(FrameError::NotUtf8 {
            valid_up_to: 0,
            payload_len: 1
        })
    );
    let buffered = transport.buffered();
    let mut later = wire("would-edit");
    later.extend_from_slice(&[0, 0]);
    for input in [&later[..], &[][..], &wire("notify")[..]] {
        assert_eq!(
            transport.feed(input),
            Err(error.clone()),
            "fatal session must retain its first error"
        );
        assert_eq!(
            transport.buffered(),
            buffered,
            "refused bytes must not enter the decoder"
        );
        assert!(seen.lock().unwrap().requests.is_empty());
        assert_eq!(
            seen.lock().unwrap().drops,
            0,
            "handler lives until shutdown"
        );
    }
    let other = Arc::new(Mutex::new(Observed::default()));
    assert_eq!(
        transport.start(Spy(Arc::clone(&other))),
        Err(TransportError::AlreadyStarted)
    );
    assert_eq!(seen.lock().unwrap().drops, 0);
    transport.shutdown().unwrap();
    assert_eq!(seen.lock().unwrap().drops, 1);
    assert_eq!(
        transport.feed(&wire("new")),
        Err(TransportError::NotStarted { operation: "feed" })
    );
    transport.start(Spy(Arc::clone(&seen))).unwrap();
    assert_eq!(transport.feed(&wire("new")), Ok(vec![wire("new")]));
    assert_eq!(seen.lock().unwrap().requests, ["new"]);
}

// traceability: untraced - B12-04-01/02/03 oversized reply latches after exactly the failing call (EX-253).
// mutant: do not store encoder errors or clear the retained error at feed entry.
#[test]
fn oversized_reply_retains_first_error_and_never_replays_a_batch_suffix() {
    let (mut transport, seen) = start();
    let mut batch = wire("ok");
    batch.extend(wire("loud"));
    batch.extend(wire("would-edit"));
    let error = transport.feed(&batch).unwrap_err();
    assert_eq!(
        error,
        TransportError::Frame(FrameError::ResponseTooLarge {
            bytes: 17,
            limit: 16
        })
    );
    assert_eq!(seen.lock().unwrap().requests, ["ok", "loud"]);
    let buffered = transport.buffered();
    for input in [&wire("would-edit")[..], &[0, 0, 0, 1, 255][..], &[][..]] {
        assert_eq!(transport.feed(input), Err(error.clone()));
        assert_eq!(transport.buffered(), buffered);
        assert_eq!(seen.lock().unwrap().requests, ["ok", "loud"]);
        assert_eq!(seen.lock().unwrap().drops, 0);
    }
    transport.shutdown().unwrap();
    transport.start(Spy(Arc::clone(&seen))).unwrap();
    assert_eq!(transport.feed(&wire("new")), Ok(vec![wire("new")]));
    assert_eq!(seen.lock().unwrap().requests, ["ok", "loud", "new"]);
}

// traceability: untraced - B12-04-01/02/03 retained oversized-header refusal, control already terminal on base (EX-253).
#[test]
fn oversized_request_keeps_first_error_and_an_explicit_restart_works() {
    let (mut transport, seen) = start();
    let error = transport.feed(&33_u32.to_be_bytes()).unwrap_err();
    assert_eq!(
        error,
        TransportError::Frame(FrameError::DeclaredTooLarge {
            declared: 33,
            limit: 32
        })
    );
    assert_eq!(transport.feed(&wire("later")), Err(error));
    assert!(seen.lock().unwrap().requests.is_empty());
    transport.shutdown().unwrap();
    transport.start(Spy(Arc::clone(&seen))).unwrap();
    assert_eq!(transport.feed(&wire("new")), Ok(vec![wire("new")]));
}

// traceability: untraced - B12-04-03 retained valid fragmentation, coalescing and notification silence (EX-253).
#[test]
fn valid_fragmented_unicode_and_notifications_keep_their_existing_order() {
    let (mut transport, seen) = start();
    let first = wire("界e\u{301}");
    assert_eq!(transport.feed(&first[..5]), Ok(vec![]));
    let mut rest = first[5..].to_vec();
    rest.extend(wire("notify"));
    rest.extend(wire("last"));
    assert_eq!(transport.feed(&rest), Ok(vec![first, wire("last")]));
    assert_eq!(
        seen.lock().unwrap().requests,
        ["界e\u{301}", "notify", "last"]
    );
    assert_eq!(transport.buffered(), 0);
}
