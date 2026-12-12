# Screenshots

Every terminal frame and animated GIF on this page comes from the shipping
`editxr` release binary running in **Kitty on Linux**, captured window-only via
`kitten @ screenshot` by [`assets/readme/capture_kitty.py`](assets/readme/capture_kitty.py).
Nothing is mocked or drawn by hand. Full-command and key references live in
[`keybindings.md`](keybindings.md).

## 1. Core editing and rendered Markdown projection

![An editing session](assets/readme/editing-session.gif)

*Editing session (GIF, Kitty on Linux).* `editxr open notes.md`, moving to the
checklist, typing ` (release)`, saving atomically with `Ctrl+S` (`Saved successfully`),
undoing with `Ctrl+Z` (`[+]` returns), and pressing `Ctrl+Q`, which raises the
unsaved-changes prompt instead of exiting silently.

![Rendered view, raw source toggle, caret reveal and the command palette](assets/readme/views-and-palette.gif)

*Views and palette (GIF, Kitty on Linux).* Opening `notes.md` in rendered
projection, toggling `Ctrl+R` to raw Markdown and back, moving onto `## Checklist`
so the active caret line reveals its `##` syntax, and filtering the command
palette (`Ctrl+P`) to `doc`.

| | |
|---|---|
| ![Rendered projection](assets/readme/rendered-view.png) | ![Raw source after Ctrl+R](assets/readme/raw-source.png) |
| *Rendered projection (`F-001`, `F-003`, `F-009`, `F-011`): heading hashes, emphasis delimiters, link URLs and list dashes are hidden; bold and italic render with true font styles; pipe tables are aligned and bordered; Mermaid and Rust code fences render inline.* | *Raw source (`F-057`): one `Ctrl+R` shows the exact Markdown bytes on disk, table pipes and fence delimiters included.* |
| ![Caret line reveals its syntax](assets/readme/caret-reveals-syntax.png) | ![Command palette filtered to doc](assets/readme/command-palette.png) |
| *Caret syntax reveal (`F-005`): moving onto `## Checklist` reveals `##` on the active line while surrounding blocks remain projected.* | *Filtered command palette (`F-029`): `Ctrl+P` followed by `doc` lists `File: Save Document`, `File: Open Document`, `Help: Integration Doctor`, PDF/DOCX export, and `LSP: Document Outline`.* |
| ![Typing on a list item](assets/readme/editing.png) | ![Unsaved-changes prompt](assets/readme/dirty-quit-prompt.png) |
| *Interactive editing (`F-002`, `F-028`, `F-037`): typing ` (release)` marks the buffer dirty (`[+]`) and advances the single-writer revision (`r10`).* | *Dirty-exit guard (`F-034`): `Ctrl+Q` on unsaved work offers `[S]` Save and exit, `[D]` Discard, or `[C]` Cancel.* |

![Headings H1 to H6 told apart by size, colour and underline](assets/readme/headings.png)

*Heading hierarchy (`F-003`).* Levels H1 through H6 above body text in Kitty on Linux.

![Rendered view of block quotes, rules, task boxes, spaced bullets, setext headings, escapes, entities, reference links, bare URLs, inline images and table cell markup](assets/readme/projection-showcase.png)

*Projection showcase (`F-003`, `F-009`, `F-037`, `F-038`).* Blockquote with
bold, nested bold-italic and link styling, thematic break, interactive task
boxes (`☐` / `☑`), spaced bullets, `1)` ordered items, setext heading, `\*`
escapes and `&copy;` (`©`) entities, reference and bare links, indented code,
literal HTML block, and inline table markup.

| | |
|---|---|
| ![Typed-input trigger converts `# ` followed by `Title` into a rendered heading row](assets/readme/typed-trigger.png) | ![Line-number gutter, YAML front matter and active selection](assets/readme/line-gutter-selection.png) |
| *Typed-input trigger (`F-004`): typing `# ` then `Title` in an empty buffer projects the heading immediately (`typed-trigger.md [+] \| r7`, `Ln 1, Col 8`).* | *Line-number gutter, front matter and selection (`F-056`, `F-040`, `F-006`): `Ctrl+T` displays line numbers alongside preserved YAML front matter (`---`) and a `Shift+Right` selection highlight.* |
| ![Context menu on a task list item](assets/readme/context-menu.png) | ![Find prompt with active query](assets/readme/find-prompt.png) |
| *Context menu (`F-010`, `F-038`): `Shift+F10` (or right-click) on a checklist row opens contextual block actions (`Mark Complete`, `Convert to Bullet List`, `Delete Task Item`).* | *Find prompt (`F-036`): `Ctrl+F` opens `Search:` with `Enter`/`Ctrl+N` next-match and `Ctrl+P` previous-match navigation.* |

## 2. Full 53-command palette, modal & Emacs subsets, tabs, LSP and export

![Unfiltered command palette showing all 53 built-in commands](assets/readme/palette-all.png)

*Complete command palette (`F-027`, `F-029`).* `Ctrl+P` in a tall (`100x64`)
Kitty window displaying all 53 built-in palette entries (50 standard commands
plus the 3 `--web` browser-session commands) in one frame, including
`Agent: Stop agent writes`, `IPC: Resume stopped writes`, `Proposals: Review Pending`,
`Web: Show browser link`, `Generate image`, `Export current document to PDF/DOCX`,
`LSP: Document Outline`, and the modal/Emacs toggles.

| | |
|---|---|
| ![Modal editing subset in Visual selection mode](assets/readme/modal-editing.png) | ![Emacs-style subset running incremental literal search](assets/readme/emacs-editing.png) |
| *Modal editing subset (`F-032`): opt-in raw-source Normal/Insert/Visual keymap (`Edit: Toggle modal editing subset`) with active Visual word selection.* | *Emacs-style subset (`F-032`): opt-in raw-source mark/kill/yank and `Alt+S` literal search (`Emacs literal search: Checklist`).* |
| ![Multi-tab switcher with dirty and untitled tabs](assets/readme/tab-switcher.png) | ![File: Open Document path prompt](assets/readme/open-document-prompt.png) |
| *Tabs and switcher (`Tabs`, `F-033`): open documents, dirty markers, and untitled buffers navigated through `File: Switch Tab`.* | *Open Document prompt (`F-001`): `File: Open Document` prompts for a path to open in a new tab.* |
| ![Read-only stdio LSP Document Outline symbol picker](assets/readme/lsp-outline.png) | ![Offline PDF export destination prompt](assets/readme/export-pdf-prompt.png) |
| *Language Server (`LSP`): `LSP: Document Outline` displaying read-only `textDocument/documentSymbol` results from a configured stdio server.* | *Offline PDF/DOCX export (`Export`, `F-035`): `Export current document to PDF` prompts for a new output path and writes deterministic PDF 1.4 offline.* |

## 3. Built-in Mermaid flowchart preview

![Mermaid block drawn by the built-in text preview](assets/readme/mermaid-preview.png)

*Mermaid flowchart preview (`F-012`).* The fenced `mermaid` source stays
editable while the built-in layout engine renders boxes, decision diamonds,
labelled edges, the `Save worker` subgraph, and the dashed retry loop below it.

## 4. Read-only Git status, HEAD diff and line blame

| | |
|---|---|
| ![Ctrl+D read-only diff against HEAD with git:main status bar](assets/readme/git-diff-view.png) | ![Git: Blame Current Line overlay](assets/readme/git-blame.png) |
| *Git `HEAD` diff (`F-016`): `git:main` in the status bar and `Ctrl+D` read-only diff overlay against `HEAD`.* | *Git line blame (`F-016`): `Git: Blame Current Line` showing commit revision, author, timestamp, and summary.* |

## 5. Crash recovery, external-change conflict, workspace trust and link policy

| | |
|---|---|
| ![Crash recovery prompt offering Recover, Discard or View Diff](assets/readme/crash-recovery-modal.png) | ![External-change conflict modal on a dirty buffer](assets/readme/conflict-modal.png) |
| *Crash recovery (`F-015`): reopening a file after an unclean exit with a private `.exr` checkpoint offers `R` Recover, `D` Discard, or `V` View Diff.* | *External-change conflict (`F-013`, `F-014`): external disk modification while local edits are unsaved raises `R` Reload, `K` Keep local, `D` Diff, `O` Overwrite disk, or `C` Save a copy.* |
| ![Workspace trust prompt on startup when .editxr/config.toml is present](assets/readme/trust-prompt.png) | ![First-open link policy confirmation with full URL](assets/readme/link-policy-prompt.png) |
| *Workspace trust (`F-045`): `.editxr/config.toml` starts `Restricted` until explicitly trusted for the session.* | *Link confirmation (`F-039`): `Open Link` displays the complete URL before invoking any opener.* |

## 6. Agents: proposal review, audit trail and Integration Doctor

| | |
|---|---|
| ![Proposals: Review Pending diff modal](assets/readme/proposal-review-modal.png) | ![Help: Audit Trail overlay](assets/readme/audit-trail.png) |
| *Agent proposal review (`F-026`, `F-017`..`F-025`): a `Proposer` submits a revision-checked transaction over the local Unix socket; `Proposals: Review Pending` previews the diff (`a` accept into one undoable revision, `r` reject).* | *Audit trail (`F-047`): `Help: Audit Trail` records proposal submissions, approvals, and session events without exposing tokens or secrets.* |

![Help: Integration Doctor diagnostic report](assets/readme/integration-doctor.png)

*Integration Doctor (`F-030`, `F-050`).* Pressing `F1` checks single-writer
filesystem readiness, Git worktree state, OSC 52 clipboard support, local MCP
socket status, and CLI adapters with automatic secret redaction.

## 7. Loopback browser editing (`--web`)

![Loopback browser editing session with active client and one-time link modal](assets/readme/browser-editing-web.png)

*Browser editing (`F-060`).* `editxr open collab.md --web --trust` binds
`127.0.0.1` only, serves the embedded offline CodeMirror 6 client, reports
`web: on, 1 clients` in the status bar while connected, and shows the unlogged
one-time bootstrap URL on `Web: Show browser link`.

## 8. Kitty inline graphics, image references and AI image-generation consent

| | |
|---|---|
| ![Inline PNG rendered directly in Kitty via the Kitty graphics protocol](assets/readme/inline-image-kitty.png) | ![AI image generation consent preview defaulting to Deny](assets/readme/image-consent-preview.png) |
| *Kitty inline graphics (`F-055`): Kitty decodes and renders referenced PNG assets inline inside the document viewport.* | *AI image-generation consent (`F-059`): `Generate image` previews the provider, prompt, and output directory with `[ Deny ]` focused by default.* |
| ![Fallback text placeholder when an image asset is unavailable or terminal graphics are off](assets/readme/image-placeholder.png) | ![Ctrl+G image reference insertion](assets/readme/image-insert.png) |
| *Image placeholder (`F-055`): unavailable assets or terminals without Kitty graphics render a sized text placeholder box (`![Diagram placeholder](missing-diagram.png){width=38c height=5c}`).* | *Image reference insertion (`F-055`): `Ctrl+G` inserts a Markdown image block and reports `IMG 40x4`.* |

![Insert Image Reference in the command palette](assets/readme/image-reference-palette.png)

*Insert Image Reference shortcut (`Ctrl+Shift+I`) in the command palette.*

## 9. Light, high-contrast and `NO_COLOR` accessible themes

| | |
|---|---|
| ![Light theme on a matching warm-light Kitty background](assets/readme/theme-light.png) | ![High-contrast theme on a pure black/white Kitty canvas](assets/readme/theme-high-contrast.png) |
| *Light theme (`F-058`): `theme = "light"` paired with a matching light terminal background.* | *High-contrast theme (`F-058`): `theme = "high_contrast"` maximising foreground/chrome contrast.* |

![NO_COLOR=1 accessible monochrome rendering](assets/readme/theme-no-color.png)

*Strict `NO_COLOR=1` mode (`F-049`, `F-058`).* Every ANSI colour sequence is
omitted while bold, underline, reverse video, and modal borders remain intact.

## 10. Regenerating the screenshots

All frames above were captured from Kitty `0.49.2` on Linux (`kitten @ screenshot`,
window-only, one Kitty instance per background palette; headless runs work under
`Xvfb` with Mesa `llvmpipe` verified via `glxinfo -B`):

```bash
cargo build --release -p editxr
python3 docs/assets/readme/capture_kitty.py --binary ./target/release/editxr
python3 docs/assets/readme/capture_kitty.py --verify-only
```

For environments without Kitty, [`assets/readme/capture.py`](assets/readme/capture.py)
provides a headless `pyte` + `Pillow` fallback for the core text scenes
(`pip install pillow pyte && python3 docs/assets/readme/capture.py`).
