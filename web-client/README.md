# editxr Web Client (F-060, D5)

Offline, pinned CodeMirror 6 static client bundle for `editxr open FILE --web`.

## Built assets (embedded into `crates/editxr-web`)

- `dist/index.html` — served at `/` (server substitutes `__CSP_NONCE__` in `<meta name="csp-nonce" content="__CSP_NONCE__">`)
- `dist/app.js` — served at `/app.js` (ASCII-only minified IIFE bundle, zero CDN calls)
- `dist/app.css` — served at `/app.css` (zero animations, `prefers-contrast: more` >= 7:1, `forced-colors: active`, `prefers-reduced-motion: reduce`)

## Pinned dependencies (all MIT)

Exact versions in `package.json` and integrity hashes in `package-lock.json`:

- `@codemirror/state` `6.7.6`
- `@codemirror/view` `6.44.2`
- `@codemirror/commands` `6.11.2` (editing keymap only; no browser `history()` undo stack)
- `@codemirror/language` `6.13.1`
- `@codemirror/lang-markdown` `6.5.3`
- `@codemirror/collab` `6.1.1`
- `@lezer/highlight` `1.2.5`
- `esbuild` `0.28.2` (devDependency, offline bundler)

## Offline rebuild & verification

```sh
cd web-client
npm ci --offline
npm run build:check
npm test
```

## Protocol notes (D-INTERFACES.md §4 + AUDIT-060)

- Token extraction reads `#t=<token>` and immediately calls `history.replaceState(null, '', '/')` before `POST /exchange` (A-21).
- `POST /exchange` sends `Content-Type: application/json`, `credentials: 'omit'`, `cache: 'no-store'`, body `{"token":"..."}`; accepts `session_secret` or `secret` in the JSON response and keeps it in closure memory only (UBI-32).
- `push` sends one CodeMirror `Update` at a time with `base_revision = getSyncedVersion` and current `client_id` (AD-3 rule 1, UBI-35).
- `command` (`undo` / `redo` / `save`) sends `{"type":"command","name":...,"base_revision":...}` only when zero unconfirmed updates exist and no push is in flight (AD-4, UBI-37, A-17).
- Non-1001 write refusal drops unconfirmed changes into the read-only `"Unsent text"` panel with the refusal reason, reconfigures the collab `Compartment` with a new `client_id`, and requests one fresh snapshot via `{"type":"pull","revision":0,"snapshot":true}` (EVT-13, EVT-30, EVT-31).
