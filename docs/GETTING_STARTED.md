# Getting started with editxr

editxr is a terminal editor for Markdown that people and coding agents can use on
the same file. This guide builds it, walks through a first editing session, and
then shows the agent and safety features. Every command here was run against the
release binary.

## 1. Prerequisites

- **Rust 1.86 or newer.** This is the workspace `rust-version`.
  `rust-toolchain.toml` pins 1.97.0 with `clippy` and `rustfmt`, so rustup picks
  that toolchain inside a checkout. Check with `rustc --version`.
- **Linux or macOS.** Windows is not built or tested in CI. WSL2 may work but is
  untested.
- **A terminal.** Any modern terminal works. Kitty gets the best results: inline
  images and every key chord. Other terminals fall back to a text placeholder for
  images, and a few chords have alternatives (see
  [`keybindings.md`](keybindings.md)).
- **Git (and Python 3.10+ for Unix PTY tests).** Set `core.autocrlf` to `false`
  so checkouts keep LF line endings.

## 2. Build

```bash
git clone https://github.com/mihender50/editxr.git
cd editxr
cargo build --release -p editxr
./target/release/editxr --version
```

`./target/release/editxr` is the only binary. Put it on your `PATH` if you like.
`cargo build --workspace` builds all 11 crates, and `cargo test --workspace` runs
the tests.

## 3. A first session

Make a scratch file:

```bash
mkdir -p /tmp/xr-demo && cd /tmp/xr-demo
printf '# Notes\n\nSome *text* here.\n\n## Checklist\n\n- [ ] one\n- [x] two\n\n| Name | Role |\n|---|---|\n| Ann | dev |\n' > notes.md
editxr open notes.md
```

You see the rich view: no `#`, no `*`, task boxes, and a drawn table. The bottom
row is the status line: file name, revision (`r0`), Git state if the file is in a
repository, and the caret position.

1. **See the source.** Press Ctrl+R. The raw Markdown appears, byte for byte.
   Ctrl+R again returns to the rich view. Ctrl+T toggles line numbers.
2. **Edit.** Press Down twice, End, and type ` here`. The status line shows `[+]`
   (unsaved) and the revision climbing. Ctrl+Z undoes, Ctrl+Y redoes.
3. **Tables.** Move into the `Ann` row, press Tab to jump to the next cell. In the
   last cell, Enter appends a row.
4. **Save.** Press Ctrl+S. The status line reports `Saved successfully`. Saves are
   atomic.
5. **The command palette.** Press Ctrl+P and type a few letters (try `find` or
   `export`). Up and Down move, Enter runs, Esc closes. Every command is listed,
   disabled ones with the reason.
6. **Find.** Ctrl+F opens `Search:`. Enter, Down, or Ctrl+N goes to the next
   match; Up or Ctrl+P goes to the previous match; Esc closes.
7. **Quit.** Press Ctrl+Q. With unsaved work you get Save and exit, Discard, or
   Cancel. Nothing exits silently.

`editxr` with no argument starts an untitled document (requires a terminal).
Save As (Ctrl+Shift+S) asks for a path. `editxr open FILE --line 20` starts on
line 20 and `editxr open FILE --readonly` refuses every edit. Both flags are
listed by `editxr --help`.

## 4. Git, tabs and export

Put the folder under Git (`git init && git add . && git commit -m init`) and open
the file again. The status line shows `git:main` and the file state.

- Edit a line, then press Ctrl+D. A read-only diff against `HEAD` opens. Use j and
  k to scroll, n and p for hunks, Space and b to page, Esc to close. Alt+N and
  Alt+P jump between changed hunks in the editor.
- Palette: `Git: Blame Current Line` shows the commit, author and summary.
- Palette: `File: Open Document`, type a path, Enter. The file opens in a second
  tab. Ctrl+PageDown and Ctrl+PageUp switch. `File: Switch Tab` opens a picker.
  `File: Close Tabs to Right` closes every tab right of the active one, but only
  if they are all saved.
- Palette: `Export current document to PDF` asks for a destination and writes a
  new file. It never overwrites.

## 5. Agents

editxr starts a local socket on Unix. Agents read through it, and propose or write
under rules you control.

```bash
editxr open notes.md                              # agents may read and propose
editxr open notes.md --trust --allow-agent-writes # agents may also write
```

- Every agent write names the revision it was based on. If you edited since, it
  is refused with `REVISION_CONFLICT`.
- `Proposals: Review Pending` lists proposals with a diff. Press a to accept, r to
  reject, Esc to leave.
- `Agent: Stop agent writes` or Ctrl+Shift+Esc revokes every agent write.
  `Help: Audit Trail` shows what was approved or denied.
- **Permission scopes.** An agent is limited to the open document and its
  workspace, and to its role. Anything outside is refused with `CAPABILITY_DENIED`.
- **Resume.** After a stop, run `IPC: Resume stopped writes` from the palette.
  It issues new credentials. It works only if you started editxr with
  `--trust --allow-agent-writes`.
- **A2A.** A supervising agent can delegate a task over the same local socket with
  `a2a.delegate_task`. See [`protocol/README.md`](protocol/README.md).
- `editxr integrations claude mcp [--workspace DIR] notes.md` and
  `editxr integrations copilot mcp [--policy FILE] [--workspace DIR] notes.md` serve the
  document read-only using standard MCP stdio framing (newline-delimited UTF-8
  JSON-RPC 2.0, while the local Unix socket uses 4-byte big-endian length-prefixed
  frames). Register a document with Claude Code using:

  ```bash
  claude mcp add editxr -- editxr integrations claude mcp --workspace "$PWD" "$PWD/notes.md"
  ```

  See `editxr --help` for Codex and Copilot, and [`protocol/README.md`](protocol/README.md)
  for the wire protocol.

## 6. Browser editing (`--web`)

On Unix, you can open the same document in a local browser tab alongside the
terminal using the embedded CodeMirror 6 source editor (no CDN, no outbound
network connections, loopback `127.0.0.1` only):

```bash
editxr open notes.md --web          # browser opens read-only by default
editxr open notes.md --web --trust  # browser edits join the single-writer history
```

- At startup editxr prints a one-time loopback URL (`http://127.0.0.1:<port>/#t=<token>`;
  add `--web-port N` to pin a port). Open that URL in your browser.
- While connected, the status line shows `web: on, 1 clients (since HH:MM:SS)`.
  Edits in either window stay synchronized through the single-writer engine and
  share undo/redo history.
- Use the command palette (`Ctrl+P`) for `Web: Show browser link`, `Web: Copy
  browser link`, and `Web: End browser session`. Browser edits are human-originated
  and are not stopped by `Agent: Stop agent writes`. See
  [`trust-tiers.md`](trust-tiers.md#browser-editing---web).

## 7. Theme, images and recovery

- **Theme.** Put `theme = "light"` (or `"high_contrast"`, default `"dark"`) in
  `~/.config/editxr/config.toml` on Linux, or
  `~/Library/Application Support/editxr/config.toml` on macOS. Restart editxr. The
  status line, prompts and overlays change palette. `NO_COLOR=1` removes colour.
  The README lists every config key.
- `Insert Image Reference` (Ctrl+Shift+I, or Ctrl+G) adds an image line.
- `Generate image` asks for a prompt, then shows a consent preview with the
  service, the model and exactly what is sent. The default is Deny. To use a real
  provider, put `provider = "gemini"` under `[image_generation]` in your user
  config and run `editxr image-key set`. To try the flow offline, start editxr with
  `EDITXR_IMAGE_FIXTURE=/path/to/small.png`: the consent preview then names the
  offline fixture and no key or network is used. Allow runs the request once and
  writes one image file beside the document. One Undo removes the inserted
  reference.
- **Crash recovery.** Type something, then kill the process (`kill -9`). Open the
  file again: editxr offers `R` Recover, `D` Discard or `V` View Diff.
- **External changes.** Change the file from another program while editxr has it
  open. A clean buffer reloads. With unsaved edits you get a conflict prompt.

## 8. For contributors: the 11 crates and the quality gates

### The 11 Crates

```
editxr-document   canonical rope, transactions, anchors, undo and redo
editxr-projection viewport projection and Unicode grapheme measurement
editxr-core       single-writer state machine: reducer, effects, palette, config
editxr-terminal   terminal driver, input decoding, frame painter
editxr-ipc        JSON-RPC 2.0, MCP server and vendor adapters
editxr-fs         file open and save, watcher, crash recovery
editxr-diagram    isolated diagram preview renderer
editxr-imagegen   image generation: credentials, provider, writer, worker
editxr-web        opt-in loopback browser editing listener, session, and collab adapter
editxr-testkit    shared test fixtures and invariant checkers
editxr            the editxr binary (crates/editxr-app)
```

Dependencies flow strictly downward from `editxr` (`crates/editxr-app`) through `editxr-core` to
`editxr-document` and the leaf crates.

### Quality gates

Run the workspace checks locally before opening a pull request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
cargo deny check
```

## 9. Troubleshooting

- **`cargo: command not found`.** Add Cargo to your path:
  `export PATH="$HOME/.cargo/bin:$PATH"`.
- **Keys do nothing or print escape sequences.** Your terminal may not support
  kitty keyboard enhancement. Set `EDITXR_KITTY_KEYBOARD=0` to force it off, or use
  the command palette.
- **Line endings.** The repository uses LF. If Git flags every file,
  run `git config core.autocrlf false` and re-checkout.

## 10. Next steps

- Every key: [`keybindings.md`](keybindings.md).
- Screenshots from the release binary: [`SCREENSHOTS.md`](SCREENSHOTS.md).
- Crash recovery, trust tiers, and diagram preview: [`recovery.md`](recovery.md), [`trust-tiers.md`](trust-tiers.md), [`diagram-preview.md`](diagram-preview.md).
- Agent wire protocol: [`protocol/README.md`](protocol/README.md).
- Contribution guidelines: [`../CONTRIBUTING.md`](../CONTRIBUTING.md).
