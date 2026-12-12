//! The editor's end of local JSON-RPC IPC (spec §19, F-018).
//!
//! The listener threads in `editxr_ipc::listener` hold no editor state. They
//! hand validated requests to this host through a bounded channel; the UI
//! thread takes at most [`MAX_IPC_PER_PASS`] per loop pass, reduces each as
//! [`AppCommand::Rpc`](editxr_core::AppCommand::Rpc), and routes the
//! reducer's `Effect::SendRpc` back to the waiting connection. Nothing here
//! blocks: every reply is a `try_send` into a capacity-1 channel whose
//! receiver is already waiting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use editxr_core::command::{RpcEnvelope, RpcRequest};
use editxr_document::ClientId;
use editxr_ipc::limits::Limits;
use editxr_ipc::permission::AgentOperation;
use editxr_ipc::{AgentRole, CapabilityPolicy, GlobalStopController};
use editxr_ipc::{
    AppServerMutationRequest, ApprovalRequest, BoundSocket, CodexAppServerIngest,
    CodexAppServerRefuse, CodexAppServerSession, CodexAppServerTransport, CodexEvent, IpcHandle,
    IpcListener, IpcRequest, ProtocolError,
};

/// Requests reduced per loop pass, matching ADR-013's per-turn command bound.
pub(crate) const MAX_IPC_PER_PASS: usize = 8;

/// Marker lines the binary emits for R411A/R411B App Server witnesses.
pub(crate) const CODEX_APP_SERVER_CONNECTED: &str = "CODEX_APP_SERVER_CONNECTED";
pub(crate) const CODEX_APP_SERVER_REFUSED: &str = "CODEX_APP_SERVER_REFUSED";
pub(crate) const CODEX_APP_SERVER_APPROVAL_PENDING: &str = "CODEX_APP_SERVER_APPROVAL_PENDING";
pub(crate) const CODEX_APP_SERVER_APPROVAL_ACCEPTED: &str = "CODEX_APP_SERVER_APPROVAL_ACCEPTED";
pub(crate) const CODEX_APP_SERVER_APPROVAL_REJECTED: &str = "CODEX_APP_SERVER_APPROVAL_REJECTED";
pub(crate) const CODEX_APP_SERVER_UNAPPROVED_REFUSED: &str = "CODEX_APP_SERVER_UNAPPROVED_REFUSED";
pub(crate) const CODEX_APP_SERVER_MUTATION_APPLIED: &str = "CODEX_APP_SERVER_MUTATION_APPLIED";
pub(crate) const CODEX_APP_SERVER_MUTATION_REFUSED: &str = "CODEX_APP_SERVER_MUTATION_REFUSED";

#[derive(Debug, Clone)]
struct ListenerConfig {
    runtime_dir: Option<PathBuf>,
    pid: u32,
    limits: Limits,
    reply_timeout: Duration,
    original_writes_allowed: bool,
    reviewer_proposals_enabled: bool,
}

pub(crate) struct IpcHost {
    handle: Option<IpcHandle>,
    inbox: Option<Receiver<IpcRequest>>,
    pending: HashMap<(ClientId, String), SyncSender<String>>,
    write_grant: Arc<AtomicBool>,
    /// Global Stop Agents state (F-027). The socket transport has no
    /// out-of-band cancel, so no agent is registered for cancellation: a stop
    /// fails closed by refusing mutations (1010) and revoking credentials.
    stop: GlobalStopController,
    started: Instant,
    /// Original trusted listener location and policy captured at startup so
    /// explicit resume never re-reads process environment to widen authority.
    listener_config: Option<ListenerConfig>,
    /// Set once `shutdown` or `stop_accepting` begins; blocks any subsequent resume.
    shutting_down: bool,
    #[cfg(test)]
    last_resume_discarded_inbox: usize,
    /// Optional Codex App Server child + registration state (R411A; F-019 stay reach=no).
    codex_app_server: Option<CodexAppServerLink>,
}

struct CodexAppServerLink {
    transport: CodexAppServerTransport,
    session: CodexAppServerSession,
    probe_after_disconnect: bool,
    probed: bool,
    /// Latest pending approval surfaced to the editor (cleared on resolve/disconnect).
    visible_pending: Option<ApprovalRequest>,
    /// Latest pending mutation after approval (cleared on apply/refuse/disconnect).
    visible_mutation: Option<AppServerMutationRequest>,
}

impl IpcHost {
    /// Binds the local IPC socket (XDG when set, else `/tmp`) and starts the listener.
    ///
    /// # Errors
    ///
    /// Why IPC is unavailable. The editor runs without it (survivable).
    pub(crate) fn start_from_env(
        writes_allowed: bool,
        reviewer_proposals_enabled: bool,
    ) -> Result<Self, String> {
        let xdg = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from);
        let mut host = Self::start_for_runtime(
            xdg,
            std::process::id(),
            writes_allowed,
            reviewer_proposals_enabled,
            Duration::from_secs(2),
        )?;
        // App Server connect failures must not tear down F-018 local IPC (B2).
        host.maybe_start_codex_app_server_from_env(writes_allowed);
        Ok(host)
    }

    /// Binds an authenticated local IPC listener for an explicit trusted
    /// runtime location and retains its original authority/policy for explicit
    /// resume (F-027 / #419).
    pub(crate) fn start_for_runtime(
        runtime_dir: Option<PathBuf>,
        pid: u32,
        writes_allowed: bool,
        reviewer_proposals_enabled: bool,
        reply_timeout: Duration,
    ) -> Result<Self, String> {
        let limits = Limits::default();
        let bound = BoundSocket::bind_for_process(runtime_dir.as_deref(), pid)
            .map_err(|error| error.to_string())?;
        let (sink, inbox) = mpsc::sync_channel(limits.max_connections);
        let write_grant = Arc::new(AtomicBool::new(writes_allowed));
        let handle = IpcListener::start_authenticated_with_reviewer_proposals(
            bound,
            limits,
            sink,
            reply_timeout,
            CapabilityPolicy::for_role(AgentRole::Editor),
            Arc::clone(&write_grant),
            reviewer_proposals_enabled,
        )
        .map_err(|error| error.to_string())?;
        let mut host = Self::new_with_grant(Some(handle), inbox, write_grant);
        host.listener_config = Some(ListenerConfig {
            runtime_dir,
            pid,
            limits,
            reply_timeout,
            original_writes_allowed: writes_allowed,
            reviewer_proposals_enabled,
        });
        Ok(host)
    }

    #[cfg(test)]
    pub(crate) fn new(handle: Option<IpcHandle>, inbox: Receiver<IpcRequest>) -> Self {
        Self::new_with_grant(handle, inbox, Arc::new(AtomicBool::new(false)))
    }

    fn new_with_grant(
        handle: Option<IpcHandle>,
        inbox: Receiver<IpcRequest>,
        write_grant: Arc<AtomicBool>,
    ) -> Self {
        Self {
            handle,
            inbox: Some(inbox),
            pending: HashMap::new(),
            write_grant,
            stop: GlobalStopController::new(),
            started: Instant::now(),
            listener_config: None,
            shutting_down: false,
            #[cfg(test)]
            last_resume_discarded_inbox: 0,
            codex_app_server: None,
        }
    }

    /// Spawns the Codex App Server named by `EDITXR_CODEX_APP_SERVER` and waits for `ThreadStarted`.
    ///
    /// Gated (B2): ignored under `--readonly` / `writes_allowed == false`; requires
    /// `EDITXR_CODEX_APP_SERVER_ALLOW=1` plus an absolute path to a regular non-symlink file.
    /// Failures emit `CODEX_APP_SERVER_REFUSED` and leave F-018 IPC intact.
    ///
    /// Optional `EDITXR_CODEX_APP_SERVER_PROBE=1` makes the host refuse one probe request after
    /// disconnect so the binary witness can observe `CODEX_APP_SERVER_REFUSED`.
    fn maybe_start_codex_app_server_from_env(&mut self, writes_allowed: bool) {
        let Ok(program) = std::env::var("EDITXR_CODEX_APP_SERVER") else {
            return;
        };
        if program.is_empty() {
            return;
        }
        if !writes_allowed {
            eprintln!(
                "editxr: {CODEX_APP_SERVER_REFUSED} reason=readonly detail=App Server spawn refused under readonly"
            );
            return;
        }
        let allow =
            std::env::var_os("EDITXR_CODEX_APP_SERVER_ALLOW").is_some_and(|value| value == "1");
        if !allow {
            eprintln!(
                "editxr: {CODEX_APP_SERVER_REFUSED} reason=unvetted-program detail=EDITXR_CODEX_APP_SERVER_ALLOW=1 required"
            );
            return;
        }
        let path = Path::new(&program);
        if let Err((reason, detail)) = validate_codex_app_server_program(path) {
            eprintln!("editxr: {CODEX_APP_SERVER_REFUSED} reason={reason} detail={detail}");
            return;
        }
        let args: Vec<String> = std::env::var("EDITXR_CODEX_APP_SERVER_ARGS")
            .ok()
            .map(|raw| {
                raw.split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let probe = std::env::var_os("EDITXR_CODEX_APP_SERVER_PROBE").is_some_and(|v| v == "1");
        if let Err(err) = self.connect_codex_app_server(path, &args, probe) {
            eprintln!("editxr: {CODEX_APP_SERVER_REFUSED} reason=connect-failed detail={err}");
        }
    }

    /// Connects to a Codex App Server child, registers on `ThreadStarted`, emits the connect marker.
    pub(crate) fn connect_codex_app_server(
        &mut self,
        program: &Path,
        args: &[String],
        probe_after_disconnect: bool,
    ) -> Result<(), ProtocolError> {
        let mut transport = CodexAppServerTransport::spawn(program, args)?;
        let mut session = CodexAppServerSession::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && session.registered_thread().is_none() {
            match transport.try_read_event(Duration::from_millis(50)) {
                Ok(Some(event)) => {
                    let _ = session.ingest(event);
                }
                Ok(None) if !transport.child_alive() => {
                    // The child has exited (and child_alive() killed its process group, closing
                    // stdout write-ends), but the reader thread may still be forwarding buffered
                    // lines (`thread.started`) before delivering pipe EOF. Drain up to a bounded
                    // window before declaring child-exited without ThreadStarted.
                    let drain_deadline = deadline.min(Instant::now() + Duration::from_millis(250));
                    while Instant::now() < drain_deadline
                        && session.registered_thread().is_none()
                        && !session.is_disconnected()
                    {
                        match transport.try_read_event(Duration::from_millis(50)) {
                            Ok(Some(event)) => {
                                let _ = session.ingest(event);
                            }
                            Ok(None) => {}
                            Err(err) => {
                                let reason = if err.to_string().contains("pipe closed") {
                                    "pipe-closed"
                                } else {
                                    "protocol-error"
                                };
                                session.mark_transport_closed(reason);
                                break;
                            }
                        }
                    }
                    if session.registered_thread().is_none() {
                        session.mark_child_exited();
                    }
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    // Pipe EOF / protocol error during handshake is a named refuse, not hang.
                    let reason = if err.to_string().contains("pipe closed") {
                        "pipe-closed"
                    } else {
                        "protocol-error"
                    };
                    session.mark_transport_closed(reason);
                    break;
                }
            }
            if session.is_disconnected() {
                break;
            }
        }
        let thread = session.registered_thread().cloned().ok_or_else(|| {
            ProtocolError::new(
                editxr_ipc::ErrorCode::Application(editxr_ipc::ApplicationErrorCode::InvalidAnchor),
                "Codex App Server did not emit ThreadStarted",
            )
        })?;
        eprintln!("editxr: {CODEX_APP_SERVER_CONNECTED} thread={}", thread.0);
        self.codex_app_server = Some(CodexAppServerLink {
            transport,
            session,
            probe_after_disconnect,
            probed: false,
            visible_pending: None,
            visible_mutation: None,
        });
        self.poll_codex_app_server();
        if probe_after_disconnect {
            // Stub fixtures exit right after ThreadStarted; wait briefly so the
            // refuse probe can observe child-exited without racing the reaper.
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                self.poll_codex_app_server();
                if self
                    .codex_app_server
                    .as_ref()
                    .is_some_and(|link| link.session.is_disconnected() && link.probed)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    }

    /// Drains App Server events into the approval flow; pipe EOF/protocol error disconnects (B1).
    pub(crate) fn poll_codex_app_server(&mut self) {
        let Some(link) = self.codex_app_server.as_mut() else {
            return;
        };
        loop {
            match link.transport.try_read_event(Duration::ZERO) {
                Ok(Some(event)) => Self::ingest_codex_app_server_event(link, event),
                Ok(None) => break,
                Err(err) => {
                    let reason = if err.to_string().contains("pipe closed") {
                        "pipe-closed"
                    } else {
                        "protocol-error"
                    };
                    link.session.mark_transport_closed(reason);
                    link.visible_pending = None;
                    link.visible_mutation = None;
                    break;
                }
            }
        }
        if !link.transport.child_alive() {
            // Drain any events the child flushed before exit that the reader thread has not yet
            // delivered to the channel before marking the session disconnected.
            let drain_deadline = Instant::now() + Duration::from_millis(250);
            while !link.session.is_disconnected() && Instant::now() < drain_deadline {
                match link.transport.try_read_event(Duration::from_millis(50)) {
                    Ok(Some(event)) => Self::ingest_codex_app_server_event(link, event),
                    Ok(None) => {}
                    Err(err) => {
                        let reason = if err.to_string().contains("pipe closed") {
                            "pipe-closed"
                        } else {
                            "protocol-error"
                        };
                        link.session.mark_transport_closed(reason);
                        break;
                    }
                }
            }
            link.session.mark_child_exited();
            link.visible_pending = None;
            link.visible_mutation = None;
        }
        if link.probe_after_disconnect && link.session.is_disconnected() && !link.probed {
            link.probed = true;
            if let Err(refuse) = link.session.serve_request("probe") {
                eprintln!(
                    "editxr: {CODEX_APP_SERVER_REFUSED} reason={} detail={}",
                    refuse.reason, refuse.detail
                );
            }
        }
    }

    fn ingest_codex_app_server_event(link: &mut CodexAppServerLink, event: CodexEvent) {
        match link.session.ingest(event) {
            CodexAppServerIngest::ApprovalPending(request) => {
                eprintln!(
                    "editxr: {CODEX_APP_SERVER_APPROVAL_PENDING} request={} thread={} category={} intent={} scope={} permission_mode={}",
                    request.request_id,
                    request.thread_id.0,
                    request.category,
                    request.intent,
                    if request.scope.is_empty() {
                        "not-supplied"
                    } else {
                        request.scope.as_str()
                    },
                    if request.permission_mode.is_empty() {
                        "not-supplied"
                    } else {
                        request.permission_mode.as_str()
                    },
                );
                link.visible_pending = Some(request);
            }
            CodexAppServerIngest::MutationPending(request) => {
                // P1-2: never silently overwrite a queued mutation.
                if link.visible_mutation.is_some() {
                    eprintln!(
                        "editxr: {CODEX_APP_SERVER_MUTATION_REFUSED} reason=mutation-already-pending detail=refusing overwrite of pending App Server mutation"
                    );
                    let _ = link.session.take_pending_mutation();
                    return;
                }
                // Own the request on the host; drop the session copy so a later
                // take cannot re-authorize against an advanced live revision.
                let _ = link.session.take_pending_mutation();
                link.visible_mutation = Some(request);
            }
            CodexAppServerIngest::UnapprovedRefused { reason, detail } => {
                eprintln!(
                    "editxr: {CODEX_APP_SERVER_UNAPPROVED_REFUSED} reason={reason} detail={detail}"
                );
                if reason == "approval-pending"
                    || reason == "unapproved"
                    || reason == "approval-missing"
                    || reason == "approval-rejected"
                    || reason == "mutation-already-pending"
                    || reason == "thread-mismatch"
                    || reason == "thread-not-registered"
                    || reason == "thread-disconnected"
                {
                    eprintln!(
                        "editxr: {CODEX_APP_SERVER_MUTATION_REFUSED} reason={reason} detail={detail}"
                    );
                }
            }
            CodexAppServerIngest::Disconnected => {
                link.visible_pending = None;
                link.visible_mutation = None;
            }
            CodexAppServerIngest::Registered | CodexAppServerIngest::Noted => {}
        }
    }

    /// Host-originated Codex request on the registered App Server thread (R411A-02 / R411B).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn serve_codex_app_server_request(
        &mut self,
        kind: &str,
    ) -> Result<(), CodexAppServerRefuse> {
        self.poll_codex_app_server();
        let Some(link) = self.codex_app_server.as_ref() else {
            return Err(CodexAppServerRefuse::new(
                "thread-not-registered",
                "no Codex App Server session",
            ));
        };
        link.session.serve_request(kind)
    }

    /// Pending App Server approval for the editor UI, if any.
    #[must_use]
    pub(crate) fn codex_app_server_pending_approval(&self) -> Option<&ApprovalRequest> {
        self.codex_app_server
            .as_ref()
            .and_then(|link| link.visible_pending.as_ref())
    }

    pub(crate) fn codex_app_server_mutation_pending(&mut self) -> bool {
        self.poll_codex_app_server();
        self.codex_app_server
            .as_ref()
            .is_some_and(|link| link.visible_mutation.is_some())
    }

    /// Accept the pending App Server approval without mutating the document (R411B-02 / P2-2).
    ///
    /// Writes the decision to App Server stdin before local ACCEPTED; write failure is fail-closed.
    pub(crate) fn accept_codex_app_server_approval(
        &mut self,
    ) -> Result<ApprovalRequest, CodexAppServerRefuse> {
        self.resolve_codex_app_server_approval(true, "user-accept")
    }

    /// Reject the pending App Server approval without mutating the document (R411B-03 / P2-2).
    pub(crate) fn reject_codex_app_server_approval(
        &mut self,
        reason: &str,
    ) -> Result<ApprovalRequest, CodexAppServerRefuse> {
        self.resolve_codex_app_server_approval(false, reason)
    }

    fn resolve_codex_app_server_approval(
        &mut self,
        accepted: bool,
        reject_reason: &str,
    ) -> Result<ApprovalRequest, CodexAppServerRefuse> {
        self.poll_codex_app_server();
        // P1-1: accepting (not rejecting) requires writes enabled and Global Stop clear.
        if accepted {
            self.refuse_if_agent_writes_blocked()?;
        }
        let Some(link) = self.codex_app_server.as_mut() else {
            return Err(CodexAppServerRefuse::new(
                "thread-not-registered",
                "no Codex App Server session",
            ));
        };
        let request_id = link
            .session
            .pending_approval()
            .ok_or_else(|| {
                CodexAppServerRefuse::new(
                    "no-pending-approval",
                    "no App Server approval is pending",
                )
            })?
            .request_id
            .clone();
        // Transport write first: never emit ACCEPTED/REJECTED if stdin is closed (P2-2).
        if let Err(err) = link
            .transport
            .write_approval_decision(&request_id, accepted)
        {
            link.session.mark_transport_closed("stdin-write-failed");
            link.visible_pending = None;
            return Err(CodexAppServerRefuse::new(
                "approval-response-failed",
                format!("failed to write approval decision: {err}"),
            ));
        }
        let request = if accepted {
            link.session.accept_pending()?
        } else {
            link.session.reject_pending(reject_reason)?
        };
        if accepted {
            eprintln!(
                "editxr: {CODEX_APP_SERVER_APPROVAL_ACCEPTED} request={}",
                request.request_id
            );
        } else {
            eprintln!(
                "editxr: {CODEX_APP_SERVER_APPROVAL_REJECTED} request={}",
                request.request_id
            );
        }
        link.visible_pending = None;
        Ok(request)
    }

    /// Authorizes a pending mutation against `live_revision` and returns its payload (R411C).
    ///
    /// On refuse, emits `CODEX_APP_SERVER_MUTATION_REFUSED` and clears the pending mutation.
    /// The editor must apply via the revision-safe commit path, then call
    /// [`Self::note_codex_app_server_mutation_applied`].
    pub(crate) fn take_authorized_codex_mutation(
        &mut self,
        live_revision: u64,
    ) -> Result<AppServerMutationRequest, CodexAppServerRefuse> {
        self.poll_codex_app_server();
        if self.codex_app_server.is_none() {
            return Err(CodexAppServerRefuse::new(
                "thread-not-registered",
                "no Codex App Server session",
            ));
        }
        if let Err(refuse) = self.refuse_if_agent_writes_blocked() {
            if let Some(link) = self.codex_app_server.as_mut() {
                link.visible_mutation = None;
                link.session.note_mutation_budget_consumed();
            }
            eprintln!(
                "editxr: {CODEX_APP_SERVER_MUTATION_REFUSED} reason={} detail={}",
                refuse.reason, refuse.detail
            );
            return Err(refuse);
        }
        let Some(link) = self.codex_app_server.as_mut() else {
            return Err(CodexAppServerRefuse::new(
                "thread-not-registered",
                "no Codex App Server session",
            ));
        };
        let request = link
            .visible_mutation
            .take()
            .or_else(|| link.session.take_pending_mutation())
            .ok_or_else(|| {
                CodexAppServerRefuse::new(
                    "no-pending-mutation",
                    "no App Server mutation is pending",
                )
            })?;
        if let Err(refuse) =
            link.session
                .authorize_mutation(request.expected_revision, live_revision, &request.text)
        {
            // P1-2: a refused attempt still consumes the single-approval budget.
            link.session.note_mutation_budget_consumed();
            eprintln!(
                "editxr: {CODEX_APP_SERVER_MUTATION_REFUSED} reason={} detail={}",
                refuse.reason, refuse.detail
            );
            return Err(refuse);
        }
        Ok(request)
    }

    /// Records that the editor applied an authorized mutation and emits the applied marker.
    pub(crate) fn note_codex_app_server_mutation_applied(&mut self, new_revision: u64) {
        if let Some(link) = self.codex_app_server.as_mut() {
            link.session.note_mutation_applied();
            link.visible_mutation = None;
        }
        eprintln!("editxr: {CODEX_APP_SERVER_MUTATION_APPLIED} revision={new_revision}");
    }

    /// Consumes the one-mutation approval budget without emitting an applied marker (P1-2).
    pub(crate) fn consume_codex_app_server_mutation_budget(&mut self) {
        if let Some(link) = self.codex_app_server.as_mut() {
            link.session.note_mutation_budget_consumed();
            link.visible_mutation = None;
        }
    }

    /// Host-side authorize helper used by unit tests and refuse probes (R411C).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn authorize_codex_app_server_mutation(
        &mut self,
        expected_revision: u64,
        live_revision: u64,
        text: &str,
    ) -> Result<(), CodexAppServerRefuse> {
        self.poll_codex_app_server();
        if self.codex_app_server.is_none() {
            return Err(CodexAppServerRefuse::new(
                "thread-not-registered",
                "no Codex App Server session",
            ));
        }
        if let Err(refuse) = self.refuse_if_agent_writes_blocked() {
            eprintln!(
                "editxr: {CODEX_APP_SERVER_MUTATION_REFUSED} reason={} detail={}",
                refuse.reason, refuse.detail
            );
            return Err(refuse);
        }
        let Some(link) = self.codex_app_server.as_mut() else {
            return Err(CodexAppServerRefuse::new(
                "thread-not-registered",
                "no Codex App Server session",
            ));
        };
        match link
            .session
            .authorize_mutation(expected_revision, live_revision, text)
        {
            Ok(()) => Ok(()),
            Err(refuse) => {
                eprintln!(
                    "editxr: {CODEX_APP_SERVER_MUTATION_REFUSED} reason={} detail={}",
                    refuse.reason, refuse.detail
                );
                Err(refuse)
            }
        }
    }

    /// F-027 / write-grant gate for App Server mutation and approval resolution (R2 P1-1).
    fn refuse_if_agent_writes_blocked(&self) -> Result<(), CodexAppServerRefuse> {
        let client = ClientId("codex-app-server".into());
        if self.stop.verify_mutation_allowed(&client, false).is_err() {
            return Err(CodexAppServerRefuse::new(
                "agent-mutations-stopped",
                "refusing App Server mutation/approval: Global Stop is engaged",
            ));
        }
        if !self.writes_enabled() {
            return Err(CodexAppServerRefuse::new(
                "capability-denied",
                "refusing App Server mutation/approval: agent writes are disabled",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn codex_app_server_thread_id(&self) -> Option<String> {
        self.codex_app_server
            .as_ref()
            .and_then(|link| link.session.registered_thread().map(|id| id.0.clone()))
    }

    #[cfg(test)]
    pub(crate) fn codex_app_server_disconnected(&self) -> bool {
        self.codex_app_server
            .as_ref()
            .is_some_and(|link| link.session.is_disconnected())
    }

    #[cfg(test)]
    pub(crate) fn codex_app_server_mutations_applied(&self) -> u32 {
        self.codex_app_server
            .as_ref()
            .map_or(0, |link| link.session.mutations_applied())
    }

    pub(crate) fn writes_enabled(&self) -> bool {
        self.write_grant.load(Ordering::SeqCst)
    }

    pub(crate) fn permits_agent_operation(
        &self,
        client_id: &ClientId,
        operation: AgentOperation,
        active_document: &Path,
        active_workspace: &Path,
    ) -> bool {
        let Some(handle) = self.handle.as_ref() else {
            return true;
        };
        handle.session_profile(client_id).is_some_and(|profile| {
            profile.permits(
                operation,
                active_document,
                active_workspace,
                active_document,
            )
        })
    }

    pub(crate) const fn policy_denial_body() -> &'static str {
        "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED\"}}"
    }

    /// Emergency stop (F-027): clears the write grant, revokes the current
    /// session credentials (token file removed, no later Editor or Proposer
    /// handshake on that generation) and records the stop. A later request on
    /// an already-open socket sees the cleared atomic flag, and queued requests
    /// are checked by the UI. Access stays stopped unless an explicit
    /// human-authorized [`Self::resume_agent_writes`] installs a fresh
    /// authenticated generation.
    pub(crate) fn stop_agent_writes(&mut self) {
        // Revoke first, so an apply in the gap is refused with 1010, not 1003.
        if let Some(handle) = self.handle.as_ref() {
            handle.revoke_credentials();
        }
        self.write_grant.store(false, Ordering::SeqCst);
        let now_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.stop.stop_agents("user", now_ms);
        // P1-1: clear queued App Server approval/mutation and fail-close the session.
        if let Some(link) = self.codex_app_server.as_mut() {
            link.visible_pending = None;
            link.visible_mutation = None;
            link.session
                .mark_transport_closed("agent-mutations-stopped");
            link.session.note_mutation_budget_consumed();
            link.transport.shutdown();
        }
    }

    /// Read-only eligibility query for explicit human-authorized local IPC
    /// resume (F-027 / #419). Returns `true` only when a live, originally
    /// write-enabled host is currently user-stopped and has not begun shutdown.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn can_resume_agent_writes(&self) -> bool {
        let Some(config) = self.listener_config.as_ref() else {
            return false;
        };
        let Some(handle) = self.handle.as_ref() else {
            return false;
        };
        config.original_writes_allowed
            && self.stop.is_stopped()
            && !self.shutting_down
            && !handle.shutdown_requested()
    }

    /// Explicitly resumes stopped local agent IPC access by installing a fresh
    /// authenticated listener generation (F-027 / #419).
    ///
    /// Returns `Ok(true)` when a new generation is installed and enabled,
    /// `Ok(false)` when access is already running (without rotating
    /// credentials, restarting a provider, or changing the grant), and `Err`
    /// when resume is refused or fresh listener/token creation fails. Error
    /// strings never contain credential values.
    pub(crate) fn resume_agent_writes(&mut self) -> Result<bool, String> {
        if self.shutting_down
            || self
                .handle
                .as_ref()
                .is_some_and(IpcHandle::shutdown_requested)
        {
            return Err("cannot resume agent writes after shutdown has begun".to_owned());
        }
        let Some(config) = self.listener_config.clone() else {
            return Err("cannot resume agent writes without a live local IPC listener".to_owned());
        };
        let Some(current_path) = self
            .handle
            .as_ref()
            .and_then(|handle| handle.path().map(Path::to_path_buf))
        else {
            return Err("cannot resume agent writes without a live local IPC listener".to_owned());
        };
        if !config.original_writes_allowed {
            return Err(
                "cannot resume agent writes: host was started with writes disabled".to_owned(),
            );
        }
        if !self.stop.is_stopped() {
            if self.writes_enabled() {
                return Ok(false);
            }
            return Err(
                "cannot resume agent writes: host is not in a user-stopped state".to_owned(),
            );
        }

        // Refuse before tearing down the stopped listener if any foreign or
        // colliding entry occupies the credential path (including a same-owner
        // mode-0600 file that SessionTokens::create would otherwise reclaim).
        ensure_token_path_absent(&current_path.with_extension("tokens"))?;

        // Revoke defense-in-depth, discard all queued/pending work from the
        // stopped generation, and tear down its listener and connections before
        // binding the replacement generation.
        if let Some(handle) = self.handle.as_ref() {
            handle.revoke_credentials();
        }
        self.write_grant.store(false, Ordering::SeqCst);
        let old_inbox = self.inbox.take();
        #[cfg(test)]
        let mut discarded = 0usize;
        let mut saw_shutdown = false;
        if let Some(inbox) = old_inbox {
            for request in inbox.try_iter() {
                #[cfg(test)]
                {
                    discarded += 1;
                }
                if matches!(request.request, RpcRequest::ShutdownService) {
                    saw_shutdown = true;
                }
            }
        }
        #[cfg(test)]
        {
            self.last_resume_discarded_inbox = discarded;
        }
        self.pending.clear();
        let mut old_shutdown_requested = false;
        if let Some(mut old_handle) = self.handle.take() {
            old_handle.shutdown();
            old_shutdown_requested = old_handle.shutdown_requested();
        }
        if saw_shutdown || old_shutdown_requested {
            self.shutting_down = true;
            return Err("cannot resume agent writes after shutdown has begun".to_owned());
        }

        let bound = BoundSocket::bind_for_process(config.runtime_dir.as_deref(), config.pid)
            .map_err(|error| format!("cannot resume agent writes: {error}"))?;
        ensure_token_path_absent(&bound.path().with_extension("tokens"))?;

        let (sink, new_inbox) = mpsc::sync_channel(config.limits.max_connections);
        let new_write_grant = Arc::new(AtomicBool::new(false));
        let new_handle = IpcListener::start_authenticated_with_reviewer_proposals(
            bound,
            config.limits,
            sink,
            config.reply_timeout,
            CapabilityPolicy::for_role(AgentRole::Editor),
            Arc::clone(&new_write_grant),
            config.reviewer_proposals_enabled,
        )
        .map_err(|error| format!("cannot resume agent writes: {error}"))?;

        // Only after the new authenticated generation is live and installed do
        // we transition the stop controller and enable the new write grant.
        // Stopped vendor sessions (codex_app_server) stay disconnected.
        self.handle = Some(new_handle);
        self.inbox = Some(new_inbox);
        self.write_grant = new_write_grant;
        let _ = self.stop.resume_agents();
        self.write_grant.store(true, Ordering::SeqCst);
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn last_resume_discarded_inbox(&self) -> usize {
        self.last_resume_discarded_inbox
    }

    /// The JSON-RPC error body for an apply that is refused because writes are
    /// off: 1010 after a Global Stop, else 1003.
    pub(crate) fn write_denial_body(&self, client_id: &ClientId) -> &'static str {
        match self.stop.verify_mutation_allowed(client_id, false) {
            Err(_) => "{\"error\":{\"code\":1010,\"message\":\"AGENT_MUTATIONS_STOPPED\"}}",
            Ok(()) => "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED\"}}",
        }
    }

    #[cfg(test)]
    pub(crate) fn set_write_grant_for_test(&mut self) {
        self.write_grant.store(true, Ordering::SeqCst);
    }

    /// Takes at most [`MAX_IPC_PER_PASS`] waiting requests, keeping each
    /// reply channel until [`Self::finish`].
    pub(crate) fn take_batch(&mut self) -> Vec<RpcEnvelope> {
        self.poll_codex_app_server();
        if self
            .handle
            .as_ref()
            .is_some_and(IpcHandle::shutdown_requested)
        {
            self.shutdown();
            return Vec::new();
        }
        let Some(inbox) = self.inbox.as_ref() else {
            return Vec::new();
        };
        let mut batch = Vec::new();
        for request in inbox.try_iter().take(MAX_IPC_PER_PASS) {
            if matches!(request.request, RpcRequest::ShutdownService) {
                self.shutting_down = true;
            }
            self.pending.insert(
                (request.client_id.clone(), request.request_id.clone()),
                request.reply,
            );
            batch.push(RpcEnvelope {
                client_id: request.client_id,
                request_id: request.request_id,
                request: request.request,
            });
        }
        batch
    }

    /// Answers the waiting connection. A connection that has gone, or that
    /// was already answered, drops the body.
    pub(crate) fn route_send_rpc(&mut self, client_id: &ClientId, request_id: &str, body: &str) {
        if let Some(reply) = self
            .pending
            .remove(&(client_id.clone(), request_id.to_owned()))
        {
            let _ = reply.try_send(body.to_owned());
        }
    }

    /// Releases a request's reply channel. A request the reducer did not
    /// answer is then answered with an error by its connection.
    pub(crate) fn finish(&mut self, client_id: &ClientId, request_id: &str) {
        self.pending
            .remove(&(client_id.clone(), request_id.to_owned()));
    }

    /// Whether a connection is waiting on this editor.
    pub(crate) fn has_outstanding(&self) -> bool {
        !self.pending.is_empty() || self.handle.as_ref().is_some_and(|h| h.in_flight() > 0)
    }

    /// Stops accepting new connections (§19A.9 step 1).
    pub(crate) fn stop_accepting(&mut self) {
        self.shutting_down = true;
        self.stop_agent_writes();
        if let Some(handle) = self.handle.as_mut() {
            handle.stop_accepting();
        }
    }

    /// Refuses whatever is still queued, closes every connection, joins the
    /// threads within their bound and unlinks the socket (§19A.9 steps 3-5).
    pub(crate) fn shutdown(&mut self) {
        self.shutting_down = true;
        self.stop_agent_writes();
        self.stop_accepting();
        self.inbox = None;
        self.pending.clear();
        if let Some(mut handle) = self.handle.take() {
            handle.shutdown();
        }
        // Keep the session so later requests refuse with thread-disconnected (B1),
        // not thread-not-registered after take().
        if let Some(link) = self.codex_app_server.as_mut() {
            link.visible_pending = None;
            link.visible_mutation = None;
            link.session.mark_child_exited();
            link.transport.shutdown();
        }
    }
}

fn ensure_token_path_absent(tokens_path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(tokens_path) {
        Ok(_) => Err(format!(
            "cannot resume agent writes: colliding credential entry at {}",
            tokens_path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot resume agent writes: cannot inspect credential path {}: {error}",
            tokens_path.display()
        )),
    }
}

/// True when `path` is a standard OS root firmlink/symlink (`/tmp`, `/var`, `/etc` on macOS).
///
/// Those roots are not grounds to refuse an otherwise absolute regular App Server program;
/// a custom symlink ancestor still is (EX-411a-fix3 / R4 P1-1).
fn is_standard_os_root_symlink(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        const ROOTS: &[&str] = &["/tmp", "/var", "/etc"];
        if !ROOTS.iter().any(|root| path == Path::new(root)) {
            return false;
        }
        std::fs::symlink_metadata(path)
            .ok()
            .is_some_and(|meta| meta.file_type().is_symlink())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// Validates `EDITXR_CODEX_APP_SERVER` for shipping spawn (B2): absolute, regular, not a symlink.
///
/// Canonicalizes via realpath, then requires the resolved target to be an absolute regular file
/// that is not itself a symlink. Standard OS root firmlinks (`/tmp`, `/var`, `/etc` on macOS) are
/// not grounds for refusal; a leaf symlink and a custom symlink ancestor still are (R4 P1-1).
fn validate_codex_app_server_program(path: &Path) -> Result<(), (&'static str, String)> {
    if !path.is_absolute() {
        return Err((
            "relative-path",
            format!("App Server path must be absolute: {}", path.display()),
        ));
    }

    // Refuse a leaf that is itself a symlink before following.
    let leaf_meta = std::fs::symlink_metadata(path).map_err(|err| {
        (
            "missing-program",
            format!("cannot stat App Server {}: {err}", path.display()),
        )
    })?;
    if leaf_meta.file_type().is_symlink() {
        return Err((
            "symlink-refused",
            format!(
                "App Server path must not include a symlink component: {}",
                path.display()
            ),
        ));
    }
    if !leaf_meta.is_file() {
        return Err((
            "not-regular-file",
            format!("App Server path must be a regular file: {}", path.display()),
        ));
    }

    // Refuse custom symlink ancestors on the caller-supplied path; skip OS root firmlinks.
    for ancestor in path.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() || ancestor == Path::new("/") {
            continue;
        }
        if is_standard_os_root_symlink(ancestor) {
            continue;
        }
        let meta = std::fs::symlink_metadata(ancestor).map_err(|err| {
            (
                "missing-program",
                format!("cannot stat App Server {}: {err}", ancestor.display()),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err((
                "symlink-refused",
                format!(
                    "App Server path must not include a symlink component: {}",
                    ancestor.display()
                ),
            ));
        }
    }

    let canonical = std::fs::canonicalize(path).map_err(|err| {
        (
            "missing-program",
            format!("cannot resolve App Server {}: {err}", path.display()),
        )
    })?;
    if !canonical.is_absolute() {
        return Err((
            "relative-path",
            format!(
                "App Server canonical path must be absolute: {}",
                canonical.display()
            ),
        ));
    }
    let cmeta = std::fs::symlink_metadata(&canonical).map_err(|err| {
        (
            "missing-program",
            format!("cannot stat App Server {}: {err}", canonical.display()),
        )
    })?;
    if cmeta.file_type().is_symlink() {
        return Err((
            "symlink-refused",
            format!(
                "App Server path must not include a symlink component: {}",
                canonical.display()
            ),
        ));
    }
    if !cmeta.is_file() {
        return Err((
            "not-regular-file",
            format!(
                "App Server path must be a regular file: {}",
                canonical.display()
            ),
        ));
    }
    Ok(())
}

impl Drop for IpcHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editxr_core::command::RpcRequest;
    use std::sync::mpsc::TryRecvError;

    mod stub_writer {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../test-support/stub_writer.rs"
        ));
    }

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // traceability: untraced #409 - F-017 the kill switch is one-way for the process lifetime.
    #[test]
    fn agent_write_grant_revokes_without_closing_reads() {
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        host.set_write_grant_for_test();
        assert!(host.writes_enabled());
        host.stop_agent_writes();
        assert!(!host.writes_enabled());
        assert!(host.take_batch().is_empty());
        host.set_write_grant_for_test();
        host.shutdown();
        assert!(
            !host.writes_enabled(),
            "closing the host must clear its grant"
        );
    }

    // traceability: F-027-EVT-01 - writes are denied with 1003 before a Stop and 1010 after it, for any client.
    #[test]
    fn write_denial_is_1003_until_stop_then_1010() {
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        let client = ClientId("ipc_1".into());
        assert!(host.write_denial_body(&client).contains("\"code\":1003"));
        host.stop_agent_writes();
        assert!(host.write_denial_body(&client).contains("\"code\":1010"));
        assert!(host
            .write_denial_body(&ClientId("later".into()))
            .contains("\"code\":1010"));
    }

    // traceability: F-027-EVT-01 - closing the host without a prior Stop still revokes credentials, and stopping twice is harmless.
    #[cfg(unix)]
    #[test]
    fn closing_the_host_revokes_credentials_and_a_second_stop_is_harmless() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_tmp::temp_dir().join(format!(
            "exhost-{}-{}",
            std::process::id(),
            next_test_seq()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bound = BoundSocket::bind_xdg(&dir, 4242).expect("bind");
        let tokens = bound.path().with_extension("tokens");
        let (sink, inbox) = mpsc::sync_channel(1);
        let grant = Arc::new(AtomicBool::new(true));
        let handle = IpcListener::start_authenticated(
            bound,
            Limits::default(),
            sink,
            Duration::from_secs(1),
            CapabilityPolicy::for_role(AgentRole::Editor),
            Arc::clone(&grant),
        )
        .expect("listener");
        let mut host = IpcHost::new_with_grant(Some(handle), inbox, grant);
        assert!(tokens.exists());
        host.stop_accepting();
        assert!(!tokens.exists(), "closing revokes credentials");
        let client = ClientId("ipc_1".into());
        assert!(host.write_denial_body(&client).contains("\"code\":1010"));
        host.stop_agent_writes();
        host.stop_agent_writes();
        assert!(host.write_denial_body(&client).contains("\"code\":1010"));
        host.shutdown();
    }

    fn request(n: usize) -> (IpcRequest, Receiver<String>) {
        let (reply, answer) = mpsc::sync_channel(1);
        (
            IpcRequest {
                client_id: ClientId(format!("ipc_{n}")),
                request_id: n.to_string(),
                request: RpcRequest::EditorInfo,
                reply,
            },
            answer,
        )
    }

    // traceability: F-018 - the UI thread reduces at most eight IPC requests per loop pass (F-018-EVT-01, ADR-013)
    #[test]
    fn ipc_requests_are_drained_at_most_eight_per_pass() {
        let (sink, inbox) = mpsc::sync_channel(32);
        let mut answers = Vec::new();
        for n in 0..10 {
            let (req, answer) = request(n);
            sink.try_send(req).expect("queue");
            answers.push(answer);
        }
        let mut host = IpcHost::new(None, inbox);
        assert_eq!(host.take_batch().len(), MAX_IPC_PER_PASS);
        assert_eq!(host.take_batch().len(), 2);
        assert!(host.take_batch().is_empty());
    }

    // traceability: F-018 - a SendRpc body reaches the connection waiting on that request (F-018-EVT-01)
    #[test]
    fn a_send_rpc_effect_reaches_the_waiting_client() {
        let (sink, inbox) = mpsc::sync_channel(4);
        let (req, answer) = request(1);
        sink.try_send(req).expect("queue");
        let mut host = IpcHost::new(None, inbox);
        let batch = host.take_batch();
        assert!(host.has_outstanding());
        host.route_send_rpc(
            &batch[0].client_id,
            &batch[0].request_id,
            "{\"revision\":0}",
        );
        assert_eq!(answer.try_recv().as_deref(), Ok("{\"revision\":0}"));
        assert!(!host.has_outstanding());
    }

    // traceability: F-018 - a request the reducer leaves unanswered releases its waiting connection at once (INV-011)
    #[test]
    fn an_unanswered_request_releases_its_waiter() {
        let (sink, inbox) = mpsc::sync_channel(4);
        let (req, answer) = request(1);
        sink.try_send(req).expect("queue");
        let mut host = IpcHost::new(None, inbox);
        let batch = host.take_batch();
        host.finish(&batch[0].client_id, &batch[0].request_id);
        assert_eq!(answer.try_recv(), Err(TryRecvError::Disconnected));
    }

    fn next_test_seq() -> usize {
        static TEST_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        TEST_SEQ.fetch_add(1, Ordering::Relaxed)
    }

    fn write_app_server_stub(label: &str, body: &str) -> (PathBuf, PathBuf) {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "ex-411a-{label}-{}-{}-{}",
            std::process::id(),
            next_test_seq(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("tmpdir");
        let stub = dir.join("fake-app-server");
        stub_writer::write_executable_stub(&stub, format!("#!/bin/sh\n{body}"))
            .expect("write stub");
        (dir, stub)
    }

    const APP_SERVER_STUB_SPAWN_ATTEMPTS: usize = 8;

    fn stub_spawn_error(stub: &Path, detail: &str) -> ProtocolError {
        ProtocolError::new(
            editxr_ipc::ErrorCode::Application(editxr_ipc::ApplicationErrorCode::CapabilityDenied),
            format!("cannot spawn Codex App Server {}: {detail}", stub.display()),
        )
    }

    // CI observed ETXTBSY on this test stub; its filesystem cause is not proven.
    // Bound only the test harness retries. Production spawn and connect timeouts stay unchanged.
    fn connect_test_app_server_with<T>(
        stub: &Path,
        mut connect: impl FnMut() -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        let busy_error = stub_spawn_error(stub, "Text file busy (os error 26)");
        for attempt in 1..=APP_SERVER_STUB_SPAWN_ATTEMPTS {
            match connect() {
                Ok(value) => return Ok(value),
                Err(err) if err == busy_error => {
                    if attempt == APP_SERVER_STUB_SPAWN_ATTEMPTS {
                        return Err(ProtocolError::new(
                            err.code,
                            format!("fake-app-server ETXTBSY harness bound exhausted after {attempt} attempts: {}", err.message),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(err) => return Err(err),
            }
        }
        unreachable!("nonzero test-stub attempt bound")
    }

    fn connect_test_app_server(
        host: &mut IpcHost,
        stub: &Path,
        args: &[String],
        probe_after_disconnect: bool,
    ) -> Result<(), ProtocolError> {
        connect_test_app_server_with(stub, || {
            host.connect_codex_app_server(stub, args, probe_after_disconnect)
        })
    }

    // traceability: untraced - FETXT1-01/02 exact test-stub ETXTBSY recovers at the finite attempt boundary; no FS root-cause claim (EX-253).
    #[test]
    fn flake_etxtbsy1_recovers_at_last_attempt_and_keeps_cleanup() {
        let (dir, stub) = write_app_server_stub(
            "etxtbsy-recovers",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-etxtbsy"}'"#,
        );
        let cleanup = Cleanup(dir.clone());
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        let mut attempts = 0;
        let result = connect_test_app_server_with(&stub, || {
            attempts += 1;
            if attempts < APP_SERVER_STUB_SPAWN_ATTEMPTS {
                Err(stub_spawn_error(&stub, "Text file busy (os error 26)"))
            } else {
                host.connect_codex_app_server(&stub, &[], false)
            }
        });
        assert!(
            result.is_ok(),
            "controlled ETXTBSY must recover: {result:?}"
        );
        assert_eq!(attempts, APP_SERVER_STUB_SPAWN_ATTEMPTS);
        assert_eq!(
            host.codex_app_server_thread_id().as_deref(),
            Some("th-etxtbsy")
        );
        host.shutdown();
        drop(cleanup);
        assert!(!dir.exists(), "existing Cleanup must remove the test stub");
    }

    // traceability: untraced - FETXT1-03 repeated exact ETXTBSY stops at the named test-harness bound (EX-253).
    #[test]
    fn flake_etxtbsy1_repeated_busy_stops_at_named_bound() {
        let stub = Path::new("/owned-fixture/fake-app-server");
        let mut attempts = 0;
        let error = connect_test_app_server_with::<()>(stub, || {
            attempts += 1;
            assert!(
                attempts <= APP_SERVER_STUB_SPAWN_ATTEMPTS,
                "ETXTBSY retry exceeded harness bound"
            );
            Err(stub_spawn_error(stub, "Text file busy (os error 26)"))
        })
        .expect_err("repeated ETXTBSY must fail");
        assert_eq!(attempts, APP_SERVER_STUB_SPAWN_ATTEMPTS);
        assert!(
            error
                .message
                .contains("ETXTBSY harness bound exhausted after 8 attempts"),
            "named bound diagnostic: {error:?}"
        );
    }

    // traceability: untraced - FETXT1-04 distinct errors and lookalikes surface byte-for-byte without retry (EX-253).
    #[test]
    fn flake_etxtbsy1_distinct_spawn_errors_are_not_retried() {
        let stub = Path::new("/owned-fixture/fake-app-server");
        let mut errors = vec![
            stub_spawn_error(stub, "Permission denied (os error 13)"),
            stub_spawn_error(stub, "No such file or directory (os error 2)"),
            stub_spawn_error(stub, "Text file busy (os error 260)"),
            stub_spawn_error(
                Path::new("/other/fake-app-server"),
                "Text file busy (os error 26)",
            ),
            ProtocolError::new(
                editxr_ipc::ErrorCode::JsonRpc(editxr_ipc::JsonRpcErrorCode::InternalError),
                stub_spawn_error(stub, "Text file busy (os error 26)").message,
            ),
        ];
        errors.push(
            stub_spawn_error(stub, "Text file busy (os error 26)")
                .with_data(editxr_ipc::JsonValue::Bool(true)),
        );
        for expected in errors {
            let mut attempts = 0;
            let actual = connect_test_app_server_with::<()>(stub, || {
                attempts += 1;
                assert_eq!(
                    attempts, 1,
                    "non-ETXTBSY error entered retry path: {expected:?}"
                );
                Err(expected.clone())
            })
            .expect_err("distinct spawn error");
            assert_eq!(actual, expected);
            assert_eq!(attempts, 1);
        }
    }

    // traceability: untraced - R411A-01 host registers ThreadStarted from App Server child (EX-411a).
    #[test]
    fn codex_app_server_registers_thread_on_started() {
        let (dir, stub) = write_app_server_stub(
            "reg",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-host-1"}'"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], true).expect("connect");
        assert_eq!(
            host.codex_app_server_thread_id().as_deref(),
            Some("th-host-1")
        );
        // Stub exits after ThreadStarted; wait on the disconnect barrier, then probe must refuse.
        wait_for_codex_disconnect(&mut host);
        assert!(host.codex_app_server_disconnected());
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("must refuse after disconnect");
        assert_eq!(err.reason, "thread-disconnected");
        host.shutdown();
    }

    // traceability: untraced - R411A-02 mutant: thread never registered (EX-411a).
    #[test]
    fn codex_app_server_refuses_when_thread_not_registered() {
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        let err = host
            .serve_codex_app_server_request("probe")
            .expect_err("no session");
        assert_eq!(err.reason, "thread-not-registered");
    }

    fn wait_for_codex_disconnect_with_timeout(
        host: &mut IpcHost,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            let _ = host.take_batch();
            if host.codex_app_server_disconnected() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "codex app server disconnect not observed by host within {timeout:?}"
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_codex_disconnect(host: &mut IpcHost) {
        if let Err(msg) = wait_for_codex_disconnect_with_timeout(host, Duration::from_secs(2)) {
            panic!("{msg}");
        }
    }

    // traceability: untraced - R411A-02 mutant: request after disconnect refused (EX-411a).
    #[test]
    fn codex_app_server_refuses_request_after_disconnect() {
        let (dir, stub) = write_app_server_stub(
            "disc",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-host-2"}'
printf '%s\n' '{"event":"disconnected","thread_id":"th-host-2","reason":"bye"}'"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        wait_for_codex_disconnect(&mut host);
        assert!(host.codex_app_server_disconnected());
        assert_eq!(host.codex_app_server_mutations_applied(), 0);
        let err = host
            .serve_codex_app_server_request("mutate")
            .expect_err("disconnected");
        assert_eq!(err.reason, "thread-disconnected");
        host.shutdown();
        let err = host
            .serve_codex_app_server_request("mutate")
            .expect_err("after shutdown");
        assert_eq!(err.reason, "thread-disconnected");
    }

    // traceability: untraced - FLAKE-IPCHOST1 delayed disconnect race reproduction (#253).
    #[test]
    fn flake_ipchost1_delayed_disconnect_waits_for_host_observation_then_refuses() {
        let (dir, stub) = write_app_server_stub(
            "disc-delayed",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-host-delayed"}'
sleep 0.08
printf '%s\n' '{"event":"disconnected","thread_id":"th-host-delayed","reason":"bye"}'"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        wait_for_codex_disconnect(&mut host);
        let err = host
            .serve_codex_app_server_request("mutate")
            .expect_err("disconnected");
        assert_eq!(err.reason, "thread-disconnected");
        host.shutdown();
    }

    // traceability: untraced - FLAKE-IPCHOST1 missing disconnect observation diagnostic (#253).
    #[test]
    fn flake_ipchost1_missing_disconnect_observation_reports_named_timeout() {
        let (dir, stub) = write_app_server_stub(
            "disc-missing",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-host-live"}'
sleep 2"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        let err = wait_for_codex_disconnect_with_timeout(&mut host, Duration::from_millis(50))
            .expect_err("must report missing disconnect observation");
        assert!(
            err.contains("codex app server disconnect not observed by host"),
            "unexpected timeout message: {err}"
        );
        host.shutdown();
    }

    fn write_executable_stub(path: &Path) {
        stub_writer::write_executable_stub(path, "#!/bin/sh\nexit 0\n").expect("write stub");
    }

    // traceability: untraced - FET2-01 executable publication replaces rather than overwrites an inode (EX-253).
    #[cfg(unix)]
    #[test]
    fn flake_etxtbsy2_stub_publication_preserves_previous_inode() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "ex-fet2-{}-{}",
            std::process::id(),
            next_test_seq()
        ));
        std::fs::create_dir_all(&dir).expect("create fixture directory");
        let _cleanup = Cleanup(dir.clone());
        let stub = dir.join("stub");
        let previous = dir.join("previous");
        std::fs::write(&previous, b"previous contents").expect("write old file");
        std::fs::hard_link(&previous, &stub).expect("retain old inode");
        write_executable_stub(&stub);
        assert_eq!(
            std::fs::read(&previous).expect("read old inode"),
            b"previous contents"
        );
        let mut child = connect_test_app_server_with(&stub, || {
            std::process::Command::new(&stub)
                .spawn()
                .map_err(|error| stub_spawn_error(&stub, &error.to_string()))
        })
        .expect("spawn stub");
        assert!(child.wait().expect("wait for stub").success());
    }

    // traceability: untraced - B2 program gate: relative/leaf/custom-ancestor refuse; /tmp+/var OK (EX-411a-fix3).
    // mutant: restore unbounded ancestor symlink walk (reject /tmp and /var)
    #[test]
    fn codex_app_server_program_gate_rejects_relative_and_symlink() {
        let err = validate_codex_app_server_program(Path::new("./relsub/unvetted-rel"))
            .expect_err("relative");
        assert_eq!(err.0, "relative-path");

        // Explicit /var path (macOS /var -> /private/var). Prefer /var/tmp so the
        // probe still hits the OS root symlink even when process TMPDIR is elsewhere.
        let var_parent = if Path::new("/var/tmp").is_dir() {
            PathBuf::from("/var/tmp")
        } else {
            crate::test_tmp::temp_dir()
        };
        let var_dir = var_parent.join(format!(
            "ex-411a-gate-var-{}-{}-{}",
            std::process::id(),
            next_test_seq(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&var_dir).expect("var tmpdir");
        let _cleanup_var = Cleanup(var_dir.clone());
        let var_target = var_dir.join("real-target-bin");
        write_executable_stub(&var_target);
        #[cfg(unix)]
        {
            let link = var_dir.join("symlink-app-server");
            std::os::unix::fs::symlink(&var_target, &link).expect("symlink");
            let err = validate_codex_app_server_program(&link).expect_err("leaf symlink");
            assert_eq!(err.0, "symlink-refused");
            validate_codex_app_server_program(&var_target).expect("absolute regular under /var ok");

            // Custom symlinked ancestor must still refuse.
            let real_dir = var_dir.join("real_dir");
            std::fs::create_dir_all(&real_dir).expect("real_dir");
            let nested = real_dir.join("app_server.sh");
            write_executable_stub(&nested);
            let sym_dir = var_dir.join("sym_dir");
            std::os::unix::fs::symlink(&real_dir, &sym_dir).expect("sym_dir");
            let via_sym = sym_dir.join("app_server.sh");
            let err = validate_codex_app_server_program(&via_sym).expect_err("ancestor symlink");
            assert_eq!(err.0, "symlink-refused");
        }

        // Explicit /tmp path (macOS /tmp -> /private/tmp); check_ipc_binary uses dir="/tmp".
        let tmp_root = Path::new("/tmp").join(format!(
            "ex-411a-gate-tmp-{}-{}-{}",
            std::process::id(),
            next_test_seq(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp_root).expect("/tmp dir");
        let _cleanup_tmp = Cleanup(tmp_root.clone());
        let tmp_target = tmp_root.join("fake-app-server");
        write_executable_stub(&tmp_target);
        validate_codex_app_server_program(&tmp_target).expect("absolute regular under /tmp ok");

        #[cfg(unix)]
        {
            let real_dir = tmp_root.join("real_dir");
            std::fs::create_dir_all(&real_dir).expect("tmp real_dir");
            let nested = real_dir.join("app_server.sh");
            write_executable_stub(&nested);
            let sym_dir = tmp_root.join("sym_dir");
            std::os::unix::fs::symlink(&real_dir, &sym_dir).expect("tmp sym_dir");
            let via_sym = sym_dir.join("app_server.sh");
            let err = validate_codex_app_server_program(&via_sym).expect_err("tmp custom ancestor");
            assert_eq!(err.0, "symlink-refused");
        }
    }

    fn wait_for_codex_approval(host: &mut IpcHost) -> ApprovalRequest {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let _ = host.take_batch();
            if let Some(pending) = host.codex_app_server_pending_approval().cloned() {
                return pending;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("approval pending never appeared");
    }

    // traceability: untraced - R411B-01/02/03/04 host approval stream (EX-411b).
    #[test]
    fn codex_app_server_approval_pending_accept_reject_and_unapproved() {
        let (dir, stub) = write_app_server_stub(
            "appr",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-ap"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-ap","request_id":"req-1","category":"filesystem","intent":"touch"}'
printf '%s\n' '{"event":"tool.call.started","thread_id":"th-ap","tool_name":"write","call_id":"c1"}'
IFS= read -r _
sleep 2
"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        host.set_write_grant_for_test();
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        let pending = wait_for_codex_approval(&mut host);
        assert_eq!(pending.request_id, "req-1");
        let err = host
            .serve_codex_app_server_request("mutate")
            .expect_err("unapproved while pending");
        assert_eq!(err.reason, "approval-pending");
        host.reject_codex_app_server_approval("nope")
            .expect("reject");
        assert!(host.codex_app_server_pending_approval().is_none());
        assert_eq!(host.codex_app_server_mutations_applied(), 0);
        let err = host
            .serve_codex_app_server_request("mutate")
            .expect_err("rejected is terminal");
        assert_eq!(err.reason, "approval-rejected");
        host.shutdown();
    }

    // traceability: untraced - R411B-05 disconnect mid-approval (EX-411b).
    #[test]
    fn codex_app_server_disconnect_mid_approval_refuses() {
        let (dir, stub) = write_app_server_stub(
            "mid",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-mid"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-mid","request_id":"req-m","category":"fs","intent":"x"}'
"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], true).expect("connect");
        wait_for_codex_disconnect(&mut host);
        assert!(host.codex_app_server_disconnected());
        assert!(host.codex_app_server_pending_approval().is_none());
        assert_eq!(host.codex_app_server_mutations_applied(), 0);
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("after disconnect");
        assert_eq!(err.reason, "thread-disconnected");
        host.shutdown();
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("after shutdown");
        assert_eq!(err.reason, "thread-disconnected");
    }

    fn write_mid_approval_barrier_stub(
        label: &str,
        emit_approval: bool,
        release_timeout_secs: u64,
    ) -> (PathBuf, PathBuf) {
        let approval = if emit_approval {
            r#"printf '%s\n' '{"event":"approval.requested","thread_id":"th-mid-delayed","request_id":"req-m-delayed","category":"fs","intent":"x"}'"#
        } else {
            ""
        };
        let body = format!(
            r#"printf '%s\n' '{{"event":"thread.started","thread_id":"th-mid-delayed"}}'
{approval}
: > "$0.emitted"
deadline=$(( $(/bin/date +%s) + {release_timeout_secs} ))
while [ ! -f "$0.release" ]; do
    if [ "$(/bin/date +%s)" -ge "$deadline" ]; then
        printf '%s\n' 'mid-approval release missing' > "$0.timeout"
        exit 9
    fi
    sleep 0.02
done
printf '%s\n' '{{"event":"disconnected","thread_id":"th-mid-delayed","reason":"bye"}}'
"#
        );
        write_app_server_stub(label, &body)
    }

    fn observe_mid_approval(
        host: &mut IpcHost,
        timeout: Duration,
    ) -> Result<ApprovalRequest, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let _ = host.take_batch();
            if let Some(pending) = host.codex_app_server_pending_approval().cloned() {
                return Ok(pending);
            }
            if Instant::now() >= deadline {
                host.shutdown();
                return Err("mid-approval pending observation missing".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn finish_mid_approval(
        host: &mut IpcHost,
        stub: &Path,
        timeout: Duration,
    ) -> Result<(), String> {
        let result = wait_for_codex_disconnect_with_timeout(host, timeout).and_then(|()| {
            if stub.with_extension("timeout").exists() {
                Err("mid-approval release missing".into())
            } else {
                Ok(())
            }
        });
        if result.is_err() {
            host.shutdown();
        }
        result
    }

    // traceability: untraced - FLAKE-IPC1/FIPC2 observed approval gates disconnect (#253).
    #[test]
    fn flake_ipc1_delayed_mid_approval_disconnect_waits_for_barrier_then_refuses() {
        let (dir, stub) = write_mid_approval_barrier_stub("mid-delayed", true, 30);
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        // The scheduling delay starts after the child has emitted its approval.
        let emitted_deadline = Instant::now() + Duration::from_secs(30);
        while !stub.with_extension("emitted").exists() {
            if Instant::now() >= emitted_deadline {
                host.shutdown();
                panic!("mid-approval emission missing");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // FIPC2-04: deliberately miss the old stub's 80 ms scheduling window.
        std::thread::sleep(Duration::from_millis(200));
        let pending = observe_mid_approval(&mut host, Duration::from_secs(30))
            .expect("mid-approval observation");
        assert_eq!(pending.request_id, "req-m-delayed");
        std::fs::write(stub.with_extension("release"), b"observed")
            .expect("release after observation");
        finish_mid_approval(&mut host, &stub, Duration::from_secs(30))
            .expect("disconnect after release");
        assert!(host.codex_app_server_disconnected());
        assert!(host.codex_app_server_pending_approval().is_none());
        assert_eq!(host.codex_app_server_mutations_applied(), 0);
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("after disconnect");
        assert_eq!(err.reason, "thread-disconnected");
        host.shutdown();
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("after shutdown");
        assert_eq!(err.reason, "thread-disconnected");
    }

    // traceability: untraced - FIPC2-03 missing approval diagnoses and reaps this fixture only (#253).
    #[test]
    fn flake_ipc2_missing_approval_reports_observation_and_reaps_child() {
        let (dir, stub) = write_mid_approval_barrier_stub("mid-no-approval", false, 30);
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        let err = observe_mid_approval(&mut host, Duration::from_millis(100))
            .expect_err("missing approval must refuse");
        assert_eq!(err, "mid-approval pending observation missing");
        assert!(!host
            .codex_app_server
            .as_mut()
            .expect("link")
            .transport
            .child_alive());
        assert!(!stub.with_extension("release").exists());
        assert!(
            !stub.with_extension("timeout").exists(),
            "host cleanup must not wait for stub expiry"
        );
        assert_eq!(host.codex_app_server_mutations_applied(), 0);
    }

    // traceability: untraced - FIPC2-03 missing release diagnoses and reaps this fixture only (#253).
    #[test]
    fn flake_ipc2_missing_release_reports_barrier_and_reaps_child() {
        let (dir, stub) = write_mid_approval_barrier_stub("mid-no-release", true, 0);
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        let mut attempts = 0;
        connect_test_app_server_with(&stub, || {
            attempts += 1;
            if attempts == 1 {
                Err(stub_spawn_error(&stub, "Text file busy (os error 26)"))
            } else {
                host.connect_codex_app_server(&stub, &[], false)
            }
        })
        .expect("connect after injected busy error");
        assert_eq!(attempts, 2);
        let err = finish_mid_approval(&mut host, &stub, Duration::from_secs(30))
            .expect_err("missing release must refuse");
        assert_eq!(err, "mid-approval release missing");
        assert_eq!(
            std::fs::read_to_string(stub.with_extension("timeout")).expect("diagnostic"),
            "mid-approval release missing\n"
        );
        assert!(!host
            .codex_app_server
            .as_mut()
            .expect("link")
            .transport
            .child_alive());
        assert!(!stub.with_extension("release").exists());
        assert_eq!(host.codex_app_server_mutations_applied(), 0);
    }

    // traceability: untraced - FIPC2-04 independent live fixtures cannot release or clean each other (#253).
    #[test]
    fn flake_ipc2_parallel_barriers_are_isolated() {
        let (dir1, stub1) = write_mid_approval_barrier_stub("mid-parallel", true, 30);
        let (dir2, stub2) = write_mid_approval_barrier_stub("mid-parallel", true, 30);
        let _cleanup1 = Cleanup(dir1);
        let _cleanup2 = Cleanup(dir2);
        assert_ne!(stub1, stub2);
        let (_sink1, inbox1) = mpsc::sync_channel(1);
        let (_sink2, inbox2) = mpsc::sync_channel(1);
        let mut first = IpcHost::new(None, inbox1);
        let mut second = IpcHost::new(None, inbox2);
        connect_test_app_server(&mut first, &stub1, &[], false).expect("first connect");
        connect_test_app_server(&mut second, &stub2, &[], false).expect("second connect");
        assert_eq!(
            observe_mid_approval(&mut first, Duration::from_secs(30))
                .expect("first pending")
                .request_id,
            "req-m-delayed"
        );
        assert_eq!(
            observe_mid_approval(&mut second, Duration::from_secs(30))
                .expect("second pending")
                .request_id,
            "req-m-delayed"
        );
        std::fs::write(stub1.with_extension("release"), b"observed").expect("release first");
        finish_mid_approval(&mut first, &stub1, Duration::from_secs(30)).expect("first disconnect");
        first.shutdown();
        assert!(second
            .codex_app_server
            .as_mut()
            .expect("second link")
            .transport
            .child_alive());
        assert!(second.codex_app_server_pending_approval().is_some());
        assert!(!stub2.with_extension("release").exists());
        std::fs::write(stub2.with_extension("release"), b"observed").expect("release second");
        finish_mid_approval(&mut second, &stub2, Duration::from_secs(30))
            .expect("second disconnect");
        assert_eq!(first.codex_app_server_mutations_applied(), 0);
        assert_eq!(second.codex_app_server_mutations_applied(), 0);
    }

    // traceability: untraced - FLAKE-IPC1 fast-exit child pipe drain before disconnect (#253).
    #[test]
    fn flake_ipc1_fast_exit_after_approval_drains_events_before_disconnect() {
        let (dir, stub) = write_app_server_stub(
            "mid-fast-exit",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-mid-fast"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-mid-fast","request_id":"req-m-fast","category":"fs","intent":"x"}'
printf '%s\n' '{"event":"mutation.apply","thread_id":"th-mid-fast","expected_revision":"0","text":"x"}'
"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        host.set_write_grant_for_test();
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        wait_for_codex_disconnect(&mut host);
        assert!(host.codex_app_server_disconnected());
        assert!(host.codex_app_server_pending_approval().is_none());
        assert!(!host.codex_app_server_mutation_pending());
        assert_eq!(host.codex_app_server_mutations_applied(), 0);
        assert_eq!(
            host.authorize_codex_app_server_mutation(0, 0, "x")
                .unwrap_err()
                .reason,
            "thread-disconnected"
        );
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("after disconnect");
        assert_eq!(err.reason, "thread-disconnected");
        host.shutdown();
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("after shutdown");
        assert_eq!(err.reason, "thread-disconnected");
    }

    fn run_flake_ipc1_drain_probes(
        iter: usize,
        stub_reg_drain: &Path,
        stub_disc_drain: &Path,
    ) -> Result<(), String> {
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, stub_reg_drain, &[], false)
            .map_err(|e| format!("connect-drain failed at iteration {iter}: {e}"))?;
        wait_for_codex_disconnect_with_timeout(&mut host, Duration::from_secs(2))
            .map_err(|e| format!("connect-drain disconnect failed at iteration {iter}: {e}"))?;
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("connect-drain must refuse after disconnect");
        if err.reason != "thread-disconnected" {
            return Err(format!(
                "connect-drain expected thread-disconnected at iteration {iter}, got: {}",
                err.reason
            ));
        }
        host.shutdown();

        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, stub_disc_drain, &[], false)
            .map_err(|e| format!("poll-drain connect failed at iteration {iter}: {e}"))?;
        wait_for_codex_disconnect_with_timeout(&mut host, Duration::from_secs(2))
            .map_err(|e| format!("poll-drain disconnect failed at iteration {iter}: {e}"))?;
        let err = host
            .serve_codex_app_server_request("mutate")
            .expect_err("poll-drain must refuse after disconnect");
        if !err.detail.contains("(bye)") {
            return Err(format!(
                "poll-drain dropped peer disconnect reason at iteration {iter}: got detail '{}'",
                err.detail
            ));
        }
        host.shutdown();
        Ok(())
    }

    fn run_flake_ipc1_fast_exit_triplet(
        iter: usize,
        stub_reg: &Path,
        stub_disc: &Path,
        stub_fast: &Path,
    ) -> Result<(), String> {
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, stub_reg, &[], true).map_err(|e| {
            format!("codex_app_server_registers_thread_on_started failed at iteration {iter}: {e}")
        })?;
        wait_for_codex_disconnect_with_timeout(&mut host, Duration::from_secs(2))
            .map_err(|e| format!("reg disconnect failed at iteration {iter}: {e}"))?;
        let err = host
            .serve_codex_app_server_request("later")
            .expect_err("must refuse after disconnect");
        if err.reason != "thread-disconnected" {
            return Err(format!(
                "reg unexpected reason at iteration {iter}: {}",
                err.reason
            ));
        }
        host.shutdown();

        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, stub_disc, &[], false).map_err(|e| {
            format!(
                "codex_app_server_refuses_request_after_disconnect failed at iteration {iter}: {e}"
            )
        })?;
        wait_for_codex_disconnect_with_timeout(&mut host, Duration::from_secs(2))
            .map_err(|e| format!("disc disconnect failed at iteration {iter}: {e}"))?;
        let err = host
            .serve_codex_app_server_request("mutate")
            .expect_err("disconnected");
        if err.reason != "thread-disconnected" || !err.detail.contains("(bye)") {
            return Err(format!(
                "disc unexpected refuse at iteration {iter}: reason={} detail={}",
                err.reason, err.detail
            ));
        }
        host.shutdown();

        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        host.set_write_grant_for_test();
        connect_test_app_server(&mut host, stub_fast, &[], false)
            .map_err(|e| {
                format!(
                    "flake_ipc1_fast_exit_after_approval_drains_events_before_disconnect failed at iteration {iter}: {e}"
                )
            })?;
        wait_for_codex_disconnect_with_timeout(&mut host, Duration::from_secs(2))
            .map_err(|e| format!("mid-fast disconnect failed at iteration {iter}: {e}"))?;
        if host.codex_app_server_pending_approval().is_some()
            || host.codex_app_server_mutation_pending()
            || host.codex_app_server_mutations_applied() != 0
        {
            return Err(format!(
                "mid-fast state invariant violated at iteration {iter}"
            ));
        }
        host.shutdown();
        Ok(())
    }

    // traceability: untraced - FLAKE-IPC1 bounded stress loop pinning connect/poll drains and next_test_seq (#253).
    #[test]
    fn flake_ipc1_stress_loop_pins_connect_and_poll_drains_and_test_seq() {
        let seq0 = next_test_seq();
        let seq1 = next_test_seq();
        assert!(
            seq1 > seq0,
            "next_test_seq must advance monotonically across calls (got {seq0} then {seq1})"
        );

        let (dir_reg_drain, stub_reg_drain) = write_app_server_stub(
            "reg-drain",
            "printf '%s' '{\"event\":\"thread.started\",\"thread_id\":\"th-host-1\"}'\nsleep 2 &\nexit 0\n",
        );
        let _cleanup_reg_drain = Cleanup(dir_reg_drain);

        let (dir_disc_drain, stub_disc_drain) = write_app_server_stub(
            "disc-drain",
            "printf '%s\\n' '{\"event\":\"thread.started\",\"thread_id\":\"th-host-2\"}'\nprintf '%s' '{\"event\":\"disconnected\",\"thread_id\":\"th-host-2\",\"reason\":\"bye\"}'\nsleep 2 &\nsleep 0.06\nexit 0\n",
        );
        let _cleanup_disc_drain = Cleanup(dir_disc_drain);

        let (dir_reg, stub_reg) = write_app_server_stub(
            "reg-loop",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-host-1"}'"#,
        );
        let _cleanup_reg = Cleanup(dir_reg);

        let (dir_disc, stub_disc) = write_app_server_stub(
            "disc-loop",
            "printf '%s\\n' '{\"event\":\"thread.started\",\"thread_id\":\"th-host-2\"}'\nprintf '%s\\n' '{\"event\":\"disconnected\",\"thread_id\":\"th-host-2\",\"reason\":\"bye\"}'",
        );
        let _cleanup_disc = Cleanup(dir_disc);

        let (dir_fast, stub_fast) = write_app_server_stub(
            "mid-fast-loop",
            "printf '%s\\n' '{\"event\":\"thread.started\",\"thread_id\":\"th-mid-fast\"}'\nprintf '%s\\n' '{\"event\":\"approval.requested\",\"thread_id\":\"th-mid-fast\",\"request_id\":\"req-m-fast\",\"category\":\"fs\",\"intent\":\"x\"}'\nprintf '%s\\n' '{\"event\":\"mutation.apply\",\"thread_id\":\"th-mid-fast\",\"expected_revision\":\"0\",\"text\":\"x\"}'\n",
        );
        let _cleanup_fast = Cleanup(dir_fast);

        let target_iterations: usize = 240;
        let wall_deadline = Instant::now() + Duration::from_secs(15);
        let next_iter = std::sync::atomic::AtomicUsize::new(0);
        let completed = std::sync::atomic::AtomicUsize::new(0);
        let first_failure: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| loop {
                    if first_failure.lock().unwrap().is_some() {
                        break;
                    }
                    let iter = next_iter.fetch_add(1, Ordering::Relaxed);
                    if iter >= target_iterations || Instant::now() >= wall_deadline {
                        break;
                    }
                    let res = if iter % 16 == 0 {
                        run_flake_ipc1_drain_probes(iter, &stub_reg_drain, &stub_disc_drain)
                    } else {
                        Ok(())
                    }
                    .and_then(|()| {
                        run_flake_ipc1_fast_exit_triplet(iter, &stub_reg, &stub_disc, &stub_fast)
                    });
                    if let Err(msg) = res {
                        let mut guard = first_failure.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(msg);
                        }
                        break;
                    }
                    completed.fetch_add(1, Ordering::Relaxed);
                });
            }
        });

        if let Some(failure) = first_failure.into_inner().unwrap() {
            panic!("{failure}");
        }
        let done = completed.load(Ordering::Relaxed);
        assert!(
            done >= 60,
            "stress loop completed too few iterations within wall budget: {done}"
        );
    }

    // traceability: untraced - R411C host mutation authorize / pending (EX-411c).
    #[test]
    fn codex_app_server_mutation_authorized_after_accept_refuses_unapproved_and_disconnect() {
        let (dir, stub) = write_app_server_stub(
            "mut",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-mut"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-mut","request_id":"req-mut","category":"edit","intent":"ins"}'
# consume approval.decision before continuing
IFS= read -r _
sleep 2
"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        host.set_write_grant_for_test();
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        let _ = wait_for_codex_approval(&mut host);
        assert_eq!(
            host.authorize_codex_app_server_mutation(0, 0, "x")
                .unwrap_err()
                .reason,
            "approval-pending"
        );
        host.accept_codex_app_server_approval().expect("accept");
        assert_eq!(
            host.codex_app_server_mutations_applied(),
            0,
            "accepting an approval must not mutate the document"
        );
        host.authorize_codex_app_server_mutation(0, 0, "x")
            .expect("authorized after accept");
        assert_eq!(
            host.authorize_codex_app_server_mutation(9, 0, "x")
                .unwrap_err()
                .reason,
            "revision-conflict"
        );
        host.note_codex_app_server_mutation_applied(1);
        assert_eq!(host.codex_app_server_mutations_applied(), 1);
        host.shutdown();

        let (dir2, stub2) = write_app_server_stub(
            "mut-d",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-d"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-d","request_id":"req-d","category":"edit","intent":"ins"}'
printf '%s\n' '{"event":"mutation.apply","thread_id":"th-d","expected_revision":"0","text":"x"}'
"#,
        );
        let _cleanup2 = Cleanup(dir2);
        let (_sink2, inbox2) = mpsc::sync_channel(1);
        let mut host2 = IpcHost::new(None, inbox2);
        host2.set_write_grant_for_test();
        // Unapproved mutation.apply while approval still pending (stub exits).
        connect_test_app_server(&mut host2, &stub2, &[], true).expect("connect");
        wait_for_codex_disconnect(&mut host2);
        assert!(host2.codex_app_server_disconnected());
        assert_eq!(host2.codex_app_server_mutations_applied(), 0);
        assert_eq!(
            host2
                .authorize_codex_app_server_mutation(0, 0, "x")
                .unwrap_err()
                .reason,
            "thread-disconnected"
        );
        host2.shutdown();
    }

    // traceability: untraced - R2 P1-1 Global Stop / writes_enabled gate (EX-411c-fix).
    // mutant: skip refuse_if_agent_writes_blocked in take_authorized_codex_mutation
    #[test]
    fn p1_1_global_stop_and_writes_disabled_refuse_mutation_and_accept() {
        let (dir, stub) = write_app_server_stub(
            "stop",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-stop"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-stop","request_id":"req-stop","category":"edit","intent":"ins"}'
IFS= read -r _
printf '%s\n' '{"event":"mutation.apply","thread_id":"th-stop","expected_revision":"0","text":"STOPPED_EDIT\n"}'
sleep 2
"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        // writes disabled: accept must refuse with capability-denied
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        let _ = wait_for_codex_approval(&mut host);
        assert_eq!(
            host.accept_codex_app_server_approval().unwrap_err().reason,
            "capability-denied"
        );
        host.shutdown();

        let (dir2, stub2) = write_app_server_stub(
            "stop2",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-stop2"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-stop2","request_id":"req-s2","category":"edit","intent":"ins"}'
IFS= read -r _
printf '%s\n' '{"event":"mutation.apply","thread_id":"th-stop2","expected_revision":"0","text":"STOPPED_EDIT\n"}'
sleep 2
"#,
        );
        let _cleanup2 = Cleanup(dir2);
        let (_sink2, inbox2) = mpsc::sync_channel(1);
        let mut host2 = IpcHost::new(None, inbox2);
        host2.set_write_grant_for_test();
        connect_test_app_server(&mut host2, &stub2, &[], false).expect("connect");
        let _ = wait_for_codex_approval(&mut host2);
        host2.accept_codex_app_server_approval().expect("accept");
        assert_eq!(host2.codex_app_server_mutations_applied(), 0);
        host2.stop_agent_writes();
        assert!(!host2.writes_enabled());
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_refuse = false;
        while Instant::now() < deadline {
            match host2.take_authorized_codex_mutation(0) {
                Err(refuse)
                    if refuse.reason == "agent-mutations-stopped"
                        || refuse.reason == "thread-disconnected"
                        || refuse.reason == "no-pending-mutation" =>
                {
                    if refuse.reason == "agent-mutations-stopped"
                        || refuse.reason == "thread-disconnected"
                    {
                        saw_refuse = true;
                        break;
                    }
                }
                Ok(_) => panic!("mutation must not authorize after Global Stop"),
                Err(_) => {}
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_refuse,
            "expected agent-mutations-stopped or thread-disconnected after Global Stop"
        );
        host2.shutdown();
    }

    // traceability: untraced - P2-3 AUTO_DECISION ignored in release host path (EX-411b-fix).
    // mutant: restore EDITXR_CODEX_APP_SERVER_AUTO_DECISION accept branch in poll_codex_app_server
    #[test]
    fn p2_3_auto_decision_env_does_not_resolve_approval() {
        let _guard = EnvVarGuard::set("EDITXR_CODEX_APP_SERVER_AUTO_DECISION", "accept");
        let (dir, stub) = write_app_server_stub(
            "auto",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-auto"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-auto","request_id":"req-auto","category":"fs","intent":"x","scope":"ws","permission_mode":"sandbox"}'
sleep 2
"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        let pending = wait_for_codex_approval(&mut host);
        assert_eq!(pending.request_id, "req-auto");
        host.poll_codex_app_server();
        assert!(
            host.codex_app_server_pending_approval().is_some(),
            "still pending after poll with AUTO_DECISION inherited"
        );
        host.shutdown();
    }

    // traceability: untraced - P2-2 host writes decision then accepts (EX-411b-fix).
    #[test]
    fn p2_2_accept_writes_decision_then_clears_pending() {
        let (dir, stub) = write_app_server_stub(
            "dec",
            r#"printf '%s\n' '{"event":"thread.started","thread_id":"th-dec"}'
printf '%s\n' '{"event":"approval.requested","thread_id":"th-dec","request_id":"req-dec","category":"fs","intent":"x"}'
# consume the approval.decision line from editor stdin
IFS= read -r _
while :; do sleep 1; done
"#,
        );
        let _cleanup = Cleanup(dir);
        let (_sink, inbox) = mpsc::sync_channel(1);
        let mut host = IpcHost::new(None, inbox);
        host.set_write_grant_for_test();
        connect_test_app_server(&mut host, &stub, &[], false).expect("connect");
        let pending = wait_for_codex_approval(&mut host);
        assert_eq!(pending.request_id, "req-dec");
        host.accept_codex_app_server_approval()
            .expect("accept after stdin write");
        assert!(host.codex_app_server_pending_approval().is_none());
        assert!(!host.codex_app_server_mutation_pending());
        assert_eq!(
            host.codex_app_server_mutations_applied(),
            0,
            "accepting an approval must not mutate the document"
        );
        host.serve_codex_app_server_request("probe")
            .expect("authorized after accept");
        host.shutdown();
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[cfg(test)]
#[path = "ipc_host_resume_generation_tests.rs"]
mod resume_generation_tests;
