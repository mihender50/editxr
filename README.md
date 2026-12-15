<p align="center">
  <img src="https://github.com/mihender50/editxr/raw/main/docs/assets/readme/editxr-banner.jpg" alt="editxr: Markdown in the terminal. People and agents, one writer." width="100%">
</p>

# editxr

editxr is a terminal editor for Markdown. People and coding agents can edit
the same file at the same time, and neither can overwrite the other by accident.

The file on disk stays ordinary Markdown. On screen you see a rich view:
headings without their `#`, drawn tables, task boxes, code fences with a
background, Mermaid flowcharts as boxes and arrows. Press one key to see the
raw bytes.

Every edit, from a person or from an agent, goes through one writer with
revision numbers. An agent that edits a stale revision is refused. Agent
writes are off until you ask for them. Nothing leaves your machine unless you
approve it for that one request.

> The source Markdown is canonical. The parser is derived. The projection is
> derived. The terminal canvas is disposable.

**Who it is for.** People who write Markdown in a terminal. Teams that let
coding agents (Claude Code, Codex, GitHub Copilot CLI) read and propose edits
to the same documents. Anyone who wants a Markdown editor whose behaviour is
checked against the real binary.

## What it looks like

![An editing session](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/editing-session.gif)

*Open a file, move, type, save with Ctrl+S, undo with Ctrl+Z. Ctrl+Q on unsaved
work raises a Save / Discard / Cancel prompt instead of exiting.*

![Rendered view, raw source toggle, caret reveal and the command palette](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/views-and-palette.gif)

*The rendered view, Ctrl+R for raw source and back, the caret line showing its
own `##`, and the command palette on Ctrl+P.*

| | |
|---|---|
| ![Rendered projection](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/rendered-view.png) | ![Raw source after Ctrl+R](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/raw-source.png) |
| *Rendered: markers hidden, table aligned and ruled, code fence shaded.* | *Raw: the same bytes as on disk.* |

![Mermaid block drawn by the built-in text preview](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/mermaid-preview.png)

Every terminal screenshot and GIF here and in
[`docs/SCREENSHOTS.md`](docs/SCREENSHOTS.md) comes from the release binary
running in Kitty on Linux, captured window-only with `kitten @ screenshot`
(including the full 53-entry command palette in
[`docs/assets/readme/palette-all.png`](docs/assets/readme/palette-all.png)).

## Install and first run

You need Rust 1.86 or newer (the workspace `rust-version`; `rust-toolchain.toml`
pins 1.97.0 with `clippy` and `rustfmt`, so rustup selects it in a checkout),
Linux or macOS, and Python 3.10+ only for the repository checks. There is no
packaged release yet: build from source.

```bash
git clone https://github.com/mihender50/editxr.git
cd editxr
cargo build --release -p editxr
./target/release/editxr open README.md
```

Run `editxr` with no argument to start an untitled document (requires a
terminal). Press Ctrl+P for the command palette: every command is there, with
its key if it has one. Ctrl+Q quits. [`docs/GETTING_STARTED.md`](docs/GETTING_STARTED.md)
walks through a first session.

When stdout is not a terminal, `editxr open FILE` prints the buffer metadata
and exits. That is useful in scripts.

## What it does

Each item names the palette command or key that reaches it. Keys are in
[`docs/keybindings.md`](docs/keybindings.md).

### Editing

- **Rich view and raw source.** Ctrl+R toggles. Syntax reappears on the line the
  caret is on. Ctrl+T toggles a line-number gutter.
- **Tables.** Pipe tables draw as aligned, ruled tables. Tab and Shift+Tab move
  between cells, Enter in the last cell appends a row. Palette: `Table: Insert
  Column`, `Table: Delete Column`.
- **Lists and tasks.** Enter continues a list, Tab and Shift+Tab indent and
  dedent an item, Alt+Enter toggles a task box. A right-click or Shift+F10 opens
  a context menu with `Mark complete` and other block actions.
- **Typed triggers.** In an empty document, typing `# `, `- `, `1. ` or `> `
  starts that block. Pasting the same bytes inserts literal text.
- **Code fences.** Backtick (`` ``` ``) and tilde (`~~~`) fenced blocks draw
  with a shaded background while keeping the language label visible. Built-in
  line-bounded syntax highlighting covers Rust (`rust`/`rs`) and Python
  (`python`/`py`) and degrades to plain text for unknown languages or unclosed
  fences. Inside a code fence, typed block triggers and task-box toggles are
  suppressed so code bytes stay literal.
- **Selection, clipboard, undo.** Shift+arrows select, Ctrl+X, Ctrl+C and Ctrl+V
  use the clipboard, Ctrl+Z and Ctrl+Y undo and redo. Multi-cursor: Ctrl+Alt+Down,
  Ctrl+Alt+Up, and `Edit: Select Next Occurrence`, `Edit: Select All Occurrences`,
  `Edit: Select Previous Occurrence` (raw source view).
- **Find.** Ctrl+F opens `Search:` (up to 256 UTF-8 bytes); Enter, Down, or
  Ctrl+N jumps to the next match and Up or Ctrl+P jumps to the previous match.
  The palette commands `Find and Replace` and `Replace All` add a `Replace with:`
  field (Tab switches field): Enter there replaces the match at the caret with
  the literal text, Alt+Enter replaces every match as one undo step.
  Find has no go-to-line or regex mode.
- **Front matter.** YAML (`---`) and TOML (`+++`) front matter blocks at the top
  of a file are kept as canonical source. The palette command `Edit front matter`
  jumps the caret to the first raw front-matter content line (or reports if the
  document has no front matter or an unclosed opening delimiter).
- **Links.** `Open Link` (Ctrl+Enter) shows the full URL and asks before the first
  open in a `--trust` session. `Edit Existing Link` edits the target.
  On a relative file link such as `[x](other.md)` it opens that file in a tab, if the file is inside the workspace.
- **Intent.** `Intent: Transform Selection with TypeSafe Jev` (Ctrl+I on kitty
  keyboards): describe a structural change to the current line, for example "make
  this a heading". A local rule-based evaluator maps it to an operation and shows a
  before and after preview. `Y` commits, `N` or Esc rejects. No model is called.
- **Modal and Emacs-style subsets.** Opt-in, raw source only, off by default.
  `Edit: Toggle modal editing subset` (Normal, Insert, Visual; not a Vim
  interpreter) and `Edit: Toggle Emacs-style subset` (mark, kill, yank, literal
  search).
- **Encodings.** UTF-8, BOM and LF or CRLF line endings are preserved byte for
  byte on save.

| | |
|---|---|
| ![Line-number gutter, YAML front matter and selection](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/line-gutter-selection.png) | ![Context menu on a task list item](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/context-menu.png) |
| *`Ctrl+T` line-number gutter, preserved YAML front matter, and active selection.* | *`Shift+F10` / right-click context menu on a checklist item.* |
| ![Modal editing subset in Visual selection mode](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/modal-editing.png) | ![Emacs-style subset running literal search](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/emacs-editing.png) |
| *Opt-in modal subset (`Edit: Toggle modal editing subset`) in Visual mode.* | *Opt-in Emacs subset (`Edit: Toggle Emacs-style subset`) with `Alt+S` search.* |

### Tabs

Up to 8 documents open at once. `File: Open Document` opens a path in a new tab,
`File: New Tab` opens an untitled one. Ctrl+PageUp and Ctrl+PageDown switch,
Alt+1 to Alt+9 jump, Ctrl+W closes. `File: Switch Tab` opens a picker: j and k, g
and G, digits, `*` and `#` for the next or previous unsaved tab, Enter or Space to
choose, Esc or q to cancel. Also `File: Move Tab Left`, `Move Tab Right`,
`Move Tab First`, `Move Tab Last`, `Close Other Tabs`, `Reopen Closed Tab`
(Ctrl+Shift+T) and `Clear Closed Tab History`.

`File: Close Tabs to Right` closes every tab to the right of the active one, and
only if all of them are clean. If one has unsaved work, nothing closes and the
status line names the first such tab. It needs two or more open tabs.

![Multi-tab switcher with dirty and untitled tabs](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/tab-switcher.png)

### Diagrams

A fenced `mermaid` block gets a built-in text preview below its source: `graph`
and `flowchart` diagrams with the four direction keywords, box, round, stadium,
diamond and circle nodes, solid, dotted and thick edges with labels, and nested
`subgraph` blocks. Only the first `mermaid` block in a document is drawn. Other diagram kinds show a hint. `Preview: HTML snapshot`
(needs `--trust`) writes a sandboxed static HTML page of the document and hands
it to the system opener. See [`docs/diagram-preview.md`](docs/diagram-preview.md).

### Git view

Read-only and local, against `HEAD`. The status line shows branch, upstream,
worktree and file state. A gutter marks changed lines. Ctrl+D opens a `HEAD` diff
overlay (j, k, n and p for hunks, Space and b to page, h and l to pan). Alt+N and
Alt+P, or `Git: Next Changed Hunk` and `Git: Previous Changed Hunk`, jump between
hunks. `Git: Blame Current Line` shows the commit, author, time and summary.

| | |
|---|---|
| ![Ctrl+D read-only diff against HEAD](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/git-diff-view.png) | ![Git: Blame Current Line overlay](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/git-blame.png) |
| *`git:main` status bar and `Ctrl+D` read-only `HEAD` diff.* | *`Git: Blame Current Line` commit, author, and summary.* |

### Language server (LSP)

Read-only. Configure a server over stdio in the user config (see Configuration).
You get diagnostics (F8 and Shift+F8 to jump), hover (Ctrl+K or Alt+H), `LSP:
Preview Definition` with a picker, and `LSP: Document Outline`. The client never
edits the buffer. A workspace config cannot define the server command.

![Read-only stdio LSP Document Outline symbol picker](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/lsp-outline.png)

### Export

`Export current document to PDF` (PDF 1.4) and `Export current document to DOCX`
prompt for a destination and write a new file only. Output is deterministic and
offline: no child process, no network, no auto-open. Limits: 64 KiB of source,
4096 lines and 64 pages.

![Offline PDF export destination prompt](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/export-pdf-prompt.png)

### Recovery and safety

- **Crash recovery.** Dirty work is checkpointed in the background. After a crash,
  reopening the file offers `R` Recover, `D` Discard or `V` View Diff, and only if
  the file on disk is unchanged since the checkpoint. See
  [`docs/recovery.md`](docs/recovery.md).
- **External changes, rename and delete.** A clean buffer reloads when the file
  changes on disk. A buffer with unsaved edits opens a conflict prompt: Reload,
  Keep, Diff, Overwrite or Save a copy. If the open file is deleted or renamed
  away on disk (confirmed across debounced watcher polls so atomic save-via-rename
  never false-triggers), the buffer detaches without losing edits: editing, undo
  and redo keep working, and Save opens Save As to recreate or write to a new
  path. If a file reappears at the original path, a clean buffer reloads it and
  a dirty buffer raises the conflict prompt instead of overwriting it.
- **Dirty exit and safe save.** Quitting with unsaved work always asks. Saves are
  atomic.
- **Autosave.** Off by default. Set `autosave_interval_secs` to turn it on.
- **Read-only mode.** `editxr open FILE --readonly` refuses every edit.
- **Workspace trust.** A workspace that carries `.editxr/config.toml` starts
  `Restricted` and prompts. `--trust` grants trust for that session only. See
  [`docs/trust-tiers.md`](docs/trust-tiers.md).
- **Large files and memory.** A file over 50 MiB opens as editable plain source
  with a notice. A file over 256 MiB is refused before any of it is read, with a
  message naming its size and the limit. A document too large for the 8 MiB
  projection pool is drawn as literal source with a notice naming the limit.
  Saves and exports are still possible.

| | |
|---|---|
| ![Crash recovery prompt offering Recover, Discard or View Diff](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/crash-recovery-modal.png) | ![External-change conflict modal](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/conflict-modal.png) |
| *Crash recovery prompt (`R` Recover, `D` Discard, `V` View Diff).* | *Dirty-buffer external-change conflict prompt.* |

### Agents: IPC, MCP and integrations

On Unix, `editxr open` starts a local socket (`$XDG_RUNTIME_DIR/editxr/<pid>.sock`,
else `/tmp/editxr.<uid>.<pid>.sock`, owner-only) that speaks 4-byte big-endian
length-prefixed JSON-RPC 2.0 and the Model Context Protocol. If the socket cannot
be created the editor runs without it.

- **Read access.** Outline, blocks, bounded neighbourhoods, ranges, Markdown
  validity and `changes_since`, with revision-bound anchors (context brokerage). Seven
  MCP resources and six prompt templates.
- **Writes are off by default.** `--trust --allow-agent-writes` turns them on.
  Every write names its base revision. A stale revision gets `REVISION_CONFLICT`.
  Two agents touching the same blocks get the conflicting anchors back.
- **Proposals.** Reviewer and Proposer credentials can submit a proposal that
  changes nothing until you accept it: `Proposals: Review Pending` (a accept,
  r reject). Accept is one revision and one Undo. `--disable-reviewer-proposals`
  turns proposals off.
- **Permission scopes.** Each agent connection has a role (Editor, Reviewer or
  Proposer) and is scoped to the open document and its workspace. Every request
  is checked against the role and the scope, and a refusal is `CAPABILITY_DENIED`
  (code 1003), returned before the request reaches the document. An Editor with
  the write grant can narrow another connected agent's role with `agent.delegate`
  or `agent.policy.tighten` (parameters `agent_id` and `role`). Both can only
  remove permissions, never add them.
- **Stop and resume.** `Agent: Stop agent writes` or Ctrl+Shift+Esc revokes every
  agent write and every session credential at once. To allow agents again, run
  `IPC: Resume stopped writes` from the command palette. It starts a new
  listener with new credentials, so tokens from before the stop stay dead. It needs
  an editor that was started with `--trust --allow-agent-writes` and is not
  read-only. Otherwise it says why it refused.
- **A2A.** The same socket serves a local Agent-to-Agent (A2A) facade. See below.
- **Audit and diagnostics redaction.** `Help: Audit Trail` lists approvals and
  denials. `Help: Integration Doctor` (F1) checks integration readiness and
  passes every rendered report through privacy redaction: API keys, bearer
  tokens, passwords and secret patterns (`ghp_`, `gho_`, `glpat-`, `sk-`,
  `xoxb-`/`xoxp-`, `bearer`, `api_key=`, `token=`, `secret=`, `password=`,
  `auth=`) are replaced with `[REDACTED]`, and persistent diagnostics exclude
  raw document source, prompts, environment values and clipboard content while
  hashing full file paths to stable local hashes.
- **Adapters.** `editxr integrations claude mcp [--workspace DIR] FILE` and `claude headless`,
  `integrations codex spawn`, `integrations copilot mcp [--policy FILE] [--workspace DIR] FILE`,
  `copilot spawn` and `copilot install-template`. The Claude and Copilot MCP routes are
  read-only and speak standard MCP stdio framing (newline-delimited UTF-8 JSON-RPC 2.0);
  register with Claude Code via
  `claude mcp add editxr -- editxr integrations claude mcp --workspace "$PWD" "$PWD/notes.md"`.

The wire protocol is in [`docs/protocol/`](docs/protocol/README.md).

| | |
|---|---|
| ![Proposals: Review Pending diff modal](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/proposal-review-modal.png) | ![Help: Audit Trail overlay](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/audit-trail.png) |
| *`Proposals: Review Pending` diff preview (`a` accept, `r` reject).* | *`Help: Audit Trail` recording proposals and approvals without leaking secrets.* |

![Help: Integration Doctor diagnostic report](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/integration-doctor.png)

#### A2A (agent-to-agent)

A supervising agent can delegate a task to editxr over the local socket with
JSON-RPC methods. It is local only: there is no network A2A listener, and a config file that
sets `a2a_network_listener` or `allow_insecure_remote_agents` to `true`, or a remote `agent_binding`, is refused.

- `a2a.agent_card` returns the Agent Card (name `editxr`) and needs no login. It
  lists four skills: `review_markdown_document`, `navigate_document`,
  `propose_document_transaction` and `validate_document_specification`.
- `a2a.delegate_task` takes `task_id`, `sender_id`, `skill_id`, `workspace_id` and
  `artifacts`. The caller must first authenticate with an Editor or Proposer
  token. The skill then runs through the same permission checks as a direct
  request, so a task can never do more than its connection could.
- `a2a.get_task` reads a task record. `a2a.disconnect` ends delegation and marks
  unfinished tasks `disconnected`; reads, edits and MCP keep working.
  `a2a.reconnect` restores it.
- Limits: at most 8 text artifacts per task, 65536 bytes each, and 64 task records
  kept. Records keep artifact names and sizes, never their content. A refused
  request leaves no task behind.
- Stop agent writes also ends A2A access.

### Browser editing (`--web`)

On Unix, `editxr open FILE --web` starts an opt-in loopback HTTP/WebSocket
listener on `127.0.0.1` only (off by default, no config key, `--web-port N` to
pin a port) and prints one URL (`http://127.0.0.1:<port>/#t=<token>`). The URL
opens a single-page CodeMirror 6 Markdown source editor embedded in the binary
(no CDN, no outbound network connections).

- **Read-only by default.** `editxr open FILE --web` opens the browser in
  read-only mode (`Read-only: start editxr with --trust`). Pass `--trust` at
  startup to allow browser writes (accepting an interactive trust prompt
  mid-session does not elevate browser read-only mode; `--readonly` still
  refuses every write).
- **Single writer, human origin.** Browser edits enter the same single-writer
  transaction engine and shared undo history as terminal keystrokes (labelled
  `browser edit`). Browser edits are human-originated and are not blocked by
  `Agent: Stop agent writes`. While a browser socket is connected, the status
  line displays `web: on, 1 clients (since HH:MM:SS)` and `Help: Audit Trail`
  records session start/end and browser commands.
- **Palette commands.** `Web: Show browser link` (unlogged modal), `Web: Copy
  browser link` (clipboard), and `Web: End browser session` (closes the active
  socket and revokes its secret). See [`docs/trust-tiers.md`](docs/trust-tiers.md#browser-editing---web).

![Loopback browser editing session with active client and one-time link modal](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/browser-editing-web.png)

### Image generation, with consent

`Insert Image Reference` (Ctrl+Shift+I, or Ctrl+G) adds an image line. Images draw
through the kitty graphics protocol when the terminal answers it, and as a text
placeholder otherwise. `Generate image` asks for a prompt, then shows a consent
preview naming the service and model and exactly what will be sent (your prompt,
nothing from the document). The default is Deny. Allow runs the request once,
writes one image file and inserts one reference; one Undo removes the reference.
With a live provider the file goes into an `assets` folder beside the document
(created if missing); with the offline fixture it goes directly beside the
document. The consent preview names that exact directory (`Directory: ...`).

Set `provider = "gemini"` under `[image_generation]` in your user config and store
a key with `editxr image-key set` (hidden prompt, never argv; `editxr image-key
status` never prints it). The key lives in the OS keychain. If the keychain is
absent or unavailable, `EDITXR_IMAGE_API_KEY` is used as a fallback, and the consent
preview discloses that. If neither the keychain nor `EDITXR_IMAGE_API_KEY` holds a
key, `Generate image` refuses at once, before it asks for a prompt, and the message
names both places. Without a provider the command reports "live generation is
disabled" at once and opens neither the prompt nor the consent.
`EDITXR_IMAGE_FIXTURE=/path/to/image.png` selects an offline fixture for testing:
no network, no key.

| | |
|---|---|
| ![Inline PNG rendered directly in Kitty via the Kitty graphics protocol](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/inline-image-kitty.png) | ![AI image generation consent preview defaulting to Deny](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/image-consent-preview.png) |
| *Inline PNG rendered in Kitty via the Kitty graphics protocol.* | *`Generate image` consent preview naming service, prompt, and directory (`Deny` default).* |

### Memory limits

Runtime memory is bounded by byte credit pools (F-053) and frame slots (F-054).
You meet them only at the edges:

- A save or an export first takes credit from the effect pool (8 MiB by default).
  If another payload holds it, the save is refused with `runtime byte credits
  busy`. The file on disk and your unsaved edit are untouched, and you can retry.
- A document too large for the 8 MiB projection pool is drawn as literal source
  with a notice naming the limit.
- A screen that would need more than its frame slot is not drawn. The status line
  reads `frame capacity exceeded - simplify the view`.
- `EDITXR_BYTE_CREDIT_LIMITS=effect=BYTES,projection=BYTES` lowers a pool for
  testing. A value above the 8 MiB ceiling or a non-number is refused at startup
  with exit status 2, never clamped.

### Accessibility, theme and terminal

- Every action has a keyboard route, and the keyboard and mouse routes to an edit
  give identical bytes.
- The `theme` setting picks the palette for the status line, prompts and overlays:
  `dark` (Charmtone Pantera, the default), `light` or `high_contrast`. Truecolor,
  256-colour and 16-colour terminals each get a matching fallback. `NO_COLOR`
  removes colour and keeps bold, underline and reverse video.
- Headings differ by colour plus underline, bold or italic. Terminals that
  support OSC 66 text sizing get sized headings.
- `EDITXR_KITTY_KEYBOARD=1` forces kitty keyboard enhancement on, `0` forces it
  off. It turns itself on in kitty.
- Terminal resize reflows without losing the caret. Soft wrap is off by default:
  set `soft_wrap = true` in the config file, or `EDITXR_SOFT_WRAP=1`.
  `EDITXR_SOFT_WRAP=0` forces it off over the config value.

| | |
|---|---|
| ![Light theme on a matching warm-light Kitty background](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/theme-light.png) | ![High-contrast theme on a pure black/white Kitty canvas](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/theme-high-contrast.png) |
| *`theme = "light"` on a matching light terminal background.* | *`theme = "high_contrast"`.* |

![NO_COLOR=1 accessible monochrome rendering](https://github.com/mihender50/editxr/raw/main/docs/assets/readme/theme-no-color.png)

## Configuration

A user file at `~/Library/Application Support/editxr/config.toml` (macOS) or
`$XDG_CONFIG_HOME/editxr/config.toml` (Linux, else `~/.config`). A workspace file
`.editxr/config.toml` applies only in a trusted session. Unknown keys are
rejected, not ignored. Settings from later layers win: user, then workspace, then
`EDITXR_*` variables, then command-line flags.

```toml
theme = "dark" # also "light" or "high_contrast"
tab_width = 4
autosave_interval_secs = 0

[keybindings]
"ctrl+s" = "file.save"

[lsp]
language_id = "rust"
command = "/absolute/path/to/rust-analyzer"

[image_generation]
provider = "gemini"
```

| Key | Values | Default | Effect |
|---|---|---|---|
| `theme` | `"dark"`, `"light"`, `"high_contrast"` | `"dark"` | Palette for the status line, prompts and overlays. |
| `tab_width` | 1 to 16 | 4 | Tab width in columns. |
| `soft_wrap` | `true`, `false` | `false` | `true` wraps long lines at the window edge; `false` truncates them and follows the caret. `EDITXR_SOFT_WRAP` (`1`/`true` or `0`/`false`) overrides it. |
| `autosave_interval_secs` | whole seconds, 0 = off | 0 | Background autosave of a dirty buffer. |
| `[keybindings]` | `"chord" = "action"` | built-in keys | Re-points `file.save`, `file.quit`, `palette.open` or `help.doctor` to another chord. It cannot add new commands. |
| `[lsp]` | `language_id`, `command`, optional `args` | none | Read-only language server over stdio. User config only. |
| `[image_generation]` | `provider = "gemini"` | none | Turns on `Generate image`. |

To try the light theme, put `theme = "light"` in your user config and restart
editxr. The document canvas keeps the terminal's own colours, so pick a terminal
background that matches.

`editxr migrate-config --from-version M.m INPUT NEW-OUTPUT` upgrades an older
config file. The output path must not exist yet.

### Command line

| Command | What it does |
|---|---|
| `editxr` | Start an untitled document. |
| `editxr open FILE` | Open a file. Flags: `--readonly`, `--line N`, `--trust`, `--allow-agent-writes`, `--disable-reviewer-proposals`, `--workspace DIR`, `--web`, `--web-port N`. |
| `editxr integrations claude mcp\|headless\|spawn` | Claude Code adapter. |
| `editxr integrations codex spawn` | Start `codex` in its own process group (Unix only). |
| `editxr integrations copilot mcp\|spawn\|install-template` | Copilot CLI adapter. |
| `editxr image-key set\|status` | Store or check the image API key. |
| `editxr migrate-config --from-version M.m IN OUT` | Upgrade a config file. |
| `editxr --version`, `editxr --help` | Version and usage. `--help` lists every flag the parser accepts. |

## Status

**11 workspace crates.** Core editing, rendered Markdown projection, crash
recovery, external-change conflict handling, Mermaid flowchart preview,
consent-gated image generation, local Unix-socket MCP/A2A agent integration,
and the opt-in loopback browser editor (`--web`) are implemented and verified
by workspace unit, integration, and pseudo-terminal tests against the shipping
binary.

## Known limits

- Windows is not built or tested in CI, and the local socket is Unix-only.
- The document canvas uses the terminal's default colours; select a matching
  terminal background for the light or high-contrast theme.
- Find has no go-to-line or regex; replace is literal text only.
- Export and the HTML preview refuse documents over 64 KiB. Reload after an
  external change reads at most 1 MiB of UTF-8; larger files keep your buffer and
  report `Reload failed`.
- Mermaid previews cover flowcharts only, and only the first block in a document. The optional external renderer is off
  unless `EDITXR_MERMAID_RENDERER` names an absolute executable, and has not been
  exercised against a real `mmdc` in CI.
- Live Gemini image generation has not been exercised in CI (no key, no network
  there); the consent flow and the file and reference handling are.
- Without kitty keyboard enhancement, a terminal sends Tab for Ctrl+I and cannot
  send Ctrl+Shift+I. Ctrl+G inserts an image reference there, and the palette
  reaches every command.
- A2A is local only, and runs only on the Unix socket. There is no A2A network
  listener; the optional web client listens on `127.0.0.1` only when started
  with `--web` (Unix only, one browser session at a time, documents up to 1 MiB,
  at most 256 change ranges per push, and reloading the browser page requires a
  new link via `Web: Show browser link`).

## Documentation

- [`docs/GETTING_STARTED.md`](docs/GETTING_STARTED.md) - build, first session, workspace overview, and checks.
- [`docs/SCREENSHOTS.md`](docs/SCREENSHOTS.md) - terminal captures from the release binary.
- [`docs/keybindings.md`](docs/keybindings.md) - every key.
- [`docs/protocol/README.md`](docs/protocol/README.md) - the agent wire protocol.
- [`docs/recovery.md`](docs/recovery.md), [`docs/trust-tiers.md`](docs/trust-tiers.md), [`docs/diagram-preview.md`](docs/diagram-preview.md).

## Repository layout

```
Cargo.toml                     workspace (11 crates under crates/)
crates/                        editxr-{app,core,document,projection,terminal,
                               ipc,fs,diagram,imagegen,web,testkit}
web-client/                    offline CodeMirror 6 browser client bundle (--web)
docs/                          user and protocol documentation
fixtures/ benches/ tests/      integration tests, goldens, and fixtures
```

## Quality gates

These run locally and in CI (`.github/workflows/ci.yml`):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
cargo deny check
```

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for contribution guidelines and architectural invariants. In short: every source mutation goes through the single-writer transaction engine, the Markdown parser is never canonical, external dependencies use exact version pins checked by `cargo deny`, and behavioral changes include regression tests.

## License

Licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option (`MIT OR Apache-2.0`). Copyright (c) 2026 Mike Henderson.

Workspace crates declare `license = "MIT OR Apache-2.0"`.
