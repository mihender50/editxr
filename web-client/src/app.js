/**
 * Browser entrypoint for editxr --web static client (F-060, D5).
 * Bundles CodeMirror 6 + @codemirror/lang-markdown + @codemirror/collab offline.
 * No CDN, no inline scripts/styles, no browser undo stack, no cookie/storage persistence.
 */
import { ChangeSet, Compartment, EditorState, Text } from '@codemirror/state';
import { EditorView, drawSelection, highlightActiveLine, keymap, lineNumbers } from '@codemirror/view';
import { defaultKeymap } from '@codemirror/commands';
import { LanguageSupport, defaultHighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { markdownKeymap, markdownLanguage } from '@codemirror/lang-markdown';
import { collab, getSyncedVersion, receiveUpdates, sendableUpdates } from '@codemirror/collab';
import {
  WebSessionController,
  exchangeToken,
  extractAndClearToken,
  wireChangesToChangeSpecs,
} from './protocol.js';

function readCspNonce() {
  const meta = document.querySelector('meta[name="csp-nonce"]');
  if (!meta) {
    return '';
  }
  const value = meta.getAttribute('content') || '';
  if (!value || value === '__CSP_NONCE__') {
    return '';
  }
  return value;
}

function buildWsUrl() {
  const scheme = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${scheme}//${window.location.host}/ws`;
}

function main() {
  const editorMount = document.getElementById('editor');
  const statusEl = document.getElementById('connection-status');
  const readonlyEl = document.getElementById('readonly-notice');
  const unsentPanel = document.getElementById('unsent-panel');
  const unsentReasonEl = document.getElementById('unsent-reason');
  const unsentTextEl = document.getElementById('unsent-text');
  const btnUndo = document.getElementById('btn-undo');
  const btnRedo = document.getElementById('btn-redo');
  const btnSave = document.getElementById('btn-save');
  const btnDismissUnsent = document.getElementById('btn-dismiss-unsent');

  const collabCompartment = new Compartment();
  const editableCompartment = new Compartment();
  const cspNonce = readCspNonce();

  let controller = null;
  let applyingRemote = false;
  let syncedDoc = Text.empty;

  const commandKeymap = keymap.of([
    {
      key: 'Mod-z',
      preventDefault: true,
      run: () => {
        if (controller) {
          controller.sendCommand('undo');
        }
        return true;
      },
    },
    {
      key: 'Mod-Shift-z',
      preventDefault: true,
      run: () => {
        if (controller) {
          controller.sendCommand('redo');
        }
        return true;
      },
    },
    {
      key: 'Mod-y',
      preventDefault: true,
      run: () => {
        if (controller) {
          controller.sendCommand('redo');
        }
        return true;
      },
    },
    {
      key: 'Mod-s',
      preventDefault: true,
      run: () => {
        if (controller) {
          controller.sendCommand('save');
        }
        return true;
      },
    },
  ]);

  // Intercept browser context-menu / mobile historyUndo and historyRedo (AD-4, UBI-16).
  const historyInputGuard = EditorView.domEventHandlers({
    beforeinput(event) {
      if (event.inputType === 'historyUndo') {
        event.preventDefault();
        if (controller) {
          controller.sendCommand('undo');
        }
        return true;
      }
      if (event.inputType === 'historyRedo') {
        event.preventDefault();
        if (controller) {
          controller.sendCommand('redo');
        }
        return true;
      }
      return false;
    },
  });

  // Note: defaultKeymap without history() and without indentWithTab so Tab leaves the editor (UBI-25).
  const baseExtensions = [
    EditorState.lineSeparator.of('\n'),
    EditorView.contentAttributes.of({ 'aria-label': 'Markdown document editor' }),
    lineNumbers(),
    highlightActiveLine(),
    drawSelection(),
    new LanguageSupport(markdownLanguage),
    syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
    commandKeymap,
    keymap.of([...markdownKeymap, ...defaultKeymap]),
    historyInputGuard,
    EditorView.updateListener.of((update) => {
      if (!applyingRemote && update.docChanged && controller) {
        controller.onLocalDocChanged();
      }
    }),
    editableCompartment.of([
      EditorView.editable.of(false),
      EditorState.readOnly.of(true),
    ]),
    collabCompartment.of(collab({ startVersion: 0 })),
  ];

  if (cspNonce) {
    baseExtensions.push(EditorView.cspNonce.of(cspNonce));
  }

  const view = new EditorView({
    state: EditorState.create({
      doc: '',
      extensions: baseExtensions,
    }),
    parent: editorMount,
  });

  function setStatus(text) {
    statusEl.textContent = text;
  }

  function setReadonlyNotice(reason) {
    if (reason) {
      readonlyEl.textContent = reason;
      readonlyEl.hidden = false;
    } else {
      readonlyEl.textContent = '';
      readonlyEl.hidden = true;
    }
  }

  function showUnsentText(text, reason) {
    unsentReasonEl.textContent = reason || '';
    unsentTextEl.value = text || '';
    unsentPanel.hidden = false;
  }

  function setEditable(isEditable) {
    view.dispatch({
      effects: editableCompartment.reconfigure([
        EditorView.editable.of(isEditable),
        EditorState.readOnly.of(!isEditable),
      ]),
    });
  }

  function updateCommands() {
    const enabled = Boolean(controller && controller.canSendCommand());
    btnUndo.disabled = !enabled;
    btnRedo.disabled = !enabled;
    btnSave.disabled = !enabled;
  }

  controller = new WebSessionController({
    crypto: window.crypto,
    createWebSocket: () => new window.WebSocket(buildWsUrl()),
    setStatus,
    setReadonlyNotice,
    showUnsentText,
    setEditable,
    updateCommands,
    getDocText: () => syncedDoc.toString(),
    getSyncedVersion: () => getSyncedVersion(view.state),
    getSendableUpdates: () => sendableUpdates(view.state),
    applySnapshot: ({ text, revision, clientId, editable }) => {
      applyingRemote = true;
      try {
        syncedDoc = Text.of(text.split('\n'));
        // Step 1: unmount old collab field while replacing document so no unconfirmed
        // update is recorded for the snapshot replacement (AD-3 rule 3, UBI-38).
        view.dispatch({
          changes: { from: 0, to: view.state.doc.length, insert: text },
          effects: collabCompartment.reconfigure([]),
        });
        // Step 2: mount fresh collab field at the exact snapshot revision & client_id.
        view.dispatch({
          effects: [
            collabCompartment.reconfigure(collab({ startVersion: revision, clientID: clientId })),
            editableCompartment.reconfigure([
              EditorView.editable.of(editable),
              EditorState.readOnly.of(!editable),
            ]),
          ],
        });
      } finally {
        applyingRemote = false;
      }
    },
    applyRemoteUpdates: (entries) => {
      applyingRemote = true;
      try {
        let nextSynced = syncedDoc;
        const cmUpdates = [];
        for (const entry of entries) {
          const specs = wireChangesToChangeSpecs(entry.changes);
          const changeSet = ChangeSet.of(specs, nextSynced.length);
          nextSynced = changeSet.apply(nextSynced);
          cmUpdates.push({
            changes: changeSet,
            clientID: entry.origin_client_id || 'server',
          });
        }
        view.dispatch(receiveUpdates(view.state, cmUpdates));
        syncedDoc = nextSynced;
      } finally {
        applyingRemote = false;
      }
    },
  });

  btnUndo.addEventListener('click', () => controller.sendCommand('undo'));
  btnRedo.addEventListener('click', () => controller.sendCommand('redo'));
  btnSave.addEventListener('click', () => controller.sendCommand('save'));
  btnDismissUnsent.addEventListener('click', () => {
    unsentTextEl.value = '';
    unsentReasonEl.textContent = '';
    unsentPanel.hidden = true;
    view.focus();
  });

  window.addEventListener('pagehide', () => {
    controller.dispose();
  });

  updateCommands();

  // Extract and clear #t=<token> BEFORE any network call (A-21 / EVT-06).
  let token = extractAndClearToken(window.location, window.history);
  if (!token) {
    setStatus('No session token — Open a new link from editxr');
    setReadonlyNotice('Missing one-time token. Run "Web: Show browser link" in editxr.');
    return;
  }

  setStatus('Exchanging session token...');
  const pendingToken = token;
  token = null;

  exchangeToken(window.fetch.bind(window), pendingToken)
    .then((result) => {
      if (!result.ok) {
        setStatus(`Session unavailable (${result.status})`);
        setReadonlyNotice(result.reason);
        updateCommands();
        return;
      }
      controller.startWithSecret(result.secret);
    })
    .catch(() => {
      setStatus('Connection failed — Open a new link from editxr');
      setReadonlyNotice('Could not reach the local editxr server.');
      updateCommands();
    });
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', main, { once: true });
} else {
  main();
}
