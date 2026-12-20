//! Focused acceptance and boundary tests for post-v1 read-only stdio LSP client
//! support (`R935-LSP-01`..`R935-LSP-06`, issue #661).

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use editxr_core::{ConfigSourceLayer, WorkspaceTrust};
use editxr_document::BufferRevision;
use editxr_ipc::json::JsonValue;

use super::lsp_client::{
    encode_lsp_frame, read_lsp_frame, sanitize_lsp_text, utf16_col_to_utf8_byte,
    utf8_byte_to_utf16_col, validate_server_spec, LspClient, LspFrameError, CHANNEL_CAPACITY,
    LSP_SHUTDOWN_TIMEOUT, MAX_LSP_DIAGNOSTICS, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES,
    MAX_LSP_FRAME_BYTES, MAX_LSP_HEADER_BYTES, MAX_LSP_HOVER_BYTES, MAX_LSP_HOVER_LINES,
};
use super::tests::{create_test_app, settle_saves};
use super::*;
use crate::cli::OpenOptions;
use crate::config_loader::{
    load_config_layers, load_open_configuration, ConfigEnv, LspServerSpec, MAX_LSP_ARGS,
    MAX_LSP_ARG_BYTES,
};
use crate::testutil::ScratchDir;

fn step(app: &mut EditorApp, key: Option<&str>) {
    let mut screen = Screen::default();
    let mut paint = |_: &Frame| Ok(());
    let mut once = Some(key.map(|k| InputEvent::Key(k.to_owned())));
    let mut next = |_: Duration| Ok(once.take().flatten());
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next).expect("one loop pass");
}

fn frame_contains_escape_or_control(frame: &Frame) -> bool {
    for row in 0..frame.height() {
        for col in 0..frame.width() {
            if let Some(cell) = frame.cell(CellPosition { row, col }) {
                if cell.glyph.chars().any(char::is_control) {
                    return true;
                }
            }
        }
    }
    false
}

fn frame_text(frame: &Frame) -> String {
    let mut out = String::new();
    for row in 0..frame.height() {
        for col in 0..frame.width() {
            if let Some(cell) = frame.cell(CellPosition { row, col }) {
                if cell.width > 0 {
                    out.push_str(&cell.glyph);
                }
            }
        }
        out.push('\n');
    }
    out
}

const FIXTURE_POLL_INTERVAL: Duration = Duration::from_millis(2);
const DEFAULT_FIXTURE_STARTUP_BUDGET: Duration = Duration::from_secs(5);

fn ensure_python_stdio_fixture_warmed() {
    static WARMED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    WARMED.get_or_init(|| {
        let python = Path::new("/usr/bin/python3");
        if !python.exists() {
            return;
        }
        let Ok(mut child) = std::process::Command::new(python)
            .args(["-c", "import json, os, pathlib, sys, time"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return;
        };
        let deadline = Instant::now() + DEFAULT_FIXTURE_STARTUP_BUDGET;
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(FIXTURE_POLL_INTERVAL),
            }
        }
    });
}

fn fixture_startup_delay() -> Duration {
    std::env::var("EDITXR_LSP_TEST_STARTUP_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(Duration::ZERO, Duration::from_millis)
}

fn fixture_startup_budget() -> Duration {
    std::env::var("EDITXR_LSP_TEST_STARTUP_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(DEFAULT_FIXTURE_STARTUP_BUDGET, Duration::from_millis)
}

fn fixture_protocol_budget(default_secs: u64) -> Duration {
    std::env::var("EDITXR_LSP_TEST_PROTOCOL_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or_else(|| Duration::from_secs(default_secs), Duration::from_millis)
}

fn pid_file_for_ready(ready: &Path) -> PathBuf {
    ready.with_extension("ready.pid")
}

#[derive(Debug, Clone)]
struct FixtureLaunchRecord {
    token: String,
    claimed_pid: Option<i32>,
    disarmed: bool,
}

fn fixture_launch_registry(
) -> &'static std::sync::Mutex<std::collections::BTreeMap<PathBuf, FixtureLaunchRecord>> {
    static REGISTRY: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<PathBuf, FixtureLaunchRecord>>,
    > = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

fn issue_fixture_launch_token(ready: &Path) -> String {
    static NEXT_LAUNCH_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = NEXT_LAUNCH_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let token = format!("editxr-lsp-launch-{}-{seq}", std::process::id());
    if let Ok(mut reg) = fixture_launch_registry().lock() {
        reg.insert(
            ready.to_path_buf(),
            FixtureLaunchRecord {
                token: token.clone(),
                claimed_pid: None,
                disarmed: false,
            },
        );
    }
    token
}

fn parse_bound_fixture_pid_file(candidate: &Path, ready: &Path) -> Option<i32> {
    let raw = std::fs::read_to_string(candidate).ok()?;
    let mut parts = raw.split_whitespace();
    let pid = parts.next()?.parse::<i32>().ok().filter(|&p| p > 1)?;
    let file_token = parts.next()?;
    let mut reg = fixture_launch_registry().lock().ok()?;
    let record = reg.get_mut(ready)?;
    if record.token != file_token {
        return None;
    }
    if let Some(claimed) = record.claimed_pid {
        if claimed != pid {
            return None;
        }
    } else {
        record.claimed_pid = Some(pid);
    }
    Some(pid)
}

fn read_ready_bound_fixture_pid(ready: &Path) -> Option<i32> {
    parse_bound_fixture_pid_file(ready, ready)
}

fn read_owned_fixture_pid(ready: &Path) -> Option<i32> {
    for candidate in [pid_file_for_ready(ready), ready.to_path_buf()] {
        if let Some(pid) = parse_bound_fixture_pid_file(&candidate, ready) {
            return Some(pid);
        }
    }
    None
}

fn fixture_launch_is_disarmed(ready: &Path) -> bool {
    fixture_launch_registry()
        .lock()
        .ok()
        .and_then(|reg| reg.get(ready).map(|r| r.disarmed))
        .unwrap_or(true)
}

fn disarm_owned_fixture_pid(ready: &Path) {
    if let Ok(mut reg) = fixture_launch_registry().lock() {
        if let Some(record) = reg.get_mut(ready) {
            record.disarmed = true;
        }
    }
}

#[cfg(unix)]
fn owned_pid_is_alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

#[cfg(not(unix))]
fn owned_pid_is_alive(_pid: i32) -> bool {
    false
}

fn owned_fixture_pid_alive(ready: &Path) -> bool {
    read_owned_fixture_pid(ready).is_some_and(owned_pid_is_alive)
}

#[cfg(unix)]
struct FixtureBarrierListener {
    listener: std::os::unix::net::UnixListener,
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for FixtureBarrierListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn write_barrier_held_early_exit_fixture(
    dir: &ScratchDir,
    ready: &Path,
) -> (PathBuf, FixtureBarrierListener) {
    use std::os::unix::net::UnixListener;

    let script = dir.path().join("barrier_held_early_exit.py");
    let pid_path = pid_file_for_ready(ready);
    let launch_token = issue_fixture_launch_token(ready);
    let barrier = crate::test_tmp::temp_dir().join(format!(
        "pfz-{}-{}.sock",
        std::process::id(),
        launch_token.rsplit('-').next().unwrap_or("launch")
    ));
    let pid_lit = pid_path.to_string_lossy();
    let barrier_lit = barrier.to_string_lossy();
    std::fs::write(
        &script,
        format!(
            r"import os, pathlib, socket, sys
pid_file = pathlib.Path({pid_lit:?})
tmp_file = pid_file.with_suffix('.tmp')
tmp_file.write_text(f'{{os.getpid()}} {launch_token}\n')
tmp_file.replace(pid_file)
control = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
control.connect({barrier_lit:?})
control.sendall(f'{{os.getpid()}} {launch_token}\n'.encode())
control.recv(1)
sys.exit(2)
"
        ),
    )
    .unwrap();
    let listener = UnixListener::bind(&barrier).unwrap();
    listener.set_nonblocking(true).unwrap();
    (
        script,
        FixtureBarrierListener {
            listener,
            path: barrier,
        },
    )
}

#[cfg(unix)]
fn bind_fixture_client_child(ready: &Path, client: &LspClient) -> Result<i32, String> {
    let pid = client
        .fixture_owned_child_id()
        .and_then(|pid| i32::try_from(pid).ok())
        .ok_or_else(|| "phase=fixture-launch, no actual owned Child".to_owned())?;
    let mut registry = fixture_launch_registry()
        .lock()
        .map_err(|_| "phase=fixture-launch, launch registry unavailable".to_owned())?;
    let record = registry
        .get_mut(ready)
        .ok_or_else(|| "phase=fixture-launch, launch was not registered".to_owned())?;
    if record.disarmed || record.claimed_pid.is_some_and(|bound| bound != pid) {
        return Err("phase=fixture-launch, actual Child does not match registered launch".into());
    }
    record.claimed_pid = Some(pid);
    Ok(pid)
}

#[cfg(unix)]
fn accept_barrier_held_fixture_launch(
    ready: &Path,
    listener: &FixtureBarrierListener,
    client: &LspClient,
) -> Result<std::os::unix::net::UnixStream, String> {
    use std::io::Read;

    let pid = bind_fixture_client_child(ready, client)?;
    // Setup has its own load-safe budget; no protocol session clock is started or reset.
    let deadline = Instant::now() + fixture_protocol_budget(30);
    let mut stream = loop {
        if Instant::now() >= deadline {
            return Err("phase=fixture-launch, deadline waiting for owned child barrier".into());
        }
        match listener.listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(FIXTURE_POLL_INTERVAL);
            }
            Err(error) => return Err(format!("phase=fixture-launch, accept failed: {error}")),
        }
    };
    stream
        .set_nonblocking(true)
        .map_err(|error| format!("phase=fixture-launch, nonblocking setup failed: {error}"))?;
    let mut identity = Vec::new();
    loop {
        if Instant::now() >= deadline {
            return Err("phase=fixture-launch, deadline waiting for child identity".into());
        }
        let mut bytes = [0_u8; 128];
        match stream.read(&mut bytes) {
            Ok(0) => return Err("phase=fixture-launch, child closed identity barrier".into()),
            Ok(n) => {
                identity.extend_from_slice(&bytes[..n]);
                if identity.len() > 256 {
                    return Err("phase=fixture-launch, child identity exceeds fixture bound".into());
                }
                if identity.contains(&b'\n') {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(FIXTURE_POLL_INTERVAL);
            }
            Err(error) => {
                return Err(format!(
                    "phase=fixture-launch, identity read failed: {error}"
                ))
            }
        }
    }
    let identity = std::str::from_utf8(&identity)
        .map_err(|_| "phase=fixture-launch, malformed child identity".to_owned())?;
    let token = fixture_launch_registry()
        .lock()
        .ok()
        .and_then(|registry| registry.get(ready).map(|record| record.token.clone()))
        .ok_or_else(|| "phase=fixture-launch, missing registered launch".to_owned())?;
    if identity.trim() != format!("{pid} {token}") || read_owned_fixture_pid(ready) != Some(pid) {
        return Err(
            "phase=fixture-launch, barrier identity does not match actual owned launch".into(),
        );
    }
    stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_write_timeout(Some(fixture_protocol_budget(30))))
        .map_err(|error| format!("phase=fixture-launch, release setup failed: {error}"))?;
    Ok(stream)
}

#[cfg(unix)]
#[derive(Debug)]
struct ObservedFixtureExit {
    pid: i32,
}

#[cfg(unix)]
fn observe_owned_fixture_exit_without_reaping(
    ready: &Path,
    client: &LspClient,
    timeout: Duration,
) -> Result<ObservedFixtureExit, String> {
    use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};

    let pid = bind_fixture_client_child(ready, client)?;
    if read_owned_fixture_pid(ready) != Some(pid) {
        return Err("phase=child-exit, missing launch-bound actual Child identity".into());
    }
    let pid = Pid::from_raw(pid)
        .ok_or_else(|| "phase=child-exit, invalid launch-bound child identity".to_owned())?;
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Err("phase=child-exit, deadline waiting for owned child exit".into());
        }
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(status)) if status.exited() || status.killed() || status.dumped() => {
                return Ok(ObservedFixtureExit {
                    pid: pid.as_raw_pid(),
                })
            }
            Ok(Some(_)) => {
                return Err("phase=child-exit, child changed to a nonterminal state".into())
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(FIXTURE_POLL_INTERVAL),
            Ok(None) => {
                return Err("phase=child-exit, deadline waiting for owned child exit".into())
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("phase=child-exit, waitid failed: {error}")),
        }
    }
}

#[cfg(unix)]
fn wait_for_observed_owned_fixture_exit(
    ready: &Path,
    observed: Option<ObservedFixtureExit>,
    client: &mut LspClient,
    timeout: Duration,
) -> Result<String, String> {
    let Some(observed) = observed else {
        return Err("phase=child-exit, missing non-reaping exit observation".into());
    };
    if bind_fixture_client_child(ready, client)? != observed.pid
        || read_owned_fixture_pid(ready) != Some(observed.pid)
    {
        return Err("phase=child-exit, observed child identity no longer matches launch".into());
    }
    let outcome = wait_for_controlled_stdio_server_result(ready, Some(client), timeout);
    if !client.has_child_process() {
        disarm_owned_fixture_pid(ready);
    }
    outcome
        .err()
        .ok_or_else(|| "phase=child-exit, observed exited child unexpectedly became ready".into())
}

fn stop_and_reap_owned_fixture_pid(ready: &Path) {
    if fixture_launch_is_disarmed(ready) {
        return;
    }
    let Some(pid) = read_owned_fixture_pid(ready) else {
        return;
    };
    #[cfg(unix)]
    if owned_pid_is_alive(pid) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
        let deadline = Instant::now() + LSP_SHUTDOWN_TIMEOUT * 2;
        while owned_pid_is_alive(pid) && Instant::now() < deadline {
            if let Some(rpid) = rustix::process::Pid::from_raw(pid) {
                let _ = rustix::process::waitpid(Some(rpid), rustix::process::WaitOptions::NOHANG);
            }
            if !owned_pid_is_alive(pid) {
                break;
            }
            std::thread::sleep(FIXTURE_POLL_INTERVAL);
        }
    }
    disarm_owned_fixture_pid(ready);
}

struct OwnedFixtureChildGuard {
    ready_path: PathBuf,
}

impl OwnedFixtureChildGuard {
    fn new(ready_path: PathBuf) -> Self {
        Self { ready_path }
    }
}

impl Drop for OwnedFixtureChildGuard {
    fn drop(&mut self) {
        stop_and_reap_owned_fixture_pid(&self.ready_path);
    }
}

fn reap_owned_fixture_client_and_pid(
    client: &mut LspClient,
    path: &Path,
    revision: BufferRevision,
    ready: &Path,
) -> bool {
    if !poll_until_child_reaped(client, path, revision) {
        *client = LspClient::new();
    }
    if owned_fixture_pid_alive(ready) {
        stop_and_reap_owned_fixture_pid(ready);
    } else {
        disarm_owned_fixture_pid(ready);
    }
    !client.has_child_process() && !owned_fixture_pid_alive(ready)
}

fn write_fake_stdio_server_script(dir: &ScratchDir) -> (PathBuf, PathBuf) {
    let script = dir.path().join("fake_lsp_server.py");
    let ready = dir.path().join("fake_lsp_server.ready");
    let pid_path = pid_file_for_ready(&ready);
    let launch_token = issue_fixture_launch_token(&ready);
    let startup_secs = fixture_startup_delay().as_secs_f64();
    let ready_lit = ready.to_string_lossy();
    let pid_lit = pid_path.to_string_lossy();
    let body = format!(
        r#"import json, os, pathlib, sys, time

pid_text = f"{{os.getpid()}} {launch_token}\n"
pid_file = pathlib.Path({pid_lit:?})
pid_tmp = pid_file.with_suffix(".tmp")
pid_tmp.write_text(pid_text)
pid_tmp.replace(pid_file)

if {startup_secs:.6} > 0:
    time.sleep({startup_secs:.6})

ready_file = pathlib.Path({ready_lit:?})
ready_tmp = ready_file.with_suffix(".tmp")
ready_tmp.write_text(pid_text)
ready_tmp.replace(ready_file)

def read_msg():
    headers = {{}}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('ascii', 'replace').strip()
        if not s:
            break
        if ':' in s:
            k, v = s.split(':', 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get('content-length', '0'))
    if n <= 0:
        return None
    body = sys.stdin.buffer.read(n)
    return json.loads(body.decode('utf-8', 'replace'))

def send_msg(obj):
    raw = json.dumps(obj).encode('utf-8')
    hdr = f"Content-Length: {{len(raw)}}\r\n\r\n".encode('ascii')
    sys.stdout.buffer.write(hdr + raw)
    sys.stdout.buffer.flush()

last_uri = ""
last_version = 1
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method", "")
    if method == "initialize":
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": {{"capabilities": {{"hoverProvider": True}}}}}})
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        td = msg.get("params", {{}}).get("textDocument", {{}})
        last_uri = td.get("uri", last_uri)
        last_version = td.get("version", last_version)
        send_msg({{
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {{
                "uri": last_uri,
                "version": last_version,
                "diagnostics": [{{
                    "range": {{"start": {{"line": 0, "character": 0}}, "end": {{"line": 0, "character": 4}}}},
                    "severity": 2,
                    "message": f"rev-{{last_version}} warning \u001b[31mstripped\u001b[0m"
                }}]
            }}
        }})
    elif method == "textDocument/hover":
        pos = msg.get("params", {{}}).get("position", {{}})
        line = pos.get("line", 0)
        ch = pos.get("character", 0)
        send_msg({{
            "jsonrpc": "2.0",
            "id": msg.get("id"),
            "result": {{
                "contents": {{
                    "kind": "markdown",
                    "value": f"Hover rev {{last_version}} at {{line}}:{{ch}}\n\u001b]52;c;evil\u0007Read-only card"
                }}
            }}
        }})
    elif method == "shutdown":
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": None}})
    elif method == "exit":
        break
"#
    );
    std::fs::write(&script, body).expect("write fake lsp script");
    (script, ready)
}

fn write_controlled_stdio_server_script(dir: &ScratchDir) -> (PathBuf, PathBuf) {
    write_controlled_stdio_server_script_with_delay(dir, fixture_startup_delay())
}

fn write_controlled_stdio_server_script_with_delay(
    dir: &ScratchDir,
    startup_delay: Duration,
) -> (PathBuf, PathBuf) {
    let script = dir.path().join("controlled_lsp_server.py");
    let ready = dir.path().join("controlled_lsp_server.ready");
    let pid_path = pid_file_for_ready(&ready);
    let launch_token = issue_fixture_launch_token(&ready);
    let pid_lit = pid_path.to_string_lossy();
    let startup_secs = startup_delay.as_secs_f64();
    let body = format!(
        r#"import os, pathlib, sys, time

pid_text = f"{{os.getpid()}} {launch_token}\n"
pid_file = pathlib.Path({pid_lit:?})
pid_tmp = pid_file.with_suffix(".tmp")
pid_tmp.write_text(pid_text)
pid_tmp.replace(pid_file)

if {startup_secs:.6} > 0:
    time.sleep({startup_secs:.6})
ready_file = pathlib.Path(sys.argv[1])
ready_tmp = ready_file.with_suffix(".tmp")
ready_tmp.write_text(pid_text)
ready_tmp.replace(ready_file)
while sys.stdin.buffer.read(1):
    pass
"#
    );
    std::fs::write(&script, body).expect("write controlled LSP server script");
    (script, ready)
}

fn client_ready_handshake_verified(
    ready: &Path,
    started: Instant,
    client: &mut Option<&mut LspClient>,
) -> Result<bool, String> {
    let Some(pid) = read_ready_bound_fixture_pid(ready) else {
        return Ok(false);
    };
    if let Some(c) = client.as_deref_mut() {
        if started.elapsed() >= Duration::from_secs(2)
            || !c.has_child_process()
            || !c.accepts_document_sync()
            || !owned_pid_is_alive(pid)
        {
            let _ = c.poll(None, BufferRevision::from_u64(0), |_| None);
            if !c.has_child_process() || !c.accepts_document_sync() || !owned_pid_is_alive(pid) {
                let status = c.last_status().map(str::to_owned);
                let _ = poll_until_child_reaped(c, Path::new(""), BufferRevision::from_u64(0));
                return Err(format!(
                    "controlled LSP child did not complete its ready handshake (phase=startup-ready, child exited early, status={status:?})"
                ));
            }
        }
    } else if !owned_pid_is_alive(pid) {
        return Err(format!(
            "controlled LSP child did not complete its ready handshake (phase=startup-ready, child exited early, pid={pid})"
        ));
    }
    Ok(true)
}

fn wait_for_controlled_stdio_server_result(
    ready: &Path,
    mut client: Option<&mut LspClient>,
    timeout: Duration,
) -> Result<(), String> {
    let started = Instant::now();
    let ready_deadline = started + timeout;
    loop {
        if client_ready_handshake_verified(ready, started, &mut client)? {
            return Ok(());
        }
        if let Some(c) = client.as_deref_mut() {
            let _ = c.poll(None, BufferRevision::from_u64(0), |_| None);
            if !c.has_child_process() || !c.accepts_document_sync() {
                let status = c.last_status().map(str::to_owned);
                let _ = poll_until_child_reaped(c, Path::new(""), BufferRevision::from_u64(0));
                if client_ready_handshake_verified(ready, started, &mut client)? {
                    return Ok(());
                }
                return Err(format!(
                    "controlled LSP child did not complete its ready handshake (phase=startup-ready, child exited early, status={status:?})"
                ));
            }
        }
        if Instant::now() >= ready_deadline {
            break;
        }
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    if client_ready_handshake_verified(ready, started, &mut client)? {
        return Ok(());
    }
    if let Some(c) = client {
        let _ = c.poll(None, BufferRevision::from_u64(0), |_| None);
        if !c.has_child_process() || !c.accepts_document_sync() {
            let status = c.last_status().map(str::to_owned);
            let _ = poll_until_child_reaped(c, Path::new(""), BufferRevision::from_u64(0));
            return Err(format!(
                "controlled LSP child did not complete its ready handshake (phase=startup-ready, child exited early, status={status:?})"
            ));
        }
        Err(format!(
            "controlled LSP child did not complete its ready handshake (phase=startup-ready, deadline={timeout:?}, has_child={}, status={:?})",
            c.has_child_process(),
            c.last_status()
        ))
    } else {
        Err(format!(
            "controlled LSP child did not complete its ready handshake (phase=startup-ready, deadline={timeout:?})"
        ))
    }
}

fn wait_for_controlled_stdio_server(ready: &Path, client: &mut LspClient) {
    if let Err(msg) =
        wait_for_controlled_stdio_server_result(ready, Some(client), fixture_startup_budget())
    {
        panic!("{msg}");
    }
}

fn start_controlled_stdio_server(
    app: &mut EditorApp,
    dir: &ScratchDir,
    path: &Path,
    revision: BufferRevision,
) {
    ensure_python_stdio_fixture_warmed();
    let (script, ready) = write_controlled_stdio_server_script(dir);
    let spec = LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/usr/bin/python3"),
        args: vec![
            script.to_string_lossy().into_owned(),
            ready.to_string_lossy().into_owned(),
        ],
        transport: "stdio".to_owned(),
    };
    app.lsp_client
        .start_server(
            &spec,
            ConfigSourceLayer::User,
            path,
            revision,
            "ablinear one\n",
        )
        .unwrap();
    wait_for_controlled_stdio_server(&ready, &mut app.lsp_client);
    let _ = app
        .lsp_client
        .poll(Some(path), revision, |_| Some("abline one".to_owned()));
    assert!(
        app.lsp_client.accepts_document_sync() && app.lsp_client.has_child_process(),
        "controlled stdio server must not synthesize InitializeResult after session failure or timeout: {:?}",
        app.lsp_client.last_status()
    );
    app.lsp_client.handle_incoming_json(
        r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#,
        Some(path),
        revision,
        |_| Some("abline one".to_owned()),
    );
}

fn write_controlled_initialize_stdio_server_script(
    dir: &ScratchDir,
    init_delay: Duration,
) -> (PathBuf, PathBuf) {
    write_controlled_initialize_stdio_server_script_with_delays(
        dir,
        fixture_startup_delay(),
        init_delay,
    )
}

fn write_controlled_initialize_stdio_server_script_with_delays(
    dir: &ScratchDir,
    startup_delay: Duration,
    init_delay: Duration,
) -> (PathBuf, PathBuf) {
    let script = dir.path().join("controlled_init_lsp_server.py");
    let ready = dir.path().join("controlled_init_lsp_server.ready");
    let pid_path = pid_file_for_ready(&ready);
    let release_path = init_release_file_for_ready(&ready);
    let _ = std::fs::remove_file(&release_path);
    let launch_token = issue_fixture_launch_token(&ready);
    let pid_lit = pid_path.to_string_lossy();
    let release_lit = release_path.to_string_lossy();
    let startup_secs = startup_delay.as_secs_f64();
    let delay_secs = init_delay.as_secs_f64();
    let body = format!(
        r#"import json, os, pathlib, sys, time

pid_text = f"{{os.getpid()}} {launch_token}\n"
pid_file = pathlib.Path({pid_lit:?})
pid_tmp = pid_file.with_suffix(".tmp")
pid_tmp.write_text(pid_text)
pid_tmp.replace(pid_file)

if {startup_secs:.6} > 0:
    time.sleep({startup_secs:.6})

def read_msg():
    headers = {{}}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('ascii', 'replace').strip()
        if not s:
            break
        if ':' in s:
            k, v = s.split(':', 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get('content-length', '0'))
    if n <= 0:
        return None
    body = sys.stdin.buffer.read(n)
    return json.loads(body.decode('utf-8', 'replace'))

def send_msg(obj):
    raw = json.dumps(obj).encode('utf-8')
    hdr = f"Content-Length: {{len(raw)}}\r\n\r\n".encode('ascii')
    sys.stdout.buffer.write(hdr + raw)
    sys.stdout.buffer.flush()

ready_file = pathlib.Path(sys.argv[1])
ready_tmp = ready_file.with_suffix(".tmp")
ready_tmp.write_text(pid_text)
ready_tmp.replace(ready_file)
msg = read_msg()
if msg is not None and msg.get("method") == "initialize":
    release_file = pathlib.Path({release_lit:?})
    release_deadline = time.monotonic() + 10.0
    while not release_file.exists() and time.monotonic() < release_deadline:
        time.sleep(0.002)
    if not release_file.exists():
        raise SystemExit(0)
    if {delay_secs:.6} > 0:
        time.sleep({delay_secs:.6})
    send_msg({{"jsonrpc": "2.0", "id": msg.get("id", 1), "result": {{"capabilities": {{"hoverProvider": True}}}}}})
while sys.stdin.buffer.read(1):
    pass
"#
    );
    std::fs::write(&script, body).expect("write controlled initialize LSP server script");
    (script, ready)
}

fn client_is_initialized(app: &EditorApp) -> bool {
    app.lsp_client.accepts_document_sync()
        && app
            .lsp_client
            .sent_messages()
            .iter()
            .any(|msg| msg.contains(r#""method":"initialized""#))
        && app
            .lsp_client
            .sent_messages()
            .iter()
            .any(|msg| msg.contains(r#""method":"textDocument/didOpen""#))
}

fn client_is_initialized_at(app: &EditorApp, revision: BufferRevision) -> bool {
    client_is_initialized(app) && app.lsp_client.last_synced_revision == Some(revision)
}

fn wait_for_lsp_client_initialized_result(
    app: &mut EditorApp,
    path: &Path,
    revision: BufferRevision,
    line: &str,
    timeout: Duration,
) -> Result<(), String> {
    if let Some(dir_path) = path.parent() {
        let candidate_ready = dir_path.join("controlled_init_lsp_server.ready");
        if candidate_ready.exists() {
            release_controlled_initialize(&candidate_ready);
        }
    }
    let deadline = Instant::now() + timeout;
    while !client_is_initialized_at(app, revision) && Instant::now() < deadline {
        app.lsp_client
            .poll(Some(path), revision, |_| Some(line.to_owned()));
        if !app.lsp_client.accepts_document_sync() || !app.lsp_client.has_child_process() {
            break;
        }
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    if client_is_initialized_at(app, revision) {
        Ok(())
    } else {
        Err(format!(
            "LSP client did not reach initialized state before deadline (phase=protocol-initialize, revision={}, has_child={}, synced_rev={:?}, status={:?})",
            revision.get(),
            app.lsp_client.has_child_process(),
            app.lsp_client.last_synced_revision,
            app.lsp_client.last_status()
        ))
    }
}

fn wait_for_lsp_client_initialized(
    app: &mut EditorApp,
    path: &Path,
    revision: BufferRevision,
    line: &str,
) {
    if let Err(msg) = wait_for_lsp_client_initialized_result(
        app,
        path,
        revision,
        line,
        fixture_protocol_budget(2),
    ) {
        panic!("{msg}");
    }
}

fn wait_for_lsp_app_initialized(app: &mut EditorApp, revision: BufferRevision) {
    let deadline = Instant::now() + fixture_protocol_budget(2);
    while !client_is_initialized_at(app, revision) && Instant::now() < deadline {
        app.poll_lsp();
        if !app.lsp_client.accepts_document_sync() || !app.lsp_client.has_child_process() {
            break;
        }
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    assert!(
        client_is_initialized_at(app, revision),
        "LSP app did not reach initialized state at revision {} before deadline (has_child={}, synced_rev={:?}, status={:?})",
        revision.get(),
        app.lsp_client.has_child_process(),
        app.lsp_client.last_synced_revision,
        app.lsp_client.last_status()
    );
}

// traceability: untraced - post-v1 R935-LSP-01 roadmap slice (#661): direct-argv stdio launch validation and arg bounds
// mutant: validate_server_spec: return Ok(()) without checking relative path, shell wrapper, transport, plugin, or arg bounds
#[test]
#[allow(clippy::range_plus_one)]
fn lsp_01_direct_argv_launch_validation_boundary_and_refusals() {
    let valid = LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/usr/bin/python3"),
        args: (0..MAX_LSP_ARGS - 1)
            .map(|i| format!("--arg-{i}"))
            .collect(),
        transport: "stdio".to_owned(),
    };
    assert!(validate_server_spec(&valid, ConfigSourceLayer::User).is_ok());

    let exact_args = LspServerSpec {
        args: (0..MAX_LSP_ARGS).map(|i| format!("--arg-{i}")).collect(),
        ..valid.clone()
    };
    assert!(validate_server_spec(&exact_args, ConfigSourceLayer::User).is_ok());

    let over_args = LspServerSpec {
        args: (0..MAX_LSP_ARGS + 1)
            .map(|i| format!("--arg-{i}"))
            .collect(),
        ..valid.clone()
    };
    assert!(validate_server_spec(&over_args, ConfigSourceLayer::User).is_err());

    let arg_len_minus_one = LspServerSpec {
        args: vec!["a".repeat(MAX_LSP_ARG_BYTES - 1)],
        ..valid.clone()
    };
    assert!(validate_server_spec(&arg_len_minus_one, ConfigSourceLayer::User).is_ok());

    let arg_len_exact = LspServerSpec {
        args: vec!["a".repeat(MAX_LSP_ARG_BYTES)],
        ..valid.clone()
    };
    assert!(validate_server_spec(&arg_len_exact, ConfigSourceLayer::User).is_ok());

    let arg_len_plus_one = LspServerSpec {
        args: vec!["a".repeat(MAX_LSP_ARG_BYTES + 1)],
        ..valid.clone()
    };
    assert!(validate_server_spec(&arg_len_plus_one, ConfigSourceLayer::User).is_err());

    // Relative executable paths and parent traversal must be refused.
    for bad_cmd in ["marksman", "./bin/lsp", "../lsp", "/usr/local/../bin/lsp"] {
        let spec = LspServerSpec {
            command: PathBuf::from(bad_cmd),
            ..valid.clone()
        };
        assert!(
            validate_server_spec(&spec, ConfigSourceLayer::User).is_err(),
            "relative or non-normalized path {bad_cmd:?} must be refused"
        );
    }

    // Shell wrappers and command interpolation must be refused.
    for (cmd, args) in [
        ("/bin/sh", vec!["-c", "marksman"]),
        ("/bin/bash", vec!["-lc", "marksman"]),
        ("/usr/bin/env", vec!["marksman"]),
        ("/usr/bin/python3", vec!["-c", "import os"]),
    ] {
        let spec = LspServerSpec {
            command: PathBuf::from(cmd),
            args: args.into_iter().map(str::to_owned).collect(),
            ..valid.clone()
        };
        assert!(
            validate_server_spec(&spec, ConfigSourceLayer::User).is_err(),
            "shell or interpolation launch {cmd:?} must be refused"
        );
    }

    // Network transports and in-process plugins must be refused.
    let net_transport = LspServerSpec {
        transport: "tcp".to_owned(),
        ..valid.clone()
    };
    assert!(validate_server_spec(&net_transport, ConfigSourceLayer::User).is_err());

    let net_arg = LspServerSpec {
        args: vec!["--socket=127.0.0.1:9000".to_owned()],
        ..valid.clone()
    };
    assert!(validate_server_spec(&net_arg, ConfigSourceLayer::User).is_err());

    let plugin_cmd = LspServerSpec {
        command: PathBuf::from("/opt/lsp/libplugin.dylib"),
        ..valid.clone()
    };
    assert!(validate_server_spec(&plugin_cmd, ConfigSourceLayer::User).is_err());

    // Workspace source layer must always be refused.
    assert!(validate_server_spec(&valid, ConfigSourceLayer::Workspace).is_err());
}

// traceability: untraced - post-v1 R935-LSP-01 roadmap slice (#661): workspace command overrides refused without child spawn
// mutant: load_config_layers: accept ConfigSourceLayer::Workspace [lsp] table instead of refusing workspace override
#[test]
fn lsp_01_workspace_config_override_and_relative_command_are_refused_without_spawning_child() {
    let dir = ScratchDir::new("lsp_ws_override");
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    let user_cfg = home.join(".config/editxr/config.toml");
    let ws_cfg = ws.join(".editxr/config.toml");
    std::fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
    std::fs::create_dir_all(ws_cfg.parent().unwrap()).unwrap();

    std::fs::write(
        &user_cfg,
        "theme = \"light\"\n[lsp.markdown]\ncommand = \"/usr/bin/python3\"\nargs = [\"-u\"]\n",
    )
    .unwrap();
    std::fs::write(
        &ws_cfg,
        "tab_width = 2\n[lsp.markdown]\ncommand = \"./workspace-evil-lsp\"\n",
    )
    .unwrap();

    let env = ConfigEnv {
        os: "linux".to_owned(),
        home: Some(home),
        xdg_config_home: None,
        appdata: None,
    };
    let doc_path = ws.join("notes.md");
    std::fs::write(&doc_path, "# Title\nbody\n").unwrap();
    let opts = OpenOptions {
        path: doc_path,
        readonly: false,
        line: None,
        workspace_root: Some(ws),
    };

    let open_cfg = load_open_configuration(&opts, WorkspaceTrust::Trusted, &env);
    assert!(
        !open_cfg.lsp_refusals.is_empty(),
        "workspace [lsp] override must produce a refusal"
    );
    assert!(
        open_cfg.lsp_servers.is_empty(),
        "workspace override attempt must prevent any LSP server from activating"
    );

    let (mut app, _app_dir) = create_test_app("# Title\nbody\n");
    app.configure_lsp(&open_cfg);
    assert!(!app.lsp_client.has_child_process());
    assert!(
        app.notification
            .as_deref()
            .is_some_and(|msg| msg.contains("LSP refused") && msg.contains("workspace")),
        "refusal reason must be recorded in editor status, got {:?}",
        app.notification
    );

    // Editing continues normally.
    step(&mut app, Some("x"));
    assert_eq!(
        String::from_utf8(app.document_bytes()).unwrap(),
        "# xTitle\nbody\n"
    );
}

// traceability: untraced - post-v1 R935-LSP-02 and R935-LSP-03 roadmap slice (#661): stdio child syncs revisions, diagnostics, and hover
// mutant: LspClient::handle_incoming_json: ignore version matching or fail to store revision-matched diagnostics and hover
#[test]
fn lsp_02_03_stdio_server_syncs_monotonic_revisions_and_publishes_revision_matched_diagnostics() {
    let (mut app, dir) = create_test_app("hello world\nsecond line\n");
    let (script, ready) = write_fake_stdio_server_script(&dir);
    let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
    let python = Path::new("/usr/bin/python3");
    if !python.exists() {
        return;
    }
    ensure_python_stdio_fixture_warmed();
    let home = dir.path().join("home");
    let user_cfg = home.join(".config/editxr/config.toml");
    std::fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
    std::fs::write(
        &user_cfg,
        format!(
            "[lsp.markdown]\ncommand = \"/usr/bin/python3\"\nargs = [\"-u\", \"{}\"]\n",
            script.display()
        ),
    )
    .unwrap();
    let env = ConfigEnv {
        os: "linux".to_owned(),
        home: Some(home),
        xdg_config_home: None,
        appdata: None,
    };
    let opts = OpenOptions {
        path: app.session.path().to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: dir.path().parent().map(Path::to_path_buf),
    };
    let open_cfg = load_open_configuration(&opts, WorkspaceTrust::Restricted, &env);
    assert!(
        open_cfg.lsp_refusals.is_empty(),
        "{:?}",
        open_cfg.lsp_refusals
    );
    assert_eq!(open_cfg.lsp_servers.len(), 1);

    app.configure_lsp(&open_cfg);
    assert!(app.lsp_client.has_child_process());

    // Edit document to advance revision to 1 and then 2.
    step(&mut app, Some("Y"));
    step(&mut app, Some("Z"));
    let rev2 = app.editor_state.document.revision();
    assert_eq!(rev2.get(), 2);
    let bytes_after_edit = app.document_bytes();
    let cursor_after_edit = (app.cursor_row, app.cursor_col);

    // Separate child startup readiness from protocol initialize/didOpen and revision-2 response wait.
    wait_for_controlled_stdio_server(&ready, &mut app.lsp_client);
    wait_for_lsp_app_initialized(&mut app, rev2);

    // Poll until the stdio child publishes revision-2 diagnostics.
    let deadline = Instant::now() + fixture_protocol_budget(3);
    while app.lsp_client.diagnostics(rev2).is_empty() && Instant::now() < deadline {
        app.poll_lsp();
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    let diags = app.lsp_client.diagnostics(rev2);
    assert_eq!(
        diags.len(),
        1,
        "expected revision 2 diagnostic from stdio server"
    );
    assert!(diags[0].message.contains("rev-2 warning"));
    assert!(
        !diags[0].message.contains('\x1b'),
        "ANSI escape sequences must be sanitized from diagnostic messages"
    );

    // Invoke hover at the cursor via Ctrl+K and wait for the revision-2 hover card.
    step(&mut app, Some("ctrl+k"));
    let deadline = Instant::now() + fixture_protocol_budget(3);
    while app.lsp_client.active_hover(rev2).is_none() && Instant::now() < deadline {
        app.poll_lsp();
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    let hover = app
        .lsp_client
        .active_hover(rev2)
        .expect("revision-matched hover card should arrive");
    assert!(hover.lines.iter().any(|l| l.contains("Hover rev 2")));
    assert!(hover.lines.iter().all(|l| !l.contains('\x1b')));

    // Render frame at 80x24 and narrow 24x10 viewports: no escape sequences reach cells,
    // and document bytes, cursor position, and undo history remain unchanged.
    let frame80 = app.render_frame(80, 24);
    assert!(!frame_contains_escape_or_control(&frame80));
    assert!(frame_text(&frame80).contains("Hover rev 2"));

    let frame24 = app.render_frame(24, 10);
    assert!(!frame_contains_escape_or_control(&frame24));

    assert_eq!(app.document_bytes(), bytes_after_edit);
    assert_eq!((app.cursor_row, app.cursor_col), cursor_after_edit);
    assert_eq!(app.editor_state.document.revision(), rev2);
    drop(app);
}

// traceability: untraced - post-v1 R935-LSP-03 and R935-LSP-05 roadmap slice (#661): stale diagnostics, diagnostic bounds, and applyEdit refusal
// mutant: LspClient::handle_incoming_json: accept stale diagnostic revisions or allow workspace/applyEdit without refusal and sanitization
#[test]
fn lsp_03_05_stale_diagnostics_and_apply_edit_boundary_are_refused_without_mutation() {
    let (mut app, dir) = create_test_app("line one\nline two\n");
    let _child_guard = OwnedFixtureChildGuard::new(dir.path().join("controlled_lsp_server.ready"));
    step(&mut app, Some("a"));
    step(&mut app, Some("b"));
    step(&mut app, Some("c"));
    let rev3 = app.editor_state.document.revision();
    assert_eq!(rev3.get(), 3);
    let canonical_bytes = app.document_bytes();
    let cursor_before = (app.cursor_row, app.cursor_col);
    let path = app.session.resolved_path().to_path_buf();

    start_controlled_stdio_server(&mut app, &dir, &path, rev3);

    // 1. Stale revision 2 diagnostics and omitted-revision diagnostics after edit must be discarded.
    let uri = format!("file://{}", path.display());
    let stale_diag = format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","version":2,"diagnostics":[{{"range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":2}}}},"severity":1,"message":"stale rev 2"}}]}}}}"#
    );
    app.lsp_client
        .handle_incoming_json(&stale_diag, Some(&path), rev3, |_| {
            Some("abline one".to_owned())
        });
    assert!(
        app.lsp_client.diagnostics(rev3).is_empty(),
        "stale revision 2 diagnostics must be discarded at revision 3"
    );

    let omitted_rev_diag = format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","diagnostics":[{{"range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":2}}}},"severity":1,"message":"missing version"}}]}}}}"#
    );
    app.lsp_client
        .handle_incoming_json(&omitted_rev_diag, Some(&path), rev3, |_| {
            Some("abline one".to_owned())
        });
    assert!(
        app.lsp_client.diagnostics(rev3).is_empty(),
        "omitted-revision diagnostics after edit must be discarded"
    );

    // 2. Diagnostic count boundary: MAX_LSP_DIAGNOSTICS - 1, MAX_LSP_DIAGNOSTICS, MAX_LSP_DIAGNOSTICS + 1
    // and message length boundary: MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES - 1, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES + 1.
    for (count, expected) in [
        (MAX_LSP_DIAGNOSTICS - 1, MAX_LSP_DIAGNOSTICS - 1),
        (MAX_LSP_DIAGNOSTICS, MAX_LSP_DIAGNOSTICS),
        (MAX_LSP_DIAGNOSTICS + 1, MAX_LSP_DIAGNOSTICS),
    ] {
        let items: Vec<String> = (0..count)
            .map(|i| {
                let msg_len = if i == 0 {
                    MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES - 1
                } else if i == 1 {
                    MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES
                } else {
                    MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES + 1
                };
                let raw_msg = "m".repeat(msg_len);
                format!(
                    r#"{{"range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":1}}}},"severity":2,"message":"{raw_msg}"}}"#
                )
            })
            .collect();
        let batch = format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","version":3,"diagnostics":[{}]}}}}"#,
            items.join(",")
        );
        app.lsp_client
            .handle_incoming_json(&batch, Some(&path), rev3, |_| Some("abline one".to_owned()));
        let kept = app.lsp_client.diagnostics(rev3);
        assert_eq!(kept.len(), expected);
        assert_eq!(kept[0].message.len(), MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES - 1);
        assert_eq!(kept[1].message.len(), MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES);
        assert!(kept
            .iter()
            .all(|d| d.message.len() <= MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES));
    }

    // 3. Server-initiated workspace/applyEdit and workspace/executeCommand with terminal escape sequences must be refused.
    let apply_edit = r#"{"jsonrpc":"2.0","id":77,"method":"workspace/applyEdit","params":{"label":"\u001b[2J\u001b]0;PWNED\u0007inject","edit":{}}}"#;
    let notice = app
        .lsp_client
        .handle_incoming_json(apply_edit, Some(&path), rev3, |_| None)
        .expect("workspace/applyEdit must record a refusal diagnostic");
    assert!(notice.contains("refused") && notice.contains("applyEdit"));
    assert!(!notice.contains('\x1b') && !notice.chars().any(char::is_control));
    app.notification = Some(notice);

    let frame = app.render_frame(80, 24);
    assert!(!frame_contains_escape_or_control(&frame));
    assert_eq!(app.document_bytes(), canonical_bytes);
    assert_eq!(app.editor_state.document.revision(), rev3);
    assert_eq!((app.cursor_row, app.cursor_col), cursor_before);
    // Dropping the client closes its stdin pipe; the child treats EOF as the stop signal.
    drop(app);
}

// traceability: untraced - post-v1 R935-LSP-04 roadmap slice (#661): UTF-8 to UTF-16 hover coordinate mapping and hover bounds
// mutant: utf8_byte_to_utf16_col: return utf8_byte_col as u32 instead of summing UTF-16 code units
#[test]
fn lsp_04_utf8_to_utf16_hover_coordinate_mapping_and_hover_line_boundary() {
    // 'A' (1 byte, 1 utf16), 'é' (2 bytes, 1 utf16), '漢' (3 bytes, 1 utf16), '🦀' (4 bytes, 2 utf16), 'Z' (1 byte, 1 utf16)
    let line = "Aé漢🦀Z";
    assert_eq!(utf8_byte_to_utf16_col(line, 0), 0); // before 'A'
    assert_eq!(utf8_byte_to_utf16_col(line, 1), 1); // after 'A'
    assert_eq!(utf8_byte_to_utf16_col(line, 3), 2); // after 'é'
    assert_eq!(utf8_byte_to_utf16_col(line, 6), 3); // after '漢'
    assert_eq!(utf8_byte_to_utf16_col(line, 10), 5); // after '🦀' (surrogate pair = +2)
    assert_eq!(utf8_byte_to_utf16_col(line, 11), 6); // after 'Z'

    assert_eq!(utf16_col_to_utf8_byte(line, 0), 0);
    assert_eq!(utf16_col_to_utf8_byte(line, 1), 1);
    assert_eq!(utf16_col_to_utf8_byte(line, 2), 3);
    assert_eq!(utf16_col_to_utf8_byte(line, 3), 6);
    assert_eq!(utf16_col_to_utf8_byte(line, 5), 10);
    assert_eq!(utf16_col_to_utf8_byte(line, 6), 11);

    // Hover line count boundary: MAX_LSP_HOVER_LINES - 1, MAX_LSP_HOVER_LINES, MAX_LSP_HOVER_LINES + 1
    // and byte bound MAX_LSP_HOVER_BYTES.
    let (mut app, dir) = create_test_app("Aé漢🦀Z\n");
    let path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    ensure_python_stdio_fixture_warmed();
    let (script, ready) =
        write_controlled_initialize_stdio_server_script(&dir, Duration::from_millis(20));
    let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
    let spec = LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/usr/bin/python3"),
        args: vec![
            script.to_string_lossy().into_owned(),
            ready.to_string_lossy().into_owned(),
        ],
        transport: "stdio".to_owned(),
    };
    app.lsp_client
        .start_server(&spec, ConfigSourceLayer::User, &path, rev, "Aé漢🦀Z\n")
        .unwrap();
    wait_for_controlled_stdio_server(&ready, &mut app.lsp_client);
    wait_for_lsp_client_initialized(&mut app, &path, rev, line);

    // Place cursor after '🦀' (UTF-8 byte 10 -> UTF-16 col 5).
    app.cursor_row = 0;
    app.cursor_col = 10;
    let req_id = app
        .lsp_client
        .request_hover(Some(&path), rev, app.cursor_row, app.cursor_col, line)
        .expect("hover request id");
    assert!(
        app.lsp_client
            .sent_messages()
            .iter()
            .any(|msg| msg.contains(r#""character":5"#)),
        "hover request must map UTF-8 byte 10 to UTF-16 character 5"
    );

    for (line_count, expected_lines) in [
        (MAX_LSP_HOVER_LINES - 1, MAX_LSP_HOVER_LINES - 1),
        (MAX_LSP_HOVER_LINES, MAX_LSP_HOVER_LINES),
        (MAX_LSP_HOVER_LINES + 1, MAX_LSP_HOVER_LINES),
    ] {
        let req = app
            .lsp_client
            .request_hover(Some(&path), rev, app.cursor_row, app.cursor_col, line)
            .unwrap_or(req_id);
        let body_lines: Vec<String> = (0..line_count).map(|i| format!("hover-line-{i}")).collect();
        let reply = format!(
            r#"{{"jsonrpc":"2.0","id":{req},"result":{{"contents":{{"kind":"markdown","value":"{}"}}}}}}"#,
            body_lines.join("\\n")
        );
        app.lsp_client
            .handle_incoming_json(&reply, Some(&path), rev, |_| Some(line.to_owned()));
        let hover = app
            .lsp_client
            .active_hover(rev)
            .expect("hover card installed");
        assert_eq!(hover.col_utf8, 10);
        assert_eq!(hover.col_utf16, 5);
        assert_eq!(hover.lines.len(), expected_lines);
    }

    // Sanitization byte boundary: MAX_LSP_HOVER_BYTES - 1, MAX_LSP_HOVER_BYTES, MAX_LSP_HOVER_BYTES + 1
    assert_eq!(
        sanitize_lsp_text(&"x".repeat(MAX_LSP_HOVER_BYTES - 1), MAX_LSP_HOVER_BYTES).len(),
        MAX_LSP_HOVER_BYTES - 1
    );
    assert_eq!(
        sanitize_lsp_text(&"x".repeat(MAX_LSP_HOVER_BYTES), MAX_LSP_HOVER_BYTES).len(),
        MAX_LSP_HOVER_BYTES
    );
    assert_eq!(
        sanitize_lsp_text(&"x".repeat(MAX_LSP_HOVER_BYTES + 1), MAX_LSP_HOVER_BYTES).len(),
        MAX_LSP_HOVER_BYTES
    );
    // Dropping the client closes its stdin pipe; the child treats EOF as the stop signal.
    drop(app);
}

// traceability: untraced - post-v1 R935-LSP-05 roadmap slice (#661): MAX_LSP_FRAME_BYTES and MAX_LSP_HEADER_BYTES boundaries
// mutant: read_lsp_frame: change length > MAX_LSP_FRAME_BYTES check to allow oversized frames
#[test]
fn lsp_05_frame_reader_enforces_max_lsp_frame_bytes_and_header_boundaries() {
    // Payload boundary: MAX_LSP_FRAME_BYTES - 1, MAX_LSP_FRAME_BYTES, MAX_LSP_FRAME_BYTES + 1
    for valid_len in [MAX_LSP_FRAME_BYTES - 1, MAX_LSP_FRAME_BYTES] {
        let body = "a".repeat(valid_len);
        let framed = encode_lsp_frame(&body).expect("frame within MAX_LSP_FRAME_BYTES");
        let mut cursor = Cursor::new(framed);
        let decoded = read_lsp_frame(&mut cursor)
            .expect("valid frame must parse")
            .expect("frame present");
        assert_eq!(decoded.len(), valid_len);
    }

    let oversized_len = MAX_LSP_FRAME_BYTES + 1;
    let oversized_body = "a".repeat(oversized_len);
    assert_eq!(
        encode_lsp_frame(&oversized_body),
        Err(LspFrameError::OversizedFrame {
            len: oversized_len,
            max: MAX_LSP_FRAME_BYTES,
        })
    );

    let oversized_wire = format!("Content-Length: {oversized_len}\r\n\r\n{{}}");
    let mut cursor = Cursor::new(oversized_wire.as_bytes());
    assert_eq!(
        read_lsp_frame(&mut cursor),
        Err(LspFrameError::OversizedFrame {
            len: oversized_len,
            max: MAX_LSP_FRAME_BYTES,
        })
    );

    // Header block boundary: MAX_LSP_HEADER_BYTES - 1, MAX_LSP_HEADER_BYTES, MAX_LSP_HEADER_BYTES + 1
    let prefix = "Content-Length: 2\r\nX-Pad: ";
    let suffix = "\r\n\r\n{}";
    for total_hdr in [MAX_LSP_HEADER_BYTES - 1, MAX_LSP_HEADER_BYTES] {
        let pad_len = total_hdr - prefix.len() - 4;
        let wire = format!("{prefix}{}{suffix}", "p".repeat(pad_len));
        let mut cur = Cursor::new(wire.as_bytes());
        assert_eq!(read_lsp_frame(&mut cur), Ok(Some("{}".to_owned())));
    }
    let over_hdr_pad = (MAX_LSP_HEADER_BYTES + 1) - prefix.len() - 4;
    let over_hdr_wire = format!("{prefix}{}{suffix}", "p".repeat(over_hdr_pad));
    let mut cur = Cursor::new(over_hdr_wire.as_bytes());
    assert!(matches!(
        read_lsp_frame(&mut cur),
        Err(LspFrameError::MalformedHeader(_))
    ));

    // Malformed header without Content-Length is rejected and recorded in editor status.
    let (mut app, _dir) = create_test_app("intact\n");
    let rev = app.editor_state.document.revision();
    let path = app.session.resolved_path().to_path_buf();
    let status = app.lsp_client.handle_incoming_wire_frame(
        b"X-No-Length: true\r\n\r\n{}",
        Some(&path),
        rev,
        |_| None,
    );
    assert!(status.is_some());
    assert_eq!(String::from_utf8(app.document_bytes()).unwrap(), "intact\n");
}

// traceability: untraced - post-v1 R935-LSP-06 roadmap slice (#661): unconfigured or terminated language server leaves editing unchanged
// mutant: LspClient::poll: fail to transition to Terminated or block editing when child process exits
#[test]
fn lsp_06_unconfigured_or_terminated_server_preserves_editing_save_close_and_ipc_behavior() {
    let (mut app, _dir) = create_test_app("initial\n");
    // Unconfigured: edit, undo, redo, save all work identically.
    step(&mut app, Some("X"));
    assert_eq!(
        String::from_utf8(app.document_bytes()).unwrap(),
        "Xinitial\n"
    );
    step(&mut app, Some("ctrl+z"));
    assert_eq!(
        String::from_utf8(app.document_bytes()).unwrap(),
        "initial\n"
    );
    step(&mut app, Some("ctrl+y"));
    assert_eq!(
        String::from_utf8(app.document_bytes()).unwrap(),
        "Xinitial\n"
    );
    step(&mut app, Some("ctrl+s"));
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());

    // Configured child that exits immediately (/usr/bin/true): client detects termination cleanly.
    let path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    if Path::new("/usr/bin/true").exists() {
        let spec = LspServerSpec {
            language_id: "markdown".to_owned(),
            command: PathBuf::from("/usr/bin/true"),
            args: Vec::new(),
            transport: "stdio".to_owned(),
        };
        app.lsp_client
            .start_server(&spec, ConfigSourceLayer::User, &path, rev, "Xinitial\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while app.lsp_client.has_child_process() && Instant::now() < deadline {
            app.poll_lsp();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !app.lsp_client.has_child_process(),
            "exited child process must be reaped without hanging"
        );
        assert!(
            app.lsp_client
                .last_status()
                .is_some_and(|s| s.contains("exited") || s.contains("closed")),
            "terminated child must record status, got {:?}",
            app.lsp_client.last_status()
        );
    }

    // Editing and saving after server exit remain unchanged.
    step(&mut app, Some("Y"));
    assert_eq!(
        String::from_utf8(app.document_bytes()).unwrap(),
        "YXinitial\n"
    );
    step(&mut app, Some("ctrl+s"));
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
}

// traceability: untraced - post-v1 R935-LSP-02 roadmap slice (#661): B1 initialize response barrier, valid params, and error handling
// mutant: LspClient::send_open_handshake: emit initialized and didOpen before receiving matching InitializeResult response
#[test]
#[allow(clippy::too_many_lines)]
fn lsp_b1_initialize_handshake_barrier_valid_params_and_error_or_timeout_handling() {
    let mut client = LspClient::new();
    let doc_path = Path::new("/tmp/review_b1.md");
    let uri = super::lsp_client::file_uri_for(doc_path);
    client.send_open_handshake(
        uri.clone(),
        "file:///tmp".to_owned(),
        "markdown",
        BufferRevision::from_u64(0),
        "initial\n",
    );

    let methods: Vec<String> = client
        .sent_messages()
        .iter()
        .map(|s| {
            JsonValue::parse(s)
                .unwrap()
                .get("method")
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        methods,
        vec!["initialize"],
        "B1: initialized/didOpen must not be emitted before receiving InitializeResult"
    );

    let init_req = JsonValue::parse(&client.sent_messages()[0]).unwrap();
    let init_id = init_req.get("id").and_then(JsonValue::as_u64).unwrap();
    let params = init_req.get("params").unwrap();
    assert!(
        params
            .get("processId")
            .and_then(JsonValue::as_u64)
            .is_some(),
        "B1: initialize params must include numeric processId"
    );
    assert_eq!(
        params
            .get("capabilities")
            .and_then(|c| c.get("textDocument"))
            .and_then(|td| td.get("publishDiagnostics"))
            .and_then(|pd| pd.get("versionSupport")),
        Some(&JsonValue::Bool(true)),
        "B1: initialize capabilities must advertise publishDiagnostics.versionSupport"
    );

    // While initialization is pending, edits coalesce without emitting premature didChange,
    // and hover requests are refused.
    client.notify_document_changed(
        Some(doc_path),
        BufferRevision::from_u64(1),
        "updated while initializing\n",
    );
    assert_eq!(
        client.sent_messages().len(),
        1,
        "B1: didChange must not be sent before InitializeResult"
    );
    assert!(
        client
            .request_hover(Some(doc_path), BufferRevision::from_u64(1), 0, 0, "updated")
            .is_none(),
        "B1: hover must be refused while initialize handshake is pending"
    );

    // Mismatched response id must not unlock initialization.
    client.handle_incoming_json(
        &format!(
            r#"{{"jsonrpc":"2.0","id":{},"result":{{"capabilities":{{}}}}}}"#,
            init_id + 99
        ),
        Some(doc_path),
        BufferRevision::from_u64(1),
        |_| Some("updated while initializing".to_owned()),
    );
    assert_eq!(client.sent_messages().len(), 1);

    // Matching InitializeResult unlocks initialized + textDocument/didOpen with latest coalesced revision/text.
    client.handle_incoming_json(
        &format!(r#"{{"jsonrpc":"2.0","id":{init_id},"result":{{"capabilities":{{}}}}}}"#),
        Some(doc_path),
        BufferRevision::from_u64(1),
        |_| Some("updated while initializing".to_owned()),
    );
    let methods_after: Vec<String> = client
        .sent_messages()
        .iter()
        .filter_map(|s| {
            JsonValue::parse(s)
                .ok()?
                .get("method")?
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(
        methods_after,
        vec!["initialize", "initialized", "textDocument/didOpen"],
        "B1: matching InitializeResult must emit initialized then textDocument/didOpen"
    );
    let did_open_msg = JsonValue::parse(client.sent_messages().last().unwrap()).unwrap();
    let td = did_open_msg
        .get("params")
        .and_then(|p| p.get("textDocument"))
        .unwrap();
    assert_eq!(td.get("version").and_then(JsonValue::as_u64), Some(1));
    assert_eq!(
        td.get("text").and_then(JsonValue::as_str),
        Some("updated while initializing\n")
    );
    assert_eq!(
        client.last_synced_revision,
        Some(BufferRevision::from_u64(1))
    );

    // Initialize error response on a fresh session fails closed without emitting initialized/didOpen.
    let mut err_client = LspClient::new();
    err_client.send_open_handshake(
        uri,
        "file:///tmp".to_owned(),
        "markdown",
        BufferRevision::from_u64(0),
        "initial\n",
    );
    let err_init_id = JsonValue::parse(&err_client.sent_messages()[0])
        .unwrap()
        .get("id")
        .and_then(JsonValue::as_u64)
        .unwrap();
    let err_notice = err_client.handle_incoming_json(
        &format!(
            r#"{{"jsonrpc":"2.0","id":{err_init_id},"error":{{"code":-32603,"message":"init boom"}}}}"#
        ),
        Some(doc_path),
        BufferRevision::from_u64(0),
        |_| Some("initial".to_owned()),
    );
    assert!(err_notice.is_some_and(|s| s.contains("initialize failed")));
    assert_eq!(err_client.sent_messages().len(), 1);
    assert_eq!(err_client.last_synced_revision, None);
}

// traceability: untraced - post-v1 R935-LSP-02 roadmap slice (#661): B2 outgoing delivery loss never recorded as synchronized
// mutant: LspClient::notify_document_changed: advance last_synced_revision before outbox try_send or frame size check
#[test]
fn lsp_b2_outgoing_queue_full_oversized_and_disconnected_never_advance_synced_revision() {
    let doc_path = Path::new("/tmp/review_b2.md");

    // 1. Full outbox must not advance last_synced_revision, and draining + poll retries the pending change.
    let mut full_client = LspClient::new();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    tx.try_send(vec![0]).unwrap();
    full_client.outbox = Some(tx);
    full_client.active_uri = Some(super::lsp_client::file_uri_for(doc_path));
    full_client.opened_uri = full_client.active_uri.clone();
    full_client.last_synced_revision = Some(BufferRevision::from_u64(1));

    full_client.notify_document_changed(Some(doc_path), BufferRevision::from_u64(2), "changed");
    assert_eq!(
        full_client.last_synced_revision,
        Some(BufferRevision::from_u64(1)),
        "B2: failed try_send on full outbox must not record revision 2 as synchronized"
    );
    assert!(
        full_client
            .request_hover(Some(doc_path), BufferRevision::from_u64(2), 0, 0, "changed")
            .is_none(),
        "B2: hover must be refused while local revision 2 is not synchronized with server"
    );

    // Drain the blocked slot and poll: pending revision 2 must now synchronize.
    let _ = rx.try_recv().unwrap();
    let _ = full_client.poll(Some(doc_path), BufferRevision::from_u64(2), |_| {
        Some("changed".to_owned())
    });
    assert_eq!(
        full_client.last_synced_revision,
        Some(BufferRevision::from_u64(2)),
        "B2: draining outbox and polling must retry and synchronize pending revision 2"
    );

    // 2. Oversized outgoing snapshot (boundary pair around MAX_LSP_FRAME_BYTES) must not advance watermark.
    assert!(encode_lsp_frame(&"a".repeat(MAX_LSP_FRAME_BYTES - 1)).is_ok());
    assert!(encode_lsp_frame(&"a".repeat(MAX_LSP_FRAME_BYTES)).is_ok());
    assert!(encode_lsp_frame(&"a".repeat(MAX_LSP_FRAME_BYTES + 1)).is_err());

    let mut over_client = LspClient::new();
    let (tx2, _rx2) = std::sync::mpsc::sync_channel(1);
    over_client.outbox = Some(tx2);
    over_client.active_uri = Some(super::lsp_client::file_uri_for(doc_path));
    over_client.opened_uri = over_client.active_uri.clone();
    over_client.last_synced_revision = Some(BufferRevision::from_u64(1));
    over_client.notify_document_changed(
        Some(doc_path),
        BufferRevision::from_u64(2),
        &"x".repeat(MAX_LSP_FRAME_BYTES),
    );
    assert!(over_client
        .last_status()
        .is_some_and(|s| s.contains("exceeded")));
    assert_eq!(
        over_client.last_synced_revision,
        Some(BufferRevision::from_u64(1)),
        "B2: encoding failure on oversized snapshot must not advance last_synced_revision"
    );

    // 3. Disconnected outbox fails closed without advancing last_synced_revision.
    let mut disc_client = LspClient::new();
    let (tx3, rx3) = std::sync::mpsc::sync_channel(1);
    drop(rx3);
    disc_client.outbox = Some(tx3);
    disc_client.active_uri = Some(super::lsp_client::file_uri_for(doc_path));
    disc_client.opened_uri = disc_client.active_uri.clone();
    disc_client.last_synced_revision = Some(BufferRevision::from_u64(1));
    disc_client.notify_document_changed(Some(doc_path), BufferRevision::from_u64(2), "after drop");
    // R950-LSP-F2: the terminal failure clears the watermark; it must never advance to revision 2.
    assert_eq!(
        disc_client.last_synced_revision, None,
        "B2: disconnected outbox must not advance last_synced_revision"
    );
}

// traceability: untraced - post-v1 R935-LSP-03 roadmap slice (#661): B3 untrusted diagnostic position validation and overflow prevention
// mutant: LspClient::handle_publish_diagnostics: unchecked first.line + 1 or accept out-of-domain diagnostic positions
#[test]
fn lsp_b3_untrusted_diagnostic_positions_validate_domain_and_never_overflow_or_panic() {
    let doc_path = Path::new("/tmp/review_b3.md");
    let mut client = LspClient::new();
    let extreme_json = r#"{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":"file:///tmp/review_b3.md","version":1,"diagnostics":[{"range":{"start":{"line":18446744073709551615,"character":0}},"message":"extreme"}]}}"#;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        client.handle_incoming_json(
            extreme_json,
            Some(doc_path),
            BufferRevision::from_u64(1),
            |_| None,
        )
    }));
    assert!(
        outcome.is_ok(),
        "B3: u64::MAX diagnostic line must not panic on line + 1 overflow"
    );
    assert!(
        client.diagnostics(BufferRevision::from_u64(1)).is_empty(),
        "B3: out-of-domain diagnostic line must be rejected"
    );

    // Mixed batch with negative, fractional, missing, over-u31, out-of-document line, out-of-line character, and 1 valid entry.
    let mixed_json = r#"{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":"file:///tmp/review_b3.md","version":2,"diagnostics":[
        {"range":{"start":{"line":-1,"character":0}},"message":"neg"},
        {"range":{"start":{"line":1.5,"character":0}},"message":"frac"},
        {"range":{"start":{"character":0}},"message":"missing-line"},
        {"range":{"start":{"line":2147483648,"character":0}},"message":"over-i32"},
        {"range":{"start":{"line":5,"character":0}},"message":"out-of-doc-line"},
        {"range":{"start":{"line":0,"character":99}},"message":"out-of-line-char"},
        {"range":{"start":{"line":0,"character":2}},"severity":2,"message":"valid-diag"}
    ]}}"#;
    let status = client.handle_incoming_json(
        mixed_json,
        Some(doc_path),
        BufferRevision::from_u64(2),
        |line_idx| (line_idx == 0).then(|| "hello".to_owned()),
    );
    assert!(status.is_some());
    let kept = client.diagnostics(BufferRevision::from_u64(2));
    assert_eq!(
        kept.len(),
        1,
        "B3: only the valid in-document diagnostic must be retained"
    );
    assert_eq!(kept[0].line, 0);
    assert_eq!(kept[0].col_utf16, 2);
    assert_eq!(kept[0].col_utf8, 2);
    assert_eq!(kept[0].message, "valid-diag");
}

// traceability: untraced - post-v1 R935-LSP-04 roadmap slice (#661): R1-R5 URI encoding, close identity, hover cancel/timeout, and atomic config
// mutant: LspClient::dismiss_hover: leave pending_hover populated when dismissing hover
#[test]
fn lsp_r1_r2_r3_r4_r5_uri_encoding_close_identity_hover_cancel_timeout_and_atomic_layer() {
    // R1: file URI percent-encoding for space, '#', and '%', plus notify_document_closed clearing active_uri.
    assert_eq!(
        super::lsp_client::file_uri_for(Path::new("/tmp/a #%.md")),
        "file:///tmp/a%20%23%25.md"
    );
    let doc_path = Path::new("/tmp/review_r1.md");
    let mut client = LspClient::new();
    client.active_uri = Some(super::lsp_client::file_uri_for(doc_path));
    client.last_synced_revision = Some(BufferRevision::from_u64(1));
    client.notify_document_closed(Some(doc_path));
    assert!(
        client.active_uri.is_none(),
        "R1: explicit-path didClose must clear active_uri"
    );
    assert!(
        client.last_synced_revision.is_none(),
        "R1: didClose must clear last_synced_revision"
    );

    // R2: dismiss_hover cancels pending_hover so a late response does not resurrect the overlay.
    let mut hover_client = LspClient::new();
    let req_id = hover_client
        .request_hover(Some(doc_path), BufferRevision::from_u64(1), 0, 0, "text")
        .unwrap();
    hover_client.dismiss_hover();
    hover_client.handle_incoming_json(
        &format!(r#"{{"jsonrpc":"2.0","id":{req_id},"result":{{"contents":"late"}}}}"#),
        Some(doc_path),
        BufferRevision::from_u64(1),
        |_| None,
    );
    assert!(
        hover_client
            .active_hover(BufferRevision::from_u64(1))
            .is_none(),
        "R2: Esc-dismissed pending hover response must not resurrect overlay"
    );

    // R2: hover request deadline expires pending_hover on poll after LSP_SHUTDOWN_TIMEOUT.
    let mut timeout_client = LspClient::new();
    timeout_client.request_hover(Some(doc_path), BufferRevision::from_u64(1), 0, 0, "text");
    std::thread::sleep(LSP_SHUTDOWN_TIMEOUT + Duration::from_millis(30));
    timeout_client.poll(Some(doc_path), BufferRevision::from_u64(1), |_| None);
    assert!(
        timeout_client.pending_hover.is_none(),
        "R2: poll must expire pending hover request after timeout"
    );

    // R4: atomic config layer rejection when core config has an error, and comma-in-quotes arg parsing.
    let dir = ScratchDir::new("lsp_r4_atomic");
    let home = dir.path().join("home");
    let xdg = home.join(".config");
    std::fs::create_dir_all(xdg.join("editxr")).unwrap();
    std::fs::write(
        xdg.join("editxr/config.toml"),
        "tab_size = 999\n[lsp.markdown]\ncommand = \"/usr/bin/python3\"\nargs = [\"--flag=a,b\", \"--stdio\"]\n",
    )
    .unwrap();
    let env = ConfigEnv {
        os: "macos".to_owned(),
        home: Some(home),
        xdg_config_home: Some(xdg.clone()),
        appdata: None,
    };
    let rejected = load_config_layers(&env, None);
    assert!(
        rejected.lsp_servers.is_empty(),
        "R4: invalid core config layer must not partially activate LSP servers"
    );

    // Valid core config with comma inside quoted arg parses cleanly as 2 args.
    std::fs::write(
        xdg.join("editxr/config.toml"),
        "tab_width = 4\n[lsp.markdown]\ncommand = \"/usr/bin/python3\"\nargs = [\"--flag=a,b\", \"--stdio\"]\n",
    )
    .unwrap();
    let accepted = load_config_layers(&env, None);
    assert_eq!(accepted.lsp_servers.len(), 1);
    assert_eq!(
        accepted.lsp_servers[0].args,
        vec!["--flag=a,b".to_owned(), "--stdio".to_owned()]
    );
}

fn drain_methods(rx: &std::sync::mpsc::Receiver<Vec<u8>>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        let text = String::from_utf8(frame).unwrap();
        let body = text.split("\r\n\r\n").nth(1).unwrap().to_owned();
        let parsed = JsonValue::parse(&body).unwrap();
        out.push(
            parsed
                .get("method")
                .and_then(JsonValue::as_str)
                .unwrap_or("<response>")
                .to_owned(),
        );
    }
    out
}

fn init_id_of(client: &LspClient) -> u64 {
    JsonValue::parse(&client.sent_messages()[0])
        .unwrap()
        .get("id")
        .and_then(JsonValue::as_u64)
        .unwrap()
}

fn init_result(id: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"capabilities":{{}}}}}}"#)
}

// traceability: untraced - post-v1 R935-LSP-02 roadmap slice (#661): R2-B1 initialized is never dropped under QueueFull
// mutant: LspClient::complete_open_after_initialize: return without retaining a pending initialized on QueueFull
#[test]
fn lsp_r2_b1_one_slot_queue_retains_initialized_before_didopen_and_ready() {
    let doc_path = Path::new("/tmp/r2_b1_small.md");
    let mut client = LspClient::new();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    client.outbox = Some(tx);
    client.send_open_handshake(
        super::lsp_client::file_uri_for(doc_path),
        "file:///tmp".to_owned(),
        "markdown",
        BufferRevision::from_u64(0),
        "text\n",
    );
    let id = init_id_of(&client);
    // Slot holds `initialize`; the reply to the initialize result finds the queue full.
    client.handle_incoming_json(
        &init_result(id),
        Some(doc_path),
        BufferRevision::from_u64(0),
        |_| None,
    );
    assert!(
        client
            .request_hover(Some(doc_path), BufferRevision::from_u64(0), 0, 0, "text")
            .is_none(),
        "R2-B1: Ready must not be declared before initialized is enqueued"
    );
    assert_eq!(
        client.last_synced_revision, None,
        "didOpen must not be recorded before initialized"
    );

    let mut wire = drain_methods(&rx);
    for _ in 0..6 {
        let _ = client.poll(Some(doc_path), BufferRevision::from_u64(0), |_| None);
        wire.extend(drain_methods(&rx));
    }
    assert_eq!(
        wire,
        vec!["initialize", "initialized", "textDocument/didOpen"],
        "R2-B1: initialized must be retried and precede didOpen"
    );
    assert_eq!(
        client.last_synced_revision,
        Some(BufferRevision::from_u64(0))
    );
}

// traceability: untraced - post-v1 R935-LSP-02 roadmap slice (#661): R2-B1 real-capacity ordering
// mutant: LspClient::try_flush_desired_open: send didOpen while initialized is still pending
#[test]
fn lsp_r2_b1_production_capacity_responses_cannot_overtake_initialized() {
    let doc_path = Path::new("/tmp/r2_b1_prod.md");
    let mut client = LspClient::new();
    let (tx, rx) = std::sync::mpsc::sync_channel(CHANNEL_CAPACITY);
    client.outbox = Some(tx);
    client.send_open_handshake(
        super::lsp_client::file_uri_for(doc_path),
        "file:///tmp".to_owned(),
        "markdown",
        BufferRevision::from_u64(0),
        "text\n",
    );
    let id = init_id_of(&client);
    for n in 0..(CHANNEL_CAPACITY + 8) {
        client.handle_incoming_json(
            &format!(
                r#"{{"jsonrpc":"2.0","id":"s{n}","method":"window/showMessageRequest","params":{{}}}}"#
            ),
            Some(doc_path),
            BufferRevision::from_u64(0),
            |_| None,
        );
    }
    client.handle_incoming_json(
        &init_result(id),
        Some(doc_path),
        BufferRevision::from_u64(0),
        |_| None,
    );
    assert!(
        client
            .request_hover(Some(doc_path), BufferRevision::from_u64(0), 0, 0, "text")
            .is_none(),
        "R2-B1: Ready must not be declared while initialized is not enqueued"
    );
    let mut wire = drain_methods(&rx);
    assert!(
        !wire.iter().any(|m| m == "textDocument/didOpen"),
        "didOpen overtook initialized: {wire:?}"
    );
    for _ in 0..6 {
        let _ = client.poll(Some(doc_path), BufferRevision::from_u64(0), |_| None);
        wire.extend(drain_methods(&rx));
    }
    let init_pos = wire.iter().position(|m| m == "initialized");
    let open_pos = wire.iter().position(|m| m == "textDocument/didOpen");
    assert!(init_pos.is_some(), "R2-B1: initialized lost: {wire:?}");
    assert!(open_pos.is_some(), "R2-B1: didOpen never sent: {wire:?}");
    assert!(
        init_pos < open_pos,
        "R2-B1: didOpen before initialized: {wire:?}"
    );
    assert_eq!(wire.iter().filter(|m| *m == "initialized").count(), 1);
    assert_eq!(wire[0], "initialize");
}

// traceability: untraced - post-v1 R935-LSP-02 roadmap slice (#661): R2-B1 edits while initialized pending coalesce behind it
// mutant: LspClient::notify_document_changed: treat a pending initialized as ready and send didOpen/didChange
#[test]
fn lsp_r2_b1_edit_while_initialized_pending_does_not_overtake() {
    let doc_path = Path::new("/tmp/r2_b1_edit.md");
    let mut client = LspClient::new();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    client.outbox = Some(tx);
    client.send_open_handshake(
        super::lsp_client::file_uri_for(doc_path),
        "file:///tmp".to_owned(),
        "markdown",
        BufferRevision::from_u64(0),
        "a\n",
    );
    let id = init_id_of(&client);
    client.handle_incoming_json(
        &init_result(id),
        Some(doc_path),
        BufferRevision::from_u64(0),
        |_| None,
    );
    let mut wire = drain_methods(&rx);
    client.notify_document_changed(Some(doc_path), BufferRevision::from_u64(1), "b\n");
    for _ in 0..8 {
        let _ = client.poll(Some(doc_path), BufferRevision::from_u64(1), |_| None);
        wire.extend(drain_methods(&rx));
    }
    assert_eq!(
        wire,
        vec!["initialize", "initialized", "textDocument/didOpen"],
        "{wire:?}"
    );
    assert_eq!(
        client.last_synced_revision,
        Some(BufferRevision::from_u64(1))
    );
}

fn lsp_sleep_spec(secs: &str) -> LspServerSpec {
    LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/bin/sleep"),
        args: vec![secs.to_owned()],
        transport: "stdio".to_owned(),
    }
}

fn process_alive(pattern: &str) -> bool {
    std::process::Command::new("/usr/bin/pgrep")
        .args(["-f", pattern])
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.is_empty())
}

/// Polls until the client no longer holds a child or the bounded shutdown window (plus slack) passes.
fn poll_until_child_reaped(client: &mut LspClient, path: &Path, revision: BufferRevision) -> bool {
    let deadline = Instant::now() + LSP_SHUTDOWN_TIMEOUT * 4;
    while client.has_child_process() && Instant::now() < deadline {
        let _ = client.poll(Some(path), revision, |_| None);
        std::thread::sleep(Duration::from_millis(5));
    }
    !client.has_child_process()
}

/// Client over a private channel that is Ready with `path` opened at revision 1.
fn ready_client_with_channel(
    path: &Path,
    capacity: usize,
) -> (LspClient, std::sync::mpsc::Receiver<Vec<u8>>) {
    let mut client = LspClient::new();
    let (tx, rx) = std::sync::mpsc::sync_channel(capacity);
    client.outbox = Some(tx);
    client.send_open_handshake(
        super::lsp_client::file_uri_for(path),
        "file:///tmp".to_owned(),
        "markdown",
        BufferRevision::from_u64(1),
        "a\n",
    );
    let id = init_id_of(&client);
    client.handle_incoming_json(
        &init_result(id),
        Some(path),
        BufferRevision::from_u64(1),
        |_| None,
    );
    assert_eq!(
        drain_methods(&rx),
        vec!["initialize", "initialized", "textDocument/didOpen"]
    );
    (client, rx)
}

// traceability: untraced - R950-LSP-F1..F3 post-v1 LSP residual follow-up (#661) has no authorized v1 manifest row.
// mutant: M661-F1-didchange-unopened-uri: LspClient::notify_document_changed: send didChange for a URI other than the opened one
// mutant: M661-F1-hover-unopened-uri: LspClient::request_hover: drop the opened-URI guard
#[test]
fn r950_lsp_f1_save_as_closes_old_uri_then_opens_new_uri_before_any_change() {
    let a = Path::new("/tmp/r950_a.md");
    let b = Path::new("/tmp/r950_b.md");
    let (mut client, rx) = ready_client_with_channel(a, 64);
    // Hover for a URI that was never opened is refused and sends nothing.
    assert!(client
        .request_hover(Some(b), BufferRevision::from_u64(1), 0, 0, "a")
        .is_none());
    assert!(drain_methods(&rx).is_empty());
    client.notify_document_closed(Some(a));
    client.notify_document_changed(Some(b), BufferRevision::from_u64(2), "b\n");
    assert_eq!(
        drain_methods(&rx),
        vec!["textDocument/didClose", "textDocument/didOpen"],
        "Save As must didClose(old) then didOpen(new), never didChange"
    );
    assert_eq!(
        client.last_synced_revision,
        Some(BufferRevision::from_u64(2))
    );
    // Subsequent edits to the new URI are ordinary didChange.
    client.notify_document_changed(Some(b), BufferRevision::from_u64(3), "bb\n");
    assert_eq!(drain_methods(&rx), vec!["textDocument/didChange"]);
    // A path switch without an intervening close still closes the old URI first.
    client.notify_document_changed(Some(a), BufferRevision::from_u64(4), "a2\n");
    assert_eq!(
        drain_methods(&rx),
        vec!["textDocument/didClose", "textDocument/didOpen"]
    );
}

// traceability: untraced - R950-LSP-F1..F3 post-v1 LSP residual follow-up (#661) has no authorized v1 manifest row.
// mutant: M661-F1-close-queuefull-dropped: LspClient::send_did_close: drop didClose on QueueFull instead of deferring it
#[test]
fn r950_lsp_f1_save_as_with_full_outbox_defers_didclose_before_didopen() {
    let a = Path::new("/tmp/r950_qa.md");
    let b = Path::new("/tmp/r950_qb.md");
    let (mut client, _ready_rx) = ready_client_with_channel(a, 64);
    // Swap in a two-slot outbox so the next two frames fill it.
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    client.outbox = Some(tx);
    // Fill both slots with refusal replies so didClose(A) hits QueueFull.
    for n in 0..2 {
        client.handle_incoming_json(
            &format!(r#"{{"jsonrpc":"2.0","id":"q{n}","method":"window/showMessageRequest","params":{{}}}}"#),
            Some(a),
            BufferRevision::from_u64(1),
            |_| None,
        );
    }
    client.notify_document_closed(Some(a));
    client.notify_document_changed(Some(b), BufferRevision::from_u64(2), "b\n");
    let mut wire = drain_methods(&rx);
    for _ in 0..8 {
        let _ = client.poll(Some(b), BufferRevision::from_u64(2), |_| None);
        wire.extend(drain_methods(&rx));
    }
    let wire: Vec<String> = wire.into_iter().filter(|m| m != "<response>").collect();
    assert_eq!(wire, vec!["textDocument/didClose", "textDocument/didOpen"]);
    assert_eq!(
        client.last_synced_revision,
        Some(BufferRevision::from_u64(2))
    );
}

// traceability: untraced - R950-LSP-F1..F3 post-v1 LSP residual follow-up (#661) has no authorized v1 manifest row.
// mutant: M661-F2-oversized-keeps-child: LspClient::fail_session: skip child kill so a Failed session keeps its child until Drop
#[test]
fn r950_lsp_f2_oversized_didopen_fails_session_and_reaps_child_before_drop() {
    let dir = ScratchDir::new("r950_f2_oversized");
    let doc = dir.path().join("a.md");
    let mut client = LspClient::new();
    client
        .start_server(
            &lsp_sleep_spec("3101"),
            ConfigSourceLayer::User,
            &doc,
            BufferRevision::from_u64(1),
            "x\n",
        )
        .expect("spawn");
    assert!(process_alive("sleep 3101"));
    // Coalesced as the desired document while Initializing; the didOpen frame exceeds the cap.
    client.notify_document_changed(
        Some(&doc),
        BufferRevision::from_u64(2),
        &"x".repeat(MAX_LSP_FRAME_BYTES + 1),
    );
    client.handle_incoming_json(
        &init_result(init_id_of(&client)),
        Some(&doc),
        BufferRevision::from_u64(2),
        |_| None,
    );
    assert!(client.last_status().is_some_and(|s| s.contains("exceeded")));
    assert_eq!(client.last_synced_revision, None);
    assert!(
        poll_until_child_reaped(&mut client, &doc, BufferRevision::from_u64(2)),
        "Failed session kept its child before Drop"
    );
    assert!(!process_alive("sleep 3101"));
}

// traceability: untraced - R950-LSP-F1..F3 post-v1 LSP residual follow-up (#661) has no authorized v1 manifest row.
// mutant: M661-F2-oversized-boundary: encode_lsp_frame: reject frames above MAX_LSP_FRAME_BYTES - 2048
#[test]
fn r950_lsp_f2_didopen_within_frame_limit_keeps_session_and_child() {
    let dir = ScratchDir::new("r950_f2_limit");
    let doc = dir.path().join("a.md");
    let mut client = LspClient::new();
    client
        .start_server(
            &lsp_sleep_spec("3102"),
            ConfigSourceLayer::User,
            &doc,
            BufferRevision::from_u64(1),
            "x\n",
        )
        .expect("spawn");
    client.notify_document_changed(
        Some(&doc),
        BufferRevision::from_u64(2),
        &"x".repeat(MAX_LSP_FRAME_BYTES - 1024),
    );
    client.handle_incoming_json(
        &init_result(init_id_of(&client)),
        Some(&doc),
        BufferRevision::from_u64(2),
        |_| None,
    );
    assert_eq!(
        client.last_synced_revision,
        Some(BufferRevision::from_u64(2))
    );
    assert!(client.has_child_process());
}

fn wait_for_r950_child_reaped(
    client: &mut LspClient,
    path: &Path,
    revision: BufferRevision,
    child_pid: Option<i32>,
) -> bool {
    let deadline = Instant::now() + fixture_protocol_budget(30);
    while Instant::now() < deadline {
        let _ = client.poll(Some(path), revision, |_| None);
        let pid_gone = child_pid.is_none_or(|pid| !owned_pid_is_alive(pid));
        if !client.has_child_process() && pid_gone {
            return true;
        }
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    !client.has_child_process() && child_pid.is_none_or(|pid| !owned_pid_is_alive(pid))
}

// traceability: untraced - R950-LSP-F1..F3 post-v1 LSP residual follow-up (#661) has no authorized v1 manifest row.
// mutant: M661-F2-writer-fail-keeps-child: LspClient::check_timeouts_and_child_status: ignore the writer-failed flag
#[test]
fn r950_lsp_f2_writer_pipe_failure_fails_session_and_reaps_child_before_drop() {
    // The fixture starts slower than the client's 2 s initialize deadline (LSP_INITIALIZE_TIMEOUT),
    // as a loaded host does. Left Initializing, the first poll would fail the session with
    // "LSP initialize timed out" and the writer-pipe notice would never be produced.
    const START_DELAY_SECS: f64 = 2.5;
    ensure_python_stdio_fixture_warmed();
    let dir = ScratchDir::new("r950_f2_writer");
    let script = dir.path().join("close_stdin_server_r950.py");
    let ready = dir.path().join("close_stdin_server_r950.ready");
    std::fs::write(
        &script,
        "import os, pathlib, sys, time\ntime.sleep(float(sys.argv[2]))\nos.close(0)\nready = pathlib.Path(sys.argv[1])\ntmp = ready.with_suffix('.tmp')\ntmp.write_text(f'{os.getpid()}\\n')\ntmp.replace(ready)\ntime.sleep(3103)\n",
    )
    .unwrap();
    let doc = dir.path().join("a.md");
    let spec = LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/usr/bin/python3"),
        args: vec![
            script.to_string_lossy().into_owned(),
            ready.to_string_lossy().into_owned(),
            START_DELAY_SECS.to_string(),
        ],
        transport: "stdio".to_owned(),
    };
    let mut client = LspClient::new();
    client
        .start_server(
            &spec,
            ConfigSourceLayer::User,
            &doc,
            BufferRevision::from_u64(1),
            "x\n",
        )
        .expect("spawn");
    #[cfg(unix)]
    let child_pid = client
        .fixture_owned_child_id()
        .and_then(|pid| i32::try_from(pid).ok());
    #[cfg(not(unix))]
    let child_pid: Option<i32> = None;
    #[cfg(unix)]
    assert!(child_pid.is_some(), "missing spawned child pid");

    // Finish the handshake first: an Initializing session is failed by the initialize deadline,
    // which is a different terminal path from the one under test.
    let init_id = init_id_of(&client);
    client.handle_incoming_json(
        &init_result(init_id),
        Some(&doc),
        BufferRevision::from_u64(1),
        |_| None,
    );

    let wait_budget = fixture_protocol_budget(30);
    let ready_deadline = Instant::now() + wait_budget;
    while !ready.exists() && Instant::now() < ready_deadline {
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    assert!(
        ready.exists(),
        "close_stdin_server_r950.py did not close stdin and publish ready within {wait_budget:?}"
    );

    // One server-initiated request makes the client enqueue a refusal reply; the writer thread hits
    // EPIPE and flags the pipe. No further send happens, so only `poll` can notice the failure.
    client.handle_incoming_json(
        r#"{"jsonrpc":"2.0","id":500,"method":"window/showMessageRequest","params":{}}"#,
        Some(&doc),
        BufferRevision::from_u64(1),
        |_| None,
    );
    // Wait for the observable event, the session failed with the pipe reason, not for a fixed time.
    // `poll` hands a notice out once, so every notice is kept; a send that met the already-flagged
    // pipe fails the session itself and leaves the same reason in `last_status`.
    let notice_deadline = Instant::now() + wait_budget;
    let mut notices: Vec<String> = Vec::new();
    let mut saw_pipe_failure = false;
    while Instant::now() < notice_deadline {
        notices.extend(client.poll(Some(&doc), BufferRevision::from_u64(1), |_| None));
        saw_pipe_failure = notices.iter().any(|n| n.contains("outgoing pipe"))
            || client
                .last_status()
                .is_some_and(|status| status.contains("outgoing pipe"));
        if saw_pipe_failure {
            break;
        }
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    assert!(
        saw_pipe_failure,
        "no outgoing-pipe failure within {wait_budget:?}: notices {notices:?}, last_status {:?}, \
         accepts_document_sync {}, has_child_process {}",
        client.last_status(),
        client.accepts_document_sync(),
        client.has_child_process(),
    );
    assert_eq!(client.last_synced_revision, None);
    assert!(
        wait_for_r950_child_reaped(&mut client, &doc, BufferRevision::from_u64(1), child_pid),
        "writer failure left a live child before Drop"
    );
}

// traceability: untraced - R950-LSP-F1..F3 post-v1 LSP residual follow-up (#661) has no authorized v1 manifest row.
// mutant: M661-F3-inline-shutdown-in-poll: LspClient::fail_session runs the blocking bounded child wait (shutdown_child) on the caller thread instead of handing the killed child to the nonblocking reaper
#[test]
fn r950_lsp_f3_initialize_timeout_poll_never_blocks_and_child_is_reaped() {
    const INITIALIZE_DEADLINE: Duration = Duration::from_secs(2);
    let dir = ScratchDir::new("r950_f3_timeout");
    let doc = dir.path().join("a.md");
    let mut client = LspClient::new();
    client
        .start_server(
            &lsp_sleep_spec("3104"),
            ConfigSourceLayer::User,
            &doc,
            BufferRevision::from_u64(1),
            "x\n",
        )
        .expect("spawn");
    #[cfg(unix)]
    let child_pid = client
        .fixture_owned_child_id()
        .and_then(|pid| i32::try_from(pid).ok());
    #[cfg(not(unix))]
    let child_pid: Option<i32> = None;
    #[cfg(unix)]
    assert!(child_pid.is_some(), "missing spawned child pid");

    super::lsp_client::reset_shutdown_child_calls();
    let wait_budget = fixture_protocol_budget(30);
    let start = Instant::now();
    let mut timed_out = false;
    while start.elapsed() < wait_budget {
        let poll_start = Instant::now();
        let notice = client.poll(Some(&doc), BufferRevision::from_u64(1), |_| None);
        let poll_elapsed = poll_start.elapsed();
        assert!(
            poll_elapsed < INITIALIZE_DEADLINE,
            "poll blocked for {poll_elapsed:?} (>= {INITIALIZE_DEADLINE:?})"
        );
        if notice.is_some_and(|n| n.contains("timed out")) {
            timed_out = true;
            break;
        }
        std::thread::sleep(FIXTURE_POLL_INTERVAL);
    }
    assert!(timed_out, "no bounded initialize-timeout notice");
    // The guarded defect is the blocking bounded wait on the caller thread. It is an EVENT, not a
    // duration: the failing poll must have handed the killed child to the nonblocking reaper and
    // never entered `shutdown_child`, however slowly or quickly the host scheduled the polls.
    assert_eq!(
        super::lsp_client::shutdown_child_calls(),
        0,
        "poll ran the blocking child shutdown on the caller thread"
    );
    assert!(
        wait_for_r950_child_reaped(&mut client, &doc, BufferRevision::from_u64(1), child_pid),
        "stalled child not reaped within the shutdown window"
    );
}

// ---------------------------------------------------------------------------
// R935-LSP2 (#666): read-only definition picker and preview.
// ---------------------------------------------------------------------------

use super::lsp_client::{
    build_preview_lines, parse_definition_result, resolve_definition_target, LspDefinitionOverlay,
    LspDefinitionResult, LspDefinitionTarget, MAX_LSP_DEFINITION_TARGETS, MAX_LSP_PREVIEW_LINES,
    MAX_LSP_PREVIEW_LINE_CHARS,
};

const CAP_BYTES: usize = 1_048_576;

fn write_fake_definition_server_script(dir: &ScratchDir) -> PathBuf {
    let script = dir.path().join("fake_definition_server.py");
    let launch_token = issue_fixture_launch_token(&dir.path().join("ctl").join("ready"));
    let body = format!(
        r#"import json, os, pathlib, sys

ctl = sys.argv[1]
ready_file = pathlib.Path(ctl) / "ready"
ready_tmp = pathlib.Path(ctl) / "ready.tmp"
ready_tmp.write_text(f"{{os.getpid()}} {launch_token}\n")
ready_tmp.replace(ready_file)

def read_msg():
    headers = {{}}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('ascii', 'replace').strip()
        if not s:
            break
        if ':' in s:
            k, v = s.split(':', 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get('content-length', '0'))
    if n <= 0:
        return None
    return json.loads(sys.stdin.buffer.read(n).decode('utf-8', 'replace'))

def send_msg(obj):
    raw = json.dumps(obj).encode('utf-8')
    sys.stdout.buffer.write(f"Content-Length: {{len(raw)}}\r\n\r\n".encode('ascii') + raw)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method", "")
    if method == "initialize":
        caps = {{}} if os.path.exists(os.path.join(ctl, "nocap")) else {{"definitionProvider": True}}
        with open(os.path.join(ctl, "init.json"), "w") as f:
            json.dump(msg.get("params", {{}}), f)
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": {{"capabilities": caps}}}})
    elif method == "textDocument/definition":
        with open(os.path.join(ctl, "requests.jsonl"), "a") as f:
            f.write(json.dumps(msg) + "\n")
        if os.path.exists(os.path.join(ctl, "silent")):
            continue
        with open(os.path.join(ctl, "response.json")) as f:
            result = json.load(f)
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": result}})
    elif method == "shutdown":
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": None}})
    elif method == "exit":
        break
"#
    );
    std::fs::write(&script, body).expect("write fake definition script");
    script
}

struct DefFixture {
    app: EditorApp,
    dir: ScratchDir,
    ctl: PathBuf,
    /// Keeps the symlinked temp root alive for the symlinked variant.
    _link_root: Option<ScratchDir>,
}

impl DefFixture {
    fn new(text: &str, with_capability: bool) -> Option<Self> {
        Self::build(text, with_capability, false)
    }

    /// Like `new`, but the document is opened through a symlink to the scratch directory, the
    /// way macOS `/var` and `/tmp` symlinks reach `std::env::temp_dir()`, whatever `TMPDIR` is.
    #[cfg(unix)]
    fn new_symlinked(text: &str, with_capability: bool) -> Option<Self> {
        Self::build(text, with_capability, true)
    }

    fn build(text: &str, with_capability: bool, symlinked: bool) -> Option<Self> {
        if !Path::new("/usr/bin/python3").exists() {
            return None;
        }
        let mut link_root = None;
        let (mut app, dir) = if symlinked {
            #[cfg(unix)]
            {
                let dir = ScratchDir::new("lsp-sym-real");
                let outer = ScratchDir::new("lsp-sym-link");
                let link = outer.path().join("via");
                std::os::unix::fs::symlink(dir.path(), &link).unwrap();
                let file_path = link.join("test.md");
                std::fs::write(&file_path, text.as_bytes()).unwrap();
                let (session, document) = crate::session::Session::open(&file_path).unwrap();
                let opts = OpenOptions {
                    path: file_path,
                    readonly: false,
                    line: None,
                    workspace_root: None,
                };
                link_root = Some(outer);
                (EditorApp::new(session, &document, &opts), dir)
            }
            #[cfg(not(unix))]
            {
                return None;
            }
        } else {
            create_test_app(text)
        };
        let script = write_fake_definition_server_script(&dir);
        let ctl = dir.path().join("ctl");
        std::fs::create_dir_all(&ctl).unwrap();
        if !with_capability {
            std::fs::write(ctl.join("nocap"), b"").unwrap();
        }
        let home = dir.path().join("home");
        let user_cfg = home.join(".config/editxr/config.toml");
        std::fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &user_cfg,
            format!(
                "[lsp.markdown]\ncommand = \"/usr/bin/python3\"\nargs = [\"-u\", \"{}\", \"{}\"]\n",
                script.display(),
                ctl.display()
            ),
        )
        .unwrap();
        let env = ConfigEnv {
            os: "linux".to_owned(),
            home: Some(home),
            xdg_config_home: None,
            appdata: None,
        };
        let opts = OpenOptions {
            path: app.session.path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        };
        let open_cfg = load_open_configuration(&opts, WorkspaceTrust::Restricted, &env);
        assert!(
            open_cfg.lsp_refusals.is_empty(),
            "{:?}",
            open_cfg.lsp_refusals
        );
        ensure_python_stdio_fixture_warmed();
        app.configure_lsp(&open_cfg);
        wait_for_controlled_stdio_server(&ctl.join("ready"), &mut app.lsp_client);
        let mut fx = Self {
            app,
            dir,
            ctl,
            _link_root: link_root,
        };
        fx.wait_until(|app| app.lsp_client.last_synced_revision.is_some());
        Some(fx)
    }

    fn wait_until(&mut self, done: impl Fn(&EditorApp) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(&self.app) && Instant::now() < deadline {
            self.app.poll_lsp();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The path the app hands the LSP client: the canonical document path, never the
    /// (possibly symlinked) session path the user typed.
    fn doc_path(&self) -> PathBuf {
        self.app
            .session
            .path()
            .canonicalize()
            .unwrap_or_else(|_| self.app.session.path().to_path_buf())
    }

    fn uri_of(&self, name: &str) -> String {
        super::lsp_client::file_uri_for(&self.dir.path().join(name).canonicalize().unwrap())
    }

    fn respond_with(&self, json: &str) {
        std::fs::write(self.ctl.join("response.json"), json).unwrap();
    }

    fn go_silent(&self) {
        std::fs::write(self.ctl.join("silent"), b"").unwrap();
    }

    fn invoke_via_palette(&mut self) {
        step(&mut self.app, Some("ctrl+p"));
        self.app.command_palette.set_query("preview definition");
        step(&mut self.app, Some("enter"));
    }

    fn wait_overlay(&mut self) -> bool {
        self.wait_until(|app| app.lsp_definition_overlay.is_some());
        self.app.lsp_definition_overlay.is_some()
    }

    fn requests(&self) -> Vec<JsonValue> {
        std::fs::read_to_string(self.ctl.join("requests.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| JsonValue::parse(l).unwrap())
            .collect()
    }

    fn last_definition_id(&self) -> u64 {
        self.app
            .lsp_client
            .sent_messages()
            .iter()
            .rev()
            .filter_map(|m| JsonValue::parse(m).ok())
            .find(|m| {
                m.get("method").and_then(JsonValue::as_str) == Some("textDocument/definition")
            })
            .and_then(|m| m.get("id").and_then(JsonValue::as_u64))
            .expect("a definition request was sent")
    }

    fn feed(&mut self, id: u64, result: &str) -> Option<String> {
        let path = self.doc_path();
        let rev = self.app.editor_state.document.revision();
        self.app.lsp_client.handle_incoming_json(
            &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}"),
            Some(&path),
            rev,
            |_| None,
        )
    }

    fn loc(&self, name: &str, line: u32, c0: u32, c1: u32) -> String {
        format!(
            "{{\"uri\":\"{}\",\"range\":{{\"start\":{{\"line\":{line},\"character\":{c0}}},\"end\":{{\"line\":{line},\"character\":{c1}}}}}}}",
            self.uri_of(name)
        )
    }
}

#[derive(Debug, PartialEq)]
struct DocSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved: BufferRevision,
    cursor: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    history: editxr_document::History,
}

fn snapshot(app: &EditorApp) -> DocSnapshot {
    DocSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved: app.editor_state.document.saved_revision(),
        cursor: (app.cursor_row, app.cursor_col),
        anchor: (app.selection_anchor_row, app.selection_anchor_col),
        history: app.editor_state.document.history().clone(),
    }
}

// traceability: untraced - post-v1 R935-LSP2-01/03/04 roadmap slice (#666): real palette route, UTF-16 request position, picker, preview, no document change
// mutant: LspClient::request_definition: send the raw UTF-8 byte column instead of the UTF-16 code-unit column
// mutant: EditorApp::request_lsp_definition: wire the palette action to the hover request or drop it
#[test]
fn r935_lsp2_01_palette_route_previews_definition_with_utf16_position_without_editing() {
    let Some(mut fx) = DefFixture::new("\u{1F600}x call()\n", true) else {
        return;
    };
    fx.dir
        .write("target.md", "alpha\n\u{1F600}beta\ngamma\n".as_bytes());
    // Cursor after the non-BMP character: 4 UTF-8 bytes, 2 UTF-16 units.
    fx.app.cursor_row = 0;
    fx.app.cursor_col = 4;
    fx.respond_with(&format!("[{}]", fx.loc("target.md", 1, 2, 6)));
    let before = snapshot(&fx.app);
    let doc_disk = std::fs::read(fx.doc_path()).unwrap();
    let target_disk = std::fs::read(fx.dir.path().join("target.md")).unwrap();

    fx.invoke_via_palette();
    assert!(
        fx.wait_overlay(),
        "picker should open: {:?}",
        fx.app.notification
    );

    let requests = fx.requests();
    assert_eq!(requests.len(), 1, "exactly one definition request");
    let params = requests[0].get("params").unwrap();
    assert_eq!(
        params
            .get("position")
            .unwrap()
            .get("character")
            .and_then(JsonValue::as_u64),
        Some(2),
        "UTF-16 column, not the UTF-8 byte column"
    );
    assert_eq!(
        params
            .get("position")
            .unwrap()
            .get("line")
            .and_then(JsonValue::as_u64),
        Some(0)
    );
    let sent_uri = params
        .get("textDocument")
        .unwrap()
        .get("uri")
        .and_then(JsonValue::as_str)
        .unwrap();
    assert!(sent_uri.ends_with("/test.md"), "{sent_uri}");
    let init = std::fs::read_to_string(fx.ctl.join("init.json")).unwrap();
    assert!(init.contains("\"linkSupport\": true"), "{init}");
    assert!(!init.contains("dynamicRegistration"), "{init}");

    let picker = frame_text(&fx.app.render_frame(80, 24));
    assert!(picker.contains("L2:C3"), "{picker}");
    assert!(!picker.contains("beta"), "no content before selection");

    step(&mut fx.app, Some("enter"));
    let overlay = fx.app.lsp_definition_overlay.as_ref().expect("still open");
    assert!(overlay
        .preview_lines()
        .iter()
        .any(|l| l.contains("\u{1F600}beta")));
    let shown = frame_text(&fx.app.render_frame(80, 24));
    assert!(shown.contains("on-disk snapshot"), "{shown}");
    assert!(shown.contains("beta"));
    assert_eq!(
        snapshot(&fx.app),
        before,
        "selection must not touch the document"
    );

    step(&mut fx.app, Some("esc"));
    assert!(fx.app.lsp_definition_overlay.is_none());
    assert_eq!(
        snapshot(&fx.app),
        before,
        "cancel restores the unchanged editor"
    );
    assert_eq!(std::fs::read(fx.doc_path()).unwrap(), doc_disk);
    assert_eq!(
        std::fs::read(fx.dir.path().join("target.md")).unwrap(),
        target_disk
    );
}

// traceability: untraced - post-v1 R935-LSP2-01 roadmap slice (#666): unsupported, unconfigured and revoked execution is bounded and nonfatal
// mutant: LspClient::request_definition: send the request without checking definitionProvider
#[test]
fn r935_lsp2_01_unsupported_unconfigured_and_revoked_execution_is_bounded_and_nonfatal() {
    // Server without the capability: no request leaves the client.
    if let Some(mut fx) = DefFixture::new("hello\n", false) {
        let before = snapshot(&fx.app);
        fx.invoke_via_palette();
        let note = fx.app.notification.clone().unwrap_or_default();
        assert!(note.contains("LSP definition unavailable"), "{note}");
        assert!(note.contains("definition support"), "{note}");
        assert!(fx.app.lsp_definition_overlay.is_none());
        assert!(!fx.app.lsp_client.has_pending_definition());
        assert!(fx.requests().is_empty());
        assert_eq!(snapshot(&fx.app), before);
    }
    // No configured server at all.
    let (mut app, _dir) = create_test_app("hello\n");
    let before = snapshot(&app);
    step(&mut app, Some("ctrl+p"));
    app.command_palette.set_query("preview definition");
    step(&mut app, Some("enter"));
    let note = app.notification.clone().unwrap_or_default();
    assert!(note.contains("LSP definition unavailable"), "{note}");
    assert!(app.lsp_client.sent_messages().is_empty());
    assert_eq!(snapshot(&app), before);
    // Revoked capability is refused by the shared palette validation before any LSP code runs.
    let mut palette = editxr_core::command_palette::CommandPalette::new();
    palette.open(editxr_core::command_palette::PaletteContext::default());
    palette.set_query("preview definition");
    let err = palette.execute_selected().expect_err("capability revoked");
    assert!(err.contains("read_document"), "{err}");
}

// traceability: untraced - post-v1 R935-LSP2-02 roadmap slice (#666): result shapes, order and bounds
// mutant: parse_definition_result: raise MAX_LSP_DEFINITION_TARGETS check to allow 33 entries
// mutant: parse_definition_entry: accept a reversed range or a LocationLink selection outside its target range
#[test]
#[allow(clippy::too_many_lines)]
fn r935_lsp2_02_result_shapes_and_bounds_are_normalized_without_a_false_target() {
    let Some(mut fx) = DefFixture::new("hello\n", true) else {
        return;
    };
    fx.dir.write("a.md", b"one\n");
    fx.dir.write("b.md", b"two\n");
    let a = fx.loc("a.md", 0, 0, 3);
    let b = fx.loc("b.md", 0, 1, 2);
    let a_uri = fx.uri_of("a.md");
    let link = |_name: &str, sel: (u32, u32), full: (u32, u32)| {
        format!(
            "{{\"targetUri\":\"{}\",\"targetRange\":{{\"start\":{{\"line\":0,\"character\":{}}},\"end\":{{\"line\":0,\"character\":{}}}}},\"targetSelectionRange\":{{\"start\":{{\"line\":0,\"character\":{}}},\"end\":{{\"line\":0,\"character\":{}}}}}}}",
            a_uri, full.0, full.1, sel.0, sel.1
        )
    };
    // Single Location.
    fx.respond_with(&a);
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    assert_eq!(
        fx.app
            .lsp_definition_overlay
            .as_ref()
            .unwrap()
            .targets()
            .len(),
        1
    );
    step(&mut fx.app, Some("esc"));
    // Location[] keeps server order.
    fx.respond_with(&format!("[{b},{a}]"));
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    let uris: Vec<_> = fx
        .app
        .lsp_definition_overlay
        .as_ref()
        .unwrap()
        .targets()
        .iter()
        .map(|t| t.uri.clone())
        .collect();
    assert_eq!(uris, vec![fx.uri_of("b.md"), fx.uri_of("a.md")]);
    step(&mut fx.app, Some("esc"));
    // LocationLink[] uses the selection range.
    fx.respond_with(&format!("[{}]", link("a.md", (1, 2), (0, 3))));
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    let t = fx.app.lsp_definition_overlay.as_ref().unwrap().targets()[0].clone();
    assert_eq!((t.start_char, t.end_char), (1, 2));
    step(&mut fx.app, Some("esc"));
    // null shows no definition.
    fx.respond_with("null");
    fx.invoke_via_palette();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fx
        .app
        .notification
        .as_deref()
        .unwrap_or("")
        .contains("no definition")
        && Instant::now() < deadline
    {
        fx.app.poll_lsp();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fx.app.lsp_definition_overlay.is_none());
    assert!(fx
        .app
        .notification
        .as_deref()
        .unwrap_or("")
        .contains("no definition"));
    // 32 distinct entries fit, 33 are refused with a size notice and no picker.
    let many = |n: usize| {
        let entries: Vec<_> = (0..u32::try_from(n).unwrap())
            .map(|i| fx.loc("a.md", 0, i, i + 1))
            .collect();
        format!("[{}]", entries.join(","))
    };
    let at_limit = many(MAX_LSP_DEFINITION_TARGETS);
    let over_limit = many(MAX_LSP_DEFINITION_TARGETS + 1);
    fx.respond_with(&at_limit);
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    assert_eq!(
        fx.app
            .lsp_definition_overlay
            .as_ref()
            .unwrap()
            .targets()
            .len(),
        32
    );
    step(&mut fx.app, Some("esc"));
    fx.respond_with(&over_limit);
    fx.invoke_via_palette();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fx
        .app
        .notification
        .as_deref()
        .unwrap_or("")
        .contains("size limit")
        && Instant::now() < deadline
    {
        fx.app.poll_lsp();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fx.app.lsp_definition_overlay.is_none());
    assert!(fx
        .app
        .notification
        .as_deref()
        .unwrap_or("")
        .contains("size limit"));
    // Pure normalization: reversed ranges and out-of-range link selections refuse.
    let parse = |s: &str| parse_definition_result(Some(&JsonValue::parse(s).unwrap()));
    let reversed = a.replace("\"character\":0", "\"character\":9");
    assert!(parse(&format!("[{reversed}]")).is_err());
    assert!(parse(&format!("[{}]", link("a.md", (0, 9), (0, 3)))).is_err());
    assert!(parse(&format!("[{}]", link("a.md", (0, 1), (2, 3)))).is_err());
    assert!(parse("[1]").is_err());
    assert!(parse("\"x\"").is_err());
    assert_eq!(parse("null").unwrap().len(), 0);
}

fn pv_definition_location(uri: &str, coords: [u32; 4]) -> String {
    let [sl, sc, el, ec] = coords;
    format!(
        r#"{{"uri":"{uri}","range":{{"start":{{"line":{sl},"character":{sc}}},"end":{{"line":{el},"character":{ec}}}}}}}"#
    )
}

fn pv_definition_link(uri: &str) -> String {
    format!(
        r#"{{"targetUri":"{uri}","targetRange":{{"start":{{"line":0,"character":0}},"end":{{"line":9,"character":9}}}},"targetSelectionRange":{{"start":{{"line":1,"character":2}},"end":{{"line":3,"character":4}}}}}}"#
    )
}

fn pv_parse_definitions(json: &str) -> Result<Vec<LspDefinitionTarget>, String> {
    parse_definition_result(Some(&JsonValue::parse(json).expect("valid fixture JSON")))
}

// traceability: untraced - post-v1 PV-LSPDEDUP-01/02 (#666): stable normalized equality; no v1 manifest amendment authorized.
// mutant: parse_definition_result: keep every target, or sort/reverse the unique targets.
#[test]
fn pv_lspdedup_stable_normalization_and_empty_single_controls() {
    let a = pv_definition_location("file:///z.md", [1, 2, 3, 4]);
    let b = pv_definition_location("file:///a.md", [1, 2, 3, 4]);
    let link = pv_definition_link("file:///a.md");
    let expected = vec![
        LspDefinitionTarget {
            uri: "file:///z.md".to_owned(),
            start_line: 1,
            start_char: 2,
            end_line: 3,
            end_char: 4,
        },
        LspDefinitionTarget {
            uri: "file:///a.md".to_owned(),
            start_line: 1,
            start_char: 2,
            end_line: 3,
            end_char: 4,
        },
    ];
    assert_eq!(
        pv_parse_definitions(&format!("[{a},{b},{a},{link}]")).unwrap(),
        expected
    );
    assert_eq!(
        pv_parse_definitions(&format!("[{link},{b},{a}]")).unwrap(),
        vec![expected[1].clone(), expected[0].clone()]
    );
    for empty in ["null", "[]"] {
        assert_eq!(pv_parse_definitions(empty).unwrap(), Vec::new());
    }
    assert_eq!(parse_definition_result(None).unwrap(), Vec::new());
    assert_eq!(pv_parse_definitions(&a).unwrap(), vec![expected[0].clone()]);
    assert_eq!(
        pv_parse_definitions(&format!("[{a}]")).unwrap(),
        vec![expected[0].clone()]
    );
}

// traceability: untraced - post-v1 PV-LSPDEDUP-02 (#666): each coordinate and URI spelling contributes to equality.
// mutant: parse_definition_result: deduplicate by URI alone, ignoring nonidentical ranges.
#[test]
fn pv_lspdedup_retains_each_endpoint_and_literal_uri_difference() {
    let uri = "file:///a.md";
    let coords = [
        [1, 2, 3, 4],
        [2, 2, 3, 4],
        [1, 3, 3, 4],
        [1, 2, 4, 4],
        [1, 2, 3, 5],
    ];
    let mut entries: Vec<_> = coords
        .iter()
        .map(|c| pv_definition_location(uri, *c))
        .collect();
    // Parsing is not a filesystem/URI alias resolver: these remain literal strings.
    for alias in ["file:///A.md", "file:///%61.md", "file:///./a.md"] {
        entries.push(pv_definition_location(alias, coords[0]));
    }
    let expected: Vec<_> = entries
        .iter()
        .map(|e| pv_parse_definitions(e).unwrap().remove(0))
        .collect();
    let repeated = [entries.clone(), entries].concat();
    assert_eq!(
        pv_parse_definitions(&format!("[{}]", repeated.join(","))).unwrap(),
        expected
    );
}

// traceability: untraced - post-v1 PV-LSPDEDUP-03 (#666): raw cardinality and every entry validate before dedup success.
// mutant: parse_definition_result: remove raw count check, or return accumulated targets on a later parse error.
#[test]
fn pv_lspdedup_raw_limit_and_malformed_later_entries_refuse_atomically() {
    let a = pv_definition_location("file:///a.md", [1, 2, 3, 4]);
    let repeated = |n| format!("[{}]", vec![a.clone(); n].join(","));
    assert_eq!(
        pv_parse_definitions(&repeated(MAX_LSP_DEFINITION_TARGETS))
            .unwrap()
            .len(),
        1
    );
    let error = pv_parse_definitions(&repeated(MAX_LSP_DEFINITION_TARGETS + 1)).unwrap_err();
    assert!(error.contains("size limit"), "{error}");
    let bad_link = pv_definition_link("file:///a.md")
        .replace(r#""line":9,"character":9"#, r#""line":0,"character":0"#);
    for bad in [
        pv_definition_location("file:///a.md", [3, 4, 1, 2]),
        r#"{"uri":"file:///a.md"}"#.to_owned(),
        a.replace(r#""uri":"file:///a.md""#, r#""uri":null"#),
        bad_link,
    ] {
        let error = pv_parse_definitions(&format!("[{a},{a},{bad}]")).unwrap_err();
        assert!(error.contains("malformed"), "{error}");
    }
}

// traceability: untraced - post-v1 PV-LSPDEDUP-01/04 (#666): actual response/picker/preview route preserves editor state.
// mutant: parse_definition_result: retain duplicates or reverse the unique target list.
#[test]
fn pv_lspdedup_real_picker_preserves_order_preview_and_editor_state() {
    let mut fx = DefFixture::new("call()\n", true).expect("local Python fixture is required");
    fx.dir
        .write("z.md", b"zero\nzeta second\nthree\nfour five\n");
    fx.dir
        .write("a.md", b"alpha\nalpha second\nthree\nfour five\n");
    let a = pv_definition_location(&fx.uri_of("z.md"), [1, 2, 3, 4]);
    let b = pv_definition_location(&fx.uri_of("a.md"), [1, 2, 3, 4]);
    let link = pv_definition_link(&fx.uri_of("a.md"));
    // A nonempty selection and dirty history make preservation assertions non-vacuous.
    step(&mut fx.app, Some("X"));
    fx.app.selection_anchor_row = Some(0);
    fx.app.selection_anchor_col = Some(0);
    let before = snapshot(&fx.app);
    assert_ne!(before.revision, before.saved, "fixture has unsaved history");
    let disk = std::fs::read(fx.doc_path()).unwrap();
    fx.respond_with(&format!("[{a},{b},{a},{link}]"));
    fx.invoke_via_palette();
    assert!(fx.wait_overlay(), "{:?}", fx.app.notification);
    let overlay = fx.app.lsp_definition_overlay.as_ref().unwrap();
    let uris: Vec<_> = overlay.targets().iter().map(|t| t.uri.clone()).collect();
    assert_eq!(uris, vec![fx.uri_of("z.md"), fx.uri_of("a.md")]);
    assert_eq!(
        overlay.render_lines().len(),
        3,
        "title plus exactly two picker rows"
    );
    assert_eq!(fx.requests().len(), 1);
    step(&mut fx.app, Some("down"));
    step(&mut fx.app, Some("enter"));
    let overlay = fx.app.lsp_definition_overlay.as_ref().unwrap();
    assert_eq!(overlay.selected(), 1);
    assert!(overlay
        .preview_lines()
        .iter()
        .any(|line| line.contains("alpha second")));
    assert!(overlay.preview_lines().len() <= MAX_LSP_PREVIEW_LINES);
    step(&mut fx.app, Some("Y"));
    assert_eq!(
        snapshot(&fx.app),
        before,
        "read-only picker swallowed editing"
    );
    step(&mut fx.app, Some("esc"));
    assert_eq!(snapshot(&fx.app), before);
    assert_eq!(std::fs::read(fx.doc_path()).unwrap(), disk);
}

// traceability: untraced - post-v1 PV-LSPDEDUP-03/04 (#666): malformed/oversized duplicate responses never publish a partial picker.
// mutant: parse_definition_result: skip raw limit or silently discard an invalid later entry.
#[test]
fn pv_lspdedup_real_refusal_does_not_publish_partial_targets() {
    let mut fx = DefFixture::new("call()\n", true).expect("local Python fixture is required");
    fx.dir.write("a.md", b"one\n");
    let a = fx.loc("a.md", 0, 0, 1);
    fx.respond_with(&a);
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    step(&mut fx.app, Some("esc"));
    let before = snapshot(&fx.app);
    let bad_link = pv_definition_link(&fx.uri_of("a.md"))
        .replace(r#""line":9,"character":9"#, r#""line":0,"character":0"#);
    for (response, reason) in [
        (
            format!(
                "[{}]",
                vec![a.clone(); MAX_LSP_DEFINITION_TARGETS + 1].join(",")
            ),
            "size limit",
        ),
        (format!("[{a},{a},{bad_link}]"), "malformed"),
    ] {
        fx.app.notification = None;
        fx.respond_with(&response);
        fx.invoke_via_palette();
        fx.wait_until(|app| !app.lsp_client.has_pending_definition());
        assert!(
            !fx.app.lsp_client.has_pending_definition(),
            "response completed"
        );
        let note = fx.app.notification.as_deref().unwrap_or("");
        assert!(note.contains("refused") && note.contains(reason), "{note}");
        assert!(fx.app.lsp_definition_overlay.is_none());
        assert!(fx.app.lsp_client.take_definition_result().is_none());
        assert_eq!(snapshot(&fx.app), before);
    }
}

// traceability: untraced - post-v1 PV-LSPDEDUP-04 (#666): duplicate responses still require the current request/document/revision.
// mutant: LspClient::handle_definition_response: drop revision or URI identity checks.
#[test]
fn pv_lspdedup_duplicate_responses_keep_stale_identity_fences() {
    let mut fx = DefFixture::new("call()\n", true).expect("local Python fixture is required");
    fx.dir.write("a.md", b"one\n");
    fx.go_silent();
    let a = fx.loc("a.md", 0, 0, 1);
    let response = format!("[{a},{a}]");
    let before = snapshot(&fx.app);
    let path = fx.doc_path();
    let rev = fx.app.editor_state.document.revision();
    for (current_path, current_rev) in [
        (path.clone(), BufferRevision::from_u64(rev.get() + 1)),
        (fx.dir.path().join("a.md"), rev),
    ] {
        fx.invoke_via_palette();
        let id = fx.last_definition_id();
        let _ = fx.app.lsp_client.handle_incoming_json(
            &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{response}}}"#),
            Some(&current_path),
            current_rev,
            |_| None,
        );
        assert!(fx.app.lsp_client.take_definition_result().is_none());
        fx.app.poll_lsp();
        assert!(fx.app.lsp_definition_overlay.is_none());
    }
    fx.invoke_via_palette();
    let old = fx.last_definition_id();
    fx.invoke_via_palette();
    let current = fx.last_definition_id();
    assert_ne!(old, current);
    assert!(fx.feed(old, &response).is_none());
    assert!(fx.app.lsp_client.has_pending_definition());
    assert!(fx.app.lsp_client.take_definition_result().is_none());
    assert!(fx.feed(current, &response).is_some());
    fx.app.poll_lsp();
    assert_eq!(
        fx.app
            .lsp_definition_overlay
            .as_ref()
            .unwrap()
            .targets()
            .len(),
        1
    );
    assert_eq!(snapshot(&fx.app), before);
}

// traceability: untraced - post-v1 R935-LSP2-03 roadmap slice (#666): canonical workspace and local-file restrictions
// mutant: resolve_definition_target: skip the canonical workspace-root containment check
// mutant: resolve_definition_target: accept a file: URI with a non-empty authority
#[cfg(unix)]
#[test]
fn r935_lsp2_03_targets_cannot_escape_the_captured_workspace() {
    let Some(mut fx) = DefFixture::new("hello\n", true) else {
        return;
    };
    let outside = ScratchDir::new("lsp2-outside");
    outside.write("secret.md", b"OUTSIDE-SECRET\n");
    std::os::unix::fs::symlink(
        outside.path().join("secret.md"),
        fx.dir.path().join("link.md"),
    )
    .unwrap();
    fx.dir.write("ok.md", b"fine\n");
    let range =
        "\"range\":{\"start\":{\"line\":0,\"character\":0},\"end\":{\"line\":0,\"character\":1}}";
    let uri_secret =
        super::lsp_client::file_uri_for(&outside.path().join("secret.md").canonicalize().unwrap());
    let cases = [
        (
            "file://evil.example/etc/passwd".to_owned(),
            "remote authority",
        ),
        ("http://example.com/x.md".to_owned(), "non-file scheme"),
        (fx.uri_of("ok.md").replace("ok.md", "missing.md"), "missing"),
        (fx.uri_of("ok.md").replace("ok.md", "nul%00.md"), "NUL"),
        (
            fx.uri_of("ok.md").replace("ok.md", "link.md"),
            "symlink escape",
        ),
        (uri_secret, "absolute outside path"),
        (
            format!(
                "{}/../{}",
                fx.uri_of("ok.md").trim_end_matches("/ok.md"),
                "x"
            ),
            "dotdot",
        ),
    ];
    let body = cases
        .iter()
        .map(|(u, _)| format!("{{\"uri\":\"{u}\",{range}}}"))
        .collect::<Vec<_>>()
        .join(",");
    fx.respond_with(&format!("[{body},{}]", fx.loc("ok.md", 0, 0, 1)));
    let before = snapshot(&fx.app);
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    for (idx, (_, why)) in cases.iter().enumerate() {
        step(&mut fx.app, Some("enter"));
        let ov = fx.app.lsp_definition_overlay.as_ref().unwrap();
        assert!(
            ov.preview_lines().is_empty(),
            "{why}: no content may render"
        );
        assert_eq!(ov.selected(), idx);
        let note = fx.app.notification.clone().unwrap_or_default();
        assert!(note.contains("LSP definition unavailable"), "{why}: {note}");
        let text = frame_text(&fx.app.render_frame(80, 24));
        assert!(!text.contains("OUTSIDE-SECRET"), "{why}");
        step(&mut fx.app, Some("down"));
    }
    // The in-workspace file still previews.
    step(&mut fx.app, Some("enter"));
    assert!(fx
        .app
        .lsp_definition_overlay
        .as_ref()
        .unwrap()
        .preview_lines()
        .iter()
        .any(|l| l.contains("fine")));
    assert_eq!(snapshot(&fx.app), before);
    // Unit-level boundary of the resolver.
    let root = fx.dir.path().canonicalize().unwrap();
    assert!(resolve_definition_target(&fx.uri_of("ok.md"), &root).is_ok());
    let remote = resolve_definition_target("file://localhost/etc/hosts", &root).unwrap_err();
    assert!(remote.contains("remote authority"), "{remote}");
    let scheme = resolve_definition_target("ftp://host/x", &root).unwrap_err();
    assert!(scheme.contains("not a local file"), "{scheme}");
    assert!(resolve_definition_target(&fx.uri_of("ok.md"), &root.join("sub")).is_err());
    // Explicit workspace root that does not contain the active file refuses the request itself.
    step(&mut fx.app, Some("esc"));
    fx.app.lsp_workspace_root = Some(outside.path().to_path_buf());
    fx.invoke_via_palette();
    let note = fx.app.notification.clone().unwrap_or_default();
    assert!(note.contains("outside the workspace root"), "{note}");
    assert!(fx.app.lsp_definition_overlay.is_none());
}

// traceability: untraced - post-v1 R935-LSP2-03/04 roadmap slice (#666): preview range validation, line/char bounds, same-document buffer capture, byte cap
// mutant: build_preview_lines: take 12 lines instead of MAX_LSP_PREVIEW_LINES or skip line truncation
// mutant: read_target_bounded: allow files over MAX_LSP_PREVIEW_READ_BYTES
#[test]
fn r935_lsp2_03_04_preview_is_bounded_sanitized_range_checked_and_labelled() {
    let Some(mut fx) = DefFixture::new("hello\n", true) else {
        return;
    };
    let long = format!("\u{1b}[31m{}\u{1b}[0m\u{7}\n", "x".repeat(2000));
    fx.dir.write("big.md", long.repeat(20).as_bytes());
    fx.dir.write("emoji.md", "\u{1F600}z\n".as_bytes());
    fx.dir.write("cap.md", &vec![b'a'; CAP_BYTES]);
    fx.dir.write("over.md", &vec![b'a'; CAP_BYTES + 1]);
    let esc_name = "esc\u{1b}[31mname.md";
    fx.dir.write(esc_name, b"named\n");
    let esc_uri = fx.uri_of("big.md").replace("big.md", "esc%1B%5B31mname.md");
    let cases = [
        fx.loc("big.md", 0, 0, 5),
        fx.loc("emoji.md", 0, 1, 2),   // inside the surrogate pair
        fx.loc("emoji.md", 0, 0, 9),   // end past the line
        fx.loc("emoji.md", 7, 0, 1),   // line past the file
        fx.loc("cap.md", 0, 0, 1),     // exactly at the byte cap
        fx.loc("over.md", 0, 0, 1),    // one byte over
        format!("{{\"uri\":\"{esc_uri}\",\"range\":{{\"start\":{{\"line\":0,\"character\":0}},\"end\":{{\"line\":0,\"character\":1}}}}}}"),
    ];
    fx.respond_with(&format!("[{}]", cases.join(",")));
    let before = snapshot(&fx.app);
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    // big.md: 11 lines, 1024 chars, no controls anywhere.
    step(&mut fx.app, Some("enter"));
    let lines = fx
        .app
        .lsp_definition_overlay
        .as_ref()
        .unwrap()
        .preview_lines()
        .to_vec();
    assert_eq!(lines.len(), MAX_LSP_PREVIEW_LINES);
    for l in &lines {
        let body = l.split_once("| ").unwrap().1;
        assert_eq!(
            body.chars().count(),
            MAX_LSP_PREVIEW_LINE_CHARS,
            "truncated to the cap"
        );
        assert!(!body.chars().any(char::is_control));
    }
    assert!(!frame_contains_escape_or_control(
        &fx.app.render_frame(80, 24)
    ));
    for (idx, expect) in [(1, "line"), (2, "line"), (3, "outside"), (5, "size limit")] {
        for _ in 0..idx - fx.app.lsp_definition_overlay.as_ref().unwrap().selected() {
            step(&mut fx.app, Some("down"));
        }
        step(&mut fx.app, Some("enter"));
        let ov = fx.app.lsp_definition_overlay.as_ref().unwrap();
        assert!(ov.preview_lines().is_empty(), "case {idx}");
        let note = fx.app.notification.clone().unwrap_or_default();
        assert!(note.contains(expect), "case {idx}: {note}");
    }
    // Exactly at the cap succeeds (one 1 MiB line, truncated for display).
    step(&mut fx.app, Some("up"));
    step(&mut fx.app, Some("enter"));
    let ov = fx.app.lsp_definition_overlay.as_ref().unwrap();
    assert_eq!(ov.selected(), 4);
    assert_eq!(ov.preview_lines().len(), 1);
    // Control characters in the path are stripped from the label and the file still resolves.
    for _ in 0..2 {
        step(&mut fx.app, Some("down"));
    }
    step(&mut fx.app, Some("enter"));
    let ov = fx.app.lsp_definition_overlay.as_ref().unwrap();
    assert!(ov.preview_lines().iter().any(|l| l.contains("named")));
    assert!(!frame_contains_escape_or_control(
        &fx.app.render_frame(80, 24)
    ));
    assert_eq!(snapshot(&fx.app), before);
    // Direct boundary: 11 lines of 3000 chars.
    let t = LspDefinitionTarget {
        uri: String::new(),
        start_line: 0,
        start_char: 0,
        end_line: 0,
        end_char: 0,
    };
    let text = format!("{}\n", "y".repeat(3000)).repeat(30);
    let out = build_preview_lines(text.as_bytes(), &t).unwrap();
    assert_eq!(out.len(), MAX_LSP_PREVIEW_LINES);
}

// traceability: untraced - post-v1 R935-LSP2-03 roadmap slice (#666): same-document preview uses the captured current buffer
// mutant: LspDefinitionOverlay::load_selected: read the active file from disk instead of the captured buffer
#[test]
fn r935_lsp2_03_same_document_preview_uses_the_current_buffer_not_disk() {
    let Some(mut fx) = DefFixture::new("hello world\n", true) else {
        return;
    };
    step(&mut fx.app, Some("Q"));
    let rev = fx.app.editor_state.document.revision();
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    fx.respond_with(&format!("[{}]", fx.loc("test.md", 0, 0, 1)));
    let disk = std::fs::read(fx.doc_path()).unwrap();
    let before = snapshot(&fx.app);
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    step(&mut fx.app, Some("enter"));
    let ov = fx.app.lsp_definition_overlay.as_ref().unwrap();
    assert!(
        ov.preview_lines()
            .iter()
            .any(|l| l.contains("Qhello world")),
        "{:?}",
        ov.preview_lines()
    );
    let text = frame_text(&fx.app.render_frame(80, 24));
    assert!(text.contains("current buffer"), "{text}");
    assert!(!text.contains("on-disk"));
    assert_eq!(snapshot(&fx.app), before);
    assert_eq!(
        std::fs::read(fx.doc_path()).unwrap(),
        disk,
        "no filesystem write"
    );
}

// traceability: untraced - post-v1 R935-LSP2-02/05 roadmap slice (#666): request/revision/uri join, supersession and context changes
// mutant: LspClient::handle_definition_response: skip the pending.revision != current_revision join
// mutant: LspClient::handle_definition_response: skip the URI join
// mutant: LspClient::request_definition: keep the superseded pending identity
#[test]
fn r935_lsp2_02_05_stale_superseded_and_context_changed_responses_are_discarded() {
    let Some(fx) = DefFixture::new("hello\n", true) else {
        return;
    };
    stale_superseded_and_context_changed_body(fx);
}

// traceability: untraced - post-v1 R935-LSP2-02/05 roadmap slice (#666): the join holds when the document is opened through a symlinked temp root
// mutant: DefFixture::doc_path: return the non-canonical session path
// mutant: EditorApp::request_lsp_definition: pass the session path instead of the canonical path key
#[cfg(unix)]
#[test]
fn r935_lsp2_02_05_joins_hold_under_a_symlinked_temp_root() {
    let Some(fx) = DefFixture::new_symlinked("hello\n", true) else {
        return;
    };
    assert_ne!(
        fx.app.session.path(),
        fx.app.session.path().canonicalize().unwrap().as_path(),
        "fixture must open the document through a symlink"
    );
    stale_superseded_and_context_changed_body(fx);
}

// traceability: untraced - post-v1 R935-LSP2-03 roadmap slice (#666): workspace capture canonicalizes both sides, containment still refuses escapes
// mutant: capture_workspace: skip canonicalizing the document path
// mutant: capture_workspace: skip the starts_with containment check
// mutant: capture_workspace: use the explicit root without canonicalizing
#[cfg(unix)]
#[test]
fn r935_lsp2_03_capture_workspace_canonicalizes_symlinked_paths_and_keeps_containment() {
    let real = ScratchDir::new("lsp-cap-real");
    let outside = ScratchDir::new("lsp-cap-out");
    let outer = ScratchDir::new("lsp-cap-link");
    real.write("a.md", b"x\n");
    outside.write("b.md", b"y\n");
    let link = outer.path().join("via");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    let canon_root = real.path().canonicalize().unwrap();
    // Implicit root and explicit root, both reached through the symlink.
    let (root, doc) = super::lsp_client::capture_workspace(None, &link.join("a.md")).unwrap();
    assert_eq!(root, canon_root);
    assert_eq!(doc, canon_root.join("a.md"));
    let (root, doc) =
        super::lsp_client::capture_workspace(Some(&link), &link.join("a.md")).unwrap();
    assert_eq!(root, canon_root);
    assert_eq!(doc, canon_root.join("a.md"));
    // A symlink inside the root that points outside is still refused.
    std::os::unix::fs::symlink(outside.path().join("b.md"), real.path().join("esc.md")).unwrap();
    let err = super::lsp_client::capture_workspace(Some(&link), &link.join("esc.md")).unwrap_err();
    assert!(err.contains("outside"), "{err}");
    // A document outside an explicit root is refused.
    let err = super::lsp_client::capture_workspace(Some(&link), &outside.path().join("b.md"))
        .unwrap_err();
    assert!(err.contains("outside"), "{err}");
}

fn stale_superseded_and_context_changed_body(mut fx: DefFixture) {
    fx.dir.write("a.md", b"one\n");
    fx.go_silent();
    let ok = format!("[{}]", fx.loc("a.md", 0, 0, 1));
    let rev = fx.app.editor_state.document.revision();
    let path = fx.doc_path();

    // Revision join: a response judged against a different current revision is dropped.
    fx.invoke_via_palette();
    fx.wait_until(|app| {
        !app.lsp_client.sent_messages().is_empty() && app.lsp_client.has_pending_definition()
    });
    let id = fx.last_definition_id();
    let wrong_rev = BufferRevision::from_u64(rev.get() + 5);
    let _ = fx.app.lsp_client.handle_incoming_json(
        &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{ok}}}"),
        Some(&path),
        wrong_rev,
        |_| None,
    );
    assert!(
        fx.app.lsp_client.take_definition_result().is_none(),
        "revision join"
    );

    // URI join: a response judged against another document is dropped.
    fx.invoke_via_palette();
    let id = fx.last_definition_id();
    let other = fx.dir.path().join("a.md");
    let _ = fx.app.lsp_client.handle_incoming_json(
        &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{ok}}}"),
        Some(&other),
        rev,
        |_| None,
    );
    assert!(
        fx.app.lsp_client.take_definition_result().is_none(),
        "uri join"
    );

    // Supersession: only the newest request can complete.
    fx.invoke_via_palette();
    let first = fx.last_definition_id();
    fx.invoke_via_palette();
    let second = fx.last_definition_id();
    assert_ne!(first, second);
    assert!(fx.feed(first, &ok).is_none());
    assert!(
        fx.app.lsp_client.take_definition_result().is_none(),
        "superseded id"
    );
    assert!(
        fx.app.lsp_client.has_pending_definition(),
        "newest request stays pending"
    );
    assert!(fx.feed(second, &ok).is_some());
    fx.app.poll_lsp();
    assert!(
        fx.app.lsp_definition_overlay.is_some(),
        "newest id completes"
    );
    step(&mut fx.app, Some("esc"));

    // Edit while pending: the old response is ignored (and the revision moves on).
    fx.invoke_via_palette();
    let before_edit = fx.last_definition_id();
    step(&mut fx.app, Some("Z"));
    fx.app.poll_lsp();
    assert!(!fx.app.lsp_client.has_pending_definition());
    assert!(fx.feed(before_edit, &ok).is_none());
    fx.app.poll_lsp();
    assert!(fx.app.lsp_definition_overlay.is_none());

    // Close/reopen of the document retires the pending identity.
    let rev = fx.app.editor_state.document.revision();
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    fx.invoke_via_palette();
    let pending = fx.last_definition_id();
    fx.app.lsp_client.notify_document_closed(Some(&path));
    assert!(!fx.app.lsp_client.has_pending_definition());
    assert!(fx.feed(pending, &ok).is_none());
    fx.app.poll_lsp();
    assert!(fx.app.lsp_definition_overlay.is_none());
}

// traceability: untraced - post-v1 R935-LSP2-05 roadmap slice (#666): server restart and timeout retire the pending identity, editing stays responsive
// mutant: LspClient::check_timeouts_and_child_status: never retire an expired pending definition
// mutant: LspClient::start_server: keep the pending definition across a server restart
#[test]
fn r935_lsp2_05_timeout_and_server_restart_retire_pending_and_input_stays_responsive() {
    let Some(mut fx) = DefFixture::new("hello\n", true) else {
        return;
    };
    fx.dir.write("a.md", b"one\n");
    fx.go_silent();
    let ok = format!("[{}]", fx.loc("a.md", 0, 0, 1));
    // Injected deadline.
    fx.app.lsp_client.set_definition_timeout(Duration::ZERO);
    fx.invoke_via_palette();
    let id = fx.last_definition_id();
    fx.app.poll_lsp();
    assert!(!fx.app.lsp_client.has_pending_definition());
    assert!(
        fx.app
            .notification
            .as_deref()
            .unwrap_or("")
            .contains("timed out"),
        "{:?}",
        fx.app.notification
    );
    assert!(fx.feed(id, &ok).is_none(), "late response ignored");
    fx.app.poll_lsp();
    assert!(fx.app.lsp_definition_overlay.is_none());
    // Input is still responsive and edits the document normally.
    let rev0 = fx.app.editor_state.document.revision();
    step(&mut fx.app, Some("k"));
    assert!(fx.app.editor_state.document.revision() > rev0);
    // Server restart: a new server generation drops the old identity.
    fx.app
        .lsp_client
        .set_definition_timeout(Duration::from_secs(2));
    let rev = fx.app.editor_state.document.revision();
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    fx.invoke_via_palette();
    let old = fx.last_definition_id();
    let spec = crate::config_loader::LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/usr/bin/python3"),
        args: vec![
            "-u".to_owned(),
            fx.dir
                .path()
                .join("fake_definition_server.py")
                .display()
                .to_string(),
            fx.ctl.display().to_string(),
        ],
        transport: String::new(),
    };
    let text = String::from_utf8_lossy(&fx.app.document_bytes()).into_owned();
    let path = fx.doc_path();
    fx.app
        .lsp_client
        .start_server(&spec, ConfigSourceLayer::User, &path, rev, &text)
        .expect("restart");
    assert!(!fx.app.lsp_client.has_pending_definition());
    assert!(fx.feed(old, &ok).is_none());
    assert!(fx.app.lsp_client.take_definition_result().is_none());
}

// traceability: untraced - post-v1 R935-LSP2-04 roadmap slice (#666): overlay owns navigation, swallows mutating keys, preserves all document state
// mutant: EditorApp::try_lsp_definition_key: return false for keys other than esc/up/down/enter so typing reaches the document
#[test]
fn r935_lsp2_04_overlay_swallows_mutating_keys_and_preserves_document_state() {
    let Some(mut fx) = DefFixture::new("hello\n", true) else {
        return;
    };
    fx.dir.write("a.md", b"one\ntwo\n");
    fx.respond_with(&format!(
        "[{},{}]",
        fx.loc("a.md", 0, 0, 1),
        fx.loc("a.md", 1, 0, 1)
    ));
    step(&mut fx.app, Some("x"));
    step(&mut fx.app, Some("y"));
    step(&mut fx.app, Some("ctrl+z"));
    let rev = fx.app.editor_state.document.revision();
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    let before = snapshot(&fx.app);
    assert!(before.history.can_redo(), "undo history exercised");
    fx.invoke_via_palette();
    assert!(fx.wait_overlay());
    for key in [
        "a",
        "Z",
        "space",
        "backspace",
        "delete",
        "enter",
        "ctrl+z",
        "ctrl+y",
        "ctrl+s",
        "tab",
        "left",
        "home",
        "ctrl+k",
    ] {
        step(&mut fx.app, Some(key));
        assert!(
            fx.app.lsp_definition_overlay.is_some(),
            "{key} must not close the overlay"
        );
        assert_eq!(
            snapshot(&fx.app),
            before,
            "{key} must not change any document state"
        );
    }
    assert!(fx.app.modal_owns_input());
    step(&mut fx.app, Some("down"));
    assert_eq!(
        fx.app.lsp_definition_overlay.as_ref().unwrap().selected(),
        1
    );
    step(&mut fx.app, Some("esc"));
    assert!(fx.app.lsp_definition_overlay.is_none());
    assert_eq!(
        snapshot(&fx.app),
        before,
        "Escape restores the prior editor view and selection"
    );
}

// traceability: untraced - post-v1 R935-LSP2-01 roadmap slice (#666): palette catalog entry
// mutant: command_palette: register lsp.definition with a default keybinding or without read_document
#[test]
fn r935_lsp2_palette_lists_definition_preview_without_keybinding() {
    let mut palette = editxr_core::command_palette::CommandPalette::new();
    palette.open(editxr_core::command_palette::PaletteContext {
        active_capabilities: vec!["read_document".to_owned()],
        ..editxr_core::command_palette::PaletteContext::default()
    });
    palette.set_query("LSP: Preview Definition");
    let cmd = palette.selected_command().expect("lsp.definition listed");
    assert_eq!(cmd.id, "lsp.definition");
    assert_eq!(cmd.title, "LSP: Preview Definition");
    assert_eq!(cmd.keybinding, None);
    assert_eq!(cmd.required_capability.as_deref(), Some("read_document"));
    assert_eq!(palette.execute_selected().as_deref(), Ok("lsp.definition"));
}

fn definition_target_at(
    uri: &str,
    line: u32,
    start_char: u32,
    end_char: u32,
) -> LspDefinitionTarget {
    LspDefinitionTarget {
        uri: uri.to_owned(),
        start_line: line,
        start_char,
        end_line: line,
        end_char,
    }
}

// traceability: untraced - r1062-661-lsp-definition-picker-home-end (R1062-661-LSPDEF-01, R1062-661-LSPDEF-02, R1062-661-LSPDEF-04, #661): Home and End in the open LSP Preview Definition picker select the first (0) and last (targets.len().saturating_sub(1)) definition target while keeping the picker open and respecting lsp_picker_owns_input.
// mutant: crates/editxr-app/src/editor/lsp_client.rs::LspDefinitionOverlay::select_first, LspDefinitionOverlay::select_last, and crates/editxr-app/src/editor.rs::try_lsp_definition_key (home selects index 1, end selects index 0, end closes the picker, or end steals keys when the command palette is open above the picker or the viewport is too small).
#[test]
fn r1062_661_lspdef_01_04_home_and_end_select_first_and_last_definition_target() {
    let (mut app, dir) = create_test_app("alpha\nbeta\ngamma\ndelta\n");
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    let uri = format!("file://{}", doc_path.display());
    let rev = app.editor_state.document.revision();

    let mut overlay = LspDefinitionOverlay::new(LspDefinitionResult {
        revision: rev,
        workspace_root: workspace_root.clone(),
        doc_path: doc_path.clone(),
        targets: vec![
            definition_target_at(&uri, 0, 0, 5),
            definition_target_at(&uri, 1, 0, 4),
            definition_target_at(&uri, 2, 0, 5),
            definition_target_at(&uri, 3, 0, 5),
        ],
    });
    overlay.move_selection(true);
    assert_eq!(overlay.selected(), 1);
    app.lsp_definition_overlay = Some(overlay);

    app.handle_key("end");
    let ov_end = app
        .lsp_definition_overlay
        .as_ref()
        .expect("LSP Preview Definition picker stays open after End");
    assert_eq!(ov_end.selected(), 3);
    assert!(
        ov_end.preview_lines().is_empty(),
        "End must not load a preview before Enter"
    );
    let lines_end = ov_end.render_lines();
    assert!(lines_end[4].starts_with("> L4:C1 "), "{lines_end:?}");
    assert!(lines_end[1].starts_with("  L1:C1 "), "{lines_end:?}");

    app.handle_key("home");
    let ov_home = app
        .lsp_definition_overlay
        .as_ref()
        .expect("LSP Preview Definition picker stays open after Home");
    assert_eq!(ov_home.selected(), 0);
    assert!(
        ov_home.preview_lines().is_empty(),
        "Home must not load a preview before Enter"
    );
    let lines_home = ov_home.render_lines();
    assert!(lines_home[1].starts_with("> L1:C1 "), "{lines_home:?}");
    assert!(lines_home[4].starts_with("  L4:C1 "), "{lines_home:?}");

    // AUD-SURFACE-01: when the command palette covers the picker, Home and End do not act on the definition picker.
    app.open_command_palette();
    assert!(app.command_palette.is_open());
    assert!(!app.lsp_picker_owns_input());
    app.handle_key("end");
    assert_eq!(
        app.lsp_definition_overlay.as_ref().unwrap().selected(),
        0,
        "End must not steal input when command palette is open above the definition picker"
    );
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    assert!(app.lsp_definition_overlay.is_some());

    // AUD-SURFACE-04: when the viewport is too small to draw the overlay, Home and End do not act on the definition picker.
    app.viewport = (9, 2);
    assert!(!app.lsp_picker_owns_input());
    app.handle_key("end");
    assert_eq!(
        app.lsp_definition_overlay.as_ref().unwrap().selected(),
        0,
        "End must not act on the definition picker when viewport is too small to draw it"
    );
    app.viewport = (80, 24);
    assert!(app.lsp_picker_owns_input());
    app.handle_key("end");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 3);

    // Single-target and empty-target boundary checks on saturating_sub(1).
    for count in [0u32, 1] {
        let targets: Vec<_> = (0..count)
            .map(|i| definition_target_at(&uri, i, 0, 1))
            .collect();
        app.lsp_definition_overlay = Some(LspDefinitionOverlay::new(LspDefinitionResult {
            revision: rev,
            workspace_root: workspace_root.clone(),
            doc_path: doc_path.clone(),
            targets,
        }));
        app.handle_key("end");
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
        app.handle_key("home");
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    }
}

// traceability: untraced - r1062-661-lsp-definition-picker-home-end (R1062-661-LSPDEF-03, #661): pressing Enter after End or Home in the LSP Preview Definition picker loads the read-only preview for the highlighted last or first target.
// mutant: crates/editxr-app/src/editor/lsp_client.rs::LspDefinitionOverlay::select_last and LspDefinitionOverlay::select_first (end selects index 0 or home selects index 1 so Enter after End/Home loads the wrong target preview).
#[test]
fn r1062_661_lspdef_03_enter_after_end_loads_last_target_preview() {
    let (mut app, dir) =
        create_test_app("first target line\nsecond target line\nthird target line\n");
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    let uri = format!("file://{}", doc_path.display());
    let rev = app.editor_state.document.revision();

    app.lsp_definition_overlay = Some(LspDefinitionOverlay::new(LspDefinitionResult {
        revision: rev,
        workspace_root,
        doc_path,
        targets: vec![
            definition_target_at(&uri, 0, 0, 5),
            definition_target_at(&uri, 1, 0, 6),
            definition_target_at(&uri, 2, 0, 5),
        ],
    }));

    app.handle_key("end");
    let ov_before_enter = app
        .lsp_definition_overlay
        .as_ref()
        .expect("picker stays open");
    assert_eq!(ov_before_enter.selected(), 2);
    assert!(ov_before_enter.preview_lines().is_empty());

    app.handle_key("enter");
    let ov_after_end = app
        .lsp_definition_overlay
        .as_ref()
        .expect("picker stays open with preview");
    assert_eq!(ov_after_end.selected(), 2);
    assert_eq!(
        ov_after_end.preview_lines(),
        &[
            String::from("    3 | third target line"),
            String::from("    4 | "),
        ]
    );
    let rendered_end = ov_after_end.render_lines();
    assert!(
        rendered_end
            .iter()
            .any(|l| l == "Preview (current buffer, read-only)"),
        "{rendered_end:?}"
    );
    assert!(
        rendered_end
            .iter()
            .any(|l| l == "    3 | third target line"),
        "{rendered_end:?}"
    );

    // Pressing Home moves the highlighted target index to 0 without reloading until Enter.
    app.handle_key("home");
    let ov_home_before_enter = app.lsp_definition_overlay.as_ref().unwrap();
    assert_eq!(ov_home_before_enter.selected(), 0);
    assert_eq!(
        ov_home_before_enter.preview_lines(),
        &[
            String::from("    3 | third target line"),
            String::from("    4 | "),
        ]
    );

    app.handle_key("enter");
    let ov_after_home = app.lsp_definition_overlay.as_ref().unwrap();
    assert_eq!(ov_after_home.selected(), 0);
    assert_eq!(
        ov_after_home.preview_lines().first().map(String::as_str),
        Some("    1 | first target line")
    );
}

// traceability: untraced - r1062-661-lsp-definition-picker-home-end (R1062-661-LSPDEF-04, #661): pressing Home, End, and Esc in the open LSP Preview Definition picker leaves document bytes, caret position, selection, buffer revision, and undo history untouched.
// mutant: crates/editxr-app/src/editor.rs::try_lsp_definition_key (failing to consume home or end in try_lsp_definition_key or mutating caret, selection, document bytes, revision, or undo history).
#[test]
fn r1062_661_lspdef_04_home_and_end_in_open_picker_leave_document_and_caret_untouched() {
    let (mut app, dir) = create_test_app("alpha beta\ngamma delta\n");
    app.handle_key("x");
    let workspace_root = dir.path().canonicalize().unwrap();
    let doc_path = app.session.resolved_path().canonicalize().unwrap();
    let uri = format!("file://{}", doc_path.display());

    app.cursor_row = 0;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let before = snapshot(&app);
    assert!(before.history.can_undo());

    app.lsp_definition_overlay = Some(LspDefinitionOverlay::new(LspDefinitionResult {
        revision: before.revision,
        workspace_root,
        doc_path,
        targets: vec![
            definition_target_at(&uri, 0, 0, 5),
            definition_target_at(&uri, 0, 6, 10),
            definition_target_at(&uri, 1, 0, 5),
        ],
    }));

    app.handle_key("end");
    let ov_end = app
        .lsp_definition_overlay
        .as_ref()
        .expect("picker stays open");
    assert_eq!(ov_end.selected(), 2);
    assert!(ov_end.preview_lines().is_empty());
    assert_eq!(snapshot(&app), before);

    app.handle_key("home");
    let ov_home = app
        .lsp_definition_overlay
        .as_ref()
        .expect("picker stays open");
    assert_eq!(ov_home.selected(), 0);
    assert!(ov_home.preview_lines().is_empty());
    assert_eq!(snapshot(&app), before);

    app.handle_key("esc");
    assert!(app.lsp_definition_overlay.is_none());
    assert_eq!(snapshot(&app), before);
}

// ---------------------------------------------------------------------------
// R935-LSP3 (#661): read-only document symbol outline picker.
// ---------------------------------------------------------------------------

use super::lsp_client::{
    parse_document_symbols, LspSymbolEntry, LspSymbolsOverlay, LspSymbolsResult,
    LSP_SYMBOLS_TIMEOUT, MAX_LSP_SYMBOLS, MAX_LSP_SYMBOL_DEPTH, MAX_LSP_SYMBOL_NAME_BYTES,
    MAX_LSP_SYMBOL_NAME_GRAPHEMES,
};

fn write_fake_symbols_server_script(dir: &ScratchDir) -> PathBuf {
    let script = dir.path().join("fake_symbols_server.py");
    let launch_token = issue_fixture_launch_token(&dir.path().join("ctl").join("ready"));
    let body = format!(
        r#"import json, os, pathlib, sys

ctl = sys.argv[1]
ready_file = pathlib.Path(ctl) / "ready"
ready_tmp = pathlib.Path(ctl) / "ready.tmp"
ready_tmp.write_text(f"{{os.getpid()}} {launch_token}\n")
ready_tmp.replace(ready_file)

def read_msg():
    headers = {{}}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('ascii', 'replace').strip()
        if not s:
            break
        if ':' in s:
            k, v = s.split(':', 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get('content-length', '0'))
    if n <= 0:
        return None
    return json.loads(sys.stdin.buffer.read(n).decode('utf-8', 'replace'))

def send_msg(obj):
    raw = json.dumps(obj).encode('utf-8')
    sys.stdout.buffer.write(f"Content-Length: {{len(raw)}}\r\n\r\n".encode('ascii') + raw)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method", "")
    if method == "initialize":
        caps = {{}} if os.path.exists(os.path.join(ctl, "nocap")) else {{"documentSymbolProvider": True}}
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": {{"capabilities": caps}}}})
    elif method == "textDocument/documentSymbol":
        with open(os.path.join(ctl, "requests.jsonl"), "a") as f:
            f.write(json.dumps(msg) + "\n")
        if os.path.exists(os.path.join(ctl, "crash")):
            sys.exit(0)
        if os.path.exists(os.path.join(ctl, "silent")):
            continue
        with open(os.path.join(ctl, "response.json")) as f:
            result = json.load(f)
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": result}})
    elif method == "shutdown":
        send_msg({{"jsonrpc": "2.0", "id": msg.get("id"), "result": None}})
    elif method == "exit":
        break
"#
    );
    std::fs::write(&script, body).expect("write fake symbols script");
    script
}

struct SymFixture {
    app: EditorApp,
    dir: ScratchDir,
    ctl: PathBuf,
}

impl SymFixture {
    fn new(text: &str, with_capability: bool) -> Option<Self> {
        if !Path::new("/usr/bin/python3").exists() {
            return None;
        }
        let (mut app, dir) = create_test_app(text);
        let script = write_fake_symbols_server_script(&dir);
        let ctl = dir.path().join("ctl");
        std::fs::create_dir_all(&ctl).unwrap();
        if !with_capability {
            std::fs::write(ctl.join("nocap"), b"").unwrap();
        }
        let home = dir.path().join("home");
        let user_cfg = home.join(".config/editxr/config.toml");
        std::fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &user_cfg,
            format!(
                "[lsp.markdown]\ncommand = \"/usr/bin/python3\"\nargs = [\"-u\", \"{}\", \"{}\"]\n",
                script.display(),
                ctl.display()
            ),
        )
        .unwrap();
        let env = ConfigEnv {
            os: "linux".to_owned(),
            home: Some(home),
            xdg_config_home: None,
            appdata: None,
        };
        let opts = OpenOptions {
            path: app.session.path().to_path_buf(),
            readonly: false,
            line: None,
            workspace_root: None,
        };
        let open_cfg = load_open_configuration(&opts, WorkspaceTrust::Restricted, &env);
        assert!(
            open_cfg.lsp_refusals.is_empty(),
            "{:?}",
            open_cfg.lsp_refusals
        );
        ensure_python_stdio_fixture_warmed();
        app.configure_lsp(&open_cfg);
        wait_for_controlled_stdio_server(&ctl.join("ready"), &mut app.lsp_client);
        let mut fx = Self { app, dir, ctl };
        fx.wait_until(|app| app.lsp_client.last_synced_revision.is_some());
        Some(fx)
    }

    fn wait_until(&mut self, done: impl Fn(&EditorApp) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(&self.app) && Instant::now() < deadline {
            self.app.poll_lsp();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn doc_path(&self) -> PathBuf {
        self.app
            .session
            .path()
            .canonicalize()
            .unwrap_or_else(|_| self.app.session.path().to_path_buf())
    }

    fn doc_uri(&self) -> String {
        super::lsp_client::file_uri_for(&self.doc_path().canonicalize().unwrap())
    }

    fn respond_with(&self, json: &str) {
        std::fs::write(self.ctl.join("response.json"), json).unwrap();
    }

    fn go_silent(&self) {
        std::fs::write(self.ctl.join("silent"), b"").unwrap();
    }

    fn invoke_via_palette(&mut self) {
        step(&mut self.app, Some("ctrl+p"));
        self.app.command_palette.set_query("document outline");
        step(&mut self.app, Some("enter"));
    }

    fn wait_picker(&mut self) -> bool {
        self.wait_until(|app| app.lsp_symbols_overlay.is_some());
        self.app.lsp_symbols_overlay.is_some()
    }

    fn requests(&self) -> Vec<JsonValue> {
        std::fs::read_to_string(self.ctl.join("requests.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| JsonValue::parse(l).unwrap())
            .collect()
    }

    fn wait_requests(&mut self) {
        let log = self.ctl.join("requests.jsonl");
        self.wait_until(|_| {
            std::fs::read_to_string(&log).is_ok_and(|text| text.lines().count() >= 1)
        });
    }

    fn last_symbols_id(&self) -> u64 {
        self.app
            .lsp_client
            .sent_messages()
            .iter()
            .rev()
            .filter_map(|m| JsonValue::parse(m).ok())
            .find(|m| {
                m.get("method").and_then(JsonValue::as_str) == Some("textDocument/documentSymbol")
            })
            .and_then(|m| m.get("id").and_then(JsonValue::as_u64))
            .expect("a documentSymbol request was sent")
    }

    fn feed_at(&mut self, id: u64, result: &str, rev: BufferRevision) -> Option<String> {
        let path = self.doc_path();
        self.app.lsp_client.handle_incoming_json(
            &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}"),
            Some(&path),
            rev,
            |_| None,
        )
    }

    fn feed(&mut self, id: u64, result: &str) -> Option<String> {
        let rev = self.app.editor_state.document.revision();
        self.feed_at(id, result, rev)
    }
}

fn range_json(line: u32, c0: u32, c1: u32) -> String {
    format!(
        "{{\"start\":{{\"line\":{line},\"character\":{c0}}},\"end\":{{\"line\":{line},\"character\":{c1}}}}}"
    )
}

/// One hierarchical `DocumentSymbol` object.
fn dsym(name: &str, kind: u32, line: u32, col: u32, children: &[String]) -> String {
    format!(
        "{{\"name\":{},\"kind\":{kind},\"range\":{},\"selectionRange\":{},\"children\":[{}]}}",
        JsonValue::String(name.to_owned()).serialize(),
        range_json(line, 0, col + 1),
        range_json(line, col, col + 1),
        children.join(",")
    )
}

/// One flat `SymbolInformation` object.
fn isym(name: &str, kind: u32, uri: &str, line: u32, col: u32) -> String {
    format!(
        "{{\"name\":{},\"kind\":{kind},\"location\":{{\"uri\":{},\"range\":{}}}}}",
        JsonValue::String(name.to_owned()).serialize(),
        JsonValue::String(uri.to_owned()).serialize(),
        range_json(line, col, col + 1)
    )
}

fn parse_syms(result: &str, uri: &str, lines: usize) -> (Vec<LspSymbolEntry>, bool) {
    let parsed = JsonValue::parse(result).unwrap();
    parse_document_symbols(Some(&parsed), uri, lines).expect("array result")
}

const OUTLINE_URI: &str = "file:///work/test.md";

// traceability: untraced - post-v1 R935-LSP3-01 roadmap slice (#661): palette route writes exactly one documentSymbol request and records its identity
// mutant: EditorApp::request_lsp_symbols: wire the palette action to the definition request or drop it
// mutant: LspClient::request_symbols: skip recording the pending identity after the write
#[test]
fn lsp_document_symbols_request_written_once_when_ready() {
    let Some(mut fx) = SymFixture::new("# one\n## two\n### three\n", true) else {
        return;
    };
    fx.go_silent();
    let before = snapshot(&fx.app);
    fx.invoke_via_palette();
    fx.wait_until(|app| app.lsp_client.has_pending_symbols());
    assert!(fx.app.lsp_client.has_pending_symbols());
    assert_eq!(
        fx.app.notification.as_deref(),
        Some("LSP: outline requested")
    );
    let id = fx.last_symbols_id();
    let sent: Vec<_> = fx
        .app
        .lsp_client
        .sent_messages()
        .iter()
        .filter(|m| m.contains("textDocument/documentSymbol"))
        .cloned()
        .collect();
    assert_eq!(sent.len(), 1, "exactly one request frame");
    let uri = fx.doc_uri();
    assert!(sent[0].contains(&uri), "{} vs {uri}", sent[0]);
    // The server-side log agrees: one request, nothing else.
    fx.wait_requests();
    assert_eq!(fx.requests().len(), 1);
    assert!(!fx.app.lsp_client.has_pending_definition());
    assert!(fx.app.lsp_symbols_overlay.is_none());
    // A matching response completes the identity and opens exactly one picker.
    let tree = dsym("one", 2, 0, 2, &[dsym("two", 12, 1, 3, &[])]);
    let notice = fx.feed(id, &format!("[{tree}]"));
    assert_eq!(notice.as_deref(), Some("LSP: 2 symbol(s)"));
    assert!(!fx.app.lsp_client.has_pending_symbols());
    fx.app.poll_lsp();
    assert!(fx.app.lsp_symbols_overlay.is_some());
    assert_eq!(snapshot(&fx.app), before, "the request never edits");
}

// traceability: untraced - post-v1 R935-LSP3-02 roadmap slice (#661): refusals send nothing and leave the document untouched
// mutant: LspClient::request_symbols: send the request without checking documentSymbolProvider
// mutant: LspClient::request_symbols: skip the pending-request refusal
// mutant: LspClient::request_symbols: skip the synchronized-revision refusal
#[test]
fn lsp_document_symbols_refused_without_provider_unsynced_or_pending() {
    // No documentSymbolProvider: nothing is written.
    if let Some(mut fx) = SymFixture::new("hello\n", false) {
        let before = snapshot(&fx.app);
        fx.invoke_via_palette();
        let note = fx.app.notification.clone().unwrap_or_default();
        assert!(note.contains("LSP outline unavailable"), "{note}");
        assert!(note.contains("document symbol support"), "{note}");
        assert!(fx.app.lsp_symbols_overlay.is_none());
        assert!(!fx.app.lsp_client.has_pending_symbols());
        assert!(fx.requests().is_empty());
        assert_eq!(snapshot(&fx.app), before);
    }
    let Some(mut fx) = SymFixture::new("hello\n", true) else {
        return;
    };
    fx.go_silent();
    // Unsynchronized: an edit that the client has not been told about yet.
    fx.app.handle_key("Q");
    let before = snapshot(&fx.app);
    fx.app.request_lsp_symbols();
    let note = fx.app.notification.clone().unwrap_or_default();
    assert!(note.contains("not synchronized"), "{note}");
    assert!(!fx.app.lsp_client.has_pending_symbols());
    assert_eq!(snapshot(&fx.app), before);
    let rev = fx.app.editor_state.document.revision();
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    // Pending: the second invocation sends nothing and keeps the first identity.
    fx.invoke_via_palette();
    fx.wait_until(|app| app.lsp_client.has_pending_symbols());
    let first = fx.last_symbols_id();
    let before = snapshot(&fx.app);
    fx.invoke_via_palette();
    let note = fx.app.notification.clone().unwrap_or_default();
    assert!(note.contains("already pending"), "{note}");
    assert_eq!(fx.last_symbols_id(), first, "no second request was sent");
    fx.wait_requests();
    assert_eq!(fx.requests().len(), 1);
    assert_eq!(snapshot(&fx.app), before);
}

// traceability: untraced - post-v1 R935-LSP3-03 roadmap slice (#661): both result shapes parse in pre-order with kind tags
// mutant: SymbolWalk::visit: accept a SymbolInformation whose location.uri is another document
// mutant: symbol_kind_tag: index the table with the raw kind instead of kind - 1
#[test]
fn lsp_document_symbols_parse_hierarchical_and_flat() {
    let tree = format!(
        "[{},{}]",
        dsym(
            "Outer",
            5,
            0,
            1,
            &[
                dsym("inner", 6, 1, 2, &[dsym("leaf", 13, 2, 3, &[])]),
                dsym("second", 12, 3, 0, &[])
            ]
        ),
        dsym("Tail", 99, 4, 0, &[])
    );
    let (syms, truncated) = parse_syms(&tree, OUTLINE_URI, 10);
    assert!(!truncated);
    let got: Vec<_> = syms
        .iter()
        .map(|s| (s.name.as_str(), s.kind, s.depth, s.line, s.character))
        .collect();
    assert_eq!(
        got,
        vec![
            ("Outer", "class", 1, 0, 1),
            ("inner", "meth", 2, 1, 2),
            ("leaf", "var", 3, 2, 3),
            ("second", "fn", 2, 3, 0),
            ("Tail", "?", 1, 4, 0),
        ],
        "pre-order, children after their parent, fixed kind tags with a fallback"
    );
    let flat = format!(
        "[{},{},{},{}]",
        isym("one", 12, OUTLINE_URI, 0, 0),
        isym("foreign", 12, "file:///elsewhere/other.md", 1, 0),
        isym("two", 13, OUTLINE_URI, 2, 4),
        isym("zero-kind", 0, OUTLINE_URI, 3, 0),
    );
    let (syms, _) = parse_syms(&flat, OUTLINE_URI, 10);
    let got: Vec<_> = syms
        .iter()
        .map(|s| (s.name.as_str(), s.kind, s.depth))
        .collect();
    assert_eq!(
        got,
        vec![("one", "fn", 1), ("two", "var", 1), ("zero-kind", "?", 1)],
        "the foreign URI entry is dropped, the rest keep their order"
    );
    // Dropped entries: bad or missing ranges, non-numeric positions, lines beyond the document.
    let bad = r#"[
        {"name":"no-range","kind":12},
        {"name":"bad-range","kind":12,"selectionRange":{"start":{"line":"1","character":0},"end":{"line":1,"character":1}}},
        {"name":"reversed","kind":12,"selectionRange":{"start":{"line":2,"character":5},"end":{"line":2,"character":1}}},
        {"name":"too-far","kind":12,"selectionRange":{"start":{"line":10,"character":0},"end":{"line":10,"character":1}}},
        {"name":"last-line","kind":12,"selectionRange":{"start":{"line":9,"character":0},"end":{"line":9,"character":1}}},
        42,
        {"name":"flat-bad","kind":12,"location":{"uri":"file:///work/test.md","range":{"start":{"line":0}}}}
    ]"#;
    let (syms, _) = parse_syms(bad, OUTLINE_URI, 10);
    let names: Vec<_> = syms.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["last-line"]);
    // Result shapes that are not arrays are refused; null and empty are an empty outline.
    for malformed in ["{\"name\":\"x\"}", "\"text\"", "7", "true"] {
        let parsed = JsonValue::parse(malformed).unwrap();
        assert!(
            parse_document_symbols(Some(&parsed), OUTLINE_URI, 10).is_err(),
            "{malformed}"
        );
    }
    assert_eq!(
        parse_document_symbols(None, OUTLINE_URI, 10).unwrap(),
        (Vec::new(), false)
    );
    assert_eq!(
        parse_document_symbols(Some(&JsonValue::Null), OUTLINE_URI, 10).unwrap(),
        (Vec::new(), false)
    );
}

// traceability: untraced - post-v1 R935-LSP3-03 roadmap slice (#661): count, depth and name bounds hold at their edges
// mutant: SymbolWalk::push: raise the symbol cap from 64 to 65
// mutant: SymbolWalk::visit: allow one more nesting level than MAX_LSP_SYMBOL_DEPTH
// mutant: clip_symbol_name: drop the 64-grapheme limit
// mutant: clip_symbol_name: drop the 256-byte limit
// mutant: SymbolWalk::push: never set the truncated flag
#[test]
fn lsp_document_symbols_bounds_64_entries_depth_4_names_64_256() {
    assert_eq!(MAX_LSP_SYMBOLS, 64);
    assert_eq!(MAX_LSP_SYMBOL_DEPTH, 4);
    assert_eq!(MAX_LSP_SYMBOL_NAME_GRAPHEMES, 64);
    assert_eq!(MAX_LSP_SYMBOL_NAME_BYTES, 256);
    // Counts: 0, 1, 64 are kept whole; 65 and 1000 keep 64 and report truncation.
    for (count, kept, truncated) in [
        (0usize, 0usize, false),
        (1, 1, false),
        (64, 64, false),
        (65, 64, true),
        (1000, 64, true),
    ] {
        let items: Vec<String> = (0..count)
            .map(|i| isym(&format!("s{i}"), 12, OUTLINE_URI, 0, 0))
            .collect();
        let (syms, was_truncated) = parse_syms(&format!("[{}]", items.join(",")), OUTLINE_URI, 4);
        assert_eq!(syms.len(), kept, "{count} symbols");
        assert_eq!(was_truncated, truncated, "{count} symbols");
        if kept > 0 {
            assert_eq!(
                syms[kept - 1].name,
                format!("s{}", kept - 1),
                "first 64 in order"
            );
        }
    }
    // The cap also holds for hierarchical results, children counting against it.
    let kids: Vec<String> = (0..70)
        .map(|i| dsym(&format!("k{i}"), 12, 1, 0, &[]))
        .collect();
    let (syms, truncated) = parse_syms(
        &format!("[{}]", dsym("root", 5, 0, 0, &kids)),
        OUTLINE_URI,
        4,
    );
    assert_eq!((syms.len(), truncated), (64, true));
    assert_eq!(syms[0].name, "root");
    // Depth: a chain of 5 keeps 4 and drops the fifth rather than flattening it.
    let chain = dsym(
        "d1",
        5,
        0,
        0,
        &[dsym(
            "d2",
            5,
            0,
            0,
            &[dsym(
                "d3",
                5,
                0,
                0,
                &[dsym("d4", 5, 0, 0, &[dsym("d5", 5, 0, 0, &[])])],
            )],
        )],
    );
    let (syms, truncated) = parse_syms(&format!("[{chain}]"), OUTLINE_URI, 4);
    let got: Vec<_> = syms.iter().map(|s| (s.name.as_str(), s.depth)).collect();
    assert_eq!(got, vec![("d1", 1), ("d2", 2), ("d3", 3), ("d4", 4)]);
    assert!(!truncated, "dropped deep symbols never count as truncation");
}

// traceability: untraced - post-v1 R935-LSP3-03 roadmap slice (#661): name clipping by graphemes and bytes without splitting clusters
// mutant: clip_symbol_name: drop the 64-grapheme limit
// mutant: clip_symbol_name: drop the 256-byte limit
#[test]
fn lsp_document_symbols_name_bounds_graphemes_and_bytes() {
    // Names: 64 graphemes survive, 65 are clipped to 64; clusters are never split.
    let name64 = "e\u{301}".repeat(64);
    let name65 = "e\u{301}".repeat(65);
    let (syms, _) = parse_syms(
        &format!(
            "[{},{}]",
            isym(&name64, 12, OUTLINE_URI, 0, 0),
            isym(&name65, 12, OUTLINE_URI, 0, 0)
        ),
        OUTLINE_URI,
        4,
    );
    assert_eq!(syms[0].name, name64);
    assert_eq!(
        syms[1].name, name64,
        "65th grapheme clipped, combining mark kept with its base"
    );
    // Graphemes alone bind for ASCII: 64 survive, the rest are clipped.
    let ascii64 = "a".repeat(64);
    let (syms, _) = parse_syms(
        &format!(
            "[{},{}]",
            isym(&ascii64, 12, OUTLINE_URI, 0, 0),
            isym(&"a".repeat(257), 12, OUTLINE_URI, 0, 0),
        ),
        OUTLINE_URI,
        4,
    );
    assert_eq!(syms[0].name, ascii64);
    assert_eq!(syms[1].name, ascii64, "65th grapheme clipped");
    // Bytes bind for wide clusters: 64 four-byte graphemes are exactly 256 bytes and survive;
    // 63 of them plus a 5-byte cluster is 257 bytes, so the last cluster is dropped whole.
    let emoji = "\u{1F600}";
    let name256 = emoji.repeat(64);
    let name257 = format!("{}e\u{301}\u{301}", emoji.repeat(63));
    let wide = "\u{4e2d}".repeat(64); // 192 bytes, 64 graphemes
    let (syms, _) = parse_syms(
        &format!(
            "[{},{},{}]",
            isym(&name256, 12, OUTLINE_URI, 0, 0),
            isym(&name257, 12, OUTLINE_URI, 0, 0),
            isym(&wide, 12, OUTLINE_URI, 0, 0),
        ),
        OUTLINE_URI,
        4,
    );
    assert_eq!(syms[0].name.len(), 256);
    assert_eq!(syms[0].name, name256);
    assert_eq!(
        syms[1].name,
        emoji.repeat(63),
        "no half grapheme at the byte cap"
    );
    assert_eq!(syms[1].name.len(), 252);
    assert_eq!(syms[2].name, wide);
    // Names cannot smuggle escapes or controls.
    let (syms, _) = parse_syms(
        &format!("[{}]", isym("a\u{1b}[31mb\u{7}c\nd", 12, OUTLINE_URI, 0, 0)),
        OUTLINE_URI,
        4,
    );
    assert!(
        !syms[0].name.chars().any(char::is_control),
        "{:?}",
        syms[0].name
    );
    // A name of only controls or blanks leaves nothing to show and is dropped.
    let (syms, _) = parse_syms(
        &format!("[{}]", isym("\u{7}\u{7}", 12, OUTLINE_URI, 0, 0)),
        OUTLINE_URI,
        4,
    );
    assert!(syms.is_empty());
}

// traceability: untraced - post-v1 R935-LSP3-04 roadmap slice (#661): late, mismatched, error, malformed and empty answers show no picker and retain nothing
// mutant: LspClient::handle_symbols_response: skip the pending.revision != current_revision join
// mutant: LspClient::handle_symbols_response: skip the URI join
// mutant: LspClient::request_symbols: keep a superseded identity
// mutant: LspClient::handle_symbols_response: store the result when the server answers with an error
#[test]
fn lsp_document_symbols_late_mismatched_error_malformed_empty_show_no_picker() {
    let Some(mut fx) = SymFixture::new("hello\nworld\n", true) else {
        return;
    };
    fx.go_silent();
    let ok = format!("[{}]", dsym("a", 12, 0, 0, &[]));
    let rev = fx.app.editor_state.document.revision();
    let path = fx.doc_path();
    let ask = |fx: &mut SymFixture| -> u64 {
        fx.invoke_via_palette();
        fx.wait_until(|app| app.lsp_client.has_pending_symbols());
        fx.last_symbols_id()
    };
    let no_picker = |fx: &mut SymFixture, why: &str| {
        assert!(
            fx.app.lsp_client.take_symbols_result().is_none(),
            "{why}: payload retained"
        );
        fx.app.poll_lsp();
        assert!(fx.app.lsp_symbols_overlay.is_none(), "{why}: picker shown");
        assert!(
            !fx.app.lsp_client.has_pending_symbols(),
            "{why}: still pending"
        );
    };

    // Revision join.
    let id = ask(&mut fx);
    let wrong = BufferRevision::from_u64(rev.get() + 5);
    assert!(fx.feed_at(id, &ok, wrong).is_none());
    no_picker(&mut fx, "revision mismatch");

    // URI join: judged against another document.
    let id = ask(&mut fx);
    let other = fx.dir.path().join("other.md");
    let _ = fx.app.lsp_client.handle_incoming_json(
        &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{ok}}}"),
        Some(&other),
        rev,
        |_| None,
    );
    no_picker(&mut fx, "uri mismatch");

    // Error response.
    let id = ask(&mut fx);
    let notice = fx.app.lsp_client.handle_incoming_json(
        &format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32603,\"message\":\"boom\\u001b[31m\"}}}}"
        ),
        Some(&path),
        rev,
        |_| None,
    );
    let notice = notice.unwrap_or_default();
    assert!(notice.contains("LSP outline failed: boom"), "{notice}");
    assert!(!notice.contains('\u{1b}'));
    no_picker(&mut fx, "error");

    // Malformed, empty and null results.
    for (result, expect) in [
        ("{\"name\":\"x\"}", "refused"),
        ("\"nope\"", "refused"),
        ("[]", "no symbols"),
        ("null", "no symbols"),
        ("[{\"name\":\"x\",\"kind\":12}]", "no symbols"),
    ] {
        let id = ask(&mut fx);
        let notice = fx.feed(id, result).unwrap_or_default();
        assert!(notice.contains(expect), "{result}: {notice}");
        no_picker(&mut fx, result);
    }

    // Supersession cannot happen (one pending request), and a late answer after the
    // deadline is ignored.
    fx.app.lsp_client.set_symbols_timeout(Duration::ZERO);
    let id = ask(&mut fx);
    fx.app.poll_lsp();
    assert!(!fx.app.lsp_client.has_pending_symbols());
    let note = fx.app.notification.clone().unwrap_or_default();
    assert!(note.contains("outline request timed out"), "{note}");
    assert!(fx.feed(id, &ok).is_none(), "late response ignored");
    no_picker(&mut fx, "late");
    assert_eq!(LSP_SYMBOLS_TIMEOUT, Duration::from_secs(2));
    fx.app.lsp_client.set_symbols_timeout(LSP_SYMBOLS_TIMEOUT);
    // A wrong id never completes the live request.
    let id = ask(&mut fx);
    assert!(fx.feed(id + 100, &ok).is_none());
    assert!(fx.app.lsp_client.has_pending_symbols());
    assert!(fx.app.lsp_client.take_symbols_result().is_none());
}

fn emoji_doc() -> String {
    // Line 0: a surrogate pair then text; line 1: CRLF with a pair mid-line; line 2: plain.
    "\u{1F600} alpha\r\nbeta \u{1F600}gamma\r\nlast\r\n".to_owned()
}

// traceability: untraced - post-v1 R935-LSP3-05 roadmap slice (#661): Enter moves the caret to the checked selection start through the real route
// mutant: EditorApp::jump_to_lsp_symbol: use the UTF-16 character as a UTF-8 byte column
// mutant: checked_utf16_to_utf8_or_clamp: return the line length including the CR for a column past the end
// mutant: EditorApp::try_lsp_symbols_key: leave the picker open after Enter
#[test]
fn lsp_document_symbols_enter_jumps_utf16_selection_start_on_char_boundary() {
    let text = emoji_doc();
    let Some(mut fx) = SymFixture::new(&text, true) else {
        return;
    };
    let tree = [
        dsym("A", 12, 0, 3, &[]),
        dsym("B", 12, 1, 7, &[]),
        dsym("C", 12, 1, 99, &[]),
        dsym("D", 12, 1, 6, &[]),
        dsym("E", 12, 2, 0, &[]),
    ];
    fx.respond_with(&format!("[{}]", tree.join(",")));
    let before = snapshot(&fx.app);
    fx.invoke_via_palette();
    assert!(fx.wait_picker(), "{:?}", fx.app.notification);
    let shown = frame_text(&fx.app.render_frame(80, 24));
    assert!(shown.contains("LSP: Document Outline"), "{shown}");
    assert!(shown.contains("[fn] B"), "{shown}");
    assert!(!frame_contains_escape_or_control(
        &fx.app.render_frame(80, 24)
    ));
    assert_eq!(snapshot(&fx.app).bytes, before.bytes);

    let line1 = "beta \u{1F600}gamma";
    let expectations = [
        (0usize, (0usize, 5usize)), // "\u{1F600} " is 3 UTF-16 units, 5 bytes
        (1, (1, 9)),                // "beta " + pair = 7 units, 9 bytes
        (2, (1, line1.len())),      // past the end clamps to the line without its CR
        (3, (1, 9)),                // inside the pair clamps forward to a boundary
        (4, (2, 0)),
    ];
    for (index, (row, col)) in expectations {
        if index > 0 {
            fx.invoke_via_palette();
            assert!(fx.wait_picker());
        }
        for _ in 0..index {
            step(&mut fx.app, Some("down"));
        }
        assert_eq!(
            fx.app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            index
        );
        step(&mut fx.app, Some("enter"));
        assert!(
            fx.app.lsp_symbols_overlay.is_none(),
            "Enter closes the picker"
        );
        assert_eq!(
            (fx.app.cursor_row, fx.app.cursor_col),
            (row, col),
            "entry {index}"
        );
        let line = fx.app.current_line_content();
        assert!(line.is_char_boundary(fx.app.cursor_col), "entry {index}");
        let after = snapshot(&fx.app);
        assert_eq!(after.bytes, before.bytes, "no edit");
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.saved, before.saved);
        assert_eq!(after.history, before.history);
    }
    // Esc closes without moving.
    fx.invoke_via_palette();
    assert!(fx.wait_picker());
    let at = (fx.app.cursor_row, fx.app.cursor_col);
    step(&mut fx.app, Some("down"));
    step(&mut fx.app, Some("esc"));
    assert!(fx.app.lsp_symbols_overlay.is_none());
    assert_eq!((fx.app.cursor_row, fx.app.cursor_col), at);
}

// traceability: untraced - post-v1 R935-LSP3-05 roadmap slice (#661): a moved buffer revision closes the picker and never moves the caret
// mutant: EditorApp::try_lsp_symbols_key: skip the captured-revision check on Enter and jump anyway
// mutant: EditorApp::poll_lsp: keep the outline picker open after the revision moved
#[test]
fn lsp_document_symbols_stale_revision_closes_without_move() {
    let Some(mut fx) = SymFixture::new("hello\nworld\nthird\n", true) else {
        return;
    };
    fx.respond_with(&format!(
        "[{},{}]",
        dsym("a", 12, 0, 0, &[]),
        dsym("b", 12, 2, 3, &[])
    ));
    fx.invoke_via_palette();
    assert!(fx.wait_picker());
    // The buffer moves under the picker without passing through its swallowed keys.
    let overlay = fx.app.lsp_symbols_overlay.take();
    fx.app.handle_key("Q");
    fx.app.lsp_symbols_overlay = overlay;
    step_noop_down(&mut fx.app);
    let moved = snapshot(&fx.app);
    fx.app.handle_key("enter");
    assert!(fx.app.lsp_symbols_overlay.is_none());
    let note = fx.app.notification.clone().unwrap_or_default();
    assert!(note.contains("stale"), "{note}");
    let after = snapshot(&fx.app);
    assert_eq!(after, moved, "stale Enter changes nothing, cursor included");
    assert_ne!((after.cursor.0, after.cursor.1), (2, 3));

    // Independently, the normal poll retires a picker whose revision is gone.
    fx.wait_until(|app| {
        app.lsp_client.last_synced_revision == Some(app.editor_state.document.revision())
    });
    fx.invoke_via_palette();
    assert!(fx.wait_picker());
    let overlay = fx.app.lsp_symbols_overlay.take();
    fx.app.handle_key("Z");
    fx.app.lsp_symbols_overlay = overlay;
    fx.app.poll_lsp();
    assert!(
        fx.app.lsp_symbols_overlay.is_none(),
        "stale picker retired by poll"
    );
}

fn step_noop_down(app: &mut EditorApp) {
    // The picker still owns "down" after the buffer moved.
    app.handle_key("down");
}

fn step_paste(app: &mut EditorApp, text: &str) {
    let mut screen = Screen::default();
    let mut paint = |_: &Frame| Ok(());
    let mut once = Some(Some(InputEvent::Paste(text.to_owned())));
    let mut next = |_: Duration| Ok(once.take().flatten());
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next).expect("one loop pass");
}

// traceability: untraced - post-v1 R935-LSP3-06 roadmap slice (#661): the picker owns input; reserved actions dismiss it and reach their handler once
// mutant: EditorApp::non_palette_modal_owns_input: leave the outline picker out so paste edits the document
// mutant: EditorApp::try_lsp_symbols_key: return false for non-navigation keys so typing reaches the document
// mutant: EditorApp::try_lsp_symbols_key: swallow ctrl+s instead of forwarding it
#[test]
fn lsp_document_symbols_overlay_swallows_mutation_and_forwards_reserved_once() {
    let Some(mut fx) = SymFixture::new("hello\n", true) else {
        return;
    };
    fx.respond_with(&format!(
        "[{},{}]",
        dsym("a", 12, 0, 0, &[]),
        dsym("b", 12, 0, 3, &[])
    ));
    step(&mut fx.app, Some("x"));
    step(&mut fx.app, Some("y"));
    step(&mut fx.app, Some("ctrl+z"));
    let rev = fx.app.editor_state.document.revision();
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    let before = snapshot(&fx.app);
    assert!(before.history.can_redo(), "undo history exercised");
    assert!(!fx.app.editor_state.document.is_clean(), "dirty document");
    let disk = std::fs::read(fx.doc_path()).unwrap();
    fx.invoke_via_palette();
    assert!(fx.wait_picker());
    for key in [
        "a",
        "Z",
        "space",
        "backspace",
        "delete",
        "ctrl+z",
        "ctrl+y",
        "tab",
        "left",
        "home",
        "ctrl+k",
        "ctrl+r",
    ] {
        step(&mut fx.app, Some(key));
        assert!(
            fx.app.lsp_symbols_overlay.is_some(),
            "{key} must not close the picker"
        );
        assert_eq!(snapshot(&fx.app), before, "{key} must not change any state");
    }
    step_paste(&mut fx.app, "pasted text");
    assert!(fx.app.lsp_symbols_overlay.is_some());
    assert_eq!(snapshot(&fx.app), before, "paste must not edit");
    assert_eq!(std::fs::read(fx.doc_path()).unwrap(), disk);
    assert!(fx.app.modal_owns_input());
    step(&mut fx.app, Some("down"));
    assert_eq!(fx.app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    step(&mut fx.app, Some("down"));
    assert_eq!(
        fx.app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1,
        "clamped at the last entry"
    );
    step(&mut fx.app, Some("up"));
    step(&mut fx.app, Some("up"));
    assert_eq!(fx.app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);

    // Reserved save: the picker closes and the original save route runs exactly once.
    step(&mut fx.app, Some("ctrl+s"));
    assert!(fx.app.lsp_symbols_overlay.is_none());
    settle_saves(&mut fx.app);
    let saved = snapshot(&fx.app);
    assert_eq!(saved.bytes, before.bytes);
    assert_eq!(
        saved.saved, saved.revision,
        "saved once through the original route"
    );
    assert_eq!(std::fs::read(fx.doc_path()).unwrap(), saved.bytes);

    // Reserved palette-open: the picker closes and the palette opens once.
    fx.invoke_via_palette();
    assert!(fx.wait_picker());
    step(&mut fx.app, Some("ctrl+p"));
    assert!(fx.app.lsp_symbols_overlay.is_none());
    assert!(fx.app.command_palette.is_open());
    step(&mut fx.app, Some("esc"));
    assert!(!fx.app.command_palette.is_open());

    // Reserved quit: the picker closes and the quit guard (clean document: exit phase) runs once.
    step(&mut fx.app, Some("m"));
    let rev = fx.app.editor_state.document.revision();
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    fx.invoke_via_palette();
    assert!(fx.wait_picker(), "{:?}", fx.app.notification);
    step(&mut fx.app, Some("ctrl+q"));
    assert!(fx.app.lsp_symbols_overlay.is_none());
    assert_eq!(
        fx.app.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::Prompt),
        "the dirty-exit guard owns the quit"
    );
}

// traceability: untraced - post-v1 R935-LSP3-07 roadmap slice (#661): denied, failed and cancelled paths preserve source, history and the other LSP routes
// mutant: LspClient::fail_session: skip retire_symbols
// mutant: LspClient::notify_document_closed: skip retire_symbols
// mutant: LspClient::start_server: keep the pending outline across a server restart
// mutant: LspClient::dismiss_hover: skip retire_symbols
// mutant: LspClient::check_timeouts_and_child_status: never retire an expired pending outline
#[test]
fn lsp_document_symbols_denied_paths_preserve_document_and_other_lsp_routes() {
    let Some(mut fx) = SymFixture::new("hello\nworld\n", true) else {
        return;
    };
    fx.go_silent();
    let ok = format!("[{}]", dsym("a", 12, 0, 0, &[]));
    let path = fx.doc_path();
    let rev = fx.app.editor_state.document.revision();
    // Seed diagnostics so the other routes have state to lose.
    let diag = format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{{\"uri\":{},\"version\":{},\"diagnostics\":[{{\"range\":{},\"message\":\"keep me\",\"severity\":2}}]}}}}",
        JsonValue::String(fx.doc_uri()).serialize(),
        rev.get(),
        range_json(0, 0, 1)
    );
    fx.app
        .lsp_client
        .handle_incoming_json(&diag, Some(&path), rev, |_| Some("hello".to_owned()));
    let diags = |fx: &SymFixture| {
        fx.app
            .lsp_client
            .diagnostics(fx.app.editor_state.document.revision())
            .len()
    };
    assert_eq!(diags(&fx), 1);
    let before = snapshot(&fx.app);

    // Timeout retires the pending request.
    fx.app.lsp_client.set_symbols_timeout(Duration::ZERO);
    fx.invoke_via_palette();
    fx.app.poll_lsp();
    assert!(!fx.app.lsp_client.has_pending_symbols(), "timeout retires");
    fx.app.lsp_client.set_symbols_timeout(LSP_SYMBOLS_TIMEOUT);

    // dismiss_hover (Esc / edit) retires the pending request.
    fx.invoke_via_palette();
    fx.wait_until(|app| app.lsp_client.has_pending_symbols());
    assert!(fx.app.lsp_client.has_pending_symbols());
    fx.app.lsp_client.dismiss_hover();
    assert!(!fx.app.lsp_client.has_pending_symbols(), "dismiss retires");

    // Document close retires the pending request.
    fx.invoke_via_palette();
    fx.wait_until(|app| app.lsp_client.has_pending_symbols());
    let id = fx.last_symbols_id();
    fx.app.lsp_client.notify_document_closed(Some(&path));
    assert!(!fx.app.lsp_client.has_pending_symbols(), "close retires");
    assert!(fx.feed(id, &ok).is_none());
    assert!(fx.app.lsp_client.take_symbols_result().is_none());

    // Server restart retires the old identity.
    let script = fx.dir.path().join("fake_symbols_server.py");
    let spec = crate::config_loader::LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/usr/bin/python3"),
        args: vec![
            "-u".to_owned(),
            script.display().to_string(),
            fx.ctl.display().to_string(),
        ],
        transport: String::new(),
    };
    let text = String::from_utf8_lossy(&fx.app.document_bytes()).into_owned();
    fx.app
        .lsp_client
        .start_server(&spec, ConfigSourceLayer::User, &path, rev, &text)
        .expect("restart");
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));
    fx.invoke_via_palette();
    fx.wait_until(|app| app.lsp_client.has_pending_symbols());
    assert!(fx.app.lsp_client.has_pending_symbols());
    let old = fx.last_symbols_id();
    fx.app
        .lsp_client
        .start_server(&spec, ConfigSourceLayer::User, &path, rev, &text)
        .expect("second restart");
    assert!(!fx.app.lsp_client.has_pending_symbols(), "restart retires");
    assert!(fx.feed(old, &ok).is_none());
    assert!(fx.app.lsp_client.take_symbols_result().is_none());
    fx.wait_until(|app| app.lsp_client.last_synced_revision == Some(rev));

    // A failed session (the server dies mid-request) retires the pending request too.
    std::fs::write(fx.ctl.join("crash"), b"").unwrap();
    // A long deadline, so only the failed session can retire the request here.
    fx.app
        .lsp_client
        .set_symbols_timeout(Duration::from_secs(600));
    fx.invoke_via_palette();
    fx.wait_until(|app| app.lsp_client.has_pending_symbols());
    assert!(fx.app.lsp_client.has_pending_symbols());
    fx.wait_until(|app| !app.lsp_client.has_pending_symbols());
    assert!(
        !fx.app.lsp_client.has_pending_symbols(),
        "failed session retires"
    );
    assert!(fx.app.lsp_client.take_symbols_result().is_none());
    assert_eq!(
        fx.app.lsp_client.last_synced_revision, None,
        "session failed"
    );

    // None of it touched the document, its history or saved state.
    let after = snapshot(&fx.app);
    assert_eq!(after, before);
    assert_eq!(std::fs::read(&path).unwrap(), before.bytes);
    assert!(fx.app.lsp_symbols_overlay.is_none());
    assert!(!fx.app.lsp_client.has_pending_definition());
}

// traceability: untraced - post-v1 R935-LSP3-07 roadmap slice (#661): denied outline leaves hover and diagnostics routes working
// mutant: LspClient::request_symbols: clear diagnostics or hover state when refusing
#[test]
fn lsp_document_symbols_refusal_keeps_diagnostics_and_hover_routes() {
    let Some(mut fx) = SymFixture::new("hello\n", false) else {
        return;
    };
    let path = fx.doc_path();
    let rev = fx.app.editor_state.document.revision();
    let diag = format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{{\"uri\":{},\"version\":{},\"diagnostics\":[{{\"range\":{},\"message\":\"keep me\",\"severity\":1}}]}}}}",
        JsonValue::String(fx.doc_uri()).serialize(),
        rev.get(),
        range_json(0, 0, 1)
    );
    fx.app
        .lsp_client
        .handle_incoming_json(&diag, Some(&path), rev, |_| Some("hello".to_owned()));
    assert_eq!(fx.app.lsp_client.diagnostics(rev).len(), 1);
    fx.invoke_via_palette();
    assert!(fx
        .app
        .notification
        .clone()
        .unwrap_or_default()
        .contains("LSP outline unavailable"));
    assert_eq!(
        fx.app.lsp_client.diagnostics(rev).len(),
        1,
        "diagnostics survive a refusal"
    );
    assert_eq!(
        fx.app
            .lsp_client
            .sent_messages()
            .iter()
            .filter(|m| m.contains("documentSymbol"))
            .count(),
        0
    );
}

// traceability: untraced - post-v1 R935-LSP3-07 roadmap slice (#661): palette discoverability and the golden-visible entry
// mutant: command_palette: register lsp.document_symbols with a default keybinding or without read_document
#[test]
fn palette_golden_includes_lsp_document_symbols_entry() {
    let mut palette = editxr_core::command_palette::CommandPalette::new();
    palette.open(editxr_core::command_palette::PaletteContext {
        active_capabilities: vec!["read_document".to_owned()],
        ..editxr_core::command_palette::PaletteContext::default()
    });
    palette.set_query("LSP: Document Outline");
    let cmd = palette
        .selected_command()
        .expect("lsp.document_symbols listed");
    assert_eq!(cmd.id, "lsp.document_symbols");
    assert_eq!(cmd.title, "LSP: Document Outline");
    assert_eq!(cmd.keybinding, None);
    assert!(cmd.is_enabled);
    assert_eq!(cmd.required_capability.as_deref(), Some("read_document"));
    // The rendered palette shows the entry for its query.
    let (mut app, _dir) = create_test_app("hello\n");
    step(&mut app, Some("ctrl+p"));
    app.command_palette.set_query("outline");
    let shown = frame_text(&app.render_frame(80, 24));
    assert!(shown.contains("LSP: Document Outline"), "{shown}");
}

// ---- aud-lsp-fixes (#677): AUD-LSP-01 to AUD-LSP-04, ported from the audit worktree ----

fn audit_current_path(app: &EditorApp) -> PathBuf {
    app.editor_state
        .path_key
        .as_ref()
        .map(|pk| pk.canonical_path.clone())
        .or_else(|| app.session.resolved_path_opt().map(Path::to_path_buf))
        .expect("path")
}

/// A test app whose markdown document is open on a Ready session; the outbox is returned.
fn audit_ready_app(text: &str) -> (EditorApp, ScratchDir, std::sync::mpsc::Receiver<Vec<u8>>) {
    let (mut app, dir) = create_test_app(text);
    let path = audit_current_path(&app);
    let rev = app.editor_state.document.revision();
    let (tx, rx) = std::sync::mpsc::sync_channel(64);
    app.lsp_client.outbox = Some(tx);
    app.lsp_client.send_open_handshake(
        super::lsp_client::file_uri_for(&path),
        "file:///tmp".to_owned(),
        "markdown",
        rev,
        text,
    );
    let id = init_id_of(&app.lsp_client);
    app.lsp_client
        .handle_incoming_json(&init_result(id), Some(&path), rev, |_| None);
    assert_eq!(
        drain_methods(&rx),
        vec!["initialize", "initialized", "textDocument/didOpen"]
    );
    app.lsp_synced_revision = rev;
    app.lsp_active_path = Some(path);
    (app, dir, rx)
}

/// Saves the document under `dest` through the Save As prompt and settles the save.
fn audit_save_as(app: &mut EditorApp, dest: &Path) {
    app.handle_key("ctrl+shift+s");
    for ch in dest.to_string_lossy().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    while app.has_pending_work() {
        app.drain_file_completions();
    }
}

/// Frames sent since the last drain, decoded to JSON bodies.
fn audit_drain_bodies(rx: &std::sync::mpsc::Receiver<Vec<u8>>) -> Vec<JsonValue> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        let mut reader = Cursor::new(frame);
        let body = read_lsp_frame(&mut reader)
            .expect("frame")
            .expect("one body");
        out.push(JsonValue::parse(&body).expect("json"));
    }
    out
}

fn audit_publish(app: &mut EditorApp, path: &Path, message: &str) {
    let rev = app.editor_state.document.revision();
    let msg = JsonValue::Object(vec![
        ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
        (
            "method".to_owned(),
            JsonValue::String("textDocument/publishDiagnostics".to_owned()),
        ),
        (
            "params".to_owned(),
            JsonValue::Object(vec![
                (
                    "uri".to_owned(),
                    JsonValue::String(super::lsp_client::file_uri_for(path)),
                ),
                (
                    "version".to_owned(),
                    JsonValue::Number(f64::from(u32::try_from(rev.get()).expect("small"))),
                ),
                (
                    "diagnostics".to_owned(),
                    JsonValue::Array(vec![JsonValue::Object(vec![
                        (
                            "range".to_owned(),
                            JsonValue::parse(
                                r#"{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}"#,
                            )
                            .expect("range"),
                        ),
                        ("message".to_owned(), JsonValue::String(message.to_owned())),
                    ])]),
                ),
            ]),
        ),
    ])
    .serialize();
    let rope = app.editor_state.document.rope().clone();
    app.lsp_client
        .handle_incoming_json(&msg, Some(path), rev, |i| {
            rope.line_to_string(i)
                .map(|l| l.trim_end_matches(&['\r', '\n'][..]).to_owned())
        });
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-01 (#677): Save As announces the new URI in the same poll, without an edit
#[test]
fn audit_lsp_01_save_as_leaves_new_uri_unopened_until_next_edit() {
    let (mut app, dir, rx) = audit_ready_app("hello\n");
    let old = audit_current_path(&app);
    let dest = dir.path().join("renamed.md");
    audit_save_as(&mut app, &dest);
    for _ in 0..5 {
        app.poll_lsp();
    }
    let bodies = audit_drain_bodies(&rx);
    let methods: Vec<&str> = bodies
        .iter()
        .filter_map(|b| b.get("method").and_then(JsonValue::as_str))
        .collect();
    assert_eq!(
        methods,
        vec!["textDocument/didClose", "textDocument/didOpen"],
        "after Save As the new URI must be didOpen'd once, without waiting for an edit"
    );
    let uri_of = |b: &JsonValue| {
        b.get("params")
            .and_then(|p| p.get("textDocument"))
            .and_then(|t| t.get("uri"))
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
    };
    let new = audit_current_path(&app);
    assert_ne!(old, new);
    assert_eq!(
        uri_of(&bodies[0]),
        Some(super::lsp_client::file_uri_for(&old))
    );
    assert_eq!(
        uri_of(&bodies[1]),
        Some(super::lsp_client::file_uri_for(&new))
    );
    let version = bodies[1]
        .get("params")
        .and_then(|p| p.get("textDocument"))
        .and_then(|t| t.get("version"))
        .and_then(JsonValue::as_u64);
    assert_eq!(version, Some(app.editor_state.document.revision().get()));
    assert_eq!(app.lsp_active_path.as_deref(), Some(new.as_path()));
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-01 (#677): a new path this session's server does not handle stays closed with no stale diagnostics
#[test]
fn audit_lsp_01_save_as_to_a_path_without_a_server_stays_closed() {
    let (mut app, dir, rx) = audit_ready_app("hello\n");
    let old = audit_current_path(&app);
    audit_publish(&mut app, &old, "old-file problem");
    let rev = app.editor_state.document.revision();
    assert_eq!(app.lsp_client.diagnostics(rev).len(), 1);
    audit_save_as(&mut app, &dir.path().join("renamed.rs"));
    for _ in 0..3 {
        app.poll_lsp();
    }
    step(&mut app, Some("x"));
    for _ in 0..3 {
        app.poll_lsp();
    }
    assert_eq!(
        drain_methods(&rx),
        vec!["textDocument/didClose"],
        "a markdown server must not be handed the .rs file, before or after an edit"
    );
    let rev = app.editor_state.document.revision();
    assert!(
        app.lsp_client.diagnostics(rev).is_empty(),
        "stale diagnostics"
    );
    assert_eq!(app.lsp_active_path, None);
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-02 (#677): an oversized document is attempted once per revision and reported once
#[test]
fn audit_lsp_02_oversized_didchange_makes_poll_lsp_recopy_document_every_tick() {
    let (mut app, _dir, _rx) = audit_ready_app("hello\n");
    app.handle_multi_cursor_paste(&"x".repeat(MAX_LSP_FRAME_BYTES + 10));
    let rev = app.editor_state.document.revision();
    app.notification = None;
    app.poll_lsp();
    assert_eq!(
        app.lsp_synced_revision, rev,
        "poll_lsp must reach a fixpoint; otherwise to_bytes+lossy+serialize of the whole document reruns on every UI tick"
    );
    let first = app.notification.take();
    assert!(
        first
            .as_deref()
            .is_some_and(|n| n.contains("not synchronized")),
        "{first:?}"
    );
    app.poll_lsp();
    assert_eq!(app.lsp_synced_revision, rev);
    assert_eq!(app.notification, None, "the unsynced status is set once");
    // A later revision that is still oversized is attempted, but not announced again.
    app.handle_multi_cursor_paste("y");
    let later = app.editor_state.document.revision();
    assert!(later > rev);
    app.notification = None;
    app.poll_lsp();
    assert_eq!(app.lsp_synced_revision, later);
    assert_eq!(app.notification, None, "still oversized: no second notice");
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-02 (#677): a text under the bound whose frame is oversized still reaches a fixpoint
#[test]
fn audit_lsp_02_frame_oversized_below_text_bound_still_reaches_fixpoint() {
    let (mut app, _dir, _rx) = audit_ready_app("hello\n");
    app.handle_multi_cursor_paste(&"x".repeat(MAX_LSP_FRAME_BYTES - 64));
    assert!(app.editor_state.document.rope().len_bytes() <= MAX_LSP_FRAME_BYTES);
    let rev = app.editor_state.document.revision();
    app.poll_lsp();
    assert_eq!(app.lsp_synced_revision, rev, "first poll");
    app.poll_lsp();
    assert_eq!(
        app.lsp_synced_revision, rev,
        "an unchanged revision is not retried"
    );
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-02 (#677): a failed session is inactive once reaped and is not recopied
#[test]
fn audit_lsp_03_failed_session_makes_poll_lsp_recopy_document_every_tick() {
    let (mut app, _dir, rx) = audit_ready_app("hello\n");
    drop(rx);
    step(&mut app, Some("x"));
    app.poll_lsp();
    step(&mut app, Some("y"));
    app.poll_lsp();
    let rev = app.editor_state.document.revision();
    app.poll_lsp();
    assert_eq!(
        app.lsp_synced_revision, rev,
        "after the session failed, every tick still copies the whole document"
    );
    assert!(
        !app.lsp_client.is_active(),
        "a failed session with no child left is not active"
    );
    // While teardown still holds a transport, the failed session takes no document text.
    let (tx, _late) = std::sync::mpsc::sync_channel(4);
    app.lsp_client.outbox = Some(tx);
    assert!(app.lsp_client.is_active());
    assert!(!app.lsp_client.accepts_document_sync());
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-03 (#677): an id-less server notification is quiet and leaves the status unchanged
#[test]
fn audit_lsp_04_server_notifications_overwrite_the_user_notification() {
    let mut client = LspClient::new();
    let before = client
        .handle_incoming_json(
            r#"{"jsonrpc":"2.0","id":7,"method":"workspace/applyEdit","params":{}}"#,
            None,
            BufferRevision::from_u64(1),
            |_| None,
        )
        .expect("a request is refused with a notice");
    for raw in [
        r#"{"jsonrpc":"2.0","method":"$/progress","params":{"token":1,"value":{}}}"#,
        r#"{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":3,"message":"hi"}}"#,
    ] {
        let notice = client.handle_incoming_json(raw, None, BufferRevision::from_u64(1), |_| None);
        assert!(
            notice.is_none(),
            "{notice:?}: a plain server notification is not a refusal"
        );
    }
    assert_eq!(
        client.last_status(),
        Some(before.as_str()),
        "status unchanged"
    );
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-03 (#677): a server request with an id still gets -32601 and the refusal notice
#[test]
fn audit_lsp_04_server_request_with_id_is_still_refused() {
    let (mut app, _dir, rx) = audit_ready_app("hello\n");
    let notice = app.lsp_client.handle_incoming_json(
        r#"{"jsonrpc":"2.0","id":"r1","method":"workspace/applyEdit","params":{}}"#,
        None,
        BufferRevision::from_u64(1),
        |_| None,
    );
    assert_eq!(
        notice.as_deref(),
        Some("LSP refused server-initiated workspace/applyEdit (read-only client)")
    );
    let bodies = audit_drain_bodies(&rx);
    assert_eq!(bodies.len(), 1, "one reply");
    assert_eq!(bodies[0].get("id").and_then(JsonValue::as_str), Some("r1"));
    assert_eq!(
        bodies[0]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32601)
    );
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-04 (#677): bidi overrides and isolates are neutralised
#[test]
fn audit_lsp_05_bidi_override_survives_sanitization() {
    let s = sanitize_lsp_text("evil\u{202e}gnp.rs \u{2066}x", 256);
    assert!(!s.contains('\u{202e}') && !s.contains('\u{2066}'), "{s:?}");
    assert_eq!(s, "evil gnp.rs  x");
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-04 (#677): every listed bidi control becomes a space; its neighbours pass through
#[test]
fn audit_lsp_05_every_bidi_control_is_replaced_and_neighbours_are_kept() {
    for ch in [
        '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}',
        '\u{2068}', '\u{2069}', '\u{200e}', '\u{200f}', '\u{061c}',
    ] {
        assert_eq!(
            sanitize_lsp_text(&format!("a{ch}b"), 64),
            "a b",
            "U+{:04X}",
            u32::from(ch)
        );
    }
    // Outside the listed ranges: ZWJ (emoji), U+202F, U+2065, U+206A, U+061B.
    for ch in ['\u{200d}', '\u{202f}', '\u{2065}', '\u{206a}', '\u{061b}'] {
        let s = format!("a{ch}b");
        assert_eq!(sanitize_lsp_text(&s, 64), s, "U+{:04X}", u32::from(ch));
    }
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-04 (#677): the byte bound holds after replacement
#[test]
fn audit_lsp_05_byte_bound_holds_after_bidi_replacement() {
    // U+202E is 3 bytes; its replacement is 1, so it fits exactly at a 3-byte bound.
    assert_eq!(sanitize_lsp_text("ab\u{202e}cd", 3), "ab ");
    assert_eq!(sanitize_lsp_text("ab\u{202e}cd", 2), "ab");
    let long = "\u{2066}".repeat(100);
    assert!(sanitize_lsp_text(&long, 10).len() <= 10);
}

// traceability: untraced - aud-lsp-fixes AUD-LSP-04 (#677): diagnostic text shown to the user carries no bidi control
#[test]
fn audit_lsp_05_diagnostic_message_is_bidi_safe() {
    let (mut app, _dir, _rx) = audit_ready_app("hello\n");
    let path = audit_current_path(&app);
    audit_publish(&mut app, &path, "unused \u{202e}tset\u{2069} item");
    let rev = app.editor_state.document.revision();
    let d = app.lsp_client.diagnostics(rev);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].message, "unused  tset  item");
}

// CI-MAC1 tests process readiness separately from the production initialize deadline.
// Real child ownership/poll/Drop and real framed stdin/stdout are retained; no Ready
// state or InitializeResult is synthesized. Production timeout tests use start_server.
#[cfg(unix)]
fn ci_mac1_start_fixture(
    app: &mut EditorApp,
    script: &Path,
    ready: &Path,
) -> std::sync::mpsc::Receiver<Result<String, String>> {
    use std::io::{BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    // Match the fixture release guard to the parent's load-safe protocol budget.
    let source = std::fs::read_to_string(script).expect("read CI-MAC1 script");
    let source = source.replace(
        "release_deadline = time.monotonic() + 10.0",
        &format!(
            "release_deadline = time.monotonic() + {}",
            fixture_protocol_budget(30).as_secs_f64()
        ),
    );
    std::fs::write(script, source).expect("set CI-MAC1 release budget");
    let mut child = Command::new("/usr/bin/python3")
        .arg(script)
        .arg(ready)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn CI-MAC1 fixture");
    let mut stdin = child.stdin.take().expect("fixture stdin");
    let stdout = child.stdout.take().expect("fixture stdout");
    app.lsp_client = LspClient::fixture_with_owned_child(child);
    let (out_tx, out_rx) = mpsc::sync_channel::<Vec<u8>>(CHANNEL_CAPACITY);
    app.lsp_client.outbox = Some(out_tx);
    std::thread::spawn(move || {
        while let Ok(frame) = out_rx.recv() {
            if stdin
                .write_all(&frame)
                .and_then(|()| stdin.flush())
                .is_err()
            {
                break;
            }
        }
    });
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let reply = match read_lsp_frame(&mut BufReader::new(stdout)) {
            Ok(Some(body)) => Ok(body),
            Ok(None) => Err("CI-MAC1 child exited before initialize response".to_owned()),
            Err(err) => Err(format!("CI-MAC1 invalid initialize frame: {err:?}")),
        };
        let _ = reply_tx.send(reply);
    });
    reply_rx
}

#[cfg(unix)]
fn ci_mac1_finish_initialize(
    app: &mut EditorApp,
    path: &Path,
    revision: BufferRevision,
    line: &str,
    reply: &std::sync::mpsc::Receiver<Result<String, String>>,
) -> Result<(), String> {
    // The fixture's reply is observable; scheduler/startup delay is not a protocol
    // timeout test. recv_timeout also wakes immediately on EOF or a malformed frame.
    let body = reply
        .recv_timeout(fixture_protocol_budget(30))
        .map_err(|err| format!("CI-MAC1 initialize response wait failed: {err}"))??;
    app.lsp_client
        .handle_incoming_json(&body, Some(path), revision, |_| Some(line.to_owned()));
    if !client_is_initialized_at(app, revision) {
        return Err(format!(
            "CI-MAC1 wrong initialize response: {body}; status={:?}",
            app.lsp_client.last_status()
        ));
    }
    Ok(())
}

// traceability: untraced - CI-MAC1 macOS LSP fixture startup and observable readiness (#253, #661): startup ready file and protocol initialized/didOpen remain distinct observable phases
// mutant: client_is_initialized: return app.lsp_client.has_child_process() so startup ready is mistaken for initialized protocol
#[test]
#[cfg(unix)]
fn ci_mac1_01_02_delayed_startup_and_delayed_initialize_keep_phases_distinct() {
    if !Path::new("/usr/bin/python3").exists() {
        return;
    }
    ensure_python_stdio_fixture_warmed();
    let line = "Aé漢🦀Z";
    let (mut app, dir) = create_test_app("Aé漢🦀Z\n");
    let path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    let (script, ready) = write_controlled_initialize_stdio_server_script_with_delays(
        &dir,
        fixture_startup_delay().max(Duration::from_millis(35)),
        fixture_startup_delay().max(Duration::from_millis(20)),
    );
    let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
    let started = Instant::now();
    let reply = ci_mac1_start_fixture(&mut app, &script, &ready);

    // Phase 1: child startup completes (.ready exists), while InitializeResult remains gated on parent release.
    wait_for_controlled_stdio_server_result(
        &ready,
        Some(&mut app.lsp_client),
        fixture_protocol_budget(30),
    )
    .expect("fixture readiness before protocol clock starts");
    let startup_elapsed = started.elapsed();
    let uri = super::lsp_client::file_uri_for(&path);
    app.lsp_client
        .send_open_handshake(uri.clone(), uri, "markdown", rev, "Aé漢🦀Z\n");
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        ready.exists(),
        "startup barrier must observe the child's ready file"
    );
    assert!(
        read_owned_fixture_pid(&ready).is_some(),
        "ready handshake must record the owned child PID"
    );
    assert!(
        !client_is_initialized(&app),
        "ready file alone must not be mistaken for protocol initialize/didOpen completion"
    );
    assert!(
        app.lsp_client
            .request_hover(Some(&path), rev, 0, 10, line)
            .is_none(),
        "hover must be refused while initialize/didOpen have not completed"
    );
    assert!(
        !app.lsp_client
            .sent_messages()
            .iter()
            .any(|msg| msg.contains(r#""method":"textDocument/hover""#)),
        "no hover frame may be sent before initialized and didOpen"
    );

    // Phase 2: parent releases InitializeResult, unlocking initialized + textDocument/didOpen.
    release_controlled_initialize(&ready);
    let released = Instant::now();
    ci_mac1_finish_initialize(&mut app, &path, rev, line, &reply).expect("real initialize reply");
    eprintln!("FLI startup-ready={startup_elapsed:?}, released-initialize={:?}, fixture-budget={:?}, production-limit=2s (unchanged)", released.elapsed(), fixture_protocol_budget(30));
    assert!(client_is_initialized_at(&app, rev));
    let req_id = app
        .lsp_client
        .request_hover(Some(&path), rev, 0, 10, line)
        .expect("hover request succeeds after initialized and didOpen");
    assert!(req_id >= 2);
    drop(app);
    stop_and_reap_owned_fixture_pid(&ready);
    assert!(
        !owned_fixture_pid_alive(&ready),
        "owned fixture child must be stopped and reaped after test completion"
    );
}

// traceability: untraced - FLI-02 (#253): CI-MAC1 readiness never accepts an exited child, wrong response id, or initialize error
// mutant: ci_mac1_finish_initialize: return Ok(()) for EOF or an invalid initialize response
#[test]
#[cfg(unix)]
fn ci_mac1_01_02_exited_or_wrong_initialize_response_fails_without_waiting_for_deadline() {
    for fault in ["exit", "wrong-id", "error"] {
        let (mut app, dir) = create_test_app("# fixture\n");
        let path = app.session.resolved_path().to_path_buf();
        let revision = app.editor_state.document.revision();
        let (script, ready) = write_controlled_initialize_stdio_server_script_with_delays(
            &dir,
            Duration::ZERO,
            Duration::ZERO,
        );
        let source = std::fs::read_to_string(&script).unwrap();
        let source = match fault {
            "exit" => source.replace(
                "msg = read_msg()\n",
                "msg = read_msg()\nraise SystemExit(1)\n",
            ),
            "wrong-id" => source.replace("msg.get(\"id\", 1)", "999"),
            _ => source.replace(
                "\"result\": {\"capabilities\": {\"hoverProvider\": True}}",
                "\"error\": {\"code\": -32603, \"message\": \"fixture refusal\"}",
            ),
        };
        std::fs::write(&script, source).unwrap();
        let _guard = OwnedFixtureChildGuard::new(ready.clone());
        let reply = ci_mac1_start_fixture(&mut app, &script, &ready);
        wait_for_controlled_stdio_server_result(
            &ready,
            Some(&mut app.lsp_client),
            fixture_protocol_budget(30),
        )
        .expect("fixture ready before faulty protocol reply");
        let uri = super::lsp_client::file_uri_for(&path);
        app.lsp_client
            .send_open_handshake(uri.clone(), uri, "markdown", revision, "# fixture\n");
        release_controlled_initialize(&ready);
        let err = ci_mac1_finish_initialize(&mut app, &path, revision, "# fixture", &reply)
            .expect_err("EOF or wrong initialize response must fail directly");
        assert!(
            err.contains(if fault == "exit" {
                "child exited"
            } else {
                "wrong initialize response"
            }),
            "{fault}: {err}"
        );
        assert!(
            !err.contains("response wait failed"),
            "must fail on observed reply/EOF, not the wait deadline: {err}"
        );
        assert!(!client_is_initialized_at(&app, revision));
        drop(app);
        stop_and_reap_owned_fixture_pid(&ready);
        assert!(!owned_fixture_pid_alive(&ready));
    }
}

// traceability: untraced - CI-MAC1 macOS LSP fixture startup and observable readiness (#253, #661): absent readiness, early child exit, and withheld initialize fail within bounded deadlines and reap owned children
// mutant: wait_for_controlled_stdio_server_result: return Ok(()) when ready file is absent or child exits early
#[test]
#[cfg(unix)]
#[allow(clippy::too_many_lines)]
fn ci_mac1_04_absent_readiness_and_early_child_exit_fail_bounded_and_reap_owned_children() {
    if !Path::new("/usr/bin/python3").exists() {
        return;
    }
    ensure_python_stdio_fixture_warmed();

    // 1. Early child exit before writing .ready fails with startup-ready phase and child status.
    {
        let (mut app, dir) = create_test_app("early exit\n");
        let path = app.session.resolved_path().to_path_buf();
        let rev = app.editor_state.document.revision();
        let ready = dir.path().join("early_exit_lsp.ready");
        let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
        let (script, listener) = write_barrier_held_early_exit_fixture(&dir, &ready);
        let child = std::process::Command::new("/usr/bin/python3")
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("spawn owned phase fixture directly");
        app.lsp_client = LspClient::fixture_with_owned_child(child);
        bind_fixture_client_child(&ready, &app.lsp_client).unwrap();
        let mut barrier_stream =
            accept_barrier_held_fixture_launch(&ready, &listener, &app.lsp_client)
                .expect("fixture setup must reach its launch-bound barrier within its own budget");
        let identity_file = pid_file_for_ready(&ready);
        let identity_bytes = std::fs::read(&identity_file).unwrap();
        let pid = app.lsp_client.fixture_owned_child_id().unwrap();
        assert!(
            owned_fixture_pid_alive(&ready),
            "barrier must establish a live owned child"
        );
        for forged in [format!("{pid}\n"), format!("{pid} wrong-launch-token\n")] {
            std::fs::write(&identity_file, forged).unwrap();
            assert!(
                read_owned_fixture_pid(&ready).is_none(),
                "bare/wrong-launch identity was accepted"
            );
            assert!(observe_owned_fixture_exit_without_reaping(
                &ready,
                &app.lsp_client,
                Duration::from_millis(60)
            )
            .is_err());
        }
        std::fs::write(&identity_file, identity_bytes).unwrap();
        assert!(
            observe_owned_fixture_exit_without_reaping(
                &ready,
                &LspClient::new(),
                Duration::from_millis(60)
            )
            .is_err(),
            "a PID file cannot substitute for an actual owned Child"
        );
        let held_err = wait_for_controlled_stdio_server_result(
            &ready,
            Some(&mut app.lsp_client),
            Duration::from_millis(600),
        )
        .expect_err("barrier-held child must remain a bounded readiness deadline");
        assert!(
            held_err.contains("phase=startup-ready")
                && held_err.contains("deadline=600ms")
                && held_err.contains("has_child=true"),
            "unexpected delayed-child diagnostic: {held_err}"
        );
        let premature_oracle = wait_for_observed_owned_fixture_exit(
            &ready,
            None,
            &mut app.lsp_client,
            Duration::from_millis(60),
        )
        .expect_err("early-exit oracle must refuse to run without an observed-exit proof");
        assert!(
            premature_oracle.contains("phase=child-exit")
                && premature_oracle.contains("missing non-reaping exit observation"),
            "oracle ran without the required phase proof: {premature_oracle}"
        );
        let held_exit = observe_owned_fixture_exit_without_reaping(
            &ready,
            &app.lsp_client,
            Duration::from_millis(60),
        );
        assert!(
            matches!(held_exit, Err(ref err) if err.contains("phase=child-exit") && err.contains("deadline")),
            "live barrier-held child must not satisfy the observed-exit precondition: {held_exit:?}"
        );
        std::io::Write::write_all(&mut barrier_stream, b"x").unwrap();
        let observed_exit = observe_owned_fixture_exit_without_reaping(
            &ready,
            &app.lsp_client,
            fixture_protocol_budget(30),
        )
        .expect("the launch-bound child must exit before the early-exit oracle starts");
        let second_observation = observe_owned_fixture_exit_without_reaping(
            &ready,
            &app.lsp_client,
            fixture_protocol_budget(30),
        )
        .expect("WNOWAIT must leave the child waitable for the real client");
        assert_eq!(second_observation.pid, observed_exit.pid);
        assert_eq!(app.lsp_client.fixture_owned_child_id(), Some(pid));
        let err = wait_for_observed_owned_fixture_exit(
            &ready,
            Some(observed_exit),
            &mut app.lsp_client,
            Duration::from_millis(600),
        )
        .expect("observed early-exiting child must fail startup readiness wait");
        assert!(
            err.contains("phase=startup-ready") && err.contains("exited"),
            "unexpected early-exit diagnostic: {err}"
        );
        assert!(
            fixture_launch_is_disarmed(&ready),
            "real client reap must disarm PID cleanup before guard drop"
        );
        assert_eq!(
            app.lsp_client.last_status(),
            Some("LSP server exited"),
            "real client poll must observe the exit, not a protocol-clock timeout"
        );
        assert!(
            reap_owned_fixture_client_and_pid(&mut app.lsp_client, &path, rev, &ready),
            "early-exiting owned child must be reaped"
        );
    }

    // 2. A separate LIVE child withholds ready; the real helper must retain its deadline.
    {
        let (mut app, dir) = create_test_app("withhold ready\n");
        let path = app.session.resolved_path().to_path_buf();
        let rev = app.editor_state.document.revision();
        let ready = dir.path().join("withhold_ready_lsp.ready");
        let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
        let (script, listener) = write_barrier_held_early_exit_fixture(&dir, &ready);
        let child = std::process::Command::new("/usr/bin/python3")
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("spawn live owned phase fixture directly");
        app.lsp_client = LspClient::fixture_with_owned_child(child);
        bind_fixture_client_child(&ready, &app.lsp_client).unwrap();
        let _barrier_stream =
            accept_barrier_held_fixture_launch(&ready, &listener, &app.lsp_client)
                .expect("live fixture must reach its owned launch barrier");
        let err = wait_for_controlled_stdio_server_result(
            &ready,
            Some(&mut app.lsp_client),
            Duration::from_millis(60),
        )
        .expect_err("withheld ready file must fail within bounded deadline");
        assert!(
            err.contains("phase=startup-ready")
                && err.contains("deadline=60ms")
                && err.contains("has_child=true"),
            "unexpected absent-ready diagnostic: {err}"
        );
        assert!(
            owned_fixture_pid_alive(&ready),
            "deadline must not invent an exit"
        );
        assert!(
            reap_owned_fixture_client_and_pid(&mut app.lsp_client, &path, rev, &ready),
            "withheld-ready owned child must be stopped and reaped"
        );
    }

    // 3. Child that signals .ready but withholds InitializeResult fails protocol-initialize wait and is reaped.
    {
        let (mut app, dir) = create_test_app("withhold init\n");
        let path = app.session.resolved_path().to_path_buf();
        let rev = app.editor_state.document.revision();
        let (script, ready) = write_controlled_stdio_server_script_with_delay(&dir, Duration::ZERO);
        let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
        let spec = LspServerSpec {
            language_id: "markdown".to_owned(),
            command: PathBuf::from("/usr/bin/python3"),
            args: vec![
                script.to_string_lossy().into_owned(),
                ready.to_string_lossy().into_owned(),
            ],
            transport: "stdio".to_owned(),
        };
        app.lsp_client
            .start_server(
                &spec,
                ConfigSourceLayer::User,
                &path,
                rev,
                "withhold init\n",
            )
            .unwrap();
        wait_for_controlled_stdio_server(&ready, &mut app.lsp_client);
        assert!(
            read_owned_fixture_pid(&ready).is_some(),
            "owned child PID must be recorded"
        );
        let err = wait_for_lsp_client_initialized_result(
            &mut app,
            &path,
            rev,
            "withhold init",
            Duration::from_millis(50),
        )
        .expect_err("withheld InitializeResult must fail protocol-initialize wait");
        assert!(
            err.contains("phase=protocol-initialize") && err.contains("has_child=true"),
            "unexpected absent-initialize diagnostic: {err}"
        );
        assert!(
            reap_owned_fixture_client_and_pid(&mut app.lsp_client, &path, rev, &ready),
            "withheld-initialize owned child must be stopped and reaped"
        );
    }
}

fn init_release_file_for_ready(ready: &Path) -> PathBuf {
    ready.with_extension("ready.init_release")
}

fn release_controlled_initialize(ready: &Path) {
    let release_path = init_release_file_for_ready(ready);
    let tmp_path = release_path.with_extension("init_release.tmp");
    if std::fs::write(&tmp_path, b"release\n").is_ok() {
        let _ = std::fs::rename(&tmp_path, &release_path);
    }
}

// traceability: untraced - CI-MAC1 R1 residual CIMACR1-01 (#253, #661): startup wait polls across entire budget so post-1.5s child exit and 2s initialize timeout are observed
// mutant: wait_for_controlled_stdio_server_result: suppress LspClient::poll after 1500ms so post-cutoff child exit and 2s initialize timeout are masked
#[test]
#[allow(clippy::too_many_lines)]
fn ci_mac1_r1_01_post_cutoff_child_exit_and_init_timeout_fail_startup_wait() {
    if !Path::new("/usr/bin/python3").exists() {
        return;
    }
    ensure_python_stdio_fixture_warmed();

    // 1. Child exiting at 1.7s (past the former 1.5s cutoff) must report early child exit well before the 300 s startup budget.
    {
        let (mut app, dir) = create_test_app("# T\nbody\n");
        let path = app.session.resolved_path().to_path_buf();
        let rev = app.editor_state.document.revision();
        let script = dir.path().join("exit_after_cutoff_server.py");
        let ready = dir.path().join("exit_after_cutoff_server.ready");
        std::fs::write(
            &script,
            "import time\ntime.sleep(1.7)\nraise SystemExit(1)\n",
        )
        .unwrap();
        let spec = LspServerSpec {
            language_id: "markdown".to_owned(),
            command: PathBuf::from("/usr/bin/python3"),
            args: vec![script.to_string_lossy().into_owned()],
            transport: "stdio".to_owned(),
        };
        app.lsp_client
            .start_server(&spec, ConfigSourceLayer::User, &path, rev, "# T\nbody\n")
            .unwrap();
        let started = Instant::now();
        let err = wait_for_controlled_stdio_server_result(
            &ready,
            Some(&mut app.lsp_client),
            Duration::from_secs(300),
        )
        .expect_err("exited child must fail startup wait");
        let elapsed = started.elapsed();
        assert!(
            err.contains("child exited early"),
            "post-1.5s child exit was misclassified as startup deadline timeout: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(120),
            "child exit waited for the full 300 s startup timeout: {elapsed:?}"
        );
        assert!(
            reap_owned_fixture_client_and_pid(&mut app.lsp_client, &path, rev, &ready),
            "post-cutoff exited child must be reaped"
        );
    }

    // 2. Child delaying ready past the 2s production initialize timeout must fail at the 2s initialize timeout and refuse late InitializeResult synthesis.
    {
        let (mut app, dir) = create_test_app("# T\nbody\n");
        let path = app.session.resolved_path().to_path_buf();
        let rev = app.editor_state.document.revision();
        let (script, ready) =
            write_controlled_stdio_server_script_with_delay(&dir, Duration::from_millis(2200));
        let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
        let spec = LspServerSpec {
            language_id: "markdown".to_owned(),
            command: PathBuf::from("/usr/bin/python3"),
            args: vec![
                script.to_string_lossy().into_owned(),
                ready.to_string_lossy().into_owned(),
            ],
            transport: "stdio".to_owned(),
        };
        app.lsp_client
            .start_server(&spec, ConfigSourceLayer::User, &path, rev, "# T\nbody\n")
            .unwrap();
        let started = Instant::now();
        let err = wait_for_controlled_stdio_server_result(
            &ready,
            Some(&mut app.lsp_client),
            Duration::from_secs(300),
        )
        .expect_err("startup exceeding production 2s initialize timeout must fail");
        let elapsed = started.elapsed();
        assert!(
            err.contains("LSP initialize timed out"),
            "expected production 2s initialize timeout during startup wait, got: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(120),
            "initialize timeout during startup wait must fire at the 2 s production timeout, not the 300 s wait budget; took: {elapsed:?}"
        );
        app.lsp_client.handle_incoming_json(
            r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#,
            Some(&path),
            rev,
            |_| Some("# T".to_owned()),
        );
        assert!(
            !client_is_initialized(&app),
            "late InitializeResult synthesis must not revive a session that timed out during startup"
        );
        assert!(
            reap_owned_fixture_client_and_pid(&mut app.lsp_client, &path, rev, &ready),
            "timed-out startup child must be reaped"
        );
    }
}

// traceability: untraced - CI-MAC1 R1 residual CIMACR1-02 (#253, #661): readiness requires live child plus launch-bound identity and cleanup never signals unbound PIDs
// mutant: read_owned_fixture_pid: accept any integer PID from disk without verifying launch-bound token or live LspClient child
#[test]
#[allow(clippy::too_many_lines)]
fn ci_mac1_r1_02_unbound_ready_is_rejected_and_guard_only_signals_owned_launch() {
    if !Path::new("/usr/bin/python3").exists() {
        return;
    }
    ensure_python_stdio_fixture_warmed();

    // 1. Pre-existing .ready file without a live LspClient child and without launch-bound identity is rejected.
    {
        let dir = ScratchDir::new("ci_mac1_r1_02_ready_without_child");
        let ready = dir.path().join("unbound.ready");
        std::fs::write(&ready, "not-a-child-identity\n").unwrap();
        let mut idle_client = LspClient::new();
        let outcome = wait_for_controlled_stdio_server_result(
            &ready,
            Some(&mut idle_client),
            Duration::from_millis(50),
        );
        assert!(
            outcome.is_err(),
            "ready file was accepted even though LspClient has no child process and file had no launch identity"
        );
    }

    // 2. OwnedFixtureChildGuard dropped on a .ready file containing an unrelated live process PID must not signal that process.
    {
        let dir = ScratchDir::new("ci_mac1_r1_02_wrong_pid_cleanup");
        let ready = dir.path().join("wrong-identity.ready");
        let _token = issue_fixture_launch_token(&ready);
        let mut unrelated = std::process::Command::new("/bin/sleep")
            .arg("10")
            .spawn()
            .expect("spawn unrelated child");
        std::fs::write(&ready, format!("{}\n", unrelated.id())).unwrap();
        {
            let _guard = OwnedFixtureChildGuard::new(ready.clone());
        }
        let status = unrelated.try_wait().expect("poll unrelated child");
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        assert!(
            status.is_none(),
            "OwnedFixtureChildGuard killed an unrelated process whose PID was in the ready file: {status:?}"
        );
    }

    // 3. A live, launch-bound child is stopped and reaped by the guard itself.
    {
        let dir = ScratchDir::new("ci_mac1_r1_02_owned_guard_cleanup");
        let ready = dir.path().join("owned.ready");
        let token = issue_fixture_launch_token(&ready);
        let mut owned = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn owned cleanup fixture");
        std::fs::write(
            pid_file_for_ready(&ready),
            format!("{} {token}\n", owned.id()),
        )
        .unwrap();
        assert!(
            owned_fixture_pid_alive(&ready),
            "owned fixture must be live before guard drop"
        );
        drop(OwnedFixtureChildGuard::new(ready.clone()));
        let still_alive = owned_fixture_pid_alive(&ready);
        if still_alive {
            let _ = owned.kill();
        }
        let _ = owned.wait();
        assert!(
            !still_alive,
            "owned fixture child must be stopped and reaped by its guard"
        );
    }

    // 4. Setup failure / caught-unwind cleanup stops and reaps the launch-bound fixture child and disarms subsequent guard drops.
    {
        let dir = ScratchDir::new("ci_mac1_r1_02_unwind_cleanup");
        let (script, ready) = write_controlled_stdio_server_script_with_delay(&dir, Duration::ZERO);
        let ready_for_unwind = ready.clone();
        let script_for_unwind = script.clone();
        let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = OwnedFixtureChildGuard::new(ready_for_unwind.clone());
            let mut child = std::process::Command::new("/usr/bin/python3")
                .args([
                    script_for_unwind.to_string_lossy().as_ref(),
                    ready_for_unwind.to_string_lossy().as_ref(),
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn launch-bound fixture child");
            let deadline = Instant::now() + Duration::from_secs(2);
            while read_owned_fixture_pid(&ready_for_unwind).is_none() && Instant::now() < deadline {
                std::thread::sleep(FIXTURE_POLL_INTERVAL);
            }
            assert!(
                owned_fixture_pid_alive(&ready_for_unwind),
                "launch-bound fixture child must be alive before simulated setup panic"
            );
            std::mem::forget(child.stdin.take());
            std::mem::forget(child);
            panic!("simulated setup panic after spawning launch-bound child");
        }));
        assert!(unwind_res.is_err(), "simulated setup panic must unwind");
        assert!(
            !owned_fixture_pid_alive(&ready),
            "OwnedFixtureChildGuard must stop launch-bound child during unwind"
        );
    }
}

// traceability: untraced - CI-MAC1 R1 residual CIMACR1-03 (#253, #661): Phase-1 pre-initialize negative control holds across 120ms parent scheduling delay until explicitly released
// mutant: write_controlled_initialize_stdio_server_script_with_delays: send InitializeResult after fixed 20ms sleep without waiting for init_release marker
#[test]
fn ci_mac1_r1_03_negative_control_holds_across_parent_delay_until_init_released() {
    if !Path::new("/usr/bin/python3").exists() {
        return;
    }
    ensure_python_stdio_fixture_warmed();
    let line = "Aé漢🦀Z";
    let (mut app, dir) = create_test_app("Aé漢🦀Z\n");
    let path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    let (script, ready) = write_controlled_initialize_stdio_server_script_with_delays(
        &dir,
        Duration::from_millis(15),
        Duration::from_millis(20),
    );
    let _child_guard = OwnedFixtureChildGuard::new(ready.clone());
    let spec = LspServerSpec {
        language_id: "markdown".to_owned(),
        command: PathBuf::from("/usr/bin/python3"),
        args: vec![
            script.to_string_lossy().into_owned(),
            ready.to_string_lossy().into_owned(),
        ],
        transport: "stdio".to_owned(),
    };
    app.lsp_client
        .start_server(&spec, ConfigSourceLayer::User, &path, rev, "Aé漢🦀Z\n")
        .unwrap();

    wait_for_controlled_stdio_server(&ready, &mut app.lsp_client);
    // Simulate a 120ms parent scheduling pause after .ready creation followed by LspClient::poll
    // before the parent releases InitializeResult.
    std::thread::sleep(Duration::from_millis(120));
    app.lsp_client
        .poll(Some(&path), rev, |_| Some(line.to_owned()));
    assert!(
        !client_is_initialized(&app),
        "Phase-1 negative control must remain uninitialized across a 120ms parent pause until released"
    );
    assert!(
        app.lsp_client
            .request_hover(Some(&path), rev, 0, 10, line)
            .is_none(),
        "hover must remain refused while InitializeResult release marker is withheld"
    );

    release_controlled_initialize(&ready);
    wait_for_lsp_client_initialized(&mut app, &path, rev, line);
    assert!(client_is_initialized_at(&app, rev));
    let req_id = app
        .lsp_client
        .request_hover(Some(&path), rev, 0, 10, line)
        .expect("hover request succeeds after parent releases InitializeResult");
    assert!(req_id >= 2);
    drop(app);
    stop_and_reap_owned_fixture_pid(&ready);
    assert!(!owned_fixture_pid_alive(&ready));
}

fn diag_entry(
    line: usize,
    col_utf8: usize,
    severity: u8,
    message: &str,
) -> super::lsp_client::LspDiagnostic {
    super::lsp_client::LspDiagnostic {
        line,
        col_utf8,
        col_utf16: u32::try_from(col_utf8).unwrap_or(u32::MAX),
        severity,
        message: message.to_owned(),
    }
}

// traceability: untraced - postv1-lsp-diagnostic-navigation PV-DIAGNAV-01, PV-DIAGNAV-02 (#661): f8 and shift+f8 order diagnostics by (line, col_utf8) with server tiebreak, move the caret, clear selection, and preserve document/revision/history
// mutant: crates/editxr-app/src/editor.rs::jump_to_lsp_diagnostic (leaving f8/shift+f8 unbound, skipping (line, col_utf8) sort, or keeping selection fails pv_diagnav_01_02_f8_and_shift_f8_visit_diagnostics_in_position_order)
#[test]
fn pv_diagnav_01_02_f8_and_shift_f8_visit_diagnostics_in_position_order() {
    let text = "line-00-content\nline-01-content\nline-02-content\nline-03-content\nline-04-content\nline-05-content\nline-06-content\nline-07-content\nline-08-content\nline-09-content\nline-10-content\n";
    let (mut app, _dir) = create_test_app(text);
    // Exercise history so history preservation is non-vacuous.
    app.handle_key("!");
    let rev = app.editor_state.document.revision();
    let before_bytes = app.editor_state.document.rope().to_bytes();
    let before_history = app.editor_state.document.history().clone();
    assert!(before_history.can_undo());
    // Inject out of position order to prove (line, col_utf8) ordering.
    app.lsp_client.inject_diagnostics_for_test(
        rev,
        vec![
            diag_entry(9, 1, 3, "third\x1b[31m diag"),
            diag_entry(2, 0, 2, "first diag"),
            diag_entry(5, 3, 1, "second diag"),
        ],
    );
    app.cursor_row = 4;
    app.cursor_col = 0;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(2);
    assert!(app.selection_range().is_some());

    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (5, 3));
    assert!(app.selection_range().is_none());
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 2 of 3: error: second diag")
    );

    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (9, 1));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 3 of 3: information: third diag")
    );
    assert!(
        !app.notification.as_deref().unwrap_or("").contains('\x1b'),
        "notice must never print terminal escapes"
    );

    app.handle_key("shift+f8");
    assert_eq!((app.cursor_row, app.cursor_col), (5, 3));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 2 of 3: error: second diag")
    );

    assert_eq!(app.editor_state.document.rope().to_bytes(), before_bytes);
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(app.editor_state.document.history(), &before_history);
    assert!(app.lsp_client.sent_messages().is_empty());

    // Server-order tiebreak when two diagnostics share the same (line, col_utf8).
    app.lsp_client.inject_diagnostics_for_test(
        rev,
        vec![
            diag_entry(5, 3, 2, "tie-first"),
            diag_entry(5, 3, 4, "tie-second"),
        ],
    );
    app.cursor_row = 4;
    app.cursor_col = 0;
    app.handle_key("f8");
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 1 of 2: warning: tie-first")
    );
    app.cursor_row = 6;
    app.cursor_col = 0;
    app.handle_key("shift+f8");
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 2 of 2: hint: tie-second")
    );
}

// traceability: untraced - postv1-lsp-diagnostic-navigation PV-DIAGNAV-03 (#661): f8 and shift+f8 wrap once at document ends and do not skip a single diagnostic at the caret
// mutant: crates/editxr-app/src/editor.rs::jump_to_lsp_diagnostic (using >= instead of > or dropping the wrap fails pv_diagnav_03_wraps_at_ends_and_keeps_single_diagnostic_at_caret)
#[test]
fn pv_diagnav_03_wraps_at_ends_and_keeps_single_diagnostic_at_caret() {
    let text = "line-00-content\nline-01-content\nline-02-content\nline-03-content\nline-04-content\nline-05-content\nline-06-content\nline-07-content\nline-08-content\nline-09-content\nline-10-content\n";
    let (mut app, _dir) = create_test_app(text);
    let rev = app.editor_state.document.revision();
    app.lsp_client.inject_diagnostics_for_test(
        rev,
        vec![
            diag_entry(2, 0, 2, "first diag"),
            diag_entry(5, 3, 1, "second diag"),
            diag_entry(9, 1, 3, "third diag"),
        ],
    );

    // Caret on last diagnostic (9, 1): f8 wraps to (2, 0), shift+f8 wraps back to (9, 1).
    app.cursor_row = 9;
    app.cursor_col = 1;
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 1 of 3: warning: first diag")
    );

    app.handle_key("shift+f8");
    assert_eq!((app.cursor_row, app.cursor_col), (9, 1));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 3 of 3: information: third diag")
    );

    // Single diagnostic located at the caret: notice is shown and caret stays put.
    app.lsp_client
        .inject_diagnostics_for_test(rev, vec![diag_entry(5, 3, 1, "only diag")]);
    app.cursor_row = 5;
    app.cursor_col = 3;
    app.notification = None;
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (5, 3));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 1 of 1: error: only diag")
    );
    app.notification = None;
    app.handle_key("shift+f8");
    assert_eq!((app.cursor_row, app.cursor_col), (5, 3));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 1 of 1: error: only diag")
    );
}

// traceability: untraced - postv1-lsp-diagnostic-navigation PV-DIAGNAV-04 (#661): absent, stale-revision, or unsynced diagnostics leave caret, selection, document, revision, history, and save state unchanged
// mutant: crates/editxr-app/src/editor.rs::jump_to_lsp_diagnostic (ignoring current revision or clearing selection when diagnostics are empty fails pv_diagnav_04_absent_stale_or_unsynced_diagnostics_leave_state_unchanged)
#[test]
fn pv_diagnav_04_absent_stale_or_unsynced_diagnostics_leave_state_unchanged() {
    let (mut app, _dir) = create_test_app("first line\nsecond line\nthird line\n");
    let rev1 = app.editor_state.document.revision();
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);

    // 1. Absent diagnostics.
    app.handle_key("f8");
    assert_eq!(
        app.notification.as_deref(),
        Some("No diagnostics for this revision")
    );
    assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(1))
    );
    assert_eq!(app.editor_state.document.revision(), rev1);
    assert!(app.editor_state.document.is_clean());

    // 2. Diagnostics belong to an older revision after an edit.
    app.lsp_client
        .inject_diagnostics_for_test(rev1, vec![diag_entry(0, 0, 1, "old rev diag")]);
    app.clear_selection();
    app.handle_key("x");
    let rev2 = app.editor_state.document.revision();
    assert!(rev2 > rev1);
    let bytes_after_edit = app.editor_state.document.rope().to_bytes();
    let history_after_edit = app.editor_state.document.history().clone();
    assert!(history_after_edit.can_undo());
    let caret_after_edit = (app.cursor_row, app.cursor_col);
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);

    for key in ["f8", "shift+f8"] {
        app.notification = None;
        app.handle_key(key);
        assert_eq!(
            app.notification.as_deref(),
            Some("No diagnostics for this revision")
        );
        assert_eq!((app.cursor_row, app.cursor_col), caret_after_edit);
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (Some(0), Some(0))
        );
        assert_eq!(
            app.editor_state.document.rope().to_bytes(),
            bytes_after_edit
        );
        assert_eq!(app.editor_state.document.revision(), rev2);
        assert_eq!(app.editor_state.document.history(), &history_after_edit);
        assert!(!app.editor_state.document.is_clean());
    }

    // 3. Document not synchronized for current revision.
    app.lsp_client
        .inject_diagnostics_for_test(rev2, vec![diag_entry(0, 0, 1, "unsynced diag")]);
    app.lsp_client.mark_document_unsynced(rev2);
    app.notification = None;
    app.handle_key("f8");
    assert_eq!(
        app.notification.as_deref(),
        Some("No diagnostics for this revision")
    );
    assert_eq!((app.cursor_row, app.cursor_col), caret_after_edit);
}

// traceability: untraced - postv1-lsp-diagnostic-navigation PV-DIAGNAV-05, PV-DIAGNAV-06 (#661): mid-grapheme combining/wide/ZWJ columns snap to grapheme start, deleted lines are skipped, and secondary cursors refuse the move
// mutant: crates/editxr-app/src/editor.rs::jump_to_lsp_diagnostic (skipping grapheme cluster snap, keeping vanished lines, or skipping secondary-cursor refusal fails pv_diagnav_05_06_combining_column_deleted_line_and_multiple_cursors)
#[test]
fn pv_diagnav_05_06_combining_column_deleted_line_and_multiple_cursors() {
    // Line 0: 'a' (0..1), 'e' (1..2), U+0301 combining acute (2..4), 'z' (4..5).
    // Line 1: '漢' (0..3), ZWJ sequence "👨\u{200d}💻" (3..14: '👨' 3..7, ZWJ 7..10, '💻' 10..14), '!' (14..15).
    let (mut app, _dir) = create_test_app("ae\u{0301}z\n漢👨\u{200d}💻!");
    let rev = app.editor_state.document.revision();
    let line_count = app.line_count();
    assert_eq!(line_count, 2);
    app.lsp_client.inject_diagnostics_for_test(
        rev,
        vec![
            diag_entry(0, 2, 1, "mid-combining"),
            diag_entry(0, 99, 2, "past-line-end"),
            diag_entry(line_count - 1, 1, 3, "mid-wide-cjk"),
            diag_entry(line_count - 1, 7, 4, "mid-zwj-cluster"),
            diag_entry(line_count, 0, 1, "deleted-line-at-count"),
            diag_entry(line_count + 3, 0, 1, "deleted-line-beyond"),
        ],
    );
    app.cursor_row = 0;
    app.cursor_col = 0;

    app.handle_key("f8");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 1),
        "byte 2 inside combining cluster must snap to grapheme start at byte 1"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 1 of 4: error: mid-combining"),
        "vanished lines at/beyond line_count must be excluded from live diagnostic count"
    );

    app.handle_key("f8");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 5),
        "out-of-range byte column 99 must clamp to live line length 5"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 2 of 4: warning: past-line-end")
    );

    app.handle_key("f8");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 0),
        "mid-UTF-8 byte 1 inside wide CJK glyph must snap to byte 0"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 3 of 4: information: mid-wide-cjk")
    );

    app.handle_key("f8");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 3),
        "byte 7 inside ZWJ sequence must snap to cluster start at byte 3"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 4 of 4: hint: mid-zwj-cluster")
    );

    // Narrow-terminal render check at widths 1..=3 and 24 after resize.
    for width in [1u16, 2, 3, 24] {
        let frame = app.render_frame(width, 6);
        assert!(!frame_contains_escape_or_control(&frame));
    }

    // Next f8 skips vanished lines and wraps back to diagnostic 1 at (0, 1).
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 1));

    // Secondary cursors refuse the move without changing any cursor or selection.
    app.handle_key("ctrl+alt+down");
    assert!(app.has_secondary_cursors());
    let primary_before = (app.cursor_row, app.cursor_col);
    let secondary_before = app.secondary_cursors().to_vec();
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);

    for key in ["f8", "shift+f8"] {
        app.notification = None;
        app.handle_key(key);
        assert_eq!(
            app.notification.as_deref(),
            Some("LSP diagnostics: cannot jump with multiple cursors")
        );
        assert_eq!((app.cursor_row, app.cursor_col), primary_before);
        assert_eq!(app.secondary_cursors(), secondary_before.as_slice());
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            (Some(0), Some(0))
        );
    }
}

// traceability: untraced - postv1-lsp-diagnostic-navigation PV-DIAGNAV-07 (#661): open palette, prompt, or modal owners receive f8/shift+f8 without moving the caret
// mutant: crates/editxr-app/src/editor.rs::route_key (routing f8/shift+f8 ahead of palette/prompt/modal handlers fails pv_diagnav_07_modal_and_prompt_owners_consume_f8_without_moving_caret)
#[test]
fn pv_diagnav_07_modal_and_prompt_owners_consume_f8_without_moving_caret() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma\n");
    let rev = app.editor_state.document.revision();
    app.lsp_client.inject_diagnostics_for_test(
        rev,
        vec![
            diag_entry(1, 2, 1, "beta diag"),
            diag_entry(2, 1, 2, "gamma diag"),
        ],
    );
    app.cursor_row = 0;
    app.cursor_col = 0;

    // 1. Command palette open owns input.
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.handle_key("f8");
    app.handle_key("shift+f8");
    assert!(app.command_palette.is_open());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    // 2. Find prompt open owns input.
    app.handle_key("ctrl+f");
    assert!(app.find_query.is_some());
    app.handle_key("f8");
    app.handle_key("shift+f8");
    assert!(app.find_query.is_some());
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    app.handle_key("esc");
    assert!(app.find_query.is_none());

    // 3. Modal subset Normal mode owns input.
    app.raw_view = true;
    app.toggle_modal_subset();
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
    app.toggle_modal_subset();

    // 4. Once modal/prompt owners are closed, f8 moves the caret as normal.
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 1 of 2: error: beta diag")
    );
}

fn make_outline_overlay(rev: BufferRevision, truncated: bool) -> LspSymbolsOverlay {
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision: rev,
        symbols: vec![
            LspSymbolEntry {
                name: "alpha".to_owned(),
                kind: "fn",
                depth: 1,
                line: 0,
                character: 3,
            },
            LspSymbolEntry {
                name: "beta".to_owned(),
                kind: "fn",
                depth: 1,
                line: 1,
                character: 5,
            },
            LspSymbolEntry {
                name: "gamma".to_owned(),
                kind: "struct",
                depth: 1,
                line: 1,
                character: 10,
            },
            LspSymbolEntry {
                name: "delta".to_owned(),
                kind: "fn",
                depth: 2,
                line: 2,
                character: 4,
            },
        ],
        truncated,
    })
}

// traceability: untraced - post-v1 r1062-661-lsp-outline-picker-home-end R1062-661-LSPOUT-01, R1062-661-LSPOUT-02 (#661): Home and End select the first and last symbol entry in LspSymbolsOverlay without selecting the truncation row
// mutant: crates/editxr-app/src/editor/lsp_client.rs::LspSymbolsOverlay::select_first (setting selected = 1 instead of 0 or selecting symbols.len() on the truncation row in select_last fails r1062_661_lspout_01_04_home_and_end_select_first_and_last_outline_symbol)
#[test]
fn r1062_661_lspout_01_04_home_and_end_select_first_and_last_outline_symbol() {
    let (mut app, _dir) = create_test_app("fn alpha() {}\n  fn beta() {}\n    fn delta() {}\n");
    let rev = app.editor_state.document.revision();
    app.lsp_symbols_overlay = Some(make_outline_overlay(rev, true));

    app.handle_key("down");
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1,
        "precondition: symbol index 1 is highlighted"
    );

    app.handle_key("end");
    let overlay = app
        .lsp_symbols_overlay
        .as_ref()
        .expect("picker stays open on End");
    assert_eq!(
        overlay.selected(),
        3,
        "R1062-661-LSPOUT-02: End must select the last symbol entry (index 3), never the truncation row"
    );
    assert_eq!(
        overlay.selected_symbol().map(|s| s.name.as_str()),
        Some("delta")
    );
    let lines_end = overlay.render_lines();
    assert_eq!(lines_end.len(), 6, "header + 4 symbols + truncation footer");
    assert!(lines_end[4].starts_with("> "), "{lines_end:?}");
    assert_eq!(lines_end[5], "  truncated");

    app.handle_key("home");
    let overlay = app
        .lsp_symbols_overlay
        .as_ref()
        .expect("picker stays open on Home");
    assert_eq!(
        overlay.selected(),
        0,
        "R1062-661-LSPOUT-01: Home must select the first symbol entry (index 0)"
    );
    assert_eq!(
        overlay.selected_symbol().map(|s| s.name.as_str()),
        Some("alpha")
    );
    let lines_home = overlay.render_lines();
    assert!(lines_home[1].starts_with("> "), "{lines_home:?}");

    // Empty symbols list boundary: select_last and select_first clamp safely to 0.
    let mut empty = LspSymbolsOverlay::new(LspSymbolsResult {
        revision: rev,
        symbols: Vec::new(),
        truncated: false,
    });
    empty.select_last();
    assert_eq!(empty.selected(), 0);
    empty.select_first();
    assert_eq!(empty.selected(), 0);
}

// traceability: untraced - post-v1 r1062-661-lsp-outline-picker-home-end R1062-661-LSPOUT-03 (#661): Enter after End or Home closes the picker and jumps the primary caret to the highlighted symbol
// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (closing the picker on End before Enter or failing to route home/end to select_first/select_last fails r1062_661_lspout_03_enter_after_end_and_home_jumps_caret_to_selected_symbol)
#[test]
fn r1062_661_lspout_03_enter_after_end_and_home_jumps_caret_to_selected_symbol() {
    let (mut app, _dir) = create_test_app("fn alpha() {}\n  fn beta() {}\n    fn delta() {}\n");
    let rev = app.editor_state.document.revision();
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.lsp_symbols_overlay = Some(make_outline_overlay(rev, true));

    // When command palette is open on top of the outline picker, !lsp_symbols_owns_input() holds.
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    app.command_palette
        .open(editxr_core::command_palette::PaletteContext::default());
    assert!(!app.lsp_symbols_owns_input());
    app.handle_key("end");
    app.handle_key("home");
    assert_eq!(
        app.lsp_symbols_overlay.as_ref().unwrap().selected(),
        1,
        "when the picker does not own input, home/end must not change its selection"
    );
    app.command_palette.close();
    assert!(app.lsp_symbols_owns_input());

    // End then Enter jumps to the last symbol at row 2, column 4 and closes the picker.
    app.handle_key("end");
    assert!(
        app.lsp_symbols_overlay.is_some(),
        "End must keep the picker open before Enter"
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 0),
        "caret must not move before Enter"
    );
    app.handle_key("enter");
    assert!(
        app.lsp_symbols_overlay.is_none(),
        "R1062-661-LSPOUT-03: Enter after End must close the picker"
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, 4),
        "R1062-661-LSPOUT-03: Enter after End must jump the primary caret to row 2, column 4"
    );
    assert_eq!(app.editor_state.document.revision(), rev);

    // Home after End then Enter jumps to the first symbol at row 0, column 3.
    app.lsp_symbols_overlay = Some(make_outline_overlay(rev, false));
    app.handle_key("end");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 3);
    app.handle_key("home");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("enter");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, 3),
        "R1062-661-LSPOUT-03: Enter after Home must jump the primary caret to row 0, column 3"
    );
    assert_eq!(app.editor_state.document.revision(), rev);
}

// traceability: untraced - post-v1 r1062-661-lsp-outline-picker-home-end R1062-661-LSPOUT-04 (#661): pressing Home or End in the open picker leaves the document bytes, caret position, selection, buffer revision, and undo history untouched before Enter
// mutant: crates/editxr-app/src/editor.rs::try_lsp_symbols_key (moving cursor_col on Home or End before Enter fails r1062_661_lspout_04_home_and_end_preserve_document_caret_and_revision_before_enter)
#[test]
fn r1062_661_lspout_04_home_and_end_preserve_document_caret_and_revision_before_enter() {
    let (mut app, _dir) = create_test_app("fn alpha() {}\n  fn beta() {}\n    fn delta() {}\n");
    app.handle_key("x");
    app.handle_key("ctrl+z");
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let before = snapshot(&app);
    assert_eq!(before.cursor, (0, 2));

    app.lsp_symbols_overlay = Some(make_outline_overlay(before.revision, true));

    app.handle_key("end");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 3);
    assert_eq!(
        snapshot(&app),
        before,
        "R1062-661-LSPOUT-04: End in the open picker must not move the caret or modify document state"
    );

    app.handle_key("home");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 0);
    assert_eq!(
        snapshot(&app),
        before,
        "R1062-661-LSPOUT-04: Home in the open picker must not move the caret or modify document state"
    );

    app.handle_key("esc");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(
        snapshot(&app),
        before,
        "R1062-661-LSPOUT-04: closing with Esc after End and Home leaves document, caret, selection, revision, and history unchanged"
    );
}

fn page_outline_overlay(revision: BufferRevision, count: usize) -> LspSymbolsOverlay {
    LspSymbolsOverlay::new(LspSymbolsResult {
        revision,
        symbols: (0..count)
            .map(|index| LspSymbolEntry {
                name: format!("symbol{index}"),
                kind: "fn",
                depth: 1,
                line: u32::try_from(index).expect("bounded fixture"),
                character: 3,
            })
            .collect(),
        truncated: true,
    })
}

// traceability: untraced - post-v1 R1063-661-LSPOPG-01..04 (#661): pages move eight entries, clamp, and preserve document, caret, selection, revision and history before Enter
// mutant: LSP_PICKER_PAGE_ROWS = 1 or 16, wrapping past the end, or closing on page-down fails this test
#[test]
fn r1063_661_lspopg_01_04_page_keys_move_highlight_by_eight_and_clamp() {
    let (mut app, _dir) = create_test_app(&"symbol\n".repeat(20));
    app.handle_key("x");
    app.handle_key("ctrl+z");
    app.cursor_row = 0;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let before = snapshot(&app);
    assert!(
        before.history.can_redo(),
        "history preservation is non-vacuous"
    );
    app.lsp_symbols_overlay = Some(page_outline_overlay(before.revision, 20));
    app.handle_key("down");
    app.handle_key("down");
    assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 2);

    for (key, expected) in [
        ("page-down", 10),
        ("page-down", 18),
        ("page-up", 10),
        ("page-down", 18),
        ("page-down", 19),
        ("page-down", 19),
        ("page-up", 11),
        ("page-up", 3),
        ("page-up", 0),
        ("page-up", 0),
    ] {
        let notification = app.notification.clone();
        app.handle_key(key);
        let overlay = app
            .lsp_symbols_overlay
            .as_ref()
            .expect("paging keeps picker open");
        assert_eq!(
            overlay.selected(),
            expected,
            "{key} moves eight entries and clamps"
        );
        assert_eq!(
            overlay.selected_symbol().unwrap().name,
            format!("symbol{expected}")
        );
        assert_eq!(snapshot(&app), before, "{key} must only move the highlight");
        assert_eq!(
            app.notification, notification,
            "paging does not initiate a request"
        );
        assert!(
            app.lsp_definition_overlay.is_none(),
            "paging loads no preview"
        );
    }
    app.handle_key("esc");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(snapshot(&app), before);
}

// traceability: untraced - post-v1 R1063-661-LSPOPG-03 (#661): short, empty and singleton outlines clamp without wrapping or selecting the truncation row
// mutant: wrapping past the end in LspSymbolsOverlay::move_page fails this test
#[test]
fn r1063_661_lspopg_03_small_and_empty_outlines_clamp_without_wrapping() {
    for count in [9, 8, 5, 1, 0] {
        let (mut app, _dir) = create_test_app("symbol\n");
        let before = snapshot(&app);
        app.lsp_symbols_overlay = Some(page_outline_overlay(before.revision, count));
        app.handle_key("down");
        assert_eq!(
            app.lsp_symbols_overlay.as_ref().unwrap().selected(),
            usize::from(count > 1)
        );
        for (key, expected) in [
            ("page-down", count.saturating_sub(1)),
            ("page-down", count.saturating_sub(1)),
            ("page-up", 0),
            ("page-up", 0),
        ] {
            app.handle_key(key);
            let overlay = app
                .lsp_symbols_overlay
                .as_ref()
                .expect("paging keeps picker open");
            assert_eq!(overlay.selected(), expected, "{count} entries, {key}");
            assert_eq!(overlay.selected_symbol().is_some(), count != 0);
            assert_eq!(snapshot(&app), before);
        }
    }
}

// traceability: untraced - post-v1 R1063-661-LSPOPG-01/04 (#661): paging does not jump; Enter still jumps to the highlighted symbol and closes the picker
// mutant: LSP_PICKER_PAGE_ROWS = 1 or closing on page-down fails this test
#[test]
fn r1063_661_lspopg_enter_after_paging_jumps_only_to_highlighted_symbol() {
    let (mut app, _dir) = create_test_app(&"symbol\n".repeat(20));
    let before = snapshot(&app);
    app.lsp_symbols_overlay = Some(page_outline_overlay(before.revision, 20));
    app.handle_key("down");
    app.handle_key("down");
    app.handle_key("page-down");
    assert_eq!(
        app.lsp_symbols_overlay
            .as_ref()
            .expect("open before Enter")
            .selected(),
        10
    );
    assert_eq!(snapshot(&app), before);
    app.handle_key("enter");
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!((app.cursor_row, app.cursor_col), (10, 3));
    assert_eq!(app.document_bytes(), before.bytes);
    assert_eq!(app.editor_state.document.revision(), before.revision);
    assert_eq!(app.editor_state.document.history(), &before.history);
}

// traceability: untraced - post-v1 R1063-661-LSPOPG-01/02 owner boundary (#661): palette-covered and undrawable pickers refuse Page Up and Page Down
// mutant: bypassing lsp_symbols_owns_input for page keys fails this test
#[test]
fn r1063_661_lspopg_page_keys_refuse_palette_and_small_viewport_ownership() {
    let (mut app, _dir) = create_test_app(&"symbol\n".repeat(20));
    app.lsp_symbols_overlay = Some(page_outline_overlay(
        app.editor_state.document.revision(),
        20,
    ));
    app.handle_key("down");
    app.command_palette
        .open(editxr_core::command_palette::PaletteContext::default());
    for key in ["page-down", "page-up"] {
        assert!(!app.try_lsp_symbols_key(key), "palette owns {key}");
        app.handle_key(key);
        assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    }
    app.command_palette.close();
    app.viewport = (1, 1);
    for key in ["page-down", "page-up"] {
        assert!(
            !app.try_lsp_symbols_key(key),
            "small viewport does not give picker {key}"
        );
        assert_eq!(app.lsp_symbols_overlay.as_ref().unwrap().selected(), 1);
    }
}

fn page_definition_overlay(
    revision: BufferRevision,
    doc_path: &Path,
    count: usize,
) -> lsp_client::LspDefinitionOverlay {
    lsp_client::LspDefinitionOverlay::new(lsp_client::LspDefinitionResult {
        revision,
        workspace_root: doc_path.parent().unwrap().to_path_buf(),
        doc_path: doc_path.to_path_buf(),
        targets: (0..count)
            .map(|index| lsp_client::LspDefinitionTarget {
                uri: lsp_client::file_uri_for(doc_path),
                start_line: u32::try_from(index).expect("bounded fixture"),
                start_char: 0,
                end_line: u32::try_from(index).expect("bounded fixture"),
                end_char: 1,
            })
            .collect(),
    })
}

// traceability: untraced - post-v1 R1063-661-LSPDPG-01..04 (#661): pages move eight targets, clamp and preserve document, caret, selection, revision and history
// mutant: definition move_page uses one or sixteen entries, wraps, closes or moves the caret
#[test]
fn r1063_661_lspdpg_01_04_page_keys_move_highlight_by_eight_and_clamp() {
    let (mut app, dir) = create_test_app(&"target\n".repeat(20));
    app.handle_key("x");
    app.handle_key("ctrl+z");
    app.cursor_row = 0;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let before = snapshot(&app);
    assert!(
        before.history.can_redo(),
        "history preservation is non-vacuous"
    );
    let path = dir.path().join("test.md").canonicalize().unwrap();
    app.lsp_definition_overlay = Some(page_definition_overlay(before.revision, &path, 20));
    app.handle_key("down");
    app.handle_key("down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 2);
    for (key, expected) in [
        ("page-down", 10),
        ("page-down", 18),
        ("page-up", 10),
        ("page-down", 18),
        ("page-down", 19),
        ("page-down", 19),
        ("page-up", 11),
        ("page-up", 3),
        ("page-up", 0),
        ("page-up", 0),
    ] {
        let notification = app.notification.clone();
        app.handle_key(key);
        let overlay = app
            .lsp_definition_overlay
            .as_ref()
            .expect("paging keeps picker open");
        assert_eq!(
            overlay.selected(),
            expected,
            "{key} moves eight targets and clamps"
        );
        assert_eq!(
            overlay.targets()[expected].start_line,
            u32::try_from(expected).unwrap()
        );
        assert!(
            overlay.preview_lines().is_empty(),
            "paging loads no preview before Enter"
        );
        assert_eq!(
            app.notification, notification,
            "paging does not request or load a preview"
        );
        assert_eq!(snapshot(&app), before, "{key} moves only the highlight");
    }
    app.handle_key("esc");
    assert!(app.lsp_definition_overlay.is_none());
    assert_eq!(snapshot(&app), before);
}

// traceability: untraced - post-v1 R1063-661-LSPDPG-03 (#661): definition paging clamps short, exact-page, page-plus-one, singleton, empty and maximum lists
// mutant: definition move_page wraps past the end
#[test]
fn r1063_661_lspdpg_03_small_and_empty_targets_clamp_without_wrapping() {
    for count in [32, 9, 8, 5, 1, 0] {
        let (mut app, dir) = create_test_app(&"target\n".repeat(32));
        let before = snapshot(&app);
        let path = dir.path().join("test.md").canonicalize().unwrap();
        app.lsp_definition_overlay = Some(page_definition_overlay(before.revision, &path, count));
        app.handle_key("down");
        assert_eq!(
            app.lsp_definition_overlay.as_ref().unwrap().selected(),
            usize::from(count > 1)
        );
        // Repeated keys prove clamping at both ends, including the 32-target bound.
        for key in ["page-down", "page-up"] {
            for _ in 0..5 {
                app.handle_key(key);
            }
            let overlay = app
                .lsp_definition_overlay
                .as_ref()
                .expect("picker stays open");
            assert_eq!(
                overlay.selected(),
                if key == "page-down" {
                    count.saturating_sub(1)
                } else {
                    0
                },
                "{count} targets, {key}"
            );
            assert_eq!(snapshot(&app), before);
            assert!(overlay.preview_lines().is_empty());
        }
    }
}

// traceability: untraced - post-v1 R1063-661-LSPDPG-01/04 (#661): paging preserves an existing preview until Enter explicitly previews the new target
// mutant: page-down loads the preview or uses a one-entry page
#[test]
fn r1063_661_lspdpg_enter_alone_previews_the_highlighted_target_after_paging() {
    use std::fmt::Write as _;

    let mut text = String::new();
    for index in 0..20 {
        writeln!(text, "target{index}").unwrap();
    }
    let (mut app, dir) = create_test_app(&text);
    let before = snapshot(&app);
    let path = dir.path().join("test.md").canonicalize().unwrap();
    app.lsp_definition_overlay = Some(page_definition_overlay(before.revision, &path, 20));
    app.handle_key("enter");
    let preview = app
        .lsp_definition_overlay
        .as_ref()
        .unwrap()
        .preview_lines()
        .to_vec();
    assert!(!preview.is_empty(), "existing preview is non-vacuous");
    assert!(!preview.iter().any(|line| line.contains("target16")));
    app.handle_key("page-down");
    app.handle_key("page-down");
    let overlay = app
        .lsp_definition_overlay
        .as_ref()
        .expect("page keeps picker open");
    assert_eq!(overlay.selected(), 16);
    assert_eq!(
        overlay.preview_lines(),
        preview,
        "page must not load or clear the preview"
    );
    assert_eq!(snapshot(&app), before);
    app.handle_key("enter");
    let overlay = app
        .lsp_definition_overlay
        .as_ref()
        .expect("Enter keeps the read-only preview picker open");
    assert!(overlay
        .preview_lines()
        .iter()
        .any(|line| line.contains("target16")));
    assert_ne!(overlay.preview_lines(), preview);
    assert_eq!(snapshot(&app), before);
}

// traceability: untraced - post-v1 R1063-661-LSPDPG-01/02 owner boundary (#661): covered and undrawable definition pickers refuse both page keys
// mutant: bypass lsp_picker_owns_input for page-up or page-down
#[test]
fn r1063_661_lspdpg_page_keys_refuse_palette_and_small_viewport_ownership() {
    let (mut app, dir) = create_test_app(&"target\n".repeat(20));
    let path = dir.path().join("test.md").canonicalize().unwrap();
    app.lsp_definition_overlay = Some(page_definition_overlay(
        app.editor_state.document.revision(),
        &path,
        20,
    ));
    app.handle_key("down");
    let before = snapshot(&app);
    app.command_palette
        .open(editxr_core::command_palette::PaletteContext::default());
    for key in ["page-down", "page-up"] {
        assert!(!app.try_lsp_definition_key(key), "palette owns {key}");
        app.handle_key(key);
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    }
    app.command_palette.close();
    app.viewport = (1, 1);
    for key in ["page-down", "page-up"] {
        assert!(
            !app.try_lsp_definition_key(key),
            "undrawable picker does not own {key}"
        );
        assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    }
    assert_eq!(snapshot(&app), before);
}
