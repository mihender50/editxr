# Keybindings reference

<!-- issue: #480 -->
<!-- status: active -->
<!-- owner: editor -->

## Purpose

Reference for editxr's keybindings: which chord does what, where the keymap is
defined, how a configured chord is resolved, and where custom keybindings live.

How this page is kept true. The three tables between `GENERATED` markers are
produced from the keymap in code and checked by
`crates/editxr-core/tests/keybindings_doc_tests.rs`; the test fails when they
differ. After a keymap change, run
`EDITXR_BLESS_DOCS=1 cargo test -p editxr-core --test keybindings_doc_tests`
and commit the rewritten tables. The tables between `HAND-CHECKED` markers
describe `match` arms that have no table behind them; the same test fails when
a listed key no longer appears as a string literal in the named source file.
That check proves the key still exists, not what it does; read the source file
when in doubt.

## Default config chords

Source: `AppConfig::default()` in `crates/editxr-core/src/config.rs`. These are
the chords the configuration layer knows by default.

<!-- BEGIN GENERATED: defaults -->
| Chord | Action ID |
|-------|-----------|
| `ctrl+o` | `file.open` |
| `ctrl+p` | `palette.open` |
| `ctrl+q` | `file.quit` |
| `ctrl+s` | `file.save` |
| `f1` | `help.doctor` |
<!-- END GENERATED: defaults -->

`ctrl+o` is bound to `file.open` in the config, but no key handler in `crates/`
acts on the chord `ctrl+o` or on the action `file.open` from a chord. Open a
document from the command palette (`ctrl+p`, then `File: Open Document`).
`palette.open` and `ctrl+p` are handled by the editor, see the next section.

## Shortcuts the command palette advertises

Source: the standard catalogue built in `CommandPalette::build_commands`
(`crates/editxr-core/src/command_palette.rs`), rows that carry a keybinding.
The palette shows the same chord next to the title.

<!-- BEGIN GENERATED: palette -->
| Chord | Command ID | Title | Category |
|-------|------------|-------|----------|
| `ctrl+s` | `file.save` | File: Save Document | File |
| `ctrl+shift+s` | `file.save_as` | File: Save As | File |
| `ctrl+q` | `file.quit` | Quit | File |
| `ctrl+shift+i` | `image.insert_reference` | Insert Image Reference | Edit |
| `ctrl+i` | `intent.dispatch` | Intent: Transform Selection with TypeSafe Jev | Edit |
| `ctrl+f` | `find.open` | Find | Edit |
| `ctrl+z` | `history.undo` | Undo | Edit |
| `ctrl+y` | `history.redo` | Redo | Edit |
| `f1` | `help.doctor` | Help: Integration Doctor | Help |
| `ctrl+enter` | `link.open` | Open Link | Edit |
| `ctrl+space` | `edit.emacs_set_mark` | Edit: Emacs subset Set mark | Edit |
| `ctrl+k` | `edit.emacs_kill_line` | Edit: Emacs subset Kill line | Edit |
| `ctrl+w` | `edit.emacs_kill_region` | Edit: Emacs subset Kill region | Edit |
| `alt+y` | `edit.emacs_yank` | Edit: Emacs subset Yank | Edit |
| `alt+shift+y` | `edit.emacs_yank_pop` | Edit: Emacs subset Yank-pop | Edit |
| `alt+s` | `edit.emacs_isearch_forward` | Edit: Emacs subset Literal search forward | Edit |
| `alt+r` | `edit.emacs_isearch_backward` | Edit: Emacs subset Literal search backward | Edit |
<!-- END GENERATED: palette -->

`ctrl+shift+i` (`image.insert_reference`) ships. The editor handles it in the
arm `"ctrl+shift+i" | "ctrl+g"` of `handle_editor_key`
(`crates/editxr-app/src/editor.rs`), and the palette lists it. `ctrl+g` is the
same action for terminals that cannot deliver `ctrl+shift+i`. The Emacs-style
rows (`ctrl+space`, `ctrl+k`, `ctrl+w`, `alt+y`, `alt+shift+y`, `alt+s`,
`alt+r`) are disabled until the Emacs-style subset is switched on, see below.

While the external-change conflict modal is open the palette shows only these
rows:

<!-- BEGIN GENERATED: conflict -->
| Chord | Command ID | Title | Category |
|-------|------------|-------|----------|
| `O` | `conflict.overwrite` | Conflict: Overwrite Disk File | Conflict |
| `R` | `conflict.reload` | Conflict: Reload from Disk | Conflict |
| `S` | `conflict.save_copy` | Conflict: Save As Copy | Conflict |
<!-- END GENERATED: conflict -->

## Other editor keys

These keys are handled in the editor but have no palette row.

<!-- BEGIN HAND-CHECKED: editor -->
| Key | Effect | Source |
|-----|--------|--------|
| `ctrl+r` | Toggle rendered view and raw source (leaving raw source turns the modal subset off) | `crates/editxr-app/src/editor.rs` |
| `ctrl+t` | Toggle line numbers | `crates/editxr-app/src/editor.rs` |
| `ctrl+k` / `alt+h` | Request LSP hover (`ctrl+k` is Kill line while the Emacs-style subset is on) | `crates/editxr-app/src/editor.rs` |
| `esc` | Dismiss hover, secondary cursors, context menu and notification; it does not quit | `crates/editxr-app/src/editor.rs` |
| `ctrl+alt+down` / `ctrl+alt+up` | Add a cursor below / above | `crates/editxr-app/src/editor.rs` |
| `ctrl+alt+u` | Remove the last secondary cursor | `crates/editxr-app/src/editor.rs` |
| `ctrl+g` | Insert an image reference (same as `ctrl+shift+i`) | `crates/editxr-app/src/editor.rs` |
| `up` / `down` / `left` / `right` | Move the caret | `crates/editxr-app/src/editor.rs` |
| `home` / `end` | Start / end of line | `crates/editxr-app/src/editor.rs` |
| `page-up` / `page-down` | Move one page | `crates/editxr-app/src/editor.rs` |
| `tab` | Next table cell, else indent a list item | `crates/editxr-app/src/editor.rs` |
| `enter` | Append a table row in a table, else insert a newline | `crates/editxr-app/src/editor.rs` |
| `backspace` | Delete backward | `crates/editxr-app/src/editor.rs` |
| `space` | Insert a space | `crates/editxr-app/src/editor.rs` |
| `delete` | Delete forward | `crates/editxr-app/src/editor/text_input.rs` |
| `ctrl+x` / `ctrl+c` / `ctrl+v` | Cut / copy / paste | `crates/editxr-app/src/editor/text_input.rs` |
| `shift+left` / `shift+right` / `shift+up` / `shift+down` | Extend the selection | `crates/editxr-app/src/editor/text_input.rs` |
| `ctrl+page-up` / `ctrl+page-down` | Previous / next tab | `crates/editxr-app/src/editor/tab_state.rs` |
| `ctrl+w` | Close the active tab (through the quit path, `TabClose::One`) | `crates/editxr-app/src/editor/tab_state.rs` |
<!-- END HAND-CHECKED: editor -->

## Tabs

Up to 8 documents. Palette commands: `File: Open Document`, `File: New Tab`,
`File: Switch Tab`, `File: Move Tab Left`, `File: Move Tab Right`,
`File: Move Tab First`, `File: Move Tab Last`, `File: Close Other Tabs`,
`File: Close Tabs to Right` (needs every tab to the right to be clean), `File: Reopen Closed Tab`,
`File: Clear Closed Tab History`. These keys work while
no prompt or overlay owns the keyboard.

<!-- BEGIN HAND-CHECKED: tabs -->
| Key | Effect | Source |
|-----|--------|--------|
| `ctrl+shift+page-up` / `ctrl+shift+page-down` | Move the active tab left / right | `crates/editxr-app/src/editor/tab_state.rs` |
| `alt+shift+left` / `alt+shift+right` | Move the active tab left / right (unless that chord is rebound) | `crates/editxr-app/src/editor/tab_state.rs` |
| `alt+1` / `alt+2` / `alt+3` / `alt+4` / `alt+5` / `alt+6` / `alt+7` / `alt+8` / `alt+9` | Jump to tab 1 to 9 | `crates/editxr-app/src/editor/tab_state.rs` |
| `alt+0` | Jump to the last tab | `crates/editxr-app/src/editor/tab_state.rs` |
| `ctrl+shift+t` | Reopen the most recently closed tab | `crates/editxr-app/src/editor.rs` |
<!-- END HAND-CHECKED: tabs -->

### Tab switcher (`File: Switch Tab`)

The picker owns the keyboard. A selection that no longer matches the open tabs
cancels with `Switch Tab cancelled: tabs changed`.

<!-- BEGIN HAND-CHECKED: switcher -->
| Key | Effect | Source |
|-----|--------|--------|
| `up` / `left` / `shift+tab` / `k` / `h` | Previous tab, wrapping | `crates/editxr-app/src/editor/tab_state.rs` |
| `down` / `right` / `tab` / `j` / `l` | Next tab, wrapping | `crates/editxr-app/src/editor/tab_state.rs` |
| `home` / `page-up` / `g` | First tab | `crates/editxr-app/src/editor/tab_state.rs` |
| `end` / `page-down` / `G` | Last tab | `crates/editxr-app/src/editor/tab_state.rs` |
| `*` / `#` | Next / previous tab with unsaved changes | `crates/editxr-app/src/editor/tab_state.rs` |
| `1` / `2` / `3` / `4` / `5` / `6` / `7` / `8` / `9` | Select that tab | `crates/editxr-app/src/editor/tab_state.rs` |
| `0` | Select the last tab | `crates/editxr-app/src/editor/tab_state.rs` |
| `enter` / `space` | Switch to the selected tab | `crates/editxr-app/src/editor/tab_state.rs` |
| `esc` / `ctrl+g` / `ctrl+c` / `q` | Cancel | `crates/editxr-app/src/editor/tab_state.rs` |
<!-- END HAND-CHECKED: switcher -->

`alt+` and a lowercase letter jumps to the first tab whose name starts with that
letter.

## Git view

Read-only, against `HEAD`. `Git: Next Changed Hunk`, `Git: Previous Changed Hunk` and
`Git: Blame Current Line` are palette commands. The two hunk keys are off while the
modal or Emacs-style subset is on.

<!-- BEGIN HAND-CHECKED: git -->
| Key | Effect | Source |
|-----|--------|--------|
| `ctrl+d` | Open the `HEAD` diff overlay (again to close) | `crates/editxr-app/src/editor/git_view.rs` |
| `alt+n` / `alt+p` | Next / previous changed hunk | `crates/editxr-app/src/editor/git_view.rs` |
| `j` / `k` | Scroll the diff or blame overlay | `crates/editxr-app/src/editor/git_view.rs` |
| `space` / `b` | Page down / up in the overlay | `crates/editxr-app/src/editor/git_view.rs` |
| `n` / `p` | Next / previous hunk inside the diff overlay | `crates/editxr-app/src/editor/git_view.rs` |
| `h` / `l` | Pan the diff left / right | `crates/editxr-app/src/editor/git_view.rs` |
| `g` / `G` | Top / bottom of the diff | `crates/editxr-app/src/editor/git_view.rs` |
| `0` / `$` | Pan to the left / right edge of the diff | `crates/editxr-app/src/editor/git_view.rs` |
| `esc` / `q` / `ctrl+g` / `ctrl+c` | Close the overlay | `crates/editxr-app/src/editor/git_view.rs` |
<!-- END HAND-CHECKED: git -->

## Language server

<!-- BEGIN HAND-CHECKED: lsp -->
| Key | Effect | Source |
|-----|--------|--------|
| `f8` / `shift+f8` | Jump to the next / previous diagnostic | `crates/editxr-app/src/editor.rs` |
| `up` / `down` / `k` / `j` | Move in the definition or outline picker | `crates/editxr-app/src/editor.rs` |
| `home` / `end` / `page-up` / `page-down` | First / last / page in the picker | `crates/editxr-app/src/editor.rs` |
| `enter` | Jump to the selected definition or symbol | `crates/editxr-app/src/editor.rs` |
| `esc` / `ctrl+g` / `ctrl+c` / `ctrl+[` | Close the picker | `crates/editxr-app/src/editor.rs` |
<!-- END HAND-CHECKED: lsp -->

Hover is `ctrl+k` or `alt+h` (see Other editor keys). The outline picker also
takes `b` and `space` to page.

## More editor keys

<!-- BEGIN HAND-CHECKED: more -->
| Key | Effect | Source |
|-----|--------|--------|
| `ctrl+shift+esc` | Stop all agent writes now (works over any prompt; kitty keyboards only). To allow agents again, run `IPC: Resume stopped writes` from the palette | `crates/editxr-app/src/editor.rs` |
| `alt+enter` | Toggle the task box on the current line | `crates/editxr-app/src/editor.rs` |
| `shift+tab` | Previous table cell, else dedent a list item | `crates/editxr-app/src/editor.rs` |
| `ctrl+backspace` / `ctrl+delete` | Delete the previous / next word | `crates/editxr-app/src/editor.rs` |
| `shift+f10` | Open the context menu at the caret (right-click does the same) | `crates/editxr-app/src/editor.rs` |
| `ctrl+shift+home` / `ctrl+shift+end` | Extend the selection to the start / end | `crates/editxr-app/src/editor/text_input.rs` |
<!-- END HAND-CHECKED: more -->

`ctrl+i` (Intent) and `ctrl+shift+i` need a terminal with kitty keyboard
enhancement: elsewhere the terminal sends Tab for `ctrl+i`. Use the palette, or
`ctrl+g` for the image reference.

## Prompts and overlays

Most overlays close on `esc`, `ctrl+g`, `ctrl+c` or `ctrl+[`. The keys below are
the ones that differ.

<!-- BEGIN HAND-CHECKED: prompts -->
| Key | Where | Effect | Source |
|-----|-------|--------|--------|
| `r` / `d` / `v` | Crash recovery prompt | Recover / Discard / View diff | `crates/editxr-app/src/editor.rs` |
| `r` | External-change conflict | Reload from disk | `crates/editxr-app/src/editor.rs` |
| `k` | External-change conflict | Keep local edits | `crates/editxr-app/src/editor.rs` |
| `d` | External-change conflict | Show a diff | `crates/editxr-app/src/editor.rs` |
| `o` | External-change conflict | Overwrite the disk file | `crates/editxr-app/src/editor.rs` |
| `c` / `s` | External-change conflict | Save a copy | `crates/editxr-app/src/editor.rs` |
| `y` / `n` | Intent preview | Approve and commit / reject | `crates/editxr-app/src/editor.rs` |
| `tab` / `enter` | Image consent preview | Move focus to Allow, then confirm; default is Deny | `crates/editxr-app/src/editor/image_consent.rs` |
| `n` | Image consent preview | Deny | `crates/editxr-app/src/editor/image_consent.rs` |
| `a` / `r` | Proposal review | Accept / reject the selected proposal | `crates/editxr-app/src/editor/proposal_review.rs` |
| `left` / `right` | Proposal review | Select the previous / next proposal | `crates/editxr-app/src/editor/proposal_review.rs` |
| `ctrl+n` / `ctrl+p` | Find prompt | Jump to next / previous match (same as `down` / `up`; `enter` also jumps to next match) | `crates/editxr-app/src/editor.rs` |
<!-- END HAND-CHECKED: prompts -->

## Browser editing (`--web`)

When started with `editxr open FILE --web` (Unix only), the three browser-session
actions are palette commands (`ctrl+p`, no default keyboard chords): `Web: Show
browser link`, `Web: Copy browser link`, and `Web: End browser session`. See
[`trust-tiers.md`](trust-tiers.md#browser-editing---web).

## Modal subset (Normal and Visual)

Opt-in, raw source only; not a Vim interpreter. Turn it on with the palette
command `Edit: Toggle modal editing subset` (`edit.toggle_modal_subset`, needs
raw source, `ctrl+r`). Source: `crates/editxr-app/src/editor/modal_editing.rs`
(`handle_modal_subset_key`). `esc` returns to Normal and clears the selection.
In Insert mode keys pass to the editor unchanged. In every mode, `ctrl+` and
`alt+` chords and `f1` pass through to the editor and cancel a pending
operator, except that `ctrl+x` and `ctrl+v` are refused in Normal and Visual
with a notification. A count of 1 to 99 may prefix a motion; a third digit is
refused. Any other key shows `Unsupported modal subset key`.

<!-- BEGIN HAND-CHECKED: modal -->
| Key | Mode | Effect | Source |
|-----|------|--------|--------|
| `h` / `l` | Normal, Visual | Left / right one cluster | `crates/editxr-app/src/editor/modal_editing.rs` |
| `j` / `k` | Normal, Visual | Down / up one logical row, keeping the screen column | `crates/editxr-app/src/editor/modal_editing.rs` |
| `w` / `b` / `e` | Normal, Visual | Next word start / previous word start / word end | `crates/editxr-app/src/editor/modal_editing.rs` |
| `W` / `B` / `E` | Normal, Visual | Next WORD (whitespace-delimited) start / previous WORD start / WORD end | `crates/editxr-app/src/editor/modal_editing.rs` |
| `{` / `}` | Normal, Visual | Previous / next paragraph (blank-line boundary) | `crates/editxr-app/src/editor/modal_editing.rs` |
| `0` / `^` / `$` | Normal, Visual | Start of line / first non-blank / end of line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `%` | Normal, Visual | Jump to matching bracket (`()`, `[]`, `{}`) | `crates/editxr-app/src/editor/modal_editing.rs` |
| `+` / `-` | Normal, Visual | First non-blank of next / previous line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `enter` | Normal | First non-blank of next line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `f` / `F` / `t` / `T` | Normal | Find / till next (`f`, `t`) or previous (`F`, `T`) character on the line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `;` / `,` | Normal | Repeat last `f`/`F`/`t`/`T` character find forward / backward | `crates/editxr-app/src/editor/modal_editing.rs` |
| `G` / `g` | Normal, Visual | Last row or `<count>G`; `gg` first row; `g_` last non-blank; Normal-only `ge` / `gE` previous word / WORD end, `gJ` literal join, `g~~` / `gUU` / `guu` toggle / uppercase / lowercase line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `x` / `X` | Normal | Delete the cluster under (`x`, also deletes selection in Visual) / before (`X`) the caret | `crates/editxr-app/src/editor/modal_editing.rs` |
| `r` | Normal | Replace the cluster under the caret with the next typed character | `crates/editxr-app/src/editor/modal_editing.rs` |
| `~` | Normal, Visual | Toggle case of cluster(s) under caret (Normal) or selection (Visual, up to 64 KiB) | `crates/editxr-app/src/editor/modal_editing.rs` |
| `s` / `S` | Normal | Substitute one cluster (`s`) / change line keeping terminator (`S`) and enter Insert | `crates/editxr-app/src/editor/modal_editing.rs` |
| `D` / `C` | Normal | Delete (`D`) / change (`C`) to end of line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `J` | Normal | Join current line with next line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `>` / `<` | Normal | Indent (`>>`) / outdent (`<<`) current line | `crates/editxr-app/src/editor/modal_editing.rs` |
| `d` / `c` | Normal | Operator: `dd` / `cc` line, `d0` / `c0`, `d$` / `c$`, and `dw` `db` `de` `dW` `dB` `dE` `dh` `dl` plus the `c` forms | `crates/editxr-app/src/editor/modal_editing.rs` |
| `d` / `c` | Visual | Delete / change the selection | `crates/editxr-app/src/editor/modal_editing.rs` |
| `i` / `a` / `I` / `A` | Normal | Enter Insert before caret (`i`), after caret (`a`), at first non-blank (`I`), or at end of line (`A`) | `crates/editxr-app/src/editor/modal_editing.rs` |
| `o` / `O` | Normal | Open a line below / above and enter Insert | `crates/editxr-app/src/editor/modal_editing.rs` |
| `v` | Normal | Enter Visual, anchoring the selection at the caret | `crates/editxr-app/src/editor/modal_editing.rs` |
| `o` | Visual | Swap selection anchor and caret | `crates/editxr-app/src/editor/modal_editing.rs` |
| `u` | Normal | Undo | `crates/editxr-app/src/editor/modal_editing.rs` |
| `ctrl+[` | Normal, Insert, Visual | Return to Normal and clear selection (same as `esc`) | `crates/editxr-app/src/editor/modal_editing.rs` |
<!-- END HAND-CHECKED: modal -->

In Normal mode, `|` (or `<count>|`) also jumps to the 1-based grapheme column on
the current line (`modal_editing.rs`).

## Emacs-style subset

Opt-in; turn it on with the palette command `Edit: Toggle Emacs-style subset`
(`edit.toggle_emacs_subset`, needs raw source). Source:
`crates/editxr-app/src/editor/emacs_editing.rs` (`emacs_key`). It does not take
the chords `ctrl+s`, `ctrl+shift+s`, `ctrl+q`, `ctrl+p`, `ctrl+f`, `ctrl+z`,
`ctrl+y` or `ctrl+r` (the `reserved` list in that file). It cannot run at the
same time as the modal subset or with a customised keybinding map
(`emacs_other_profile`). While a literal search is active, `enter` accepts,
`esc` / `ctrl+g` cancel, `alt+s` / `alt+r` repeat in a direction, and
`backspace` and typed characters edit the query.

<!-- BEGIN HAND-CHECKED: emacs -->
| Key | Effect | Source |
|-----|--------|--------|
| `ctrl+space` | Set mark (again to clear it) | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `ctrl+k` | Kill line | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `ctrl+w` | Kill region | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `alt+y` | Yank | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `alt+shift+y` | Yank-pop | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `alt+s` / `alt+r` | Literal search forward / backward | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `alt+u` / `alt+l` / `alt+c` | Upcase / lowercase / capitalise word | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `ctrl+a` / `ctrl+e` | Start / end of line | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `ctrl+b` / `ctrl+n` | Back one cluster / next line | `crates/editxr-app/src/editor/emacs_editing.rs` |
| `esc` / `ctrl+g` | Clear the mark | `crates/editxr-app/src/editor/emacs_editing.rs` |
<!-- END HAND-CHECKED: emacs -->

## How a configured chord is resolved

In `handle_key_after_graphics` (`crates/editxr-app/src/editor.rs`):

1. If a modal or prompt owns input (`modal_owns_input()`), the key is used as typed.
2. Otherwise the key is looked up in `config.active().keybindings`. A chord bound to `file.save`, `file.quit`, `palette.open` or `help.doctor` is rewritten to `ctrl+s`, `ctrl+q`, `ctrl+p` or `f1` and handled as that key.
3. Any other chord, or a chord bound to any other action, is passed through as typed. A custom binding therefore only re-points those four actions; it does not add new commands.

Chords are lowercased on entry (`ConfigManager::set_keybinding`,
`crates/editxr-core/src/config.rs`). Binding a chord that already maps to a
different action returns `ConfigError::KeybindingConflict`.

## Config layers and precedence

`keybindings` can be set in any `ConfigLayer`. `ConfigSourceLayer` orders the
layers, lowest first: `BuiltinDefaults`, `System`, `User`, `Workspace`,
`Environment`, `Cli`. `resolve_configuration` merges them in that order. A
`Restricted` workspace's layer is ignored and reports
`SEC-RESTRICTED-WORKSPACE-SETTING-IGNORED`.

The file loader (`crates/editxr-app/src/config_loader.rs`) reads the user file
(`~/Library/Application Support/editxr/config.toml` then XDG on macOS,
`$XDG_CONFIG_HOME/editxr/config.toml` or `~/.config/editxr/config.toml` on
Linux, `%APPDATA%\editxr\config.toml` on Windows) and then
`<workspace>/.editxr/config.toml`.

## Terminal keyboard enhancement

editxr enables progressive keyboard input without a startup query when
`TERM=xterm-kitty` or a nonempty `KITTY_WINDOW_ID` identifies Kitty
(`supports_keyboard_enhancement` in `crates/editxr-terminal/src/lifecycle.rs`).
Other terminals keep legacy input; `ctrl+g` then inserts an image reference and
the command palette provides the remaining actions. `EDITXR_KITTY_KEYBOARD=1`
forces enhancement on, `0` turns it off even in Kitty. An unsupported terminal
may show raw escape sequences if enhancement is forced on. The keyboard mode is
restored on exit.

## Out of scope

- Mouse bindings (not configurable).
- Prompt and modal key vocabularies, such as the recovery modal, the dirty-exit prompt and the conflict modal's own letters; they live beside each prompt in `crates/editxr-app/src/editor.rs` and `crates/editxr-core/src/exit.rs`.
- Terminal key delivery quirks specific to individual terminal emulators beyond Kitty keyboard enhancement.
