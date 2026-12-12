//! End-to-end loopback `WebAdapter` and edge-case collab protocol tests (`T-060-07`).

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use editxr_core::client_text::{ClientChange, TextMirror};
use editxr_core::command::{AppCommand, RpcEnvelope, RpcRequest};
use editxr_core::effect::Effect;
use editxr_core::reducer::reduce;
use editxr_core::state::{DiskIdentity, DocumentKey, EditorState, PathKey};
use editxr_core::text_feed::{FeedBatch, FeedEntry, FeedOrigin, FEED_RING_ENTRIES};
use editxr_core::web_capability::WebWriteCapability;
use editxr_document::{DocumentRope, DocumentState};
use editxr_ipc::json::JsonValue;
use editxr_ipc::listener::IpcRequest;
use editxr_web::adapter::{
    AdapterConfig, ProtocolEngine, SessionAction, WebAdapter, WebAuditKind, WsTransport,
    DEFAULT_REPLY_TIMEOUT,
};
use editxr_web::http::{bind_loopback_no_reuseaddr, ConnectionTracker};
use editxr_web::protocol::{ERR_REVISION_CONFLICT, JSON_RPC_INVALID_PARAMS, REASON_DOC_OVER_1MIB};
use editxr_web::session::{
    Clock as _, OsRandom, SessionService, SystemClock, WS_CLOSE_ENDED_BY_USER, WS_CLOSE_REPLACED,
};
use editxr_web::ws::{WsCloseError, WsEvent};
use tungstenite::protocol::frame::coding::{Control, Data, OpCode};
use tungstenite::protocol::frame::FrameSocket;

fn make_editor(content: &str) -> (EditorState, DocumentKey, WebWriteCapability) {
    let key = DocumentKey {
        editor_instance_id: 99,
        open_generation: 1,
    };
    let path_key = PathKey {
        canonical_path: PathBuf::from("/tmp/collab_adapter_test.md"),
        path_generation: 1,
    };
    let mut state = EditorState {
        document: DocumentState::new(
            DocumentRope::from_bytes(content.as_bytes()).expect("valid utf-8"),
        ),
        editor_instance_id: Some(99),
        last_open_generation: 1,
        document_key: Some(key),
        path_key: Some(path_key),
        disk_identity: Some(DiskIdentity {
            len: content.len() as u64,
            modified: None,
            unix_ids: Some((1, 77)),
            content_sha256: None,
        }),
        path_verified: true,
        ..EditorState::default()
    };
    state.document.set_commit_recording(true);
    let cap = state.enable_web_session();
    (state, key, cap)
}

fn spawn_real_reducer(
    mut state: EditorState,
    ipc_rx: mpsc::Receiver<IpcRequest>,
    feed_tx: mpsc::SyncSender<FeedBatch>,
) -> thread::JoinHandle<EditorState> {
    let mut mirror = TextMirror::from_document(&state.document).expect("mirror");
    thread::spawn(move || {
        while let Ok(req) = ipc_rx.recv() {
            let is_web_edit = matches!(req.request, RpcRequest::WebOffsetEdit { .. });
            let client_id = req.client_id.clone();
            let effects = reduce(
                &mut state,
                AppCommand::Rpc(RpcEnvelope {
                    client_id: req.client_id,
                    request_id: req.request_id,
                    request: req.request,
                }),
            );
            let drained = state.document.take_commit_records();
            if !drained.records.is_empty() {
                let mut entries = Vec::new();
                for rec in &drained.records {
                    let changes = mirror.apply_record(rec);
                    let origin = if is_web_edit {
                        FeedOrigin::Web(client_id.clone())
                    } else {
                        FeedOrigin::Terminal
                    };
                    entries.push(FeedEntry {
                        revision: rec.revision.get(),
                        origin,
                        changes,
                    });
                }
                let _ = feed_tx.try_send(FeedBatch::Entries {
                    generation: drained.generation,
                    entries,
                });
            }
            for eff in effects {
                if let Effect::SendRpc { body, .. } = eff {
                    let _ = req.reply.send(body);
                }
            }
        }
        state
    })
}

fn exchange_over_http(addr: SocketAddr, token: &str) -> String {
    let body = format!(r#"{{"token":"{token}"}}"#);
    let req = format!(
        "POST /exchange HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Origin: http://127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {len}\r\n\r\n\
         {body}",
        port = addr.port(),
        len = body.len()
    );
    let mut stream = TcpStream::connect(addr).expect("connect exchange");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream.write_all(req.as_bytes()).expect("write exchange");
    stream.flush().expect("flush");
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http headers");
    let head = std::str::from_utf8(&raw[..split]).expect("utf8 head");
    assert!(head.starts_with("HTTP/1.1 200 OK"), "head: {head}");
    let json = JsonValue::parse(std::str::from_utf8(&raw[split + 4..]).expect("utf8 body"))
        .expect("json body");
    json.get("secret")
        .and_then(JsonValue::as_str)
        .expect("secret")
        .to_owned()
}

fn upgrade_ws(addr: SocketAddr) -> FrameSocket<TcpStream> {
    let mut stream = TcpStream::connect(addr).expect("connect ws");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("write timeout");
    let req = format!(
        "GET /ws HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Origin: http://127.0.0.1:{port}\r\n\
         Sec-Fetch-Site: same-origin\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n",
        port = addr.port()
    );
    stream.write_all(req.as_bytes()).expect("write upgrade");
    stream.flush().expect("flush");

    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).expect("read upgrade head");
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let head = std::str::from_utf8(&buf).expect("utf8 upgrade head");
    assert!(
        head.starts_with("HTTP/1.1 101 Switching Protocols"),
        "head: {head}"
    );
    FrameSocket::new(stream)
}

fn send_masked_text(sock: &mut FrameSocket<TcpStream>, text: &str) {
    let payload = text.as_bytes();
    let key = [0x37u8, 0xFA, 0x21, 0x3D];
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x81); // FIN=1, opcode=Text
    if payload.len() <= 125 {
        #[allow(clippy::cast_possible_truncation)]
        out.push(0x80 | (payload.len() as u8));
    } else if payload.len() <= 65535 {
        out.push(0x80 | 0x7E);
        #[allow(clippy::cast_possible_truncation)]
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(0x80 | 0x7F);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(&key);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ key[i & 3]);
    }
    let stream = sock.get_mut();
    stream.write_all(&out).expect("write masked frame");
    stream.flush().expect("flush masked frame");
}

fn read_json_frame(sock: &mut FrameSocket<TcpStream>) -> JsonValue {
    let frame = sock
        .read(Some(4 * 1024 * 1024))
        .expect("read frame")
        .expect("frame present");
    assert_eq!(frame.header().opcode, OpCode::Data(Data::Text));
    let text = String::from_utf8(frame.into_payload().to_vec()).expect("utf8 text");
    JsonValue::parse(&text).expect("valid json")
}

fn read_close_code(sock: &mut FrameSocket<TcpStream>) -> u16 {
    let frame = sock
        .read(Some(1024))
        .expect("read close")
        .expect("close frame present");
    assert_eq!(frame.header().opcode, OpCode::Control(Control::Close));
    let payload = frame.into_payload();
    assert!(payload.len() >= 2, "close payload missing code");
    u16::from_be_bytes([payload[0], payload[1]])
}

// traceability: F-060 - F-060-EVT-07/EVT-08/EVT-10/EVT-22/EVT-23/EVT-26/EVT-32/EVT-33/EVT-34/UBI-22 live WebAdapter end-to-end TCP/HTTP/WS edit, reconnect 4000 displacement, end_session 4002 close, and <2s shutdown
// mutant: fail to close displaced socket with 4000, fail to close on end_session with 4002, or hang on shutdown
#[test]
fn live_web_adapter_exchange_edit_reconnect_replace_end_session_and_shutdown() {
    let (state, key, cap) = make_editor("😀 hi");
    let (ipc_tx, ipc_rx) = mpsc::sync_channel::<IpcRequest>(16);
    let (feed_tx, feed_rx) = mpsc::sync_channel::<FeedBatch>(64);
    let reducer = spawn_real_reducer(state, ipc_rx, feed_tx);

    let listener = bind_loopback_no_reuseaddr(0).expect("bind loopback");
    let session = Arc::new(SessionService::new());
    let token = session.mint_token().expect("mint token");
    let adapter = WebAdapter::start(
        listener,
        AdapterConfig::new(true, cap, key),
        Arc::clone(&session),
        Arc::new(ConnectionTracker::new()),
        ipc_tx,
        feed_rx,
        None,
    )
    .expect("start adapter");
    assert!(adapter.is_running());

    let addr = adapter.local_addr();
    let secret = exchange_over_http(addr, &token);

    // 1. Connect WS #1, auth, receive snapshot, push insert directly after astral emoji (UTF-16 offset 2).
    let mut ws1 = upgrade_ws(addr);
    send_masked_text(
        &mut ws1,
        &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
    );
    let snap1 = read_json_frame(&mut ws1);
    assert_eq!(
        snap1.get("type").and_then(JsonValue::as_str),
        Some("snapshot")
    );
    assert_eq!(snap1.get("text").and_then(JsonValue::as_str), Some("😀 hi"));
    let cid1 = snap1
        .get("client_id")
        .and_then(JsonValue::as_str)
        .expect("client_id")
        .to_owned();

    send_masked_text(
        &mut ws1,
        &format!(
            r#"{{"type":"push","base_revision":0,"client_id":"{cid1}","changes":[{{"from":2,"to":2,"insert":"z"}}]}}"#
        ),
    );
    let upd1 = read_json_frame(&mut ws1);
    assert_eq!(
        upd1.get("type").and_then(JsonValue::as_str),
        Some("updates")
    );
    let entry = &upd1.get("entries").and_then(JsonValue::as_array).unwrap()[0];
    assert_eq!(
        entry.get("origin_client_id").and_then(JsonValue::as_str),
        Some(cid1.as_str())
    );

    // 2. Same-secret reconnect on WS #2 displaces WS #1 with 4000 (F-060-EVT-32) and pulls rev 0.
    let mut ws2 = upgrade_ws(addr);
    send_masked_text(
        &mut ws2,
        &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
    );
    let snap2 = read_json_frame(&mut ws2);
    assert_eq!(
        snap2.get("text").and_then(JsonValue::as_str),
        Some("😀z hi")
    );
    assert_eq!(read_close_code(&mut ws1), WS_CLOSE_REPLACED);

    send_masked_text(&mut ws2, r#"{"type":"pull","revision":0}"#);
    let pulled = read_json_frame(&mut ws2);
    assert_eq!(
        pulled.get("type").and_then(JsonValue::as_str),
        Some("updates")
    );
    assert_eq!(
        pulled
            .get("entries")
            .and_then(JsonValue::as_array)
            .unwrap()
            .len(),
        1
    );

    // 3. Web: End browser session closes WS #2 with 4002 (F-060-EVT-33).
    session.end_session();
    assert_eq!(read_close_code(&mut ws2), WS_CLOSE_ENDED_BY_USER);

    // Audit records SessionStarted + SessionEnded without secret.
    let audit = adapter.audit_snapshot();
    assert!(audit.iter().any(|e| e.kind == WebAuditKind::SessionStarted));
    assert!(audit.iter().any(|e| e.kind == WebAuditKind::SessionEnded));
    for e in &audit {
        assert!(!e.details().contains(&secret));
    }

    // 4. Clean shutdown completes well under 2 s (F-060-EVT-26).
    let start = Instant::now();
    adapter.shutdown();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "shutdown must complete within 2 s"
    );

    let final_state = reducer.join().expect("reducer join");
    assert_eq!(
        String::from_utf8(final_state.document.rope().to_bytes()).unwrap(),
        "😀z hi"
    );
}

#[derive(Default)]
struct CaptureTransport {
    sent: Vec<String>,
}

impl CaptureTransport {
    fn take_json(&mut self) -> Vec<JsonValue> {
        self.sent
            .drain(..)
            .map(|s| JsonValue::parse(&s).expect("valid json"))
            .collect()
    }
}

impl WsTransport for CaptureTransport {
    fn read_next_event(&mut self, _poll_timeout: Duration) -> Result<WsEvent, WsCloseError> {
        Ok(WsEvent::Idle)
    }

    fn send_text(&mut self, text: &str) -> Result<(), WsCloseError> {
        self.sent.push(text.to_owned());
        Ok(())
    }

    fn send_close(&mut self, _code: u16, _reason: &'static str) {}
}

struct EdgeHarness {
    engine: ProtocolEngine<OsRandom, SystemClock>,
    ws: CaptureTransport,
    sock_id: editxr_web::session::SocketId,
    cid: String,
    feed_tx: mpsc::SyncSender<FeedBatch>,
    snap_rev: Arc<AtomicU64>,
    stub: thread::JoinHandle<()>,
}

fn start_edge_harness() -> EdgeHarness {
    let (state, key, cap) = make_editor("😀\r\nb\r\n");
    let session = Arc::new(SessionService::new());
    let token = session.mint_token().expect("mint");
    let secret = session.exchange(&token).expect("exchange");
    let (ipc_tx, ipc_rx) = mpsc::sync_channel::<IpcRequest>(16);
    let (feed_tx, feed_rx) = mpsc::sync_channel::<FeedBatch>(64);
    let feed_tx_stub = feed_tx.clone();
    let snap_rev = Arc::new(AtomicU64::new(5));
    let snap_rev_stub = Arc::clone(&snap_rev);

    let stub = thread::spawn(move || {
        while let Ok(req) = ipc_rx.recv() {
            match req.request {
                RpcRequest::WebSnapshot { .. } => {
                    let rev = snap_rev_stub.load(Ordering::SeqCst);
                    let _ = req.reply.send(format!(
                        r#"{{"document_key":{{"editor_instance_id":99,"open_generation":1}},"generation":1,"revision":{rev},"doc_read_only":false,"text":"😀\nb\n"}}"#
                    ));
                }
                RpcRequest::WebOffsetEdit { .. } => {
                    let base = snap_rev_stub.load(Ordering::SeqCst);
                    snap_rev_stub.store(base + 2, Ordering::SeqCst);
                    let _ = feed_tx_stub.try_send(FeedBatch::Entries {
                        generation: 1,
                        entries: vec![
                            FeedEntry {
                                revision: base + 1,
                                origin: FeedOrigin::Terminal,
                                changes: vec![ClientChange {
                                    from: 0,
                                    to: 0,
                                    insert: "p".into(),
                                }],
                            },
                            FeedEntry {
                                revision: base + 2,
                                origin: FeedOrigin::Terminal,
                                changes: vec![ClientChange {
                                    from: 1,
                                    to: 1,
                                    insert: "q".into(),
                                }],
                            },
                        ],
                    });
                    let _ = req.reply.send(format!(
                        r#"{{"error":{{"code":1001,"message":"REVISION_CONFLICT","actual_revision":{}}}}}"#,
                        base + 2
                    ));
                }
                _ => {}
            }
        }
        drop(state);
    });

    let mut engine = ProtocolEngine::new(
        AdapterConfig {
            reply_timeout: DEFAULT_REPLY_TIMEOUT,
            ..AdapterConfig::new(true, cap, key)
        },
        Arc::clone(&session),
        ipc_tx,
        feed_rx,
        None,
        OsRandom,
        SystemClock,
    );
    let mut ws = CaptureTransport::default();
    let sock_id = engine
        .authenticate_and_attach(
            &mut ws,
            &format!(r#"{{"type":"auth","secret":"{}"}}"#, secret.as_str()),
            SystemClock.now(),
        )
        .expect("auth");
    let cid = ws.take_json()[0]
        .get("client_id")
        .and_then(JsonValue::as_str)
        .unwrap()
        .to_owned();
    EdgeHarness {
        engine,
        ws,
        sock_id,
        cid,
        feed_tx,
        snap_rev,
        stub,
    }
}

// traceability: F-060 - F-060-EVT-24/UNW-31/UBI-18 snapshot/feed <= rev discard, normal CRLF non-reset, surrogate split -32602, and ring-eviction behind reset
// mutant: apply stale entries <= snapshot_rev or omit behind reset when ring evicts oldest entry
#[test]
fn edge_cases_snapshot_discard_surrogate_split_and_behind_reset() {
    let mut h = start_edge_harness();

    h.feed_tx
        .try_send(FeedBatch::Entries {
            generation: 1,
            entries: vec![
                FeedEntry {
                    revision: 4,
                    origin: FeedOrigin::Terminal,
                    changes: vec![ClientChange {
                        from: 0,
                        to: 0,
                        insert: "old".into(),
                    }],
                },
                FeedEntry {
                    revision: 5,
                    origin: FeedOrigin::Terminal,
                    changes: vec![ClientChange {
                        from: 0,
                        to: 0,
                        insert: "snap".into(),
                    }],
                },
                FeedEntry {
                    revision: 6,
                    origin: FeedOrigin::Terminal,
                    changes: vec![ClientChange {
                        from: 3,
                        to: 3,
                        insert: "\n".into(),
                    }],
                },
            ],
        })
        .unwrap();
    assert_eq!(h.engine.poll_feed(Some(&mut h.ws)), SessionAction::KeepOpen);
    let upd = h.ws.take_json();
    assert_eq!(upd.len(), 1);
    let entries = upd[0].get("entries").and_then(JsonValue::as_array).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].get("revision").and_then(JsonValue::as_u64),
        Some(6)
    );

    // Surrogate-pair split at UTF-16 offset 1 -> -32602 (UNW-31, S-WEB-81).
    h.engine.handle_ws_event(
        &mut h.ws,
        h.sock_id,
        WsEvent::Text(format!(
            r#"{{"type":"push","base_revision":6,"client_id":"{}","changes":[{{"from":1,"to":1,"insert":"x"}}]}}"#,
            h.cid
        )),
    );
    assert_eq!(
        h.ws.take_json()[0].get("code").and_then(JsonValue::as_i64),
        Some(JSON_RPC_INVALID_PARAMS)
    );

    // Evict rev 6 past FEED_RING_ENTRIES and verify pull(6) triggers reset("behind") (EVT-24, S-WEB-96).
    let bulk: Vec<_> = (0..=(FEED_RING_ENTRIES as u64))
        .map(|step| FeedEntry {
            revision: 7 + step,
            origin: FeedOrigin::Terminal,
            changes: vec![ClientChange {
                from: 0,
                to: 0,
                insert: "a".into(),
            }],
        })
        .collect();
    h.snap_rev
        .store(7 + FEED_RING_ENTRIES as u64, Ordering::SeqCst);
    h.feed_tx
        .try_send(FeedBatch::Entries {
            generation: 1,
            entries: bulk,
        })
        .unwrap();
    assert_eq!(h.engine.poll_feed(Some(&mut h.ws)), SessionAction::KeepOpen);
    let _ = h.ws.take_json();

    h.engine.handle_ws_event(
        &mut h.ws,
        h.sock_id,
        WsEvent::Text(r#"{"type":"pull","revision":6}"#.into()),
    );
    let behind = h.ws.take_json();
    assert_eq!(
        behind[0].get("type").and_then(JsonValue::as_str),
        Some("reset")
    );
    assert_eq!(
        behind[0].get("reason").and_then(JsonValue::as_str),
        Some("behind")
    );

    drop(h.engine);
    let _ = h.stub.join();
}

// traceability: F-060 - F-060-EVT-11/EVT-19 reducer 1001 race emits [error 1001, updates] without duplicate updates and >1 MiB feed closes session
// mutant: emit duplicate updates on reducer 1001 conflict or allow >1 MiB live feed growth
#[test]
fn edge_cases_reducer_1001_race_and_1mib_feed_close() {
    let mut h = start_edge_harness();

    // Push at rev 5 hits stub reducer which queues terminal rev 6 & 7 and returns 1001 (actual_revision: 7).
    h.engine.handle_ws_event(
        &mut h.ws,
        h.sock_id,
        WsEvent::Text(format!(
            r#"{{"type":"push","base_revision":5,"client_id":"{}","changes":[{{"from":0,"to":0,"insert":"z"}}]}}"#,
            h.cid
        )),
    );
    let race_out = h.ws.take_json();
    assert_eq!(
        race_out.len(),
        2,
        "expected [error 1001, updates], got: {race_out:?}"
    );
    assert_eq!(
        race_out[0].get("code").and_then(JsonValue::as_i64),
        Some(ERR_REVISION_CONFLICT)
    );
    assert_eq!(
        race_out[0]
            .get("actual_revision")
            .and_then(JsonValue::as_u64),
        Some(7)
    );
    let race_entries = race_out[1]
        .get("entries")
        .and_then(JsonValue::as_array)
        .unwrap();
    assert_eq!(race_entries.len(), 2);
    assert_eq!(
        race_entries[0].get("revision").and_then(JsonValue::as_u64),
        Some(6)
    );
    assert_eq!(
        race_entries[1].get("revision").and_then(JsonValue::as_u64),
        Some(7)
    );

    // Feed growth past 1 MiB sends closed("document over 1 MiB") (EVT-19).
    h.feed_tx
        .try_send(FeedBatch::Entries {
            generation: 1,
            entries: vec![FeedEntry {
                revision: 8,
                origin: FeedOrigin::Terminal,
                changes: vec![ClientChange {
                    from: 0,
                    to: 0,
                    insert: "x".repeat(1_048_577),
                }],
            }],
        })
        .unwrap();
    assert!(matches!(
        h.engine.poll_feed(Some(&mut h.ws)),
        SessionAction::Close { .. }
    ));
    let over = h.ws.take_json();
    assert_eq!(
        over[0].get("type").and_then(JsonValue::as_str),
        Some("closed")
    );
    assert_eq!(
        over[0].get("reason").and_then(JsonValue::as_str),
        Some(REASON_DOC_OVER_1MIB)
    );

    drop(h.engine);
    let _ = h.stub.join();
}
