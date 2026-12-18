# Workspace trust tiers

<!-- issue: #429, #468 -->
<!-- status: active -->
<!-- owner: config-security -->

## Purpose

Document the three workspace trust tiers introduced in #429 and activated in #468,
what each tier allows, how the tiers are configured via the CLI, and how they
interact with the configuration precedence hierarchy (F-045). All facts below
are verified against the release binary on 2026-12-07.

## Trust tiers

The `WorkspaceTrust` enum in `crates/editxr-core/src/config.rs` defines three
levels. The default is `Restricted`.

| Tier | Constant | What it allows | What it blocks |
|------|----------|----------------|----------------|
| **Restricted** | `WorkspaceTrust::Restricted` (default) | No workspace settings apply; all workspace-layer config is ignored. `--web` opens read-only. | Every workspace config layer; A2A listener; `allow_insecure_remote_agents`; remote agent binding; `--web` writes. |
| **Default** | `WorkspaceTrust::Default` | Benign workspace settings: theme, tab width, autosave interval, keybindings. `--web` opens read-only. | A2A listener; `allow_insecure_remote_agents`; remote agent binding (network exposure); `--web` writes. |
| **Trusted** | `WorkspaceTrust::Trusted` | Everything Default allows, plus `--web` writes (unless `--readonly`). Network A2A settings are not available in any tier, and no config key can enable `--web` (see the A2A and Browser editing sections). | Nothing beyond schema validation. |

The tier names appear in CLI output and diagnostics via
`WorkspaceTrust::as_str()`: `"restricted"`, `"default"`, `"trusted"`.

## Configuration precedence and trust boundaries

`ConfigSourceLayer` in `crates/editxr-core/src/config.rs` defines the
hierarchy (ascending):

1. `BuiltinDefaults` — compiled-in defaults
2. `System` — `/etc` or machine-wide config
3. `User` — `~/Library/Application Support/editxr/config.toml` (then XDG) on macOS, `$XDG_CONFIG_HOME/editxr/config.toml` or `~/.config/editxr/config.toml` on Linux, `%APPDATA%\editxr\config.toml` on Windows
4. **Workspace** — `.editxr/config.toml` (trust-gated)
5. `Environment` — `EDITXR_*` variables
6. `Cli` — explicit CLI flags

The `resolve_configuration` function in `crates/editxr-core/src/config.rs`
enforces trust at the workspace layer:

- **Restricted**: all workspace settings ignored; emits
  `SEC-RESTRICTED-WORKSPACE-SETTING-IGNORED` per setting category
  (theme, tab_width, autosave, keybindings).
- **Default**: benign settings accepted. The network-exposure settings
  (`a2a_network_listener`, `allow_insecure_remote_agents`, remote
  `agent_binding`) are refused when the file is loaded (see A2A below), so no
  tier can switch them on; likewise, no config key can start the `--web`
  loopback listener (any unknown key such as `web_listener` is rejected in every
  tier). The `SEC-UNTRUSTED-*-IGNORED` diagnostics remain for
  layers built through the API rather than a file.
- **Trusted**: all workspace settings accepted if schema-valid.

## CLI trust flag

The `open` subcommand in `crates/editxr-app/src/cli.rs` accepts `--trust`
to elevate the workspace trust for that invocation only:

```bash
editxr open <path> --trust
```

Without `--trust` the default is `Restricted`. The flag directly sets
`WorkspaceTrust::Trusted` for `resolve_open_configuration`, which passes it
to `ConfigManager::resolve_and_apply`.

## Configuration files

- Workspace config: `.editxr/config.toml` in the repo root (layer `Workspace`).
- User config: `~/Library/Application Support/editxr/config.toml` (then XDG) on
  macOS, `$XDG_CONFIG_HOME/editxr/config.toml` or `~/.config/editxr/config.toml`
  on Linux, `%APPDATA%\editxr\config.toml` on Windows (layer `User`).
- Schema: `AppConfig` fields — `theme`, `tab_width`, `keybindings`,
  `agent_binding`, `allow_insecure_remote_agents`, `autosave_interval_secs`,
  `a2a_network_listener`, plus user-config-only `[lsp]` and `[image_generation]`
  sections (workspace configs cannot define LSP servers or image-generation
  providers).

## Link opening

`Open Link` (palette, or Ctrl+Enter) uses the trust tier:

- `Restricted`: external targets are refused.
- Trusted session (`--trust`): the complete target URL is shown and the first open
  needs a confirmation (Enter or Ctrl+Enter confirms, Esc cancels). Local paths and
  `#` anchors stay internal.

`Preview: HTML snapshot` is also refused in a `Restricted` session
(`Preview blocked: restricted trust`).

## Workspace trust prompt

Opening a workspace that contains `.editxr/config.toml` without `--trust` starts in
`Restricted` mode and raises a prompt that names the file and the settings it
would ignore. Esc or `n` keeps `Restricted`. Enter or `y` grants `Trusted` for the
current session and reloads the workspace configuration. Trust is never persisted
across launches.

## Agent writes

Agents can read in every tier. Writes need both `--trust` and
`--allow-agent-writes`; either alone leaves them off.

`Agent: Stop agent writes` (Ctrl+Shift+Esc) revokes every agent credential. The
palette command `IPC: Resume stopped writes` brings agents back with new
credentials, but only in an editor that was started with both flags and is not
read-only.

## Browser editing (`--web`)

The optional loopback web client (`editxr open FILE --web [--web-port N]`) binds
`127.0.0.1` only and is enabled strictly from the command line on Unix. No
workspace or user config key can start it; any such key is rejected as unknown
in every trust tier.

- **Read access:** Allowed in every trust tier.
- **Write access:** Requires startup CLI `--trust` (and a non-`--readonly`
  document); accepting an interactive workspace trust prompt mid-session never
  elevates browser read-only mode. Because the browser user is the human at the
  keyboard, `--allow-agent-writes` is not required. Without startup `--trust`,
  browser writes are refused with `1003` and the page shows
  `Read-only: start editxr with --trust`.
- **Global Stop:** Browser edits are human-originated and are not blocked by
  `Agent: Stop agent writes`. Use `Web: End browser session` to close an active
  browser session and revoke its session secret.

## A2A

The A2A facade runs on the same private local socket as the rest of the agent
interface. It needs an Editor or Proposer login and is not a network service. The
`a2a_network_listener`, `allow_insecure_remote_agents` and `agent_binding` keys are
accepted only in their off forms (`false`, `false`, `"local"`) so that
`migrate-config` output loads. Setting `a2a_network_listener = true`,
`allow_insecure_remote_agents = true` or `agent_binding = "remote:<addr>"` is
refused when the config file is loaded, in every tier, with
"network A2A is not available in this build; A2A runs on the local socket".
editxr does not open a network A2A listener; the only opt-in loopback listener
is `--web` above.

## Indexing, search, and data access boundaries

When indexing, document search, or scoped queries cross a root, worktree, user,
agent, local endpoint, or export boundary, every request must establish its
principal, permitted operation, effective path scope, target revision, and
invalidation rule. **Unknown authority always denies access** (fail-closed).

- **Untrusted content is treated as data.** Markdown prose, Mermaid blocks,
  front matter, filenames, and imported artifacts are never executable
  instructions. Discovery, indexing, and syntax highlighting must never grant
  implicit trust, launch a renderer, open a network request, or invoke a tool.
- **Revalidation on permission change.** When workspace trust is downgraded or a
  document grant is revoked, cached search results, snippets, graph traversals,
  result counts, logs, diagnostics, context packages, and continuation tokens
  from the prior authorization epoch are invalidated fail-closed so no
  protected content, filename, count, or stale cursor is exposed.
- **Session-private unsaved edits.** Unsaved editor buffers remain private to
  the active session and never enter shared caches or cross-principal query
  results.
- **Boundary enforcement.** Symlinks escaping the authorized root, cross-worktree
  path aliases, malformed metadata, and stale remote revisions are denied before
  any read or publication occurs.

## Out of scope

- System-wide config discovery (implementation detail, not a user interface).
- Migration of legacy config formats.
- Agent network binding details (`AgentNetworkBinding::LocalLoopback` vs
  `Remote`).
