//! F-046 request-bound witness (Refs #430, r1066-430-f046-registry-page-cursor-payload-ingress).
//! The 1 MiB request bound holds at the frame layer before any request body
//! is read or parsed: the default `Limits` and the schema registry's
//! `MAX_REQUEST_PAYLOAD_BYTES` are the same number, a header declaring one
//! byte more is refused with `FrameError::DeclaredTooLarge` from the four
//! header bytes alone (the handler is never called), and a request body of
//! exactly the bound is admitted. No clock, terminal or network.

use editxr_ipc::frame::{self, FrameError};
use editxr_ipc::limits::Limits;
use editxr_ipc::schema_registry::{ProtocolSchemaRegistry, MAX_REQUEST_PAYLOAD_BYTES};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use editxr_ipc::transport::{LocalTransport, McpHandler, McpTransport, TransportError};

struct Counting(Arc<AtomicUsize>);

impl McpHandler for Counting {
    fn handle(&mut self, _request: &str) -> Option<String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#.to_owned())
    }
}

fn start() -> (LocalTransport<Counting>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut transport = LocalTransport::new(Limits::default());
    transport
        .start(Counting(Arc::clone(&calls)))
        .expect("starts");
    (transport, calls)
}

// traceability: untraced - R1066-430-01 witness; the F-046 manifest edit is a separate protected row.
// mutant: raise the default max_request_bytes by one, or parse the body before the header check.
#[test]
fn r1066_430_f046_01_oversize_frame_refused_before_parse_and_bound_body_accepted() {
    let bound = Limits::default().max_request_bytes;
    assert_eq!(
        bound, MAX_REQUEST_PAYLOAD_BYTES,
        "the codec and the registry share one bound"
    );
    let schema = ProtocolSchemaRegistry::new();
    assert!(schema.validate_payload_size(bound).is_ok());
    assert!(schema.validate_payload_size(bound + 1).is_err());

    // One byte over: refused from the header alone; no payload byte is sent.
    let (mut transport, calls) = start();
    let header = u32::try_from(bound + 1).unwrap().to_be_bytes();
    let error = transport.feed(&header).expect_err("bound + 1 is refused");
    assert_eq!(
        error,
        TransportError::Frame(FrameError::DeclaredTooLarge {
            declared: bound + 1,
            limit: bound
        })
    );
    // The connection is dead afterwards: even a valid small frame is not served.
    let small = frame::encode(
        r#"{"jsonrpc":"2.0","id":1,"method":"x"}"#,
        Limits::default(),
    )
    .unwrap();
    assert!(
        transport.feed(&small).is_err(),
        "close the connection after a declared-too-large header"
    );

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the handler never saw an oversize request"
    );

    // Exactly the bound: a valid request padded with whitespace is admitted whole.
    let (mut transport, calls) = start();
    let mut body = String::from(r#"{"jsonrpc":"2.0","id":7,"method":"x"}"#);
    body.push_str(&" ".repeat(bound - body.len()));
    assert_eq!(body.len(), bound);
    let replies = transport
        .feed(&frame::encode(&body, Limits::default()).unwrap())
        .expect("a body of exactly the bound is accepted");
    assert_eq!(replies.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
