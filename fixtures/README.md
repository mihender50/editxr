# fixtures/

This directory is reserved for standalone Markdown corpus files added in future
releases. No fixture files are checked into `fixtures/` today.

Checked-in test fixtures and goldens currently live under `tests/`:

- `tests/fixtures/rich_render_probe.md` — rich Markdown projection probe
- `tests/fixtures/visual/rich-render.md` — rendered headings, lists, tables, and code fences
- `tests/fixtures/visual/image-placeholder.md` — inline image placeholder rendering
- `tests/fixtures/visual/narrow-glyphs.md` — Unicode and narrow-terminal grapheme layout
- `tests/fixtures/visual/resize.md` — viewport resize and reflow
- `tests/goldens/` — expected text goldens for projection and formatting tests

Large-document, malformed-Markdown, and byte-identical round-trip stress inputs
are generated in-memory by the workspace test suites under `crates/`.
