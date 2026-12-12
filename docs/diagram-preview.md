# Diagram preview

<!-- issue: #404 -->
<!-- status: active -->
<!-- owner: diagram-editor -->

## Purpose

Document what the diagram preview feature does in the current binary, its
limits, and the flags that control it. No claims about mermaid rendering beyond
what is implemented.

## What it does

The diagram preview renders mermaid fenced code blocks (` ```mermaid `) in the
editor as a drawing in rows reserved below the fence source. It is implemented in three parts:

- **Diagram controller** (`crates/editxr-app/src/diagram_controller.rs`): holds
  rendered previews, tracks fences, and applies async completions.
- **Diagram scheduler** (`crates/editxr-app/src/diagram_scheduler.rs`): a
  single-flight, non-blocking scheduler that runs the pure
  `editxr-diagram` renderer on a dedicated worker thread.
- **Editor wiring** (`crates/editxr-app/src/editor/diagram_preview.rs`):
  polls for the first mermaid fence in the buffer, submits it to the
  scheduler, and paints completed previews.

The preview is gated by `EDITXR_DISABLE_DIAGRAM_PREVIEW=1` — when set, the
editor disables the feature entirely (driver disabled, no jobs submitted).

## Rendering pipeline

1. Editor scans the buffer for the first mermaid fence (`scan_first_mermaid_fence`).
2. If a fence is found, it is submitted to the `DiagramRenderScheduler` via
   `try_submit` with the fence's source text and language (`mermaid`).
3. The scheduler runs the render on a dedicated worker thread using
   `editxr_diagram::preview::DiagramManager`.
4. On completion, the worker sends a `DiagramRenderCompletion` back to the
   scheduler's queue.
5. Editor polls `drain_completions` in its loop and applies the result via
   `DiagramController::apply_async_render_completion`.
6. If the result is `PreviewState::Rendered`, the preview is painted in the
   allocated screen rectangle; if `PreviewState::Error`, the fence remains
   editable and the raw source is shown on focus.

## Limits and guarantees

- **Single flight**: at most one render in flight; `try_submit` returns `None`
  when a job is already in flight (tested in
  `crates/editxr-app/tests/diagram_scheduler.rs`:
  `diagram_scheduler_submit_is_nonblocking_single_flight`).
- **Bounded wait**: caller-side timeout via `DiagramConfig::default().timeout`
  (`DiagramConfig::default()` from `editxr-diagram`); timeout surfaced as
  `DiagramError::Timeout`.
- **Worker isolation**: renders run on one fixed-lifetime thread; at most one
  job in flight; channel capacity 1.
- **Failure modes**: unsupported language → `DiagramError::Unavailable`; timeout
  → `DiagramError::Timeout`; worker disconnect → `DiagramError::Unavailable`.
  On failure the fence stays editable; raw source shown on focus
  (`diagram_render_failure_leaves_fence_editable_without_install` test).
- **Fence tracking**: only the first mermaid fence is tracked; block_id and
  revision used to detect changes; stale completions discarded on fence change.

## Built-in flowchart renderer (issue #491)

When no external renderer produces an image, `graph` / `flowchart` sources are drawn
by a pure Rust layered renderer (`crates/editxr-diagram/src/flowchart.rs`, no new
dependencies, width from `editxr_core::terminal_harness::grapheme_width`):

- Supported: `graph`/`flowchart` with `TD|TB|BT|LR|RL`; node ids with `[box]`,
  `(round)`, `([stadium])`, `{diamond}`, `((circle))` or a bare id; edges `-->`,
  `---`, `-.->`, `-.-`, `==>`, `===` with `|label|` or `-- label -->`; chains,
  `a & b --> c`, nested `subgraph id[Title] ... end`, `%%` comments. `style`,
  `classDef`, `class`, `linkStyle`, `click` and `direction` lines are ignored.
- Layout: cycle edges are reversed (drawn dashed, arrowhead at the target), layers by
  longest path, barycenter ordering, orthogonal routed edges with arrowheads and labels
  on the line, subgraph members kept together inside an outer box with a title. A
  subgraph that would overlap other nodes is left unboxed with a note under the drawing.
- Limits: 200 nodes, 400 edges, 50 subgraphs, 2000 lines, 120 x 60 cell canvas, 32
  columns per node label (longer labels end in an ellipsis). Beyond a limit, unsupported
  syntax (for example `<-->`, `[(db)]`, `--o`), or a drawing wider than the view
  (`FLOWCHART_VIEW_COLUMNS` for the worker, the live view width when painting), the
  preview is the compact chain followed by an `ℹ compact chain: <reason>` hint line.
- Other mermaid kinds (`sequenceDiagram`, `classDiagram`, `gantt`, ...) stay
  source-with-hint.
- Colour: each canvas cell carries a role (node border/text, edge, edge label, subgraph
  border/title, arrowhead) painted from `Theme::diagram_*` (Charmtone); `NO_COLOR` paints
  the same characters uncoloured. `Canvas::to_plain_text` is the golden-test form
  (`crates/editxr-diagram/src/flowchart/golden/*.txt`, regenerate with `UPDATE_GOLDEN=1`).

### Decision: reserve rows for the drawing (issue #493)

Status: accepted. Context: #491 painted the drawing over the fence's own source rows, so a
3-line fence could not show a diagram that needs 8-30 rows (it fell back to the compact chain
and the README demo had to be padded with comment lines).

Decision: while the caret is outside the fence and the drawing fits the limits (120 x 60
canvas, 200 nodes, view width), the editor reserves as many virtual screen rows after the
CLOSING fence line as the drawing is tall, the way an image block reserves its height
(`MarkdownProjection::set_reserved_rows`, counted by `screen_rows`, `line_at_screen_row` and
`screen_rows_between`). The drawing is painted into those rows; the fence source stays visible
and editable and the document text is never changed.

- Hiding: the preview is HIDDEN (not collapsed to the compact chain) only while the caret is
  on the opener line or in the fence BODY. The controller drops its state on focus
  (F-012-EVT-02), the reservation goes to zero and the plain source is all there is. A caret on
  the CLOSING fence line keeps the drawing, which is right below it.
- The virtual rows are not document lines and own no caret position: Up/Down move by source
  line and skip them. A mouse press or drag end on a virtual row resolves to the END of the
  closing fence line, so pressing or dragging over the drawing never hides it mid-gesture.
  Scroll offsets and selection anchors count source lines; screen-row arithmetic (caret row,
  follow-caret, hit-testing, line numbers) counts the reserved rows.
- Stability: the reservation is sticky. Each keystroke retires the controller's installed view,
  but the last drawing and its height stay until a new render result replaces them (or the fence
  is gone), so the text below never jumps while a re-render is pending. The reservation is
  attached to the fence's current closing line by every poll and is only handed to the
  projection for the revision it was computed for, so a line inserted above the fence never
  leaves rows attached to a different source line.
- A drawing over the limits, wider than the view, or unsupported syntax reserves nothing and
  keeps the #491 behaviour: the compact chain plus a hint inside the fence rows.
- A drawing taller than the text area minus two rows reserves nothing either: scrolling
  counts source lines, so such a drawing could not be viewed. It shows the compact chain with
  the hint `drawing taller than the view`.
- The preview is painted before overlays, so menus, the palette and modals stay on top.
- Soft/word wrap is not involved. Raw view (Ctrl+R) has no reservation.
- Resizes and focus changes re-resolve the controller so the preview returns afterwards.

Rejected alternative: padding the fence source (changes the document).

## Flags and environment

| Flag / Env var | Purpose | Source |
|----------------|---------|--------|
| `EDITXR_DISABLE_DIAGRAM_PREVIEW=1` | Disable preview entirely (driver disabled, no jobs submitted) | `crates/editxr-app/src/editor/diagram_preview.rs::wiring_enabled()` |
| `EDITXR_MERMAID_RENDERER` | Opt in to an external renderer: ONE absolute path to an existing executable file (no spaces, no shell). Relative, empty, missing, non-file, non-executable, NUL or whitespace-containing values are ignored (built-in renderer stays) with a one-line startup notice. Runs only in the network-isolated sandbox (`sandbox.rs`); no sandbox gives a hint and no execution. | `crates/editxr-app/src/diagram_scheduler.rs::settings_from` |
| `EDITXR_MERMAID_RENDERER_ARGS` | Extra renderer arguments, whitespace-split with no quoting (an argument cannot contain a space); `-i <in> -o <png>` is appended. Ignored without a valid renderer. | same |
| `EDITXR_MERMAID_TIMEOUT_MS` | Background render timeout in ms, clamped to 100..=30000 (default 500). The synchronous path (`render_diagram_bounded`, `default_render_timeout()`) is always capped at min(timeout, 500 ms). Unparsable values keep the default with a notice. Settings are read once per process. A real `mmdc` usually exceeds the 500 ms sync bound, so `render_diagram_bounded` (used only by `effect_executor::apply`; the editor uses the async scheduler) reports a timeout for it while the worker still finishes that job. | same |
| `EDITXR_DISABLE_DIAGRAM_PREVIEW=1` in tests | Negative control verifying preview suppression | `crates/editxr-app/src/editor/diagram_preview.rs` |

## Supported languages

Only `mermaid` is supported (language parsed via
`editxr_diagram::preview::DiagramLanguage::parse`). Other languages return
`DiagramError::Unavailable` (tested with `"not-a-diagram-lang"`).

## PTY witness

The feature was accepted with the A-F12-PTY witness (issue #404): the editor
loop polls the scheduler and paints completions without blocking the input
loop. Since #493 the fixture is a 3-line fence (`graph TD` / `Start --> Finish`) and the
witness requires `│ Finish │`, drawn in the reserved rows below the fence. Negative control verified by `EDITXR_DISABLE_DIAGRAM_PREVIEW=1`.

## Out of scope

- Mermaid rendering details (delegated to `editxr-diagram` crate).
- Other diagram languages (plantuml, graphviz, etc.) — unsupported on main.
- Interactive preview editing or live refresh beyond the single-flight poll.
- Multi-fence simultaneous previews (only first fence tracked).
