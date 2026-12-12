/**
 * Pure protocol and collab state-machine logic for editxr --web (F-060, D5).
 * Enforces AD-3 (collab rules 1-4), AD-4 (editor-owned undo/redo/save),
 * AD-10/AD-11 (fragment clear before exchange, memory-only session secret),
 * and AUDIT-060 A-17 (base_revision on command) + A-21 (Origin/Content-Type + early fragment clear).
 */

export const TERMINAL_CLOSE_CODES = new Set([4000, 4002, 4010, 4401, 4429]);
export const ALLOWED_COMMANDS = new Set(['undo', 'redo', 'save']);

/**
 * Extract `#t=<token>` from location.hash and clear the fragment IMMEDIATELY
 * before any network request (A-21 / EVT-06).
 */
export function extractAndClearToken(loc, hist) {
  const rawHash = typeof loc?.hash === 'string' ? loc.hash : '';
  if (rawHash && hist && typeof hist.replaceState === 'function') {
    const nextPath = typeof loc?.pathname === 'string' && loc.pathname.length > 0 ? loc.pathname : '/';
    hist.replaceState(null, '', nextPath);
  }
  if (!rawHash || rawHash.length < 2) {
    return null;
  }
  const body = rawHash.startsWith('#') ? rawHash.slice(1) : rawHash;
  const params = new URLSearchParams(body);
  const token = params.get('t');
  if (!token || !token.trim()) {
    return null;
  }
  return token.trim();
}

/**
 * Generate a fresh client id using OS CSPRNG (UBI-36).
 */
export function newClientId(cryptoObj = globalThis.crypto) {
  if (cryptoObj && typeof cryptoObj.randomUUID === 'function') {
    return 'web-' + cryptoObj.randomUUID();
  }
  if (cryptoObj && typeof cryptoObj.getRandomValues === 'function') {
    const bytes = new Uint8Array(16);
    cryptoObj.getRandomValues(bytes);
    let hex = '';
    for (let i = 0; i < bytes.length; i += 1) {
      hex += bytes[i].toString(16).padStart(2, '0');
    }
    return 'web-' + hex;
  }
  throw new Error('CSPRNG unavailable for client_id generation');
}

/**
 * Exchange the one-time token for an in-memory session secret via POST /exchange.
 * Sends Content-Type: application/json and credentials: 'omit' (A-21, EVT-05).
 */
export async function exchangeToken(fetchFn, token) {
  const payload = JSON.stringify({ token });
  const resp = await fetchFn('/exchange', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    credentials: 'omit',
    cache: 'no-store',
    body: payload,
  });
  let body = null;
  let text = '';
  try {
    text = await resp.text();
    body = text ? JSON.parse(text) : null;
  } catch {
    body = null;
  }
  if (resp.ok && body && typeof body === 'object') {
    const secret = typeof body.session_secret === 'string'
      ? body.session_secret
      : (typeof body.secret === 'string' ? body.secret : null);
    if (secret && secret.length > 0) {
      return { ok: true, status: resp.status, secret };
    }
    return { ok: false, status: resp.status, reason: 'Exchange response missing session secret' };
  }
  const fallback = resp.status === 409
    ? 'Another browser session is active. Run "Web: End browser session" in the editor.'
    : `Session exchange failed (HTTP ${resp.status})`;
  const reason = (body && (body.reason || body.error || body.message)) || text.trim() || fallback;
  return { ok: false, status: resp.status, reason };
}

/**
 * Convert a CodeMirror ChangeSet to sorted, disjoint wire ClientChange objects
 * in UTF-16 code units of client LF text (AD-2, AD-5, D-INTERFACES §4).
 */
export function changeSetToWireChanges(changeSet) {
  const out = [];
  changeSet.iterChanges((fromA, toA, _fromB, _toB, inserted) => {
    out.push({
      from: fromA,
      to: toA,
      insert: inserted.toString(),
    });
  });
  return out;
}

/**
 * Convert wire ClientChange entries into CodeMirror ChangeSpec objects.
 */
export function wireChangesToChangeSpecs(changes) {
  if (!Array.isArray(changes)) {
    throw new Error('Server changes must be an array');
  }
  return changes.map((c) => {
    if (
      !c ||
      typeof c !== 'object' ||
      !Number.isInteger(c.from) ||
      !Number.isInteger(c.to) ||
      c.from < 0 ||
      c.to < c.from ||
      typeof c.insert !== 'string'
    ) {
      throw new Error('Malformed server change range');
    }
    return { from: c.from, to: c.to, insert: c.insert };
  });
}

/**
 * Render dropped unconfirmed updates as readable text for the "Unsent text" panel (EVT-30).
 */
export function formatUnsentUpdates(updates) {
  if (!Array.isArray(updates) || updates.length === 0) {
    return '';
  }
  const pieces = [];
  for (const upd of updates) {
    if (!upd || !upd.changes) {
      continue;
    }
    const wire = Array.isArray(upd.changes)
      ? upd.changes
      : changeSetToWireChanges(upd.changes);
    for (const ch of wire) {
      if (ch.insert && ch.insert.length > 0) {
        pieces.push(ch.insert);
      } else if (ch.to > ch.from) {
        pieces.push(`[deleted ${ch.to - ch.from} chars at ${ch.from}..${ch.to}]`);
      }
    }
  }
  return pieces.join('\n');
}

/**
 * Stateful WebSocket/collab session controller (AD-3, AD-4, A-17).
 * Keeps the session secret strictly in a private field (never cookie/storage/DOM).
 */
export class WebSessionController {
  #secret = null;
  #ws = null;
  #reconnectTimer = null;
  #pendingCommands = [];

  constructor(hooks) {
    this.hooks = hooks;
    this.clientId = newClientId(hooks.crypto);
    this.confirmedRevision = null;
    this.confirmedText = '';
    this.editable = false;
    this.readonlyReason = null;
    this.pushInFlight = false;
    this.awaitingSnapshot = true;
    this.closedPermanently = false;
    this.reconnectDelayMs = hooks.reconnectDelayMs ?? 1000;
  }

  hasSecret() {
    return this.#secret !== null;
  }

  pendingCommandCount() {
    return this.#pendingCommands.length;
  }

  startWithSecret(secret) {
    if (typeof secret !== 'string' || secret.length === 0) {
      throw new Error('Session secret must be a non-empty string');
    }
    this.#secret = secret;
    this.closedPermanently = false;
    this.connect();
  }

  connect() {
    if (this.closedPermanently || !this.#secret) {
      return;
    }
    this.#clearReconnectTimer();
    this.clientId = newClientId(this.hooks.crypto);
    this.pushInFlight = false;
    this.hooks.setStatus(this.confirmedRevision === null ? 'Connecting...' : 'Reconnecting...');

    const ws = this.hooks.createWebSocket();
    this.#ws = ws;

    ws.addEventListener('open', () => {
      if (this.#ws !== ws || this.closedPermanently || !this.#secret) {
        return;
      }
      this.#send({ type: 'auth', secret: this.#secret });
      if (this.confirmedRevision !== null) {
        this.#send({ type: 'pull', revision: this.confirmedRevision });
      }
    });

    ws.addEventListener('message', (event) => {
      if (this.#ws !== ws || this.closedPermanently) {
        return;
      }
      let msg;
      try {
        msg = JSON.parse(String(event.data));
      } catch {
        return;
      }
      if (msg && typeof msg === 'object' && typeof msg.type === 'string') {
        this.handleServerMessage(msg);
      }
    });

    ws.addEventListener('close', (event) => {
      if (this.#ws !== ws) {
        return;
      }
      this.#ws = null;
      this.pushInFlight = false;
      this.#pendingCommands = [];
      const code = typeof event?.code === 'number' ? event.code : 1006;
      const reason = typeof event?.reason === 'string' && event.reason ? event.reason : '';
      if (this.closedPermanently) {
        return;
      }
      if (TERMINAL_CLOSE_CODES.has(code)) {
        this.#terminateSession(reason || `Connection closed (${code})`);
        return;
      }
      if (this.#secret) {
        this.hooks.setStatus('Disconnected — reconnecting...');
        this.hooks.updateCommands();
        this.#scheduleReconnect();
      }
    });

    ws.addEventListener('error', () => {
      if (this.#ws !== ws || this.closedPermanently) {
        return;
      }
      this.hooks.setStatus('Connection error');
    });
  }

  handleServerMessage(msg) {
    switch (msg.type) {
      case 'snapshot':
        this.#applySnapshotPayload(msg);
        break;
      case 'updates':
        this.#handleUpdates(msg);
        break;
      case 'reset':
        this.#handleReset(msg);
        break;
      case 'closed':
        this.#terminateSession(msg.reason || 'Session closed by editor');
        break;
      case 'error':
        this.#handleError(msg);
        break;
      default:
        break;
    }
  }

  #applySnapshotPayload(snap, unsentReason = null) {
    const dropped = this.hooks.getSendableUpdates();
    if (Array.isArray(dropped) && dropped.length > 0) {
      const unsent = formatUnsentUpdates(dropped);
      this.hooks.showUnsentText(
        unsent || '(unconfirmed change dropped)',
        unsentReason || 'Reconnected with fresh snapshot',
      );
    }

    const text = typeof snap.text === 'string' ? snap.text : '';
    const revision = Number.isInteger(snap.revision) ? snap.revision : 0;
    const nextClientId = typeof snap.client_id === 'string' && snap.client_id.length > 0
      ? snap.client_id
      : newClientId(this.hooks.crypto);

    this.clientId = nextClientId;
    this.confirmedRevision = revision;
    this.confirmedText = text;
    this.editable = Boolean(snap.editable);
    this.readonlyReason = typeof snap.reason === 'string' && snap.reason ? snap.reason : null;
    this.pushInFlight = false;
    this.awaitingSnapshot = false;
    this.#pendingCommands = [];

    this.hooks.applySnapshot({
      text,
      revision,
      clientId: this.clientId,
      editable: this.editable,
      reason: this.readonlyReason,
    });
    this.hooks.setStatus(this.editable ? `Connected (rev ${revision})` : `Connected — read-only (rev ${revision})`);
    this.hooks.setReadonlyNotice(this.editable ? null : (this.readonlyReason || 'Read-only session'));
    this.hooks.updateCommands();
  }

  #handleUpdates(msg) {
    if (this.awaitingSnapshot) {
      return;
    }
    const rawEntries = Array.isArray(msg.entries) ? msg.entries : [];
    if (rawEntries.length === 0) {
      this.maybeFlushPush();
      this.#flushPendingCommands();
      this.hooks.updateCommands();
      return;
    }

    const freshEntries = [];
    let expectedRev = this.confirmedRevision;
    for (const entry of rawEntries) {
      if (!entry || typeof entry !== 'object') {
        continue;
      }
      if (Number.isInteger(entry.revision)) {
        if (this.confirmedRevision !== null && entry.revision <= this.confirmedRevision) {
          continue;
        }
        if (expectedRev !== null && entry.revision !== expectedRev + 1) {
          this.#requestFreshSnapshot('Revision gap detected; resynchronizing');
          return;
        }
        expectedRev = entry.revision;
      }
      freshEntries.push(entry);
    }

    if (freshEntries.length === 0) {
      this.maybeFlushPush();
      this.#flushPendingCommands();
      this.hooks.updateCommands();
      return;
    }

    let ownEchoSeen = false;
    let latestRev = this.confirmedRevision;
    for (const entry of freshEntries) {
      if (entry.origin_client_id && entry.origin_client_id === this.clientId) {
        ownEchoSeen = true;
      }
      if (Number.isInteger(entry.revision)) {
        latestRev = entry.revision;
      }
    }
    try {
      this.hooks.applyRemoteUpdates(freshEntries);
    } catch {
      this.#requestFreshSnapshot('Remote update could not be applied; resynchronizing');
      return;
    }
    if (ownEchoSeen) {
      this.pushInFlight = false;
    }
    if (latestRev !== null) {
      this.confirmedRevision = latestRev;
    }
    this.confirmedText = this.hooks.getDocText();
    this.hooks.setStatus(
      this.editable
        ? `Connected (rev ${this.confirmedRevision})`
        : `Connected — read-only (rev ${this.confirmedRevision})`,
    );
    this.maybeFlushPush();
    this.#flushPendingCommands();
    this.hooks.updateCommands();
  }

  #handleReset(msg) {
    const reason = typeof msg.reason === 'string' && msg.reason
      ? msg.reason
      : 'Document reset by editor';
    if (msg.snapshot && typeof msg.snapshot === 'object') {
      this.#applySnapshotPayload(msg.snapshot, reason);
    } else {
      this.#applySnapshotPayload(msg, reason);
    }
  }

  #requestFreshSnapshot(reason) {
    const dropped = this.hooks.getSendableUpdates();
    const unsent = formatUnsentUpdates(dropped);
    this.pushInFlight = false;
    this.#pendingCommands = [];
    if (unsent || (Array.isArray(dropped) && dropped.length > 0)) {
      this.hooks.showUnsentText(unsent || '(unconfirmed change dropped)', reason);
    } else {
      this.hooks.setStatus(`Refused: ${reason}`);
    }
    this.clientId = newClientId(this.hooks.crypto);
    this.awaitingSnapshot = true;
    this.hooks.applySnapshot({
      text: this.confirmedText,
      revision: this.confirmedRevision ?? 0,
      clientId: this.clientId,
      editable: this.editable,
      reason: this.readonlyReason,
    });
    this.#send({ type: 'pull', revision: 0, snapshot: true });
    this.hooks.updateCommands();
  }

  #handleError(msg) {
    const code = msg.code;
    const reason = typeof msg.reason === 'string' && msg.reason
      ? msg.reason
      : `Request refused (code ${code})`;

    if (code === 1001) {
      this.pushInFlight = false;
      if (Array.isArray(msg.entries) && msg.entries.length > 0) {
        this.#handleUpdates({ entries: msg.entries });
      } else {
        const synced = this.hooks.getSyncedVersion();
        this.#send({ type: 'pull', revision: synced });
      }
      return;
    }

    // Write refusal (EVT-13, EVT-30, EVT-31, UBI-36, UBI-38):
    // Drop unconfirmed changes into "Unsent text", take a fresh client id,
    // reset collab compartment to last confirmed text (no retry of dropped change),
    // and request one fresh snapshot (D-INTERFACES rev 2.1 pull snapshot:true).
    this.#requestFreshSnapshot(reason);
  }

  #terminateSession(reason) {
    this.closedPermanently = true;
    this.editable = false;
    this.pushInFlight = false;
    this.#pendingCommands = [];
    this.#secret = null;
    this.#clearReconnectTimer();
    this.hooks.setEditable(false);
    this.hooks.setStatus(`Closed — Open a new link (${reason})`);
    this.hooks.setReadonlyNotice(`Session ended: ${reason}. Open a new link from editxr.`);
    this.hooks.updateCommands();
  }

  onLocalDocChanged() {
    this.maybeFlushPush();
    this.hooks.updateCommands();
  }

  /**
   * AD-3 rule 1 / UBI-35: send ONE Update at a time, at most ONE push in flight,
   * with base_revision = getSyncedVersion.
   */
  maybeFlushPush() {
    if (this.closedPermanently || this.awaitingSnapshot || this.pushInFlight || !this.#isOpen()) {
      return false;
    }
    const pending = this.hooks.getSendableUpdates();
    if (!Array.isArray(pending) || pending.length === 0) {
      return false;
    }
    const first = pending[0];
    const changes = Array.isArray(first.changes)
      ? first.changes
      : changeSetToWireChanges(first.changes);
    const baseRevision = this.hooks.getSyncedVersion();
    this.pushInFlight = true;
    this.#send({
      type: 'push',
      base_revision: baseRevision,
      client_id: this.clientId,
      changes,
    });
    return true;
  }

  /**
   * AD-4 / UBI-37 / A-17 / S-WEB-67: send undo/redo/save ONLY when zero unconfirmed
   * updates exist and no push is in flight, carrying base_revision; if unconfirmed
   * updates exist, queue the command behind the in-flight push and flush after echo.
   */
  sendCommand(name) {
    if (!ALLOWED_COMMANDS.has(name)) {
      return false;
    }
    if (this.closedPermanently || this.awaitingSnapshot || !this.#isOpen()) {
      return false;
    }
    if (!this.editable) {
      return false;
    }
    const pending = this.hooks.getSendableUpdates();
    const hasUnconfirmed = this.pushInFlight || (Array.isArray(pending) && pending.length > 0);
    if (hasUnconfirmed) {
      this.#pendingCommands.push(name);
      this.maybeFlushPush();
      this.hooks.updateCommands();
      return true;
    }
    this.#send({
      type: 'command',
      name,
      base_revision: this.hooks.getSyncedVersion(),
    });
    return true;
  }

  #flushPendingCommands() {
    if (
      this.closedPermanently ||
      this.awaitingSnapshot ||
      this.pushInFlight ||
      !this.editable ||
      !this.#isOpen() ||
      this.#pendingCommands.length === 0
    ) {
      return;
    }
    const pending = this.hooks.getSendableUpdates();
    if (Array.isArray(pending) && pending.length > 0) {
      return;
    }
    const queued = this.#pendingCommands.splice(0);
    const baseRevision = this.hooks.getSyncedVersion();
    for (const name of queued) {
      this.#send({
        type: 'command',
        name,
        base_revision: baseRevision,
      });
    }
  }

  canSendCommand() {
    if (this.closedPermanently || this.awaitingSnapshot || !this.#isOpen()) {
      return false;
    }
    return this.editable;
  }

  dispose() {
    this.closedPermanently = true;
    this.#pendingCommands = [];
    this.#secret = null;
    this.#clearReconnectTimer();
    if (this.#ws && typeof this.#ws.close === 'function') {
      try {
        this.#ws.close(1000, 'page unload');
      } catch {
        // Ignore close errors during unload.
      }
    }
    this.#ws = null;
  }

  #isOpen() {
    return this.#ws !== null && this.#ws.readyState === 1;
  }

  #send(obj) {
    if (this.#isOpen()) {
      this.#ws.send(JSON.stringify(obj));
    }
  }

  #scheduleReconnect() {
    this.#clearReconnectTimer();
    const setTimer = this.hooks.setTimeout ?? globalThis.setTimeout;
    this.#reconnectTimer = setTimer(() => {
      this.#reconnectTimer = null;
      this.connect();
    }, this.reconnectDelayMs);
  }

  #clearReconnectTimer() {
    if (this.#reconnectTimer !== null) {
      const clearTimer = this.hooks.clearTimeout ?? globalThis.clearTimeout;
      clearTimer(this.#reconnectTimer);
      this.#reconnectTimer = null;
    }
  }
}
