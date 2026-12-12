/**
 * Comprehensive verification suite for editxr --web static client (F-060, D5).
 * Covers AD-2..AD-5, UBI-02/16/18/19/24/25/26/32/33/35/36/37/38,
 * EVT-05/06/11/12/13/14/15/16/17/18/23/24/30/31, OPT-04/05,
 * AUDIT-060 A-17, A-21, A-25, and offline reproducible bundling.
 */
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { ChangeSet, Compartment, EditorState, Text } from '@codemirror/state';
import { collab, getSyncedVersion, receiveUpdates, sendableUpdates } from '@codemirror/collab';
import {
  WebSessionController,
  changeSetToWireChanges,
  exchangeToken,
  extractAndClearToken,
  formatUnsentUpdates,
  newClientId,
  wireChangesToChangeSpecs,
} from '../src/protocol.js';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SRC = path.join(ROOT, 'src');
const DIST = path.join(ROOT, 'dist');

class FakeWebSocket {
  constructor() {
    this.readyState = 0;
    this.sent = [];
    this.closed = null;
    this.listeners = new Map();
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) {
      this.listeners.set(type, []);
    }
    this.listeners.get(type).push(fn);
  }
  emit(type, event = {}) {
    for (const fn of this.listeners.get(type) || []) {
      fn(event);
    }
  }
  open() {
    this.readyState = 1;
    this.emit('open', {});
  }
  receive(obj) {
    this.emit('message', { data: JSON.stringify(obj) });
  }
  send(data) {
    this.sent.push(JSON.parse(data));
  }
  close(code = 1000, reason = '') {
    this.readyState = 3;
    this.closed = { code, reason };
    this.emit('close', { code, reason });
  }
}

/**
 * Headless CodeMirror 6 + WebSessionController harness that runs the real
 * @codemirror/state + @codemirror/collab engine end-to-end.
 */
function createCollabHarness() {
  const collabComp = new Compartment();
  let state = EditorState.create({
    doc: '',
    extensions: [
      EditorState.lineSeparator.of('\n'),
      collabComp.of(collab({ startVersion: 0 })),
    ],
  });
  let syncedDoc = Text.empty;
  const sockets = [];
  const statuses = [];
  const notices = [];
  const unsentPanels = [];
  let editableFlag = false;
  let scheduledTimers = [];

  const controller = new WebSessionController({
    createWebSocket: () => {
      const ws = new FakeWebSocket();
      sockets.push(ws);
      return ws;
    },
    setStatus: (s) => statuses.push(s),
    setReadonlyNotice: (n) => notices.push(n),
    showUnsentText: (text, reason) => unsentPanels.push({ text, reason }),
    setEditable: (ed) => { editableFlag = ed; },
    updateCommands: () => {},
    getDocText: () => syncedDoc.toString(),
    getSyncedVersion: () => getSyncedVersion(state),
    getSendableUpdates: () => sendableUpdates(state),
    applySnapshot: ({ text, revision, clientId, editable }) => {
      syncedDoc = Text.of(text.split('\n'));
      editableFlag = editable;
      state = state.update({
        changes: { from: 0, to: state.doc.length, insert: text },
        effects: collabComp.reconfigure([]),
      }).state;
      state = state.update({
        effects: collabComp.reconfigure(collab({ startVersion: revision, clientID: clientId })),
      }).state;
    },
    applyRemoteUpdates: (entries) => {
      let nextSynced = syncedDoc;
      const cmUpdates = [];
      for (const entry of entries) {
        const specs = wireChangesToChangeSpecs(entry.changes);
        const cs = ChangeSet.of(specs, nextSynced.length);
        nextSynced = cs.apply(nextSynced);
        cmUpdates.push({
          changes: cs,
          clientID: entry.origin_client_id || 'server',
        });
      }
      state = state.update(receiveUpdates(state, cmUpdates)).state;
      syncedDoc = nextSynced;
    },
    setTimeout: (fn) => {
      scheduledTimers.push(fn);
      return scheduledTimers.length;
    },
    clearTimeout: () => {
      scheduledTimers = [];
    },
  });

  function localEdit(changes) {
    state = state.update({ changes }).state;
    controller.onLocalDocChanged();
  }

  return {
    controller,
    sockets,
    statuses,
    notices,
    unsentPanels,
    localEdit,
    getState: () => state,
    getDoc: () => state.doc.toString(),
    getSyncedDoc: () => syncedDoc.toString(),
    isEditable: () => editableFlag,
    runReconnectTimer: () => {
      const fns = scheduledTimers.splice(0);
      for (const fn of fns) {
        fn();
      }
    },
  };
}

test('A-21 / EVT-06: extractAndClearToken clears fragment BEFORE any network call', () => {
  const events = [];
  const loc = { hash: '#t=tok_abc123' };
  const hist = {
    replaceState: (_state, _title, url) => {
      events.push(['replaceState', url]);
      loc.hash = '';
    },
  };
  const token = extractAndClearToken(loc, hist);
  assert.equal(token, 'tok_abc123');
  assert.equal(loc.hash, '');
  assert.deepEqual(events, [['replaceState', '/']]);

  // Missing token still clears stray fragment and returns null.
  const loc2 = { hash: '#other=1' };
  const hist2 = { replaceState: () => { loc2.hash = ''; } };
  assert.equal(extractAndClearToken(loc2, hist2), null);
  assert.equal(loc2.hash, '');
});

test('A-21 / EVT-05 / UBI-32: exchangeToken sends POST JSON with credentials omit and handles 200/409', async () => {
  let seenUrl = null;
  let seenInit = null;
  const okFetch = async (url, init) => {
    seenUrl = url;
    seenInit = init;
    return {
      ok: true,
      status: 200,
      text: async () => JSON.stringify({ session_secret: 'sec_999' }),
    };
  };
  const res = await exchangeToken(okFetch, 'tok_1');
  assert.equal(seenUrl, '/exchange');
  assert.equal(seenInit.method, 'POST');
  assert.equal(seenInit.headers['Content-Type'], 'application/json');
  assert.equal(seenInit.credentials, 'omit');
  assert.equal(seenInit.cache, 'no-store');
  assert.deepEqual(JSON.parse(seenInit.body), { token: 'tok_1' });
  assert.deepEqual(res, { ok: true, status: 200, secret: 'sec_999' });

  // Also accepts { secret } key.
  const altRes = await exchangeToken(async () => ({
    ok: true,
    status: 200,
    text: async () => JSON.stringify({ secret: 'sec_alt' }),
  }), 'tok_2');
  assert.equal(altRes.ok, true);
  assert.equal(altRes.secret, 'sec_alt');

  // 409 reports the active-session message.
  const conflictRes = await exchangeToken(async () => ({
    ok: false,
    status: 409,
    text: async () => '',
  }), 'tok_3');
  assert.equal(conflictRes.ok, false);
  assert.equal(conflictRes.status, 409);
  assert.match(conflictRes.reason, /Web: End browser session/);
});

test('AD-3 rule 1 / UBI-35: sends one push at a time, at most one push in flight, base_revision = getSyncedVersion', () => {
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_01');
  const ws = h.sockets[0];
  ws.open();
  assert.deepEqual(ws.sent, [{ type: 'auth', secret: 'secret_01' }]);

  ws.receive({
    type: 'snapshot',
    generation: 1,
    revision: 10,
    editable: true,
    reason: null,
    client_id: 'cid-snap-1',
    text: 'hello',
  });
  assert.equal(h.getDoc(), 'hello');
  assert.equal(h.controller.clientId, 'cid-snap-1');

  // Two local edits back-to-back: ONLY the first update is pushed while in flight!
  h.localEdit({ from: 5, to: 5, insert: ' ' });
  h.localEdit({ from: 6, to: 6, insert: 'world' });
  const pushesBeforeEcho = ws.sent.filter((m) => m.type === 'push');
  assert.equal(pushesBeforeEcho.length, 1);
  assert.deepEqual(pushesBeforeEcho[0], {
    type: 'push',
    base_revision: 10,
    client_id: 'cid-snap-1',
    changes: [{ from: 5, to: 5, insert: ' ' }],
  });

  // Echo for first push arrives -> second push goes out with base_revision 11!
  ws.receive({
    type: 'updates',
    revision: 11,
    entries: [{ revision: 11, origin_client_id: 'cid-snap-1', changes: [{ from: 5, to: 5, insert: ' ' }] }],
  });
  const pushesAfterFirstEcho = ws.sent.filter((m) => m.type === 'push');
  assert.equal(pushesAfterFirstEcho.length, 2);
  assert.deepEqual(pushesAfterFirstEcho[1], {
    type: 'push',
    base_revision: 11,
    client_id: 'cid-snap-1',
    changes: [{ from: 6, to: 6, insert: 'world' }],
  });

  // Echo for second push completes sync.
  ws.receive({
    type: 'updates',
    revision: 12,
    entries: [{ revision: 12, origin_client_id: 'cid-snap-1', changes: [{ from: 6, to: 6, insert: 'world' }] }],
  });
  assert.equal(h.getDoc(), 'hello world');
  assert.equal(h.getSyncedDoc(), 'hello world');
  assert.equal(sendableUpdates(h.getState()).length, 0);
  assert.equal(h.controller.pushInFlight, false);
});

test('EVT-11 / EVT-12 / AD-2: rebases unconfirmed local edit (including UTF-16 astral emoji) onto conflicting remote edit', () => {
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_02');
  const ws = h.sockets[0];
  ws.open();
  // U+1F680 ROCKET is 2 UTF-16 code units. "a🚀b" has UTF-16 length 4.
  ws.receive({
    type: 'snapshot',
    generation: 1,
    revision: 3,
    editable: true,
    reason: null,
    client_id: 'cid-emoji-1',
    text: 'a\u{1F680}b',
  });
  assert.equal(h.getState().doc.length, 4);

  // User appends "!" at UTF-16 offset 4 (after "b").
  h.localEdit({ from: 4, to: 4, insert: '!' });
  assert.equal(ws.sent.filter((m) => m.type === 'push').length, 1);

  // Server rejects with 1001 and supplies concurrent terminal edit inserting "XX" at offset 0.
  ws.receive({
    type: 'error',
    code: 1001,
    reason: 'revision conflict',
    actual_revision: 4,
    entries: [{ revision: 4, origin_client_id: null, changes: [{ from: 0, to: 0, insert: 'XX' }] }],
  });

  // Client rebased "!" to UTF-16 offset 6 and sent a fresh push at base_revision 4!
  assert.equal(h.getDoc(), 'XXa\u{1F680}b!');
  assert.equal(h.getSyncedDoc(), 'XXa\u{1F680}b');
  const pushes = ws.sent.filter((m) => m.type === 'push');
  assert.equal(pushes.length, 2);
  assert.deepEqual(pushes[1], {
    type: 'push',
    base_revision: 4,
    client_id: 'cid-emoji-1',
    changes: [{ from: 6, to: 6, insert: '!' }],
  });
});

test('EVT-13 / EVT-30 / EVT-31 / UBI-36 / UBI-38: write refusal drops unsent text into panel, takes new client_id, requests snapshot, no retry', () => {
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_03');
  const ws = h.sockets[0];
  ws.open();
  ws.receive({
    type: 'snapshot',
    generation: 1,
    revision: 5,
    editable: true,
    reason: null,
    client_id: 'cid-orig',
    text: 'base text',
  });

  h.localEdit({ from: 9, to: 9, insert: ' unsent draft' });
  const pushesBefore = ws.sent.filter((m) => m.type === 'push').length;
  assert.equal(pushesBefore, 1);

  // Server refuses write with 1006 (> 256 change ranges / resource limit).
  ws.receive({
    type: 'error',
    code: 1006,
    reason: 'too many change ranges',
  });

  assert.equal(h.unsentPanels.length, 1);
  assert.equal(h.unsentPanels[0].text, ' unsent draft');
  assert.equal(h.unsentPanels[0].reason, 'too many change ranges');
  assert.notEqual(h.controller.clientId, 'cid-orig');
  assert.equal(h.getDoc(), 'base text');
  assert.equal(sendableUpdates(h.getState()).length, 0);
  // No retry of the dropped change!
  assert.equal(ws.sent.filter((m) => m.type === 'push').length, 1);
  // Exactly one fresh snapshot pull request sent.
  const pulls = ws.sent.filter((m) => m.type === 'pull');
  assert.equal(pulls.length, 1);
  assert.deepEqual(pulls[0], { type: 'pull', revision: 0, snapshot: true });
});

test('AD-4 / UBI-37 / A-17: commands (undo/redo/save) carry base_revision and are blocked while unconfirmed updates exist', () => {
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_04');
  const ws = h.sockets[0];
  ws.open();
  ws.receive({
    type: 'snapshot',
    generation: 1,
    revision: 7,
    editable: true,
    reason: null,
    client_id: 'cid-cmd',
    text: 'doc',
  });

  // Clean state: undo, redo, save all send with base_revision = 7.
  assert.equal(h.controller.sendCommand('undo'), true);
  assert.equal(h.controller.sendCommand('redo'), true);
  assert.equal(h.controller.sendCommand('save'), true);
  // Disallowed command rejected.
  assert.equal(h.controller.sendCommand('eval'), false);
  assert.deepEqual(ws.sent.filter((m) => m.type === 'command'), [
    { type: 'command', name: 'undo', base_revision: 7 },
    { type: 'command', name: 'redo', base_revision: 7 },
    { type: 'command', name: 'save', base_revision: 7 },
  ]);

  // With unconfirmed local edit in flight: commands are queued behind the push and sent
  // ONLY after all unconfirmed updates echo (F-060-UBI-37, S-WEB-67).
  // mutant: M3_drop_command_instead_of_queue
  h.localEdit({ from: 3, to: 3, insert: '!' });
  assert.equal(h.controller.pushInFlight, true);
  assert.equal(h.controller.sendCommand('undo'), true);
  assert.equal(h.controller.sendCommand('save'), true);
  // Still only the initial 3 commands on the wire while push is in flight!
  assert.equal(ws.sent.filter((m) => m.type === 'command').length, 3);
  assert.equal(h.controller.pendingCommandCount(), 2);

  // Echo arrives at rev 8 -> queued commands flush in FIFO order with base_revision = 8!
  ws.receive({
    type: 'updates',
    revision: 8,
    entries: [{ revision: 8, origin_client_id: 'cid-cmd', changes: [{ from: 3, to: 3, insert: '!' }] }],
  });
  const cmdsAfterEcho = ws.sent.filter((m) => m.type === 'command');
  assert.deepEqual(cmdsAfterEcho.slice(3), [
    { type: 'command', name: 'undo', base_revision: 8 },
    { type: 'command', name: 'save', base_revision: 8 },
  ]);
  assert.equal(h.controller.pendingCommandCount(), 0);
});

test('F-060-UBI-37 / S-WEB-67: queued commands are cleared on refusal, reset, and socket close', () => {
  // mutant: M3b_retain_queued_commands_on_refusal_reset_close
  // (a) Cleared on non-1001 write refusal
  {
    const h = createCollabHarness();
    h.controller.startWithSecret('secret_q1');
    const ws = h.sockets[0];
    ws.open();
    ws.receive({ type: 'snapshot', generation: 1, revision: 1, editable: true, reason: null, client_id: 'cid-q1', text: 'abc' });
    h.localEdit({ from: 3, to: 3, insert: 'd' });
    assert.equal(h.controller.sendCommand('undo'), true);
    assert.equal(h.controller.pendingCommandCount(), 1);
    ws.receive({ type: 'error', code: 1007, reason: 'document is read-only' });
    assert.equal(h.controller.pendingCommandCount(), 0);
    ws.receive({ type: 'snapshot', generation: 1, revision: 1, editable: true, reason: null, client_id: 'cid-q1b', text: 'abc' });
    assert.equal(ws.sent.filter((m) => m.type === 'command').length, 0);
  }
  // (b) Cleared on reset
  {
    const h = createCollabHarness();
    h.controller.startWithSecret('secret_q2');
    const ws = h.sockets[0];
    ws.open();
    ws.receive({ type: 'snapshot', generation: 1, revision: 1, editable: true, reason: null, client_id: 'cid-q2', text: 'abc' });
    h.localEdit({ from: 3, to: 3, insert: 'd' });
    assert.equal(h.controller.sendCommand('save'), true);
    ws.receive({
      type: 'reset',
      reason: 'reload',
      snapshot: { generation: 2, revision: 1, editable: true, reason: null, client_id: 'cid-q2b', text: 'abc' },
    });
    assert.equal(h.controller.pendingCommandCount(), 0);
    assert.equal(ws.sent.filter((m) => m.type === 'command').length, 0);
  }
  // (c) Cleared on close
  {
    const h = createCollabHarness();
    h.controller.startWithSecret('secret_q3');
    const ws = h.sockets[0];
    ws.open();
    ws.receive({ type: 'snapshot', generation: 1, revision: 1, editable: true, reason: null, client_id: 'cid-q3', text: 'abc' });
    h.localEdit({ from: 3, to: 3, insert: 'd' });
    assert.equal(h.controller.sendCommand('redo'), true);
    ws.close(1006, 'drop');
    assert.equal(h.controller.pendingCommandCount(), 0);
  }
});

test('F-060-UBI-18 / EVT-23 (Sentinel P1 #1): reconnect snapshot(R+k) followed by stale pull(R) updates([R+1..R+k]) neither throws nor double-applies, and revision gaps trigger fresh snapshot', () => {
  // mutant: M1_no_stale_revision_filter_or_gap_check
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_rec1');
  const ws1 = h.sockets[0];
  ws1.open();
  ws1.receive({ type: 'snapshot', generation: 1, revision: 5, editable: true, reason: null, client_id: 'cid-r1', text: 'hello' });

  // Drop and reconnect while server advanced to rev 7 ("hello world!").
  ws1.close(1006, 'network drop');
  h.runReconnectTimer();
  const ws2 = h.sockets[1];
  ws2.open();

  // Server answers auth with snapshot at rev 7, then answers pull(5) with updates [6, 7].
  ws2.receive({ type: 'snapshot', generation: 1, revision: 7, editable: true, reason: null, client_id: 'cid-r2', text: 'hello world!' });
  ws2.receive({
    type: 'updates',
    revision: 7,
    entries: [
      { revision: 6, origin_client_id: null, changes: [{ from: 5, to: 5, insert: ' world' }] },
      { revision: 7, origin_client_id: null, changes: [{ from: 11, to: 11, insert: '!' }] },
    ],
  });
  // Document stays exact without RangeError or double-application!
  assert.equal(h.getDoc(), 'hello world!');
  assert.equal(h.getSyncedDoc(), 'hello world!');
  assert.equal(h.controller.confirmedRevision, 7);

  // Now simulate a revision gap (rev 9 arrives while confirmedRevision is 7, missing rev 8).
  ws2.receive({
    type: 'updates',
    revision: 9,
    entries: [
      { revision: 9, origin_client_id: null, changes: [{ from: 0, to: 0, insert: 'GAP' }] },
    ],
  });
  // Must NOT apply gapped entry; must request fresh snapshot!
  assert.equal(h.getDoc(), 'hello world!');
  assert.equal(h.controller.awaitingSnapshot, true);
  const snapPulls = ws2.sent.filter((m) => m.type === 'pull' && m.snapshot === true);
  assert.equal(snapPulls.length, 1);
});

test('F-060-EVT-31 (Sentinel P1 #2 + D-INTERFACES rev 2.1): refusal pull(snapshot:true) ignores late updates until fresh snapshot arrives and unwedges cleanly', () => {
  // mutant: M2_apply_updates_while_awaiting_snapshot
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_ref1');
  const ws = h.sockets[0];
  ws.open();
  ws.receive({ type: 'snapshot', generation: 1, revision: 2, editable: true, reason: null, client_id: 'cid-ref-1', text: 'base' });
  h.localEdit({ from: 4, to: 4, insert: ' bad' });
  ws.receive({ type: 'error', code: 1005, reason: 'conflict modal active' });
  assert.equal(h.controller.awaitingSnapshot, true);

  // Late in-flight updates arriving while awaitingSnapshot MUST be ignored (no corruption).
  ws.receive({
    type: 'updates',
    revision: 3,
    entries: [{ revision: 3, origin_client_id: null, changes: [{ from: 0, to: 0, insert: 'LATE:' }] }],
  });
  assert.equal(h.controller.awaitingSnapshot, true);
  assert.equal(h.getDoc(), 'base');

  // Fresh snapshot from pull(snapshot:true) arrives -> client unwedges and accepts edits!
  ws.receive({ type: 'snapshot', generation: 1, revision: 3, editable: true, reason: null, client_id: 'cid-ref-2', text: 'LATE:base' });
  assert.equal(h.controller.awaitingSnapshot, false);
  assert.equal(h.getDoc(), 'LATE:base');
  h.localEdit({ from: 9, to: 9, insert: '!' });
  assert.equal(ws.sent.filter((m) => m.type === 'push').length, 2);
});

test('F-060-EVT-24 / S-WEB-96 (Sentinel P2 #4): reconnect snapshot preserves unconfirmed local edits in Unsent text panel', () => {
  // mutant: M4_discard_unsent_on_reconnect_snapshot
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_uns1');
  const ws1 = h.sockets[0];
  ws1.open();
  ws1.receive({ type: 'snapshot', generation: 1, revision: 10, editable: true, reason: null, client_id: 'cid-u1', text: 'orig' });

  // Disconnect and type locally before reconnect completes.
  ws1.close(1006, 'network drop');
  h.localEdit({ from: 4, to: 4, insert: ' offline-edit' });
  h.runReconnectTimer();
  const ws2 = h.sockets[1];
  ws2.open();

  // Server answers auth with a plain snapshot (NOT a reset message).
  ws2.receive({ type: 'snapshot', generation: 1, revision: 12, editable: true, reason: null, client_id: 'cid-u2', text: 'server-text' });
  assert.equal(h.getDoc(), 'server-text');
  assert.equal(h.unsentPanels.length, 1);
  assert.equal(h.unsentPanels[0].text, ' offline-edit');
  assert.match(h.unsentPanels[0].reason, /snapshot|reconnect/i);
});

test('F-060-EVT-11 / D-INTERFACES rev 2.1: 1001 error followed by separate updates message rebases cleanly and deduplicates pull echo', () => {
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_1001');
  const ws = h.sockets[0];
  ws.open();
  ws.receive({ type: 'snapshot', generation: 1, revision: 4, editable: true, reason: null, client_id: 'cid-1001', text: 'ab' });
  h.localEdit({ from: 2, to: 2, insert: 'c' });

  // Server sends 1001 WITHOUT inline entries, immediately followed by updates([rev 5]).
  ws.receive({ type: 'error', code: 1001, reason: 'revision mismatch', actual_revision: 5 });
  ws.receive({
    type: 'updates',
    revision: 5,
    entries: [{ revision: 5, origin_client_id: null, changes: [{ from: 0, to: 0, insert: 'Z' }] }],
  });
  // Duplicate updates([rev 5]) arriving from client pull must be safely filtered.
  ws.receive({
    type: 'updates',
    revision: 5,
    entries: [{ revision: 5, origin_client_id: null, changes: [{ from: 0, to: 0, insert: 'Z' }] }],
  });
  assert.equal(h.getDoc(), 'Zabc');
  assert.equal(h.getSyncedDoc(), 'Zab');
  const pushes = ws.sent.filter((m) => m.type === 'push');
  assert.equal(pushes.length, 2);
  assert.deepEqual(pushes[1], {
    type: 'push',
    base_revision: 5,
    client_id: 'cid-1001',
    changes: [{ from: 3, to: 3, insert: 'c' }],
  });
});

test('EVT-23 / EVT-24 / UBI-36: reconnect uses fresh client_id and pulls last confirmed revision; behind reset preserves unsent text', () => {
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_05');
  const ws1 = h.sockets[0];
  ws1.open();
  ws1.receive({
    type: 'snapshot',
    generation: 1,
    revision: 20,
    editable: true,
    reason: null,
    client_id: 'cid-first',
    text: 'line1',
  });

  // Abnormal close while user makes an unsent edit.
  ws1.close(1006, 'network drop');
  h.localEdit({ from: 5, to: 5, insert: '\nline2' });
  h.runReconnectTimer();

  assert.equal(h.sockets.length, 2);
  const ws2 = h.sockets[1];
  assert.notEqual(h.controller.clientId, 'cid-first');
  ws2.open();
  assert.deepEqual(ws2.sent, [
    { type: 'auth', secret: 'secret_05' },
    { type: 'pull', revision: 20 },
  ]);

  // Server answers with reset reason "behind" -> dropped unsent text goes to Unsent text panel!
  ws2.receive({
    type: 'reset',
    reason: 'behind',
    snapshot: {
      generation: 1,
      revision: 99,
      editable: true,
      reason: null,
      client_id: 'cid-reset-99',
      text: 'fresh server doc',
    },
  });
  assert.equal(h.getDoc(), 'fresh server doc');
  assert.equal(h.controller.clientId, 'cid-reset-99');
  assert.equal(h.unsentPanels.length, 1);
  assert.equal(h.unsentPanels[0].reason, 'behind');
  assert.equal(h.unsentPanels[0].text, '\nline2');
});

test('EVT-18 / AD-11: closed message drops secret from memory and disables editing with Open a new link notice', () => {
  const h = createCollabHarness();
  h.controller.startWithSecret('secret_06');
  const ws = h.sockets[0];
  ws.open();
  ws.receive({
    type: 'snapshot',
    generation: 1,
    revision: 1,
    editable: true,
    reason: null,
    client_id: 'cid-live',
    text: 'hello',
  });
  assert.equal(h.controller.hasSecret(), true);

  ws.receive({ type: 'closed', reason: 'document over 1 MiB' });
  // Follow-up WS close frame with generic reason must NOT overwrite the closed reason (F-060-EVT-19).
  ws.close(4002, 'session closed');
  assert.equal(h.controller.hasSecret(), false);
  assert.equal(h.isEditable(), false);
  assert.equal(h.controller.canSendCommand(), false);
  assert.match(h.statuses.at(-1), /document over 1 MiB/);
  assert.match(h.statuses.at(-1), /Open a new link/);
  assert.match(h.notices.at(-1), /document over 1 MiB/);
});

test('A-25 / UBI-02 / UBI-24 / UBI-32 / UBI-33: static security, XSS, storage, CDN, size, and control-byte gates', () => {
  const srcFiles = ['index.html', 'app.js', 'protocol.js', 'app.css'];
  const forbiddenInSource = [
    /\binnerHTML\b/,
    /\bouterHTML\b/,
    /\binsertAdjacentHTML\b/,
    /\bdocument\.write\b/,
    /\beval\s*\(/,
    /\bnew\s+Function\b/,
    /addEventListener\s*\(\s*['"]message['"]/,
    /https?:\/\//,
    /\blocalStorage\b/,
    /\bsessionStorage\b/,
    /\bdocument\.cookie\b/,
  ];

  // Note: ws.addEventListener('message', ...) is WebSocket, NOT window.addEventListener('message', ...);
  // check window/globalThis postMessage listeners specifically plus all XSS sinks.
  for (const fname of srcFiles) {
    const content = fs.readFileSync(path.join(SRC, fname), 'utf8');
    for (const pattern of forbiddenInSource) {
      if (pattern.source.includes('message') && fname === 'protocol.js') {
        assert.doesNotMatch(content, /(?:window|globalThis|self)\.addEventListener\s*\(\s*['"]message['"]/, `${fname} must not listen to window message`);
        continue;
      }
      assert.doesNotMatch(content, pattern, `${fname} matched forbidden pattern ${pattern}`);
    }
  }

  // Dist files exist, are ASCII/UTF-8 with zero C0 control bytes, no CDN URLs, and app.js < 500 KB.
  for (const name of ['index.html', 'app.js', 'app.css']) {
    const p = path.join(DIST, name);
    assert.ok(fs.existsSync(p), `missing dist/${name}`);
    const raw = fs.readFileSync(p);
    const text = raw.toString('utf8');
    assert.ok(text.endsWith('\n'), `dist/${name} must end with newline`);
    for (let i = 0; i < raw.length; i += 1) {
      const b = raw[i];
      const bad = (b < 0x20 && b !== 0x09 && b !== 0x0a && b !== 0x0d) || b === 0x7f;
      assert.equal(bad, false, `dist/${name} contains C0 control byte 0x${b.toString(16)} at ${i}`);
    }
    if (name === 'app.js') {
      assert.ok(raw.length < 500 * 1024, `dist/app.js (${raw.length} bytes) exceeds 500 KB pre-commit limit`);
      assert.doesNotMatch(text, /cdn\.|unpkg\.com|jsdelivr\.net|esm\.sh/, 'dist/app.js must not reference any CDN');
    }
  }

  // HTML CSP nonce meta, no inline script/style, required accessible landmarks & live regions (UBI-25/26/33).
  const html = fs.readFileSync(path.join(DIST, 'index.html'), 'utf8');
  assert.match(html, /<meta name="csp-nonce" content="__CSP_NONCE__">/);
  assert.match(html, /<link rel="stylesheet" href="\/app\.css">/);
  assert.match(html, /<script defer src="\/app\.js"><\/script>/);
  assert.doesNotMatch(html, /<style[\s>]/i, 'no inline <style> in index.html');
  assert.doesNotMatch(html, /<script(?![^>]*\bsrc=)/i, 'no inline <script> in index.html');
  assert.doesNotMatch(html, /\sstyle=/i, 'no inline style= attributes in index.html');
  assert.match(html, /id="connection-status"[^>]*role="status"[^>]*aria-live="polite"[^>]*aria-label="Connection status"[^>]*tabindex="0"/);
  assert.match(html, /id="readonly-notice"[^>]*role="status"[^>]*aria-live="assertive"[^>]*aria-label="Read-only notice"[^>]*tabindex="0"/);
  assert.match(html, /id="unsent-panel"[^>]*aria-label="Unsent text"/);
  assert.match(html, /id="btn-undo"[^>]*aria-label="Undo"/);
  assert.match(html, /id="btn-redo"[^>]*aria-label="Redo"/);
  assert.match(html, /id="btn-save"[^>]*aria-label="Save"/);

  // CSS high-contrast (>= 7:1), forced-colors, and reduced-motion rules (OPT-04, OPT-05).
  const css = fs.readFileSync(path.join(DIST, 'app.css'), 'utf8');
  assert.match(css, /prefers-contrast:\s*more/);
  assert.match(css, /forced-colors:\s*active/);
  assert.match(css, /prefers-reduced-motion:\s*reduce/);

  // package.json has exact pinned versions (no ^ or ~).
  const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, 'package.json'), 'utf8'));
  for (const section of ['dependencies', 'devDependencies']) {
    for (const [dep, ver] of Object.entries(pkg[section] || {})) {
      assert.match(ver, /^\d+\.\d+\.\d+$/, `${dep} must be exact-pinned, got ${ver}`);
    }
  }
});

test('Offline reproducibility: node scripts/build.mjs --check matches committed dist/* byte-for-byte', () => {
  const out = execFileSync(process.execPath, [path.join(ROOT, 'scripts', 'build.mjs'), '--check'], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  assert.match(out, /build check OK/);
});

test('Helper sanity: changeSetToWireChanges, formatUnsentUpdates, newClientId', () => {
  const cs = ChangeSet.of([{ from: 0, to: 3, insert: 'abc' }, { from: 5, to: 5, insert: '!' }], 10);
  assert.deepEqual(changeSetToWireChanges(cs), [
    { from: 0, to: 3, insert: 'abc' },
    { from: 5, to: 5, insert: '!' },
  ]);
  assert.equal(formatUnsentUpdates([{ changes: cs }]), 'abc\n!');
  const id1 = newClientId();
  const id2 = newClientId();
  assert.notEqual(id1, id2);
  assert.match(id1, /^web-/);
});
