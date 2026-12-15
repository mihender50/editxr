# EditorControlService protocol

Protocol version **1.0**. MCP and local JSON-RPC use
the same typed schemas; adapters may change framing, never authorization or
mutation semantics.

Files:

- [`editor-control-service.schema.json`](editor-control-service.schema.json) — JSON Schema for
  the common scalar constraints, `AnchorRef`, the `EditOperation` tagged union,
  the mutation request, and the mutation success result.
- [`operations.json`](operations.json) — the operation registry: name, whether it
  mutates, required capability, revision field, result summary.
- [`error-codes.json`](error-codes.json) — application error codes 1001–1010 plus
  the standard JSON-RPC errors.
- [`mcp-resources.json`](mcp-resources.json) — normative MCP resource URIs.

Where each operation is served (MCP-SURF1, ruling 1030):

- The MCP server (`tools/list`, `tools/call`) serves `editor_info`, `document_outline`,
  `document_get_block`, `document_validate`, `editor_focus_block`, `editor_jump_to_heading`,
  `document_apply_transaction`, `git_status` and `document_dispatch_intent`. Its tool list is
  exactly this set; a test calls every listed tool.
- `document_get_range` and `document_changes_since` are served by the local socket listener
  only; `document_propose_transaction` is a registry operation for the socket surface. None of
  the three is advertised over MCP, and an MCP `tools/call` for them answers METHOD_NOT_FOUND.
- `editxr integrations claude mcp [--workspace DIR] FILE` serves this MCP surface
  read-only over MCP stdio (newline-delimited UTF-8 JSON-RPC 2.0) for Claude Code, and
  `editxr integrations copilot mcp [--policy FILE] [--workspace DIR] FILE` does the same
  for Copilot. Over these routes a write is refused with `1003`.

## Transport framing

`editxr` uses two distinct wire framings depending on transport surface:

- **MCP stdio routes (`editxr integrations claude mcp`, `editxr integrations copilot mcp`):**
  standard MCP stdio newline-delimited UTF-8 JSON-RPC 2.0 (NDJSON). Each message is one
  compact UTF-8 JSON object terminated by `\n` (`\r\n` is accepted on input, empty lines
  are ignored, and malformed non-empty lines return a single-line `-32700` parse error).
  Inbound and outbound lines are bounded at 1 MiB (`1_048_576` bytes); oversized lines,
  invalid UTF-8, or unterminated trailing bytes at `stdin` EOF fail closed (exit `1`,
  empty `stdout`, one sanitized diagnostic line on `stderr`). JSON-RPC notifications
  without an `"id"` member (`initialized`, `notifications/*`) produce zero bytes on
  `stdout`. `stdout` carries exclusively valid protocol lines.
- **Local Unix-domain socket (`$XDG_RUNTIME_DIR/editxr/<pid>.sock`, else `/tmp/editxr.<uid>.<pid>.sock`):**
  4-byte unsigned big-endian payload length prefix followed by the UTF-8 JSON-RPC 2.0
  payload (1 MiB bound). Used by `editxr`'s local socket IPC and A2A facade.

### Live-editor stdio bridge (`editxr mcp --attach`)

`editxr mcp --attach [--socket <path>] [--role reviewer|proposer|editor]` (Unix only)
bridges MCP stdio NDJSON on `stdin`/`stdout` to a live editor's 4-byte length-framed
Unix-domain socket without opening a separate document copy:

- **Discovery:** without `--socket`, scans `$XDG_RUNTIME_DIR/editxr/<pid>.sock` (else
  `/tmp/editxr.<uid>.<pid>.sock`), accepts only a live socket owned by the current user,
  and exits `1` when zero or more than one live socket exists (listing live PIDs instead
  of guessing). Bare `editxr mcp` without `--attach` still opens a file named `mcp`.
- **Authentication:** reads the token for `--role` (default `reviewer`) from the sibling
  `<socket stem>.tokens` file after verifying it is a regular file owned by the current
  user with mode `0600`, and sends `session.authenticate` as the first socket frame.
  Tokens are never printed to argv, `stdout`, `stderr`, or logs. Writes still require the
  live editor's own `--trust --allow-agent-writes` grant; otherwise the socket refuses
  them with `1003`.
- **Framing & error handling:** enforces the 1 MiB bound on both inbound lines and
  socket replies; forwards JSON-RPC notifications (messages without `"id"`) with zero
  bytes on `stdout`; rewrites `tools/call` `1001 REVISION_CONFLICT` replies into MCP tool
  results with `isError: true` naming expected and current revisions and a retry hint;
  and fails closed (exit `1`, no partial `stdout`, one sanitized `stderr` line) on
  oversized messages, invalid UTF-8, unterminated `stdin` EOF, or editor socket close.

Rules carried by the schemas:

- `additionalProperties: false` on every request and operation object.
- Row/column indexes are zero based.
- A transaction validates every operation before applying any.
- Schema validation happens before capability dispatch and before the command
  enters the single-writer queue.
- Collections over 500 items are paged; cursors are revision bound.

The Rust protocol types in `crates/editxr-ipc` and the JSON schemas in
`docs/protocol/*.json` are validated together by the `editxr-ipc` test suite.

## What the server serves

Checked against `crates/editxr-ipc/src/server.rs` and `capability.rs`.

- MCP methods: `initialize`, `ping`, `tools/list`, `tools/call`, `resources/list`,
  `resources/read`, `prompts/list`, `prompts/get`, `shutdown`.
- `tools/list` advertises exactly the 9 tools `tools/call` serves: the 8 operations in
  `operations.json` named in the list above plus `document_dispatch_intent`, which is not in
  the registry (it needs `read_document`; alias `intent_dispatch`). `handle_tools_list` in
  `server.rs` states the set is the same as `handle_tools_call` (MCP-SURF1).
- `document_get_range`, `document_changes_since` and `document_propose_transaction` are not
  advertised over MCP; an MCP `tools/call` for them is capability-checked and `McpServer`
  answers `METHOD_NOT_FOUND` (-32601). `document_get_range` exists on the
  `EditorControlService` trait. `proposal.submit` and `document.claim_intent`
  are admitted by the listener under the propose capability.
- The seven resource URIs in `mcp-resources.json` match `resources/list`.
- Error codes 1001 to 1010 and the five JSON-RPC codes in `error-codes.json`
  match `ApplicationErrorCode` in `protocol.rs`.
- Local socket (unix, `listener.rs`): the first request on a connection may be
  `session.authenticate` with `{role, token}`. Tokens come from a mode-0600
  `<pid>.tokens` file beside the socket. A missing or invalid credential binds
  the Reviewer role. Roles: editor, reviewer, proposer (propose-only).
- After authentication, `agent.identity` returns the connection's local `agent_id`.
  An authenticated Editor with the process write grant may call `agent.delegate`
  or `agent.policy.tighten` with `{agent_id, role}`. Both intersect with the
  existing profile and cannot widen it; policy changes return `editor busy` while
  any admitted request is awaiting the editor.
- Scope: the app checks every request against the connection's profile, the open
  document and the open workspace before queuing it. A request outside that scope
  is answered `1003 CAPABILITY_DENIED`.
- After `Agent: Stop agent writes`, the listener revokes every session credential;
  writes answer `1010 AGENT_MUTATIONS_STOPPED`. The palette command `IPC: Resume
  stopped writes` (F-027) starts a new listener generation with new tokens. It is
  refused for a host that was started without writes, and for a read-only
  document.
- Roles and capabilities (`AgentRole::capabilities`): Admin has all. Editor has
  read, structure, selection, navigate, apply_transaction, git, diagnostics and
  propose. Reviewer is the same minus navigate and apply_transaction. ReadOnly is
  Reviewer minus propose.

## Vendor adapters

`editxr-ipc` has four adapters over the same `EditorControlService`. Each one
wraps a shared service in `Arc<RwLock<S>>` and issues
`document_apply_transaction` under a vendor-tagged `ClientId`. None of them adds
authority: a stale revision is `1001 REVISION_CONFLICT`, a denied operation is
`1003 CAPABILITY_DENIED`.

State of use: the app binary serves the local socket and the stdio MCP routes
above, and launches `claude`, `codex` and `copilot` through
`editxr integrations ... spawn`. The A2A facade is served on the same local socket
(`listener/a2a_facade.rs`, F-022); see the a2a section below.

### claude (`claude.rs`, F-020)

- Type: `ClaudeCodeAdapter<S>`. Permission model: `ClaudePermissionProfile::for_role`.
  Admin: mutate, propose, execute. Editor: mutate, propose. Reviewer: propose.
  ReadOnly: none. `ExecuteCommand` is denied unless the profile allows it.
- `apply_semantic_mutation` and `submit_proposal` check the profile first and
  return `CAPABILITY_DENIED` with an actionable remedy.
- The vendor `session_id` (`ClaudeSessionMetadata`) is metadata only, never
  transaction identity.
- `ingest_progress` always returns `DegradedText`; it never parses text into
  events. `normalize_task_completion` marks a result degraded when no valid JSON
  is supplied; success means exit code 0.
- `ClaudeDoctor::diagnose` runs six checks: executable present, MCP registration,
  local transport, workspace scope, mutation policy, and network exposure (no
  accidental network listener; when the opt-in `--web` loopback listener
  described in [`../trust-tiers.md`](../trust-tiers.md#browser-editing---web) is
  running, Integration Doctor reports it explicitly).
- CLI: `editxr integrations claude spawn [-- args]` replaces the editxr process
  with `claude` from an absolute PATH entry (Unix only; claude keeps its own
  permissions and exit status). `editxr integrations claude headless` runs it as a bounded
  child, and `editxr integrations claude mcp [--workspace DIR] FILE` serves the document
  read-only over MCP stdio (NDJSON). Register with Claude Code via:
  `claude mcp add editxr -- editxr integrations claude mcp --workspace /path/to/workspace /path/to/workspace/notes.md`.

### codex (`codex.rs`, F-019)

- Type: `CodexHarnessAdapter<S>`, built with a `CodexProtocolVersion`. Only
  version 1 is supported (`SUPPORTED_CODEX_PROTOCOL_VERSION`); any other version
  fails mutation with `1008 PROTOCOL_VERSION_UNSUPPORTED`.
- Input: `CodexEvent` (ThreadStarted, TurnStarted, PlanUpdate, ToolCallStarted,
  ToolCallCompleted, ApprovalRequested, TurnCompleted, TurnFailed,
  Disconnected) through `ingest_event`. A `ThreadStarted` registers an unknown
  thread, capped at 64 live threads (`MAX_AUTO_REGISTERED_THREADS`, then
  `1003`). Events never change document text. Terminal threads are not revived.
- Mutations require a bound worktree equal to the target (`1002
  WORKSPACE_MISMATCH` otherwise; auto-registered threads have none and are
  refused) and refuse Disconnected, Failed or WaitingForApproval threads.
- `ApprovalBridge` holds approval requests per thread and request id and records
  Approved or Rejected decisions; an unknown request id is `1004`.
- CLI: `editxr integrations codex spawn [-- args]` (Unix only) starts `codex`
  in its own process group and leaves its permission flags to Codex.

### copilot (`copilot.rs`, F-021)

- Type: `CopilotIntegrationAdapter<S>`, with `CopilotEnterprisePolicy`
  (`mcp_allowed`, `allowed_registries`, organization id, denial reason) and a
  `CapabilityPolicy`. Every call first runs `verify_mcp_permitted`; a disabled
  policy fails closed with `1003`, and the denial reason is stripped of control
  characters.
- Mutation needs `APPLY_TRANSACTION`; `submit_proposal` needs
  `PROPOSE_TRANSACTION` and a valid document, and returns `prop-copilot-<n>`.
- `CopilotConfigManager::safe_merge` merges the editxr MCP entry into existing
  Copilot JSON without overwriting other servers or keys.
- Templates: spec-reviewer and security-reviewer (read-only role),
  test-designer and architecture-adversary (reviewer role), written as
  `editxr-<kind>.agent.json`. `install_template` refuses an existing file or
  symlink.
- CLI: `editxr integrations copilot spawn [-- args]` replaces the process with
  `copilot` (Unix), and `editxr integrations copilot install-template <kind>
  --output-dir <dir>` with kind one of spec-reviewer, security-reviewer,
  test-designer, architecture-adversary.

### a2a (`a2a.rs`, `listener/a2a_facade.rs`, F-022)

The facade is served on the local socket only. There is no network A2A listener
(the opt-in `--web` loopback listener described in
[`../trust-tiers.md`](../trust-tiers.md#browser-editing---web) serves only
the browser editor on `127.0.0.1` and never exposes MCP or A2A).

- Methods: `a2a.agent_card`, `a2a.delegate_task`, `a2a.get_task`, `a2a.disconnect`,
  `a2a.reconnect`. `a2a.agent_card` needs no login. The others need a session that
  authenticated as Editor or Proposer; an anonymous (Reviewer) connection is
  refused with `1003`. After Global Stop Agents they are refused with `1010`.
- The Agent Card (name `editxr`) advertises four skills. Each maps to one editor
  method and runs through the same permission path as a direct request:
  `navigate_document` (outline), `validate_document_specification` (validate),
  `review_markdown_document` (validate and outline) and
  `propose_document_transaction` (submits the `transaction.json` artifact as a
  proposal).
- `a2a.delegate_task` takes `task_id`, `sender_id`, `skill_id`, `workspace_id` and
  `artifacts`. It refuses a skill not on the card (`1003`) and a workspace id this
  editor does not serve. Artifacts are text, at most 8 per task and 65536 bytes
  each. Skills run to completion inside the request, so the answer carries a task
  with status `completed` or `failed`, and the skill output.
- Task records keep artifact names and sizes, never content or skill output. At
  most 64 records are kept, oldest finished first. A refusal for authorization or
  capability leaves no task behind.
- `a2a.disconnect` ends delegation and moves `pending` and `running` tasks to
  `disconnected`. Reads, edits and MCP are unaffected. `a2a.reconnect` restores
  delegation; until then `a2a.delegate_task` answers `A2A_DISCONNECTED`.
- `a2a.rs` defines the Agent Card, skill, task status and task binding types the facade uses.
- There is no CLI entry point.
