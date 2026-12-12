//! Private socket bind and listener round trips over a real Unix socket
//! (spec §19.1-§19.3, F-018).

#![cfg(unix)]
#![allow(clippy::missing_panics_doc)]

use std::collections::VecDeque;
use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use editxr_core::command::RpcEnvelope;
use editxr_core::state::EditorState;
use editxr_core::{reduce, AppCommand, Effect};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::listener::{IpcHandle, IpcListener, IpcRequest, SERVER_ERROR};
use editxr_ipc::socket::{determine_socket_path, BoundSocket};

const PID: u32 = 4242;

/// A private, short runtime directory, removed on drop. macOS Unix socket paths
/// cannot accommodate the long isolated HOME used by the battery.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = Path::new("/tmp").join(format!("exipc-{tag}-{}-{id}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create scratch runtime dir: {error}"),
            }
        }
    }

    fn socket(&self) -> PathBuf {
        self.0.join("editxr").join(format!("{PID}.sock"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn send_frame(stream: &mut UnixStream, payload: &[u8]) {
    let len = u32::try_from(payload.len()).expect("small payload");
    stream.write_all(&len.to_be_bytes()).expect("write header");
    stream.write_all(payload).expect("write payload");
}

fn read_frame(stream: &mut UnixStream) -> String {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header).expect("read header");
    let mut body = vec![0_u8; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut body).expect("read body");
    String::from_utf8(body).expect("utf-8 reply")
}

/// Only the refused client uses this reader: setting `SO_RCVTIMEO` after the
/// server has shut down can fail with `EINVAL` on Darwin, even with a full reply.
fn read_overlimit_refusal(stream: &mut UnixStream) -> io::Result<String> {
    stream.set_nonblocking(true)?;
    read_refusal_with_clock(
        stream,
        Instant::now() + Duration::from_secs(5),
        Instant::now,
    )
}

fn read_refusal_with_clock(
    reader: &mut impl Read,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
) -> io::Result<String> {
    let mut header = [0_u8; 4];
    read_refusal_part(reader, &mut header, deadline, &mut now)?;
    let length = u32::from_be_bytes(header) as usize;
    if length > Limits::DEFAULT_MAX_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "refusal too large",
        ));
    }
    let mut body = vec![0_u8; length];
    read_refusal_part(reader, &mut body, deadline, &mut now)?;
    String::from_utf8(body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn read_refusal_part(
    reader: &mut impl Read,
    bytes: &mut [u8],
    deadline: Instant,
    now: &mut impl FnMut() -> Instant,
) -> io::Result<()> {
    let mut filled = 0;
    while filled < bytes.len() {
        if now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "refusal deadline"));
        }
        match reader.read(&mut bytes[filled..]) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(count) => filled += count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                thread::yield_now();
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

// Scripted Read responses exercise the same framed reader without wall-clock
// sleeps or depending on kernel packet fragmentation. Exhaustion is EOF.
struct RefusalReads {
    steps: VecDeque<io::Result<Vec<u8>>>,
    reads: usize,
    requested: Vec<usize>,
}

impl RefusalReads {
    fn new(steps: impl IntoIterator<Item = io::Result<Vec<u8>>>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            reads: 0,
            requested: Vec::new(),
        }
    }
}

impl Read for RefusalReads {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        self.requested.push(buffer.len());
        let Some(step) = self.steps.pop_front() else {
            return Ok(0);
        };
        let bytes = step?;
        let count = bytes.len().min(buffer.len());
        buffer[..count].copy_from_slice(&bytes[..count]);
        if count < bytes.len() {
            self.steps.push_front(Ok(bytes[count..].to_vec()));
        }
        Ok(count)
    }
}

// traceability: untraced - refused-client reader harness ordering, not a new IPC contract (EX-415)
#[test]
fn overlimit_reader_decodes_after_the_peer_has_shut_down() {
    let (mut server, mut client) = UnixStream::pair().expect("socket pair");
    let refusal = br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"connection limit 2 reached"}}"#;
    send_frame(&mut server, refusal);
    server.shutdown(Shutdown::Both).expect("peer shutdown");
    drop(server);

    let reply = read_overlimit_refusal(&mut client);
    assert!(
        reply.is_ok(),
        "complete refusal after peer shutdown: {reply:?}"
    );
    assert_eq!(reply.unwrap().as_bytes(), refusal);
}

// traceability: untraced - fragmented/WouldBlock refusal-reader harness control (EX-415)
#[test]
fn overlimit_reader_reassembles_partial_header_and_body() {
    let mut reader = RefusalReads::new([
        Err(io::ErrorKind::WouldBlock.into()),
        Ok(vec![0]),
        Err(io::ErrorKind::Interrupted.into()),
        Ok(vec![0, 0]),
        Ok(vec![5]),
        Ok(b"he".to_vec()),
        Err(io::ErrorKind::WouldBlock.into()),
        Ok(b"llo".to_vec()),
    ]);
    let now = Instant::now();
    assert_eq!(
        read_refusal_with_clock(&mut reader, now + Duration::from_secs(5), || now).unwrap(),
        "hello"
    );
    assert_eq!(reader.reads, 8, "consume each fragment and retryable error");
    assert!(reader.steps.is_empty());
}

// traceability: untraced - premature-EOF refusal-reader harness control (EX-415)
#[test]
fn overlimit_reader_rejects_eof_before_a_complete_frame() {
    for bytes in [vec![], vec![0, 0], vec![0, 0, 0, 3, b'a', b'b']] {
        let mut reader = io::Cursor::new(bytes);
        let now = Instant::now();
        let reply = read_refusal_with_clock(&mut reader, now + Duration::from_secs(5), || now);
        assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }
}

// traceability: untraced - deterministic monotonic-deadline refusal-reader harness control (EX-415)
#[test]
fn overlimit_reader_expires_on_stalls_and_partial_progress() {
    let start = Instant::now();
    for steps in [
        vec![
            Err(io::ErrorKind::WouldBlock.into()),
            Err(io::ErrorKind::WouldBlock.into()),
        ],
        vec![Ok(vec![0]), Ok(vec![0])],
        vec![Ok(vec![0, 0, 0, 2]), Ok(vec![b'a'])],
        vec![
            Err(io::ErrorKind::Interrupted.into()),
            Err(io::ErrorKind::Interrupted.into()),
        ],
    ] {
        let mut reader = RefusalReads::new(steps);
        let mut ticks = 0;
        let reply = read_refusal_with_clock(&mut reader, start + Duration::from_millis(2), || {
            let now = start + Duration::from_millis(ticks);
            ticks += 1;
            now
        });
        assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(reader.reads, 2, "no read at or after the deadline");
    }
    let mut reader = RefusalReads::new([Ok(vec![0, 0, 0, 0])]);
    let reply = read_refusal_with_clock(&mut reader, start, || start);
    assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert_eq!(reader.reads, 0, "already-expired deadline never reads");
}

// traceability: untraced - exact-cap/one-over refusal-reader allocation harness control (EX-415)
#[test]
fn overlimit_reader_caps_response_allocation_at_the_default_limit() {
    let now = Instant::now();
    let maximum = Limits::DEFAULT_MAX_RESPONSE_BYTES;
    let header = u32::try_from(maximum).unwrap().to_be_bytes();
    let mut reader = RefusalReads::new([Ok(header.to_vec()), Ok(vec![b'x'; maximum])]);
    let reply = read_refusal_with_clock(&mut reader, now + Duration::from_secs(5), || now).unwrap();
    assert_eq!(reply.len(), maximum);
    assert!(reply.bytes().all(|byte| byte == b'x'));
    assert_eq!(reader.requested, vec![4, maximum]);

    for length in [maximum + 1, u32::MAX as usize] {
        let header = u32::try_from(length).unwrap().to_be_bytes();
        let mut reader = RefusalReads::new([Ok(header.to_vec())]);
        let reply = read_refusal_with_clock(&mut reader, now + Duration::from_secs(5), || now);
        assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            reader.requested,
            vec![4],
            "reject header before body allocation/read"
        );
    }
}

// traceability: untraced - invalid text and terminal I/O refusal-reader harness controls (EX-415)
#[test]
fn overlimit_reader_rejects_invalid_utf8_and_preserves_io_errors() {
    let now = Instant::now();
    let mut empty = io::Cursor::new([0, 0, 0, 0]);
    assert_eq!(
        read_refusal_with_clock(&mut empty, now + Duration::from_secs(5), || now).unwrap(),
        ""
    );
    let mut invalid = io::Cursor::new([0, 0, 0, 1, 0xff]);
    let reply = read_refusal_with_clock(&mut invalid, now + Duration::from_secs(5), || now);
    assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::InvalidData);
    for steps in [
        vec![Err::<Vec<u8>, io::Error>(
            io::ErrorKind::PermissionDenied.into(),
        )],
        vec![
            Ok(vec![0, 0, 0, 1]),
            Err(io::ErrorKind::ConnectionReset.into()),
        ],
    ] {
        let expected = steps.last().unwrap().as_ref().unwrap_err().kind();
        let mut reader = RefusalReads::new(steps);
        let reply = read_refusal_with_clock(&mut reader, now + Duration::from_secs(5), || now);
        assert_eq!(reply.unwrap_err().kind(), expected);
    }
}

fn connect(path: &Path) -> UnixStream {
    let stream = UnixStream::connect(path).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("read timeout");
    stream
}

fn exchange(path: &Path, payload: &[u8]) -> String {
    let mut stream = connect(path);
    send_frame(&mut stream, payload);
    read_frame(&mut stream)
}

fn error_code(reply: &str) -> Option<i64> {
    JsonValue::parse(reply)
        .ok()?
        .get("error")?
        .get("code")?
        .as_i64()
}

/// Plays the editor thread: reduces every request with the real reducer and
/// answers each `SendRpc`. Returns how many requests it reduced.
fn reducer_thread(inbox: Receiver<IpcRequest>) -> (Arc<AtomicUsize>, thread::JoinHandle<()>) {
    reducer_thread_with(inbox, EditorState::default())
}

fn reducer_thread_with(
    inbox: Receiver<IpcRequest>,
    initial: EditorState,
) -> (Arc<AtomicUsize>, thread::JoinHandle<()>) {
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    let handle = thread::spawn(move || {
        let mut state = initial;
        for request in inbox {
            counter.fetch_add(1, Ordering::SeqCst);
            let effects = reduce(
                &mut state,
                AppCommand::Rpc(RpcEnvelope {
                    client_id: request.client_id,
                    request_id: request.request_id,
                    request: request.request,
                }),
            );
            for effect in effects {
                if let Effect::SendRpc { body, .. } = effect {
                    let _ = request.reply.try_send(body);
                }
            }
        }
    });
    (seen, handle)
}

/// What the real reducer answers `editor.info` with for a fresh, unbound editor.
const INFO_REPLY: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"revision":0,"workspace_id":"default","is_dirty":false,"active_file":null}}"#;

fn start(scratch: &Scratch, limits: Limits) -> (IpcHandle, Receiver<IpcRequest>) {
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(limits.max_connections);
    let handle = IpcListener::start(bound, limits, sink).expect("start");
    (handle, inbox)
}

fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    condition()
}

fn unused_tmp_socket() -> (u32, PathBuf) {
    static NEXT_PID: AtomicU32 = AtomicU32::new(10_000);
    let uid = fs::metadata(std::env::current_dir().expect("current dir"))
        .expect("stat current dir")
        .uid();
    loop {
        let pid = std::process::id().wrapping_add(NEXT_PID.fetch_add(1, Ordering::Relaxed));
        let path = determine_socket_path(None, uid, pid);
        if matches!(fs::symlink_metadata(&path), Err(ref error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            return (pid, path);
        }
    }
}

const INFO: &[u8] = br#"{"jsonrpc":"2.0","id":1,"method":"editor.info","params":{}}"#;

fn authenticated_listener(bound: BoundSocket) -> io::Result<IpcHandle> {
    let (sink, _inbox) = mpsc::sync_channel(1);
    IpcListener::start_authenticated(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(1),
        editxr_ipc::CapabilityPolicy::for_role(editxr_ipc::AgentRole::Editor),
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    )
}

// mutant: reclaim the stale socket but leave its credential file behind.
// traceability: untraced - IPCT1-04 PID reuse must not strand stale IPC credentials (#253).
#[test]
fn stale_session_tokens_are_reclaimed_with_the_dead_listener_socket() {
    let scratch = Scratch::new("stale-tokens");
    fs::create_dir(scratch.0.join("editxr")).unwrap();
    let socket = scratch.socket();
    let tokens = socket.with_extension("tokens");
    fs::write(&tokens, b"stale credentials").unwrap();
    fs::set_permissions(&tokens, fs::Permissions::from_mode(0o600)).unwrap();
    // A closed listener leaves the same on-disk state as a dead process.
    drop(UnixListener::bind(&socket).unwrap());

    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("reclaim dead session");
    let host = authenticated_listener(bound).expect("restart authenticated IPC");
    let credentials = fs::read(&tokens).unwrap();
    assert_ne!(credentials, b"stale credentials");
    assert_eq!(
        fs::metadata(&tokens).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(UnixStream::connect(&socket).is_ok());
    drop(host);
    assert!(!socket.exists());
    assert!(!tokens.exists());
}

// mutant: retain create_new-only behavior for orphaned credentials at our current PID.
// traceability: untraced - IPCT1-04 current-PID token-only state must permit authenticated restart (#253).
#[test]
fn token_only_state_for_our_current_pid_is_reclaimed() {
    let scratch = Scratch::new("orphan-tokens");
    let pid = std::process::id();
    let bound = BoundSocket::bind_xdg(&scratch.0, pid).expect("bind current process");
    let socket = bound.path().to_owned();
    let tokens = socket.with_extension("tokens");
    fs::write(&tokens, b"orphaned credentials").unwrap();
    fs::set_permissions(&tokens, fs::Permissions::from_mode(0o600)).unwrap();

    let host = authenticated_listener(bound).expect("start with current-PID orphaned credentials");
    assert_ne!(fs::read(&tokens).unwrap(), b"orphaned credentials");
    assert!(UnixStream::connect(&socket).is_ok());
    drop(host);
    assert!(!tokens.exists());
}

// mutant: delete matching tokens before probing whether the socket is live.
// traceability: untraced - IPCT1-04 a live IPC session retains its socket and credentials (#253).
#[test]
fn live_session_tokens_are_not_reclaimed() {
    let scratch = Scratch::new("live-tokens");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind live session");
    let tokens = scratch.socket().with_extension("tokens");
    // Model another live process, whose credentials are not in our registry.
    fs::write(&tokens, b"live credentials").unwrap();
    fs::set_permissions(&tokens, fs::Permissions::from_mode(0o600)).unwrap();
    let original = fs::read(&tokens).unwrap();
    assert!(BoundSocket::bind_xdg(&scratch.0, PID).is_err());
    assert_eq!(fs::read(&tokens).unwrap(), original);
    assert!(UnixStream::connect(scratch.socket()).is_ok());
    drop(bound);
}

// mutant: follow token symlinks when validating stale credentials.
// traceability: untraced - IPCT1-04 stale recovery must not remove unrelated credential paths (#253).
#[test]
fn stale_session_recovery_refuses_a_token_symlink() {
    let scratch = Scratch::new("foreign-tokens");
    fs::create_dir(scratch.0.join("editxr")).unwrap();
    drop(UnixListener::bind(scratch.socket()).unwrap());
    let victim = scratch.0.join("victim");
    fs::write(&victim, b"keep").unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();
    let tokens = scratch.socket().with_extension("tokens");
    std::os::unix::fs::symlink(&victim, &tokens).unwrap();
    assert!(BoundSocket::bind_xdg(&scratch.0, PID).is_err());
    assert!(fs::symlink_metadata(&tokens)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(scratch.socket().exists());
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
}

// traceability: F-023 - credential-file collisions disable the listener instead of falling back to an unauthenticated grant (F-023-UBI-01).
#[test]
fn authenticated_socket_refuses_a_credential_file_collision() {
    use editxr_ipc::{AgentRole, CapabilityPolicy};
    use std::sync::atomic::AtomicBool;
    let scratch = Scratch::new("auth-collision");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let path = scratch.socket().with_extension("tokens");
    fs::write(&path, b"existing private file").unwrap();
    let (sink, inbox) = mpsc::sync_channel(1);
    let result = IpcListener::start_authenticated(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(1),
        CapabilityPolicy::for_role(AgentRole::Editor),
        Arc::new(AtomicBool::new(true)),
    );
    assert!(result.is_err(), "token-file failure must disable IPC");
    assert_eq!(fs::read(&path).unwrap(), b"existing private file");
    assert!(!scratch.socket().exists());
    assert!(inbox.try_recv().is_err());
}

// traceability: F-023 - a transport mask cannot elevate a reviewer into a source writer (F-023-UNW-01).
#[test]
fn socket_reviewer_role_is_not_elevated_by_a_transport_mask() {
    use editxr_ipc::{AgentRole, CapabilityPolicy, EditorCapability};
    let scratch = Scratch::new("role-mask");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(1);
    let mut policy = CapabilityPolicy::for_role(AgentRole::Reviewer);
    policy.explicit_mask = Some(EditorCapability::ALL);
    let mut listener = IpcListener::start_with_policy(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(1),
        policy,
    )
    .expect("start");
    let reply = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":2,"method":"document.apply_transaction","params":{}}"#,
    );
    assert_eq!(
        error_code(&reply),
        Some(1003),
        "reviewer must be refused before parsing a transaction"
    );
    assert!(inbox.try_recv().is_err(), "no unauthorized work queued");
    listener.shutdown();
}

// traceability: F-018 - the bound socket is owner-only inside an owner-only directory (spec §19.1)
#[test]
fn a_bound_socket_is_owner_only_inside_an_owner_only_directory() {
    let scratch = Scratch::new("perm");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    assert_eq!(bound.path(), scratch.socket());
    let socket_mode = fs::metadata(bound.path())
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(socket_mode & 0o077, 0, "socket mode {socket_mode:o}");
    let dir_mode = fs::metadata(scratch.0.join("editxr"))
        .expect("stat dir")
        .permissions()
        .mode();
    assert_eq!(dir_mode & 0o777, 0o700, "directory mode {dir_mode:o}");
}

// traceability: F-018 - a loose editxr runtime directory is tightened to 0700 before binding (spec §19.1)
#[test]
fn a_loose_runtime_directory_is_tightened_before_binding() {
    let scratch = Scratch::new("loose");
    let dir = scratch.0.join("editxr");
    DirBuilder::new().mode(0o755).create(&dir).expect("mkdir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("chmod");
    let _bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let mode = fs::metadata(&dir).expect("stat").permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "directory mode {mode:o}");
}

// traceability: F-018 - a foreign file at the socket path is refused and never unlinked (Socket cleanup)
#[test]
fn a_foreign_file_at_the_socket_path_is_refused_and_left_in_place() {
    let scratch = Scratch::new("foreign");
    DirBuilder::new()
        .mode(0o700)
        .create(scratch.0.join("editxr"))
        .expect("mkdir");
    fs::write(scratch.socket(), b"not a socket").expect("write foreign file");
    let refused = BoundSocket::bind_xdg(&scratch.0, PID);
    assert!(refused.is_err(), "bind over a regular file must fail");
    drop(refused);
    assert_eq!(
        fs::read(scratch.socket()).expect("foreign file survives"),
        b"not a socket"
    );
}

// traceability: F-018 - a path rebound by someone else after our bind is left alone on drop (Socket cleanup)
#[test]
fn a_socket_path_replaced_after_bind_is_left_in_place_on_drop() {
    let scratch = Scratch::new("replaced");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    fs::remove_file(scratch.socket()).expect("unlink ours");
    fs::write(scratch.socket(), b"someone else").expect("replace");
    drop(bound);
    assert_eq!(
        fs::read(scratch.socket()).expect("replacement survives"),
        b"someone else"
    );
}

// traceability: F-018 - a stale socket left by a killed process is reclaimed (Socket cleanup)
#[test]
fn a_stale_own_socket_is_reclaimed() {
    let scratch = Scratch::new("stale");
    DirBuilder::new()
        .mode(0o700)
        .create(scratch.0.join("editxr"))
        .expect("mkdir");
    drop(UnixListener::bind(scratch.socket()).expect("leave a stale socket"));
    assert!(scratch.socket().exists(), "stale socket is on disk");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("reclaim and rebind");
    assert!(UnixStream::connect(bound.path()).is_ok());
}

// traceability: F-018 - a live socket at the path is refused, not stolen (Socket cleanup)
#[test]
fn a_live_socket_at_the_path_is_refused() {
    let scratch = Scratch::new("live");
    let first = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    assert!(BoundSocket::bind_xdg(&scratch.0, PID).is_err());
    assert!(
        UnixStream::connect(first.path()).is_ok(),
        "first is untouched"
    );
}

// traceability: F-018 - bind_for_process uses /tmp when XDG_RUNTIME_DIR is absent (G3 S2)
#[test]
fn bind_for_process_falls_back_to_tmp_when_xdg_is_none() {
    let probe = PathBuf::from(format!("/tmp/editxr-probe.{}", std::process::id()));
    let _ = fs::remove_dir(&probe);
    DirBuilder::new()
        .mode(0o700)
        .create(&probe)
        .expect("probe dir");
    let uid = fs::metadata(&probe).expect("probe stat").uid();
    let _ = fs::remove_dir(&probe);
    let want = determine_socket_path(None, uid, PID);
    let bound = BoundSocket::bind_for_process(None, PID).expect("bind tmp fallback");
    assert_eq!(bound.path(), want.as_path());
    drop(bound);
    assert!(!want.exists(), "tmp socket must unlink on drop");
}

/// A pid no other test or process in this run uses, so concurrent tests never
/// share a `/tmp/editxr.<uid>.<pid>.sock` path.
fn tmp_pid(offset: u32) -> u32 {
    4_000_000_000_u32.wrapping_add(std::process::id().wrapping_mul(16) % 100_000_000) + offset
}

/// Our effective uid, read from a directory this process just created.
fn own_uid() -> u32 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let probe = PathBuf::from(format!(
        "/tmp/editxr-uid.{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    DirBuilder::new()
        .mode(0o700)
        .create(&probe)
        .expect("uid probe dir");
    let uid = fs::metadata(&probe).expect("uid probe stat").uid();
    let _ = fs::remove_dir(&probe);
    uid
}

fn tmp_socket(pid: u32) -> PathBuf {
    determine_socket_path(None, own_uid(), pid)
}

/// Staging directories this process left under `/tmp`.
fn leftover_stages() -> Vec<PathBuf> {
    let prefix = format!("editxr-stage.{}.", std::process::id());
    fs::read_dir("/tmp")
        .expect("read /tmp")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
        .collect()
}

// traceability: F-018 - the /tmp fallback socket is owner-only (G3 S2, Socket cleanup)
#[test]
fn a_tmp_fallback_socket_is_owner_only() {
    let pid = tmp_pid(1);
    let bound = BoundSocket::bind_tmp(pid).expect("bind tmp");
    let mode = fs::symlink_metadata(bound.path())
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o077,
        0,
        "tmp socket mode {mode:o} is not owner-only"
    );
}

// traceability: F-018 - a stale fallback socket owned by this user is reclaimed (G3 S2, Socket cleanup)
#[test]
fn a_stale_tmp_socket_is_reclaimed() {
    let (pid, path) = unused_tmp_socket();
    drop(UnixListener::bind(&path).expect("leave stale tmp socket"));
    assert!(path.exists(), "stale socket is present before bind");

    let bound = BoundSocket::bind_for_process(None, pid).expect("reclaim and bind tmp socket");
    assert_eq!(bound.path(), path.as_path());
    assert!(
        UnixStream::connect(&path).is_ok(),
        "rebound socket accepts clients"
    );

    drop(bound);
    assert!(!path.exists(), "owned fallback socket is removed on drop");
}

// traceability: F-018 - a live socket at the /tmp fallback path is refused, not stolen (G3 S2, Socket cleanup)
#[test]
fn a_live_tmp_socket_is_refused() {
    let pid = tmp_pid(3);
    let first = BoundSocket::bind_tmp(pid).expect("bind");
    assert!(BoundSocket::bind_tmp(pid).is_err());
    assert!(
        UnixStream::connect(first.path()).is_ok(),
        "first is untouched"
    );
}

// traceability: F-018 - fallback cleanup leaves a replacement inode untouched (G3 S2, Socket cleanup)
#[test]
fn a_replaced_tmp_socket_is_left_in_place_on_drop() {
    let (pid, path) = unused_tmp_socket();
    let bound = BoundSocket::bind_for_process(None, pid).expect("bind tmp socket");
    let old_meta = fs::symlink_metadata(&path).expect("stat original socket");
    let old_identity = (old_meta.dev(), old_meta.ino());

    fs::remove_file(&path).expect("unlink original path while listener is alive");
    let replacement = UnixListener::bind(&path).expect("bind replacement socket");
    let replacement_meta = fs::symlink_metadata(&path).expect("stat replacement socket");
    let replacement_identity = (replacement_meta.dev(), replacement_meta.ino());
    assert_ne!(
        old_identity, replacement_identity,
        "replacement has a new inode"
    );

    drop(bound);
    assert_eq!(
        fs::symlink_metadata(&path)
            .expect("replacement survives owner drop")
            .ino(),
        replacement_identity.1,
    );
    assert!(
        UnixStream::connect(&path).is_ok(),
        "replacement listener remains active"
    );

    drop(replacement);
    fs::remove_file(path).expect("remove replacement path");
}

// traceability: F-018 - a refused /tmp bind removes its private staging directory (G3 S2, UNW-01)
#[test]
fn a_refused_tmp_bind_leaves_no_staging_directory() {
    let pid = tmp_pid(5);
    let path = tmp_socket(pid);
    let _ = fs::remove_file(&path);
    fs::write(&path, b"not a socket").expect("write foreign file");
    let refused = BoundSocket::bind_tmp(pid);
    assert!(refused.is_err(), "bind over a regular file must fail");
    assert_eq!(
        fs::read(&path).expect("foreign file survives"),
        b"not a socket"
    );
    let _ = fs::remove_file(&path);
    // Sibling tests hold a staging directory for an instant; a leaked one stays.
    assert!(
        wait_until(|| leftover_stages().is_empty()),
        "leaked staging directories: {:?}",
        leftover_stages()
    );
}

// traceability: F-018 - editor.info is reduced by the real reducer and answered over a real socket (F-018-EVT-01, editor.info)
#[test]
fn editor_info_round_trips_through_the_reducer_over_a_real_socket() {
    let scratch = Scratch::new("info");
    let (handle, inbox) = start(&scratch, Limits::default());
    let (seen, _ui) = reducer_thread(inbox);
    let reply = exchange(&scratch.socket(), INFO);
    assert_eq!(reply, INFO_REPLY);
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    drop(handle);
}

// traceability: F-017 - document.get_outline rides the same reducer ingress as editor.info (D2: one handler)
#[test]
fn document_get_outline_is_answered_by_the_reducer_over_a_real_socket() {
    let scratch = Scratch::new("outline");
    let (handle, inbox) = start(&scratch, Limits::default());
    let (seen, _ui) = reducer_thread(inbox);
    let reply = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":7,"method":"document.get_outline","params":{}}"#,
    );
    assert_eq!(
        reply,
        r#"{"jsonrpc":"2.0","id":7,"result":{"workspace_id":"default","revision":0,"headings":[]}}"#
    );
    assert_eq!(seen.load(Ordering::SeqCst), 1, "it reached the reducer");
    drop(handle);
}

// traceability: untraced - F-048 annex: full-document MCP reads disabled past 50 MiB (#562; features.yaml protected)
#[test]
fn document_get_outline_and_get_block_are_denied_over_a_real_socket_in_large_file_mode() {
    let scratch = Scratch::new("outline-large");
    let (handle, inbox) = start(&scratch, Limits::default());
    let mut state = EditorState {
        document: editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(b"# One\n").expect("rope"),
        ),
        ..EditorState::default()
    };
    state.apply_size_degradation(editxr_core::degradation::LARGE_FILE_THRESHOLD_BYTES + 1);
    let (seen, _ui) = reducer_thread_with(inbox, state);
    let outline = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":17,"method":"document.get_outline","params":{}}"#,
    );
    assert_eq!(
        outline,
        r#"{"jsonrpc":"2.0","id":17,"error":{"code":1003,"message":"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode"}}"#
    );
    let block = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":18,"method":"document.get_block","params":{"block_id":"blk_head_0"}}"#,
    );
    assert_eq!(
        block,
        r#"{"jsonrpc":"2.0","id":18,"error":{"code":1003,"message":"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode"}}"#
    );
    assert_eq!(error_code(&outline), Some(1003), "{outline}");
    assert_eq!(error_code(&block), Some(1003), "{block}");
    assert_eq!(seen.load(Ordering::SeqCst), 2, "both reached the reducer");
    drop(handle);
}

// traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
#[test]
fn document_get_block_is_answered_by_the_reducer_over_a_real_socket() {
    let scratch = Scratch::new("block");
    let (handle, inbox) = start(&scratch, Limits::default());
    let state = EditorState {
        document: editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(b"# One\n\ntext\n").expect("rope"),
        ),
        ..EditorState::default()
    };
    let (seen, _ui) = reducer_thread_with(inbox, state);
    let ok = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":8,"method":"document.get_block","params":{"block_id":"blk_head_0"}}"#,
    );
    assert_eq!(
        ok,
        r##"{"jsonrpc":"2.0","id":8,"result":{"workspace_id":"default","revision":0,"block_id":"blk_head_0","kind":"heading","content":"# One\n"}}"##
    );
    let missing = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":9,"method":"document.get_block","params":{"block_id":"blk_head_9"}}"#,
    );
    assert_eq!(
        missing,
        r#"{"jsonrpc":"2.0","id":9,"error":{"code":1004,"message":"INVALID_ANCHOR: stable block not found"}}"#
    );
    assert_eq!(error_code(&missing), Some(1004), "{missing}");
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    drop(handle);
}

// traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
#[test]
fn document_get_block_without_a_block_id_never_reaches_the_reducer() {
    let scratch = Scratch::new("blockbad");
    let (handle, inbox) = start(&scratch, Limits::default());
    let (seen, _ui) = reducer_thread(inbox);
    for params in [r"{}", r#"{"block_id":7}"#] {
        let request = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"document.get_block","params":{params}}}"#
        );
        let reply = exchange(&scratch.socket(), request.as_bytes());
        assert_eq!(error_code(&reply), Some(-32602), "{reply}");
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    drop(handle);
}

// traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
#[test]
fn git_status_is_answered_by_the_reducer_over_a_real_socket() {
    let scratch = Scratch::new("git");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(Limits::default().max_connections);
    let handle = IpcListener::start_with_policy(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(1),
        editxr_ipc::CapabilityPolicy::for_role(editxr_ipc::AgentRole::Reviewer),
    )
    .expect("start reviewer listener");
    let mut state = EditorState::default();
    state.git.head = editxr_core::state::GitHead::Branch("main".into());
    state.git.upstream = editxr_core::state::UpstreamStatus::Synced;
    state.git.file_status = editxr_core::state::FileGitStatus::Clean;
    let (seen, _ui) = reducer_thread_with(inbox, state);
    let reply = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":4,"method":"git.status"}"#,
    );
    assert_eq!(
        reply,
        r#"{"jsonrpc":"2.0","id":4,"result":{"branch":"main","head_sha":null,"is_detached":false,"is_rebasing":false,"upstream":"synced","file_status":"clean"}}"#
    );
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    // The underscore spellings are the MCP tool names, accepted like `editor_info`.
    let alias = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":4,"method":"git_status"}"#,
    );
    assert_eq!(alias, reply);
    drop(handle);
}

fn reducer_body(state: &mut EditorState, request: editxr_core::command::RpcRequest) -> JsonValue {
    let effects = reduce(
        state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: editxr_document::ClientId("parity".into()),
            request_id: "1".into(),
            request,
        }),
    );
    let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
        panic!("one SendRpc, got {effects:?}");
    };
    JsonValue::parse(body).expect("reducer body is JSON")
}

// traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
#[test]
fn reducer_git_status_matches_the_mcp_service_for_every_head_upstream_and_file_state() {
    use editxr_core::state::{FileGitStatus, GitHead, UpstreamStatus};
    use editxr_ipc::service::{CoreControlService, EditorControlService};
    let heads = [
        GitHead::NoRepo,
        GitHead::Branch("main".into()),
        GitHead::Detached {
            commit: "abc1234".into(),
        },
        GitHead::Rebasing {
            branch: "topic".into(),
            step: 1,
            total: 3,
        },
    ];
    let upstreams = [
        UpstreamStatus::None,
        UpstreamStatus::NoUpstream,
        UpstreamStatus::Synced,
        UpstreamStatus::Ahead(2),
        UpstreamStatus::Behind(3),
        UpstreamStatus::Diverged {
            ahead: 4,
            behind: 5,
        },
    ];
    let files = [
        FileGitStatus::UntrackedOrNoRepo,
        FileGitStatus::Clean,
        FileGitStatus::Modified,
        FileGitStatus::Staged,
        FileGitStatus::Conflict,
    ];
    for head in &heads {
        for upstream in &upstreams {
            for file in &files {
                let mut state = EditorState::default();
                state.git.head = head.clone();
                state.git.upstream = upstream.clone();
                state.git.file_status = *file;
                let expected = CoreControlService::new(&mut state)
                    .git_status()
                    .expect("service");
                let body = reducer_body(&mut state, editxr_core::command::RpcRequest::GitStatus);
                let opt = |v: Option<String>| v.map_or(JsonValue::Null, JsonValue::String);
                let want = JsonValue::Object(vec![
                    ("branch".into(), opt(expected.branch)),
                    ("head_sha".into(), opt(expected.head_sha)),
                    ("is_detached".into(), JsonValue::Bool(expected.is_detached)),
                    ("is_rebasing".into(), JsonValue::Bool(expected.is_rebasing)),
                    ("upstream".into(), JsonValue::String(expected.upstream)),
                    (
                        "file_status".into(),
                        JsonValue::String(expected.file_status),
                    ),
                ]);
                assert_eq!(
                    body.serialize(),
                    want.serialize(),
                    "{head:?} {upstream:?} {file:?}"
                );
            }
        }
    }
}

// traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
#[test]
fn reducer_get_block_matches_the_mcp_service_for_every_outline_heading() {
    use editxr_ipc::service::{CoreControlService, EditorControlService};
    let mut state = EditorState {
        document: editxr_document::DocumentState::new(
            editxr_document::DocumentRope::from_bytes(b"# One\n\ntext\n\n## Two\n").expect("rope"),
        ),
        ..EditorState::default()
    };
    state.set_workspace_id(Some("ws-parity".into()));
    let ids: Vec<String> = CoreControlService::new(&mut state)
        .document_outline()
        .expect("outline")
        .headings
        .into_iter()
        .map(|h| h.block_id)
        .collect();
    assert_eq!(ids.len(), 2);
    for id in ids {
        let b = CoreControlService::new(&mut state)
            .document_get_block(&id)
            .expect("service");
        let want = JsonValue::Object(vec![
            ("workspace_id".into(), JsonValue::String(b.workspace_id)),
            (
                "revision".into(),
                JsonValue::Number(f64::from(u32::try_from(b.revision).expect("small"))),
            ),
            ("block_id".into(), JsonValue::String(b.block_id)),
            ("kind".into(), JsonValue::String(b.kind)),
            ("content".into(), JsonValue::String(b.content)),
        ]);
        let got = reducer_body(
            &mut state,
            editxr_core::command::RpcRequest::DocumentGetBlock {
                block_id: id.clone(),
            },
        );
        assert_eq!(got.serialize(), want.serialize(), "{id}");
    }
}

// traceability: F-018 - an oversized frame closes only its own connection (F-018-UNW-01, Malformed frame)
#[test]
fn a_malformed_frame_closes_only_that_connection() {
    let scratch = Scratch::new("badframe");
    let (handle, inbox) = start(&scratch, Limits::default());
    let (seen, _ui) = reducer_thread(inbox);

    let mut bad = connect(&scratch.socket());
    bad.write_all(&(2_u32 * 1024 * 1024).to_be_bytes())
        .expect("oversized header");
    let error = read_frame(&mut bad);
    assert!(error_code(&error).is_some(), "error frame: {error}");
    let mut rest = Vec::new();
    assert_eq!(bad.read_to_end(&mut rest).expect("eof"), 0, "closed");

    let reply = exchange(&scratch.socket(), INFO);
    assert_eq!(reply, INFO_REPLY);
    assert_eq!(seen.load(Ordering::SeqCst), 1, "only B reached the reducer");
    drop(handle);
}

// traceability: F-018 - invalid JSON is answered on the IPC thread and never reaches the editor (F-018-UNW-01)
#[test]
fn invalid_json_never_reaches_the_inbox() {
    let scratch = Scratch::new("badjson");
    let (handle, inbox) = start(&scratch, Limits::default());
    let reply = exchange(&scratch.socket(), b"{");
    assert_eq!(error_code(&reply), Some(-32700), "{reply}");
    let unknown = exchange(
        &scratch.socket(),
        br#"{"jsonrpc":"2.0","id":2,"method":"document.propose_transaction"}"#,
    );
    assert_eq!(error_code(&unknown), Some(-32601), "{unknown}");
    assert!(inbox.try_recv().is_err(), "nothing was forwarded");
    drop(handle);
}

// traceability: F-018 - a connection over the limit is refused and the listener keeps serving (spec §19.3, Concurrent clients)
#[test]
fn the_thirty_third_connection_is_refused_and_the_listener_survives() {
    let scratch = Scratch::new("limit");
    let mut limits = Limits::default();
    limits.max_connections = 2;
    let (handle, inbox) = start(&scratch, limits);
    let (_seen, _ui) = reducer_thread(inbox);

    let first = connect(&scratch.socket());
    let _second = connect(&scratch.socket());
    assert!(wait_until(|| handle.connections() == 2));
    let mut third = UnixStream::connect(scratch.socket()).expect("over-limit connect");
    let refusal = read_overlimit_refusal(&mut third).expect("bounded refusal");
    assert_eq!(error_code(&refusal), Some(SERVER_ERROR), "{refusal}");
    assert!(refusal.contains("connection limit 2"), "{refusal}");

    drop(first);
    assert!(wait_until(|| handle.connections() == 1));
    let reply = exchange(&scratch.socket(), INFO);
    assert_eq!(reply, INFO_REPLY);
    drop(handle);
}

// traceability: F-018 - shutdown unlinks the socket and joins within its bound with a client attached (Socket cleanup)
#[test]
fn shutdown_unlinks_the_socket_and_joins_within_bound() {
    let scratch = Scratch::new("shutdown");
    let (mut handle, _inbox) = start(&scratch, Limits::default());
    let mut client = connect(&scratch.socket());
    assert!(wait_until(|| handle.connections() == 1));

    let started = Instant::now();
    let report = handle.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(120),
        "shutdown took {elapsed:?}"
    );
    assert_eq!(report.detached, 0);
    assert!(!scratch.socket().exists(), "socket unlinked");
    let mut rest = Vec::new();
    assert_eq!(client.read_to_end(&mut rest).expect("eof"), 0);
}

// traceability: F-018 - a request the editor never answers gets a bounded protocol error (INV-011)
#[test]
fn an_unanswered_request_times_out_with_a_protocol_error() {
    let scratch = Scratch::new("timeout");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, _inbox) = mpsc::sync_channel(4);
    let handle =
        IpcListener::start_with_timeout(bound, Limits::default(), sink, Duration::from_millis(200))
            .expect("start");
    let started = Instant::now();
    let reply = exchange(&scratch.socket(), INFO);
    assert_eq!(error_code(&reply), Some(SERVER_ERROR), "{reply}");
    assert!(started.elapsed() < Duration::from_secs(120));
    assert_eq!(handle.in_flight(), 0);
    drop(handle);
}

// ---- R7 (#253): idle and half-sent connections are closed after a read timeout ----

/// Starts with short read timeouts; the reply timeout stays the default.
fn start_timed(
    scratch: &Scratch,
    limits: Limits,
    idle: Duration,
    frame: Duration,
) -> (IpcHandle, Receiver<IpcRequest>) {
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(limits.max_connections);
    let handle = IpcListener::start_with_timeouts(
        bound,
        limits,
        sink,
        editxr_ipc::listener::REPLY_TIMEOUT,
        idle,
        frame,
    )
    .expect("start");
    (handle, inbox)
}

/// Blocks until the server closes `stream` (EOF) and returns how long that took.
fn time_to_eof(stream: &mut UnixStream, since: Instant) -> Duration {
    let mut rest = Vec::new();
    let read = stream.read_to_end(&mut rest);
    let elapsed = since.elapsed();
    assert_eq!(
        read.expect("server closed the connection, no client timeout"),
        0
    );
    assert!(rest.is_empty(), "nothing is written on a timeout close");
    elapsed
}

// traceability: untraced - R7 IPC robustness (#253): no F-018 requirement governs read timeouts yet; idle close and slot release
#[test]
fn ipc_idle_connection_is_closed_after_idle_timeout() {
    let scratch = Scratch::new("idle");
    // Keep acceptance observable for the shared 30 s completion ceiling.
    let idle = Duration::from_secs(30);
    let (handle, _inbox) = start_timed(
        &scratch,
        Limits::default(),
        idle,
        Duration::from_millis(300),
    );
    let started = Instant::now();
    let mut client = connect(&scratch.socket());
    client
        .set_read_timeout(Some(Duration::from_secs(120)))
        .expect("load-safe idle EOF ceiling");
    assert!(wait_until(|| handle.connections() == 1));
    let elapsed = time_to_eof(&mut client, started);
    assert!(
        elapsed >= idle,
        "closed before the idle timeout: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(120),
        "closed late: {elapsed:?}"
    );
    assert!(wait_until(|| handle.connections() == 0), "slot released");
    assert_eq!(handle.in_flight(), 0);
    drop(handle);
}

// traceability: untraced - R7 IPC robustness (#253): no F-018 requirement governs read timeouts yet; half-sent header closes on the frame timeout, not the idle one
#[test]
fn ipc_half_frame_is_closed_after_frame_timeout() {
    let scratch = Scratch::new("halfframe");
    let idle = Duration::from_secs(30);
    let frame = Duration::from_millis(50);
    let (handle, _inbox) = start_timed(&scratch, Limits::default(), idle, frame);
    let mut client = connect(&scratch.socket());
    assert!(wait_until(|| handle.connections() == 1));
    let sent = Instant::now();
    client.write_all(&[0, 0]).expect("two header bytes");
    let elapsed = time_to_eof(&mut client, sent);
    assert!(
        elapsed >= frame,
        "closed before the frame timeout: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(30),
        "partial frame did not close within 30 s: {elapsed:?}"
    );
    assert!(
        wait_until(|| handle.connections() == 0),
        "active count drops"
    );
    drop(handle);
}

// traceability: untraced - R7 IPC robustness (#253): no F-018 requirement governs read timeouts yet; the frame timeout bounds a whole frame, so a trickle cannot hold a slot
#[test]
fn ipc_trickled_frame_is_closed_at_the_frame_deadline() {
    let scratch = Scratch::new("trickle");
    let idle = Duration::from_secs(30);
    let frame = Duration::from_millis(100);
    let (handle, _inbox) = start_timed(&scratch, Limits::default(), idle, frame);
    let mut client = connect(&scratch.socket());
    assert!(wait_until(|| handle.connections() == 1));
    let first = Instant::now();
    client
        .write_all(&[0, 0, 0, 64])
        .expect("header of a 64-byte frame");
    // One body byte every 30 ms: each gap is inside the frame timeout, the frame is not.
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(30));
        if client.write_all(b" ").is_err() {
            break;
        }
    }
    let elapsed = time_to_eof(&mut client, first);
    assert!(
        elapsed >= frame,
        "closed before the frame deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(30),
        "a trickle kept the frame open past its deadline: {elapsed:?}"
    );
    assert!(wait_until(|| handle.connections() == 0));
    drop(handle);
}

// traceability: untraced - R7 IPC robustness (#253): no F-018 requirement governs read timeouts yet; a full table recovers once idle clients time out
#[test]
fn ipc_full_connection_table_recovers_after_idle_timeout() {
    let scratch = Scratch::new("recover");
    let mut limits = Limits::default();
    limits.max_connections = 2;
    let (handle, inbox) = start_timed(
        &scratch,
        limits,
        Duration::from_secs(30),
        Duration::from_millis(100),
    );
    let (_seen, _ui) = reducer_thread(inbox);
    let mut first = connect(&scratch.socket());
    let _second = connect(&scratch.socket());
    assert!(wait_until(|| handle.connections() == 2));
    let mut refused = UnixStream::connect(scratch.socket()).expect("over-limit connect");
    let refusal = read_overlimit_refusal(&mut refused).expect("bounded refusal");
    assert!(refusal.contains("connection limit 2"), "{refusal}");
    // Keep the full-table observation open for the shared completion ceiling;
    // then observe actual idle EOF instead of racing the old 200 ms fixture.
    first
        .set_read_timeout(Some(Duration::from_secs(120)))
        .expect("load-safe idle EOF ceiling");
    time_to_eof(&mut first, Instant::now());
    assert!(
        wait_until(|| handle.connections() == 0),
        "idle slots released"
    );
    let reply = exchange(&scratch.socket(), INFO);
    assert_eq!(reply, INFO_REPLY);
    drop(handle);
}

/// One `editor.info` request and its reply, with I/O errors returned, not unwrapped.
fn info_round_trip(stream: &mut UnixStream) -> io::Result<String> {
    let len = u32::try_from(INFO.len()).expect("small payload");
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(INFO)?;
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header)?;
    let mut body = vec![0_u8; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut body)?;
    String::from_utf8(body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

const ACTIVE_CLIENT_FRAME_TIMEOUT: Duration = Duration::from_millis(40);
const ACTIVE_CLIENT_MIN_IDLE_HEADROOM: Duration = Duration::from_millis(340);
const ACTIVE_CLIENT_MAX_SLACK: Duration = Duration::from_millis(600);
const ACTIVE_CLIENT_MIN_ROUNDS: usize = 6;

/// Measures current host scheduling wakeup slack across short sleep probes,
/// combined with any deterministic `injected_stall`, capped at
/// [`ACTIVE_CLIENT_MAX_SLACK`].
fn measure_scheduler_slack(injected_stall: Duration) -> Duration {
    let probe = Duration::from_millis(10);
    let mut max_overshoot = injected_stall;
    for _ in 0..3 {
        let started = Instant::now();
        thread::sleep(probe);
        let overshoot = started.elapsed().saturating_sub(probe);
        if overshoot > max_overshoot {
            max_overshoot = overshoot;
        }
    }
    max_overshoot.min(ACTIVE_CLIENT_MAX_SLACK)
}

/// Derives `(gap, idle)` from `frame` and calibrated scheduler headroom so that
/// `frame < gap < idle` holds with load-independent headroom above `gap`.
fn active_client_window(
    frame: Duration,
    min_headroom: Duration,
    injected_stall: Duration,
) -> (Duration, Duration) {
    let gap = frame + (frame / 2).max(Duration::from_millis(10));
    let slack = measure_scheduler_slack(injected_stall);
    let headroom = min_headroom.saturating_add(slack.saturating_mul(2));
    let idle = gap.saturating_add(headroom);
    (gap, idle)
}

fn run_active_client_inside_timeouts(
    tag: &str,
    frame: Duration,
    min_headroom: Duration,
    injected_stall: Duration,
) {
    let scratch = Scratch::new(tag);
    let (gap, idle) = active_client_window(frame, min_headroom, injected_stall);
    assert!(
        gap > frame && idle > gap,
        "invalid active-client window: frame={frame:?} gap={gap:?} idle={idle:?}"
    );
    let (handle, inbox) = start_timed(&scratch, Limits::default(), idle, frame);
    let (seen, _ui) = reducer_thread(inbox);
    let mut client = connect(&scratch.socket());
    let started = Instant::now();
    let mut rounds = 0_usize;
    // Each gap is longer than the frame timeout and shorter than the idle one
    // by the calibrated headroom; together the rounds outlast the idle timeout
    // twice over.
    loop {
        let reply = info_round_trip(&mut client);
        assert!(
            matches!(reply, Ok(ref body) if body == INFO_REPLY),
            "round {rounds} (gap={gap:?}, idle={idle:?}, elapsed={:?}): an active client was closed or misanswered: {reply:?}",
            started.elapsed()
        );
        rounds += 1;
        if rounds >= ACTIVE_CLIENT_MIN_ROUNDS && started.elapsed() > idle * 2 {
            break;
        }
        let pause = if rounds == 1 {
            gap + injected_stall
        } else {
            gap
        };
        thread::sleep(pause);
    }
    assert!(started.elapsed() > idle * 2);
    assert!(rounds >= ACTIVE_CLIENT_MIN_ROUNDS);
    assert_eq!(seen.load(Ordering::SeqCst), rounds);
    assert_eq!(handle.connections(), 1);
    drop(handle);
}

// traceability: untraced - R7 IPC robustness (#253): no F-018 requirement governs read timeouts yet; the idle timer restarts per request, so a slow live client stays open
#[test]
fn ipc_active_client_inside_timeouts_is_not_closed() {
    run_active_client_inside_timeouts(
        "active",
        ACTIVE_CLIENT_FRAME_TIMEOUT,
        ACTIVE_CLIENT_MIN_IDLE_HEADROOM,
        Duration::ZERO,
    );
}

// traceability: untraced - FLAKE-IPCSOCK1 (#253): active client inside timeouts survives CPU load and round-0 scheduler stall
#[test]
fn flake_ipcsock1_active_client_survives_load_and_round0_stall() {
    struct BurnerGuard {
        stop: Arc<std::sync::atomic::AtomicBool>,
        handles: Vec<thread::JoinHandle<()>>,
    }
    impl Drop for BurnerGuard {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            for h in self.handles.drain(..) {
                let _ = h.join();
            }
        }
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handles = (0..4)
        .map(|_| {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut x = 1_u64;
                while !stop.load(Ordering::Relaxed) {
                    x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    std::hint::black_box(x);
                }
            })
        })
        .collect();
    let _burners = BurnerGuard { stop, handles };
    run_active_client_inside_timeouts(
        "active-stall",
        ACTIVE_CLIENT_FRAME_TIMEOUT,
        Duration::from_millis(150),
        Duration::from_millis(220),
    );
}

// traceability: untraced - R7 IPC robustness (#253): no F-018 requirement governs read timeouts yet; a frame formed without a reply still restarts the frame deadline
#[test]
fn ipc_partial_after_an_unanswered_notification_gets_a_full_frame_timeout() {
    let scratch = Scratch::new("notify");
    // Load-proof margins: the 60 ms pause is a small fraction of the frame deadline, so a scheduling
    // delay of hundreds of ms cannot expire the first frame before the second write (EPIPE flake).
    let frame = Duration::from_millis(400);
    let idle = Duration::from_secs(2);
    let (handle, _inbox) = start_timed(&scratch, Limits::default(), idle, frame);
    let mut client = connect(&scratch.socket());
    assert!(wait_until(|| handle.connections() == 1));
    let notification = br#"{"jsonrpc":"2.0","method":"editor.info","params":{}}"#;
    let len = u32::try_from(notification.len()).expect("small payload");
    client.write_all(&len.to_be_bytes()).expect("header");
    thread::sleep(Duration::from_millis(60));
    // The notification's body (no reply) and two bytes of the next header, in one write.
    let mut rest = notification.to_vec();
    rest.extend_from_slice(&[0, 0]);
    let second = Instant::now();
    client.write_all(&rest).expect("body and a partial header");
    let elapsed = time_to_eof(&mut client, second);
    assert!(
        elapsed >= frame,
        "the new partial frame inherited the notification's deadline: {elapsed:?}"
    );
    assert!(wait_until(|| handle.connections() == 0));
    drop(handle);
}
