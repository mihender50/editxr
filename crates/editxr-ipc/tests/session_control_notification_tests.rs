//! Regression coverage for JSON-RPC control-notification parity in concurrent sessions.

use editxr_ipc::capability::{AgentRole, CapabilityPolicy, EditorCapability};
use editxr_ipc::frame;
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::session::ConcurrentSessionManager;

const CONTROL_METHODS: [&str; 3] = [
    "notifications/initialized",
    "initialized",
    "notifications/cancelled",
];

fn manager(policy: CapabilityPolicy) -> ConcurrentSessionManager<InMemoryControlService> {
    ConcurrentSessionManager::new(
        InMemoryControlService::new("# Session\n\nUntouched body.\n", Some("ws-session".into())),
        Limits::default(),
        policy,
    )
}

fn zero_capability_policy() -> CapabilityPolicy {
    CapabilityPolicy {
        explicit_mask: Some(EditorCapability(0)),
        ..CapabilityPolicy::default()
    }
}

fn encode_request(payload: &str) -> Vec<u8> {
    frame::encode(payload, Limits::default()).expect("fixture request is within frame limits")
}

fn decode_response(frame_bytes: &[u8]) -> JsonValue {
    assert!(
        frame_bytes.len() >= 4,
        "response has a complete length header"
    );
    let declared = usize::try_from(u32::from_be_bytes(
        frame_bytes[..4]
            .try_into()
            .expect("four-byte response header"),
    ))
    .expect("response length fits this target");
    assert_eq!(frame_bytes.len(), declared + 4, "response frame length");
    JsonValue::parse(std::str::from_utf8(&frame_bytes[4..]).expect("response payload is UTF-8"))
        .expect("response payload is JSON")
}

fn document_state(
    manager: &ConcurrentSessionManager<InMemoryControlService>,
) -> (String, u64, String) {
    manager
        .service_lock()
        .read()
        .expect("in-memory service lock is not poisoned")
        .document_source()
        .expect("fixture source is available")
}

// traceability: untraced - #253 hardening preserves JSON-RPC notification parity for the public in-process concurrent-session API; no feature/reach claim is authorized (EX-253-CONTROL-NOTIFICATIONS).
// Mutant M1: remove the id-less recognized-control early return from SessionHandler::dispatch_request.
#[test]
fn recognized_control_notifications_are_silent_under_default_and_zero_capability_policies() {
    for policy in [CapabilityPolicy::default(), zero_capability_policy()] {
        let manager = manager(policy);
        let before = document_state(&manager);
        for method in CONTROL_METHODS {
            let mut client = manager.connect_client().expect("fixture client connects");
            let payload = format!(r#"{{"jsonrpc":"2.0","method":"{method}"}}"#);
            let frames = client
                .feed_bytes(&encode_request(&payload))
                .expect("well-formed control notification is consumed");
            assert!(
                frames.is_empty(),
                "id-less {method} must emit no response frame; got {frames:?}"
            );
        }
        assert_eq!(document_state(&manager), before);
    }
}

fn assert_editor_info_only(frames: &[Vec<u8>], expected_id: u64) {
    assert_eq!(
        frames.len(),
        1,
        "the notification is silent and one request replies"
    );
    let response = decode_response(&frames[0]);
    assert_eq!(
        response.get("id").and_then(JsonValue::as_u64),
        Some(expected_id)
    );
    let result = response.get("result").expect("editor.info succeeds");
    assert_eq!(
        result.get("workspace_id").and_then(JsonValue::as_str),
        Some("ws-session")
    );
    assert_eq!(result.get("revision").and_then(JsonValue::as_u64), Some(0));
}

// traceability: untraced - #253 hardening verifies the next framed request survives a control notification without changing source/revision (EX-253-CONTROL-NOTIFICATIONS).
// Mutant M2: return after consuming the notification without dispatching remaining input bytes.
#[test]
fn following_editor_info_request_survives_coalesced_and_fragmented_notification_streams() {
    let request = encode_request(r#"{"jsonrpc":"2.0","id":73,"method":"editor.info"}"#);

    for policy in [
        CapabilityPolicy::default(),
        CapabilityPolicy::for_role(AgentRole::ReadOnly),
    ] {
        let coalesced_manager = manager(policy.clone());
        let before = document_state(&coalesced_manager);
        let mut coalesced_client = coalesced_manager
            .connect_client()
            .expect("coalesced fixture client connects");
        let notification =
            encode_request(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        let notification_len = notification.len();
        let mut stream = notification.clone();
        stream.extend_from_slice(&request);
        let frames = coalesced_client
            .feed_bytes(&stream)
            .expect("coalesced valid frames are consumed");
        assert_editor_info_only(&frames, 73);
        assert_eq!(document_state(&coalesced_manager), before);

        let fragmented_manager = manager(policy);
        let before = document_state(&fragmented_manager);
        let mut fragmented_client = fragmented_manager
            .connect_client()
            .expect("fragmented fixture client connects");
        let mut stream = notification;
        stream.extend_from_slice(&request);
        assert!(fragmented_client
            .feed_bytes(&stream[..2])
            .expect("partial notification header is buffered")
            .is_empty());
        assert!(fragmented_client
            .feed_bytes(&stream[2..stream.len().min(notification_len + 2)])
            .expect("notification payload is completed")
            .is_empty());
        let split = notification_len;
        assert!(fragmented_client
            .feed_bytes(&stream[split + 2..split + 6])
            .expect("partial request header and payload are buffered")
            .is_empty());
        let frames = fragmented_client
            .feed_bytes(&stream[split + 6..])
            .expect("remaining request payload is consumed");
        assert_editor_info_only(&frames, 73);
        assert_eq!(document_state(&fragmented_manager), before);
    }
}

// traceability: untraced - #253 hardening preserves id-bearing denial and malformed-JSON errors beside notification handling (EX-253-CONTROL-NOTIFICATIONS).
// Mutant M3: silently discard requests without distinguishing id-bearing requests from notifications.
#[test]
fn id_bearing_denial_and_malformed_json_remain_observable() {
    let allowed_manager = manager(CapabilityPolicy::default());
    let mut allowed_client = allowed_manager
        .connect_client()
        .expect("allowed fixture client connects");
    let allowed = allowed_client
        .feed_bytes(&encode_request(
            r#"{"jsonrpc":"2.0","id":90,"method":"editor.info"}"#,
        ))
        .expect("well-formed allowed request is framed");
    assert_eq!(allowed.len(), 1, "an allowed id-bearing request replies");
    let allowed = decode_response(&allowed[0]);
    assert_eq!(allowed.get("id").and_then(JsonValue::as_u64), Some(90));
    assert!(allowed.get("result").is_some(), "editor.info succeeds");

    let manager = manager(zero_capability_policy());
    let mut client = manager.connect_client().expect("fixture client connects");

    let denied = client
        .feed_bytes(&encode_request(
            r#"{"jsonrpc":"2.0","id":91,"method":"editor.info"}"#,
        ))
        .expect("well-formed denied request is framed");
    assert_eq!(denied.len(), 1, "an id-bearing denial emits one response");
    let denied = decode_response(&denied[0]);
    assert_eq!(denied.get("id").and_then(JsonValue::as_u64), Some(91));
    assert_eq!(
        denied
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1003)
    );

    let malformed = client
        .feed_bytes(&encode_request(
            r#"{"jsonrpc":"2.0","id":92,"method": "editor.info" "#,
        ))
        .expect("malformed JSON is a consumed frame, not a transport failure");
    assert_eq!(
        malformed.len(),
        1,
        "malformed JSON keeps the parse-error response"
    );
    let malformed = decode_response(&malformed[0]);
    assert_eq!(malformed.get("id"), Some(&JsonValue::Null));
    assert_eq!(
        malformed
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32700)
    );
}
