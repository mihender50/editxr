//! Transport tests (spec §19A.7).

use crate::frame::{self, FrameError};
use crate::limits::Limits;
use crate::transport::{LocalTransport, McpHandler, McpTransport, TransportError};

/// Echoes each request back, and answers a request of exactly `"notify"` with
/// silence so the notification path is exercised rather than assumed.
#[derive(Default)]
struct Echo {
    seen: Vec<String>,
}

impl McpHandler for Echo {
    fn handle(&mut self, request: &str) -> Option<String> {
        self.seen.push(request.to_owned());
        if request == "notify" {
            None
        } else {
            Some(format!("echo:{request}"))
        }
    }
}

fn small_limits() -> Limits {
    Limits {
        max_request_bytes: 64,
        max_response_bytes: 64,
        ..Limits::default()
    }
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn a_started_transport_answers_a_framed_request() {
    let mut t = LocalTransport::new(Limits::default());
    assert!(!t.is_running());
    t.start(Echo::default()).expect("starts");
    assert!(t.is_running());

    let request = frame::encode("ping", Limits::default()).expect("ok");
    let replies = t.feed(&request).expect("handled");

    assert_eq!(replies.len(), 1, "one request, one reply");
    let expected = frame::encode("echo:ping", Limits::default()).expect("ok");
    assert_eq!(replies[0], expected, "the reply is itself framed");
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn a_notification_is_answered_with_silence_not_an_empty_frame() {
    let mut t = LocalTransport::new(Limits::default());
    t.start(Echo::default()).expect("starts");

    let replies = t
        .feed(&frame::encode("notify", Limits::default()).expect("ok"))
        .expect("handled");
    assert_eq!(
        replies,
        [] as [Vec<u8>; 0],
        "a handler returning None must produce no frame at all; an empty frame \
         is a reply saying nothing, which is a different thing on the wire"
    );
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn several_requests_in_one_chunk_are_each_answered_in_order() {
    let mut t = LocalTransport::new(Limits::default());
    t.start(Echo::default()).expect("starts");

    let mut bytes = frame::encode("a", Limits::default()).expect("ok");
    bytes.extend(frame::encode("notify", Limits::default()).expect("ok"));
    bytes.extend(frame::encode("b", Limits::default()).expect("ok"));

    let replies = t.feed(&bytes).expect("handled");
    assert_eq!(replies.len(), 2, "three requests, one of them silent");
    assert_eq!(
        replies[0],
        frame::encode("echo:a", Limits::default()).expect("ok")
    );
    assert_eq!(
        replies[1],
        frame::encode("echo:b", Limits::default()).expect("ok")
    );
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn a_partial_request_is_held_and_completed_by_the_next_chunk() {
    let mut t = LocalTransport::new(Limits::default());
    t.start(Echo::default()).expect("starts");

    let encoded = frame::encode("split", Limits::default()).expect("ok");
    let (head, tail) = encoded.split_at(3);

    assert_eq!(
        t.feed(head).expect("no error"),
        [] as [Vec<u8>; 0],
        "no frame yet"
    );
    assert_eq!(t.buffered(), 3, "the partial frame is held, and bounded");

    let replies = t.feed(tail).expect("handled");
    assert_eq!(replies.len(), 1);
    assert_eq!(t.buffered(), 0);
}

// --- lifecycle of the transport itself ------------------------------------

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn feeding_before_start_is_refused_and_the_message_names_the_operation() {
    let mut t: LocalTransport<Echo> = LocalTransport::new(Limits::default());
    let err = t
        .feed(&frame::encode("ping", Limits::default()).expect("ok"))
        .expect_err("not started");
    assert_eq!(err, TransportError::NotStarted { operation: "feed" });

    let rendered = err.to_string();
    assert!(rendered.contains("`feed` did nothing"), "got {rendered:?}");
    assert!(
        rendered.contains("call `start` first"),
        "the reader is told the next action: {rendered:?}"
    );
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn starting_twice_is_refused_and_the_running_transport_is_untouched() {
    let mut t = LocalTransport::new(Limits::default());
    t.start(Echo::default()).expect("starts");

    let err = t.start(Echo::default()).expect_err("already started");
    assert_eq!(err, TransportError::AlreadyStarted);
    assert!(
        err.to_string().contains("was not restarted"),
        "got {:?}",
        err.to_string()
    );
    assert!(
        t.is_running(),
        "the refusal did not stop the running transport"
    );

    // And it still works, which is what "untouched" has to mean.
    let replies = t
        .feed(&frame::encode("ping", Limits::default()).expect("ok"))
        .expect("still handling");
    assert_eq!(replies.len(), 1);
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn shutdown_without_start_is_refused() {
    let mut t: LocalTransport<Echo> = LocalTransport::new(Limits::default());
    let err = t.shutdown().expect_err("never started");
    assert_eq!(
        err,
        TransportError::NotStarted {
            operation: "shutdown"
        }
    );
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn shutdown_releases_the_handler_and_discards_a_partial_frame() {
    let mut t = LocalTransport::new(Limits::default());
    t.start(Echo::default()).expect("starts");

    let encoded = frame::encode("half", Limits::default()).expect("ok");
    t.feed(&encoded[..2]).expect("partial");
    assert_eq!(t.buffered(), 2);

    t.shutdown().expect("shuts down");
    assert!(!t.is_running());
    assert_eq!(
        t.buffered(),
        0,
        "§19A.9 step 5 releases transport resources; a half-frame surviving \
         shutdown would be delivered to the NEXT session"
    );
}

// traceability: untraced - §19A.7's transport abstraction has no F- requirement in this manifest; inventing an F- row is forbidden by the unit packet
#[test]
fn a_transport_can_be_restarted_after_shutdown() {
    let mut t = LocalTransport::new(Limits::default());
    t.start(Echo::default()).expect("starts");
    t.shutdown().expect("shuts down");
    t.start(Echo::default())
        .expect("a shut-down transport starts again");
    assert!(t.is_running());
}

// --- bounds reach the transport, not only the codec ------------------------

#[test]
fn an_oversized_request_surfaces_through_the_transport_with_its_numbers() {
    let mut t = LocalTransport::new(small_limits());
    t.start(Echo::default()).expect("starts");

    let err = t.feed(&[0, 0, 0, 65]).expect_err("65 > 64");
    assert_eq!(
        err,
        TransportError::Frame(FrameError::DeclaredTooLarge {
            declared: 65,
            limit: 64
        })
    );
    let rendered = err.to_string();
    assert!(
        rendered.contains("declares 65 bytes") && rendered.contains("the limit is 64"),
        "the transport must not swallow the codec's figures: {rendered:?}"
    );
}

#[test]
fn an_oversized_reply_is_refused_rather_than_truncated() {
    struct Loud;
    impl McpHandler for Loud {
        fn handle(&mut self, _request: &str) -> Option<String> {
            Some("y".repeat(65))
        }
    }

    let mut t = LocalTransport::new(small_limits());
    t.start(Loud).expect("starts");

    let err = t
        .feed(&frame::encode("ping", small_limits()).expect("ok"))
        .expect_err("the reply is over the response limit");
    assert_eq!(
        err,
        TransportError::Frame(FrameError::ResponseTooLarge {
            bytes: 65,
            limit: 64
        })
    );
    assert!(
        err.to_string().contains("Nothing was written"),
        "a truncated frame would desynchronise the peer for ever: {:?}",
        err.to_string()
    );
}

#[test]
fn an_oversized_frame_with_payload_is_rejected_before_admission() {
    let mut t = LocalTransport::new(small_limits());
    t.start(Echo::default()).expect("starts");

    let mut bytes = vec![0, 0, 0, 65];
    bytes.extend([b'x'; 65]);
    let err = t.feed(&bytes).expect_err("65 > 64");
    assert_eq!(
        err,
        TransportError::Frame(FrameError::DeclaredTooLarge {
            declared: 65,
            limit: 64,
        })
    );
    assert_eq!(t.buffered(), 0, "no oversized payload byte is admitted");

    let valid = frame::encode("later", small_limits()).expect("ok");
    assert_eq!(
        t.feed(&valid)
            .expect_err("the connection is terminal after an oversized header"),
        err,
        "payload bytes from the rejected frame must not become a new header"
    );
}

#[test]
fn a_fragmented_oversized_header_refuses_a_coalesced_payload() {
    let mut t = LocalTransport::new(small_limits());
    t.start(Echo::default()).expect("starts");

    assert_eq!(
        t.feed(&[0, 0, 0]).expect("partial header"),
        [] as [Vec<u8>; 0]
    );
    assert_eq!(t.buffered(), 3);
    let mut tail = vec![65];
    tail.extend([b'x'; 65]);
    let err = t.feed(&tail).expect_err("completed oversized header");
    assert_eq!(
        err,
        TransportError::Frame(FrameError::DeclaredTooLarge {
            declared: 65,
            limit: 64,
        })
    );
    assert_eq!(t.buffered(), 0, "the coalesced payload was never admitted");
}
