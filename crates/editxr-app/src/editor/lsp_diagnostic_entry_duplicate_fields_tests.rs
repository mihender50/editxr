//! Slice-local DIE-01..03 contracts; raw publishDiagnostics notifications and no live server.
use super::*;
use std::cell::Cell;

const URI: &str = "file:///die.md";
const LINE0: &str = "a😀bc";
const LINE1: &str = "second";
const START: &str = r#"{"start":{"line":0,"character":1}}"#;

fn item_at(line: u32, character: u32, severity: u8, message: &str) -> String {
    format!(
        r#"{{"range":{{"start":{{"line":{line},"character":{character}}}}},"severity":{severity},"message":"{message}"}}"#
    )
}

fn item(message: &str) -> String {
    item_at(0, 1, 2, message)
}

fn notification(params: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{{params}}}}}"#
    )
}

fn params(items: &[String]) -> String {
    format!(
        r#""uri":"{URI}","version":0,"diagnostics":[{}]"#,
        items.join(",")
    )
}

fn feed(client: &mut LspClient, fields: &str, lookups: &Cell<usize>) -> Option<String> {
    client.handle_incoming_json(
        &notification(fields),
        Some(Path::new("/die.md")),
        BufferRevision::default(),
        |row| {
            lookups.set(lookups.get() + 1);
            match row {
                0 => Some(LINE0.to_owned()),
                1 => Some(LINE1.to_owned()),
                _ => None,
            }
        },
    )
}

fn seeded() -> LspClient {
    let mut client = LspClient::new();
    client.state = LspSessionState::Ready;
    client.active_uri = Some(URI.to_owned());
    client.opened_uri = Some(URI.to_owned());
    client.last_synced_revision = Some(BufferRevision::default());
    assert!(feed(&mut client, &params(&[item("seed")]), &Cell::new(0)).is_some());
    assert_eq!(messages(&client), ["seed"]);
    client
}

fn messages(client: &LspClient) -> Vec<String> {
    client
        .diagnostics
        .iter()
        .map(|d| d.message.clone())
        .collect()
}

fn projection(client: &LspClient) -> String {
    format!(
        "{:?}",
        (
            &client.diagnostics,
            client.diagnostics_revision,
            &client.last_status
        )
    )
}

fn diag(
    line: usize,
    col_utf8: usize,
    col_utf16: u32,
    severity: u8,
    message: &str,
) -> LspDiagnostic {
    LspDiagnostic {
        line,
        col_utf8,
        col_utf16,
        severity,
        message: message.to_owned(),
    }
}

/// One ambiguous item per case: each consumed key under plain and escaped decoded names, conflicting and
/// identical values, both orders, adjacent and nonadjacent. Every value is valid on its own, so a first-match
/// read accepts the item and coordinate checks cannot skip it for another reason.
fn duplicate_items() -> Vec<String> {
    let range_a = r#"{"start":{"line":0,"character":1},"end":{"line":0,"character":3}}"#.to_owned();
    let range_b = r#"{"start":{"line":0,"character":4}}"#.to_owned();
    let mut cases = Vec::new();
    for (key, escaped, first, second) in [
        ("range", r"\u0072ange", range_a, range_b),
        ("severity", r"sev\u0065rity", "2".to_owned(), "4".to_owned()),
        (
            "message",
            r"m\u0065ssage",
            "\"dup\"".to_owned(),
            "\"other\"".to_owned(),
        ),
    ] {
        let others: Vec<String> = [("range", START), ("severity", "2"), ("message", "\"dup\"")]
            .iter()
            .filter(|(name, _)| *name != key)
            .map(|(name, value)| format!("\"{name}\":{value}"))
            .collect();
        for (one, two) in [(key, key), (key, escaped), (escaped, key)] {
            for (a, b) in [(&first, &second), (&second, &first), (&first, &first)] {
                let lead = format!("\"{one}\":{a}");
                let repeat = format!("\"{two}\":{b}");
                let adjacent = [others.clone(), vec![lead.clone(), repeat.clone()]].concat();
                let apart = [vec![lead], others.clone(), vec![repeat]].concat();
                for fields in [adjacent, apart] {
                    cases.push(format!("{{{}}}", fields.join(",")));
                }
            }
        }
    }
    cases
}

// traceability: untraced - DIE-01 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M1 remove per-item uniqueness; M2 check only message; M5 line_lookup before the guard.
#[test]
fn die_01_duplicate_item_fields_skip_before_lookup() {
    let cases = duplicate_items();
    assert_eq!(cases.len(), 54);
    for bad in cases {
        let mut client = seeded();
        let lookups = Cell::new(0);
        let lone = feed(&mut client, &params(std::slice::from_ref(&bad)), &lookups);
        assert!(
            messages(&client).is_empty(),
            "DIE-01 lone ambiguous item accepted: {bad}"
        );
        assert_eq!(
            lookups.get(),
            0,
            "DIE-01 line_lookup ran for a lone ambiguous item: {bad}"
        );
        assert_eq!(lone.as_deref(), Some("LSP: 0 diagnostics"), "{bad}");
        let lookups = Cell::new(0);
        let items = [item("left"), bad.clone(), item("right")];
        let summary = feed(&mut client, &params(&items), &lookups);
        assert_eq!(
            messages(&client),
            ["left", "right"],
            "DIE-01 ambiguous item accepted between valid siblings: {bad}"
        );
        assert_eq!(summary.as_deref(), Some("LSP (2 diag): L1: left"), "{bad}");
        assert_eq!(
            lookups.get(),
            2,
            "DIE-01 only valid siblings looked up: {bad}"
        );
    }
}

// traceability: untraced - DIE-02 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M3 reject the whole notification on one bad item; M4 reject unknown duplicate keys.
#[allow(clippy::too_many_lines)]
#[test]
fn die_02_siblings_extensions_and_caps() {
    let mut client = seeded();
    // Several malformed siblings around valid ones: server order, exact fields and summary are kept.
    let bad_range = format!(
        r#"{{"range":{START},"message":"bad range","range":{{"start":{{"line":1,"character":0}}}}}}"#
    );
    let bad_severity =
        format!(r#"{{"severity":1,"range":{START},"sev\u0065rity":3,"message":"bad severity"}}"#);
    let bad_message =
        format!(r#"{{"range":{START},"message":"bad message","message":"bad message"}}"#);
    let items = [
        bad_range.clone(),
        item_at(1, 2, 3, "left"),
        bad_severity,
        bad_message,
        item_at(0, 3, 1, "right"),
        bad_range.clone(),
    ];
    let lookups = Cell::new(0);
    assert_eq!(
        feed(&mut client, &params(&items), &lookups),
        Some("LSP (2 diag): L2: left".to_owned()),
        "DIE-02 valid siblings survive several ambiguous items"
    );
    assert_eq!(
        client.diagnostics,
        vec![diag(1, 2, 2, 3, "left"), diag(0, 5, 3, 1, "right")]
    );
    assert_eq!(lookups.get(), 2);

    // Repeated unknown item extensions (and nested consumed-looking names) stay opaque; unique escaped
    // consumed names decode and are accepted.
    let extensions = format!(
        r#"{{"range":{START},"data":1,"data":2,"tags":[1],"tags":[2],"code":"a","code":"b","relatedInformation":{{"message":1,"message":2}},"severity":2,"message":"ext"}}"#
    );
    let escaped = format!(r#"{{"\u0072ange":{START},"sev\u0065rity":4,"m\u0065ssage":"escaped"}}"#);
    assert_eq!(
        feed(&mut client, &params(&[extensions, escaped]), &Cell::new(0)),
        Some("LSP (2 diag): L1: ext".to_owned()),
        "DIE-02 opaque duplicate extensions never suppress a valid item"
    );
    assert_eq!(
        client.diagnostics,
        vec![diag(0, 1, 1, 2, "ext"), diag(0, 1, 1, 4, "escaped")]
    );

    // Retained diagnostics are capped at MAX_LSP_DIAGNOSTICS; a skipped item does not consume retained capacity (R1089-661-LDCP-01).
    let valid = |n: usize| (0..n).map(|i| item(&format!("v{i}"))).collect::<Vec<_>>();
    let lead_bad = |n: usize| [vec![bad_range.clone()], valid(n)].concat();
    for (items, kept, label) in [
        (
            lead_bad(MAX_LSP_DIAGNOSTICS - 1),
            MAX_LSP_DIAGNOSTICS - 1,
            "bad + limit-1",
        ),
        (
            lead_bad(MAX_LSP_DIAGNOSTICS),
            MAX_LSP_DIAGNOSTICS,
            "bad + limit",
        ),
        (valid(MAX_LSP_DIAGNOSTICS), MAX_LSP_DIAGNOSTICS, "limit"),
        (
            [valid(MAX_LSP_DIAGNOSTICS), vec![bad_range.clone()]].concat(),
            MAX_LSP_DIAGNOSTICS,
            "limit + bad",
        ),
        (
            [valid(MAX_LSP_DIAGNOSTICS - 1), vec![bad_range.clone()]].concat(),
            MAX_LSP_DIAGNOSTICS - 1,
            "limit-1 + bad at the boundary",
        ),
    ] {
        assert!(
            feed(&mut client, &params(&items), &Cell::new(0)).is_some(),
            "{label}"
        );
        assert_eq!(
            client.diagnostics.len(),
            kept,
            "DIE-02 cap accounting: {label}"
        );
        let expected: Vec<String> = (0..kept).map(|i| format!("v{i}")).collect();
        assert_eq!(
            messages(&client),
            expected,
            "DIE-02 retained order: {label}"
        );
    }

    // Compatibility controls for unique items (already green before the guard): missing end, Unicode
    // columns, severity clamp/default, missing message and clipping.
    let long = "x".repeat(MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES + 40);
    let items = [
        item_at(0, 3, 2, "unicode"),
        format!(r#"{{"range":{START},"severity":9,"message":"clamped"}}"#),
        format!(r#"{{"range":{START},"severity":0,"message":"floor"}}"#),
        format!(r#"{{"range":{START},"message":"default"}}"#),
        format!(r#"{{"range":{START},"severity":"high","message":"odd"}}"#),
        format!(r#"{{"range":{START},"severity":3}}"#),
        format!(r#"{{"range":{START},"message":"{long}"}}"#),
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":3}},"message":"ended"}"#
            .to_owned(),
    ];
    assert!(feed(&mut client, &params(&items), &Cell::new(0)).is_some());
    assert_eq!(
        client.diagnostics,
        vec![
            diag(0, 5, 3, 2, "unicode"),
            diag(0, 1, 1, 4, "clamped"),
            diag(0, 1, 1, 1, "floor"),
            diag(0, 1, 1, 1, "default"),
            diag(0, 1, 1, 1, "odd"),
            diag(0, 1, 1, 3, ""),
            diag(
                0,
                1,
                1,
                1,
                &sanitize_lsp_text(&long, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES)
            ),
            diag(0, 1, 1, 1, "ended"),
        ]
    );
}

fn pending(client: &LspClient) -> String {
    format!(
        "{:?}",
        (
            &client.pending_hover,
            &client.pending_definition,
            &client.pending_symbols,
            &client.definition_result,
            &client.symbols_result,
            &client.hover,
            &client.sent_messages
        )
    )
}

fn seed_pending(client: &mut LspClient) {
    let now = Instant::now();
    let revision = BufferRevision::default();
    client.pending_hover = Some(PendingHover {
        request_id: 401,
        uri: URI.to_owned(),
        revision,
        row: 0,
        col_utf8: 1,
        col_utf16: 1,
        requested_at: now,
    });
    client.pending_symbols = Some(PendingSymbols {
        request_id: 403,
        uri: URI.to_owned(),
        revision,
        server_generation: 0,
        document_generation: 0,
        line_count: 2,
        requested_at: now,
    });
    client.hover = Some(LspHoverCard {
        revision,
        row: 0,
        col_utf8: 1,
        col_utf16: 1,
        lines: vec!["kept hover".to_owned()],
    });
}

fn canonical(app: &super::super::EditorApp) -> String {
    format!(
        "{:?}",
        (
            app.document_bytes(),
            app.editor_state.document.history().clone(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            app.editor_state.document.is_clean(),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.tabs.active,
            app.tabs.parked.len()
        )
    )
}

// traceability: untraced - DIE-03 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M1 remove per-item uniqueness (all-skipped clear and F8 count); M3 whole-notification refusal.
#[test]
fn die_03_params_identity_and_clear_controls() {
    let bad = format!(r#"{{"range":{START},"message":"dup","m\u0065ssage":"dup"}}"#);
    let mixed = [item("left"), bad.clone(), item("right")];
    // Whole-update refusals are unchanged (already green before the guard): params duplicate, stale
    // URI/version, handshake, failed and unsynced sessions keep the previous projection without lookups.
    let mut client = seeded();
    seed_pending(&mut client);
    let outstanding = pending(&client);
    let refusals = [
        format!(r#"{},"diagnostics":[]"#, params(&mixed)),
        params(&mixed).replace(URI, "file:///foreign.md"),
        params(&mixed).replace("\"version\":0", "\"version\":1"),
    ];
    for fields in &refusals {
        let before = projection(&client);
        let lookups = Cell::new(0);
        assert_eq!(feed(&mut client, fields, &lookups), None, "{fields}");
        assert_eq!(projection(&client), before, "{fields}");
        assert_eq!(lookups.get(), 0, "{fields}");
    }
    for state in [
        LspSessionState::Initializing {
            init_request_id: 1,
            started_at: Instant::now(),
        },
        LspSessionState::Failed,
    ] {
        client.state = state;
        let before = projection(&client);
        assert_eq!(feed(&mut client, &params(&mixed), &Cell::new(0)), None);
        assert_eq!(projection(&client), before);
    }
    client.state = LspSessionState::Ready;
    client.unsynced_revision = Some(BufferRevision::default());
    let before = projection(&client);
    assert_eq!(feed(&mut client, &params(&mixed), &Cell::new(0)), None);
    assert_eq!(projection(&client), before);
    client.unsynced_revision = None;
    assert_eq!(
        pending(&client),
        outstanding,
        "DIE-03 refusals keep requests"
    );

    // A valid update whose only item is ambiguous clears like an empty update.
    assert_eq!(messages(&client), ["seed"]);
    assert_eq!(
        feed(
            &mut client,
            &params(std::slice::from_ref(&bad)),
            &Cell::new(0)
        ),
        Some("LSP: 0 diagnostics".to_owned()),
        "DIE-03 all-skipped update clears"
    );
    assert!(client.diagnostics.is_empty());
    assert_eq!(client.diagnostics_revision, Some(BufferRevision::default()));
    assert!(feed(&mut client, &params(&[item("again")]), &Cell::new(0)).is_some());
    assert_eq!(
        feed(&mut client, &params(&[]), &Cell::new(0)),
        Some("LSP: 0 diagnostics".to_owned())
    );
    assert!(client.diagnostics.is_empty());
    assert_eq!(pending(&client), outstanding, "DIE-03 clears keep requests");

    // Editor display/navigation through the real client feed: F8 visits only the valid siblings.
    let (mut app, _dir) = super::super::tests::create_test_app(&format!("{LINE0}\n{LINE1}\n"));
    app.lsp_client = seeded();
    seed_pending(&mut app.lsp_client);
    let before = canonical(&app);
    let outstanding = pending(&app.lsp_client);
    let disk_path = app.session.resolved_path().to_path_buf();
    let disk = std::fs::read(&disk_path).unwrap();
    let items = [
        item_at(1, 1, 1, "left"),
        r#"{"range":{"start":{"line":1,"character":2}},"message":"dup","severity":2,"message":"dup"}"#
            .to_owned(),
        item_at(1, 4, 3, "right"),
    ];
    assert_eq!(
        feed(&mut app.lsp_client, &params(&items), &Cell::new(0)),
        Some("LSP (2 diag): L2: left".to_owned())
    );
    let revision = app.editor_state.document.revision();
    assert_eq!(app.lsp_client.diagnostics(revision).len(), 2);
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 1));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 1 of 2: error: left"),
        "DIE-03 F8 sees only the valid siblings"
    );
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 4));
    assert_eq!(
        app.notification.as_deref(),
        Some("Diagnostic 2 of 2: information: right")
    );
    app.handle_key("f8");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 1));
    assert_eq!(
        canonical(&app),
        before,
        "DIE-03 canonical document retained"
    );
    assert_eq!(pending(&app.lsp_client), outstanding);
    assert_eq!(std::fs::read(&disk_path).unwrap(), disk);
}
