//! SED-01..03 slice-local symbol entry ambiguity witnesses (Refs #661).
use super::*;

const URI: &str = "file:///sed.rs";
const RANGE: &str = r#"{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}"#;

fn json(raw: &str) -> JsonValue {
    JsonValue::parse(raw).expect("otherwise valid raw JSON")
}
fn symbol(name: &str) -> String {
    format!(r#"{{"name":"{name}","kind":12,"selectionRange":{RANGE}}}"#)
}
fn fields() -> Vec<(&'static str, String)> {
    vec![
        ("name", r#""bad""#.into()),
        ("kind", "12".into()),
        ("range", RANGE.into()),
        ("selectionRange", RANGE.into()),
        ("children", format!("[{}]", symbol("bad-child"))),
    ]
}
fn object(fields: &[(&str, String)]) -> String {
    format!(
        "{{{}}}",
        fields
            .iter()
            .map(|(k, v)| format!(r#""{k}":{v}"#))
            .collect::<Vec<_>>()
            .join(",")
    )
}
fn parse(raw: &str) -> (Vec<LspSymbolEntry>, bool) {
    parse_document_symbols(Some(&json(raw)), URI, 100).unwrap()
}
fn expected(name: &str, depth: usize) -> LspSymbolEntry {
    LspSymbolEntry {
        name: name.into(),
        kind: "fn",
        depth,
        line: 0,
        character: 0,
    }
}
fn surrounded(bad: &str) -> String {
    format!("[{},{bad},{}]", symbol("before"), symbol("after"))
}
fn survivors() -> (Vec<LspSymbolEntry>, bool) {
    (vec![expected("before", 1), expected("after", 1)], false)
}
fn escaped(key: &str) -> String {
    format!(r"\u{:04x}{}", key.as_bytes()[0], &key[1..])
}

// traceability: untraced - SED-01 decoded parent/location duplicate refusal, post-v1 slice (EX-661).
// mutant: M1 bypass guard; M2 permit identical decoded pairs: each publishes bad attribution.
#[test]
fn sed_01_decoded_duplicates_never_choose_a_value() {
    let location = format!(r#"{{"uri":"{URI}","range":{RANGE}}}"#);
    for (key, other) in [
        ("name", r#""other""#.to_owned()),
        ("kind", "13".into()),
        (
            "range",
            r#"{"start":{"line":1,"character":0},"end":{"line":1,"character":1}}"#.into(),
        ),
        (
            "selectionRange",
            r#"{"start":{"line":1,"character":0},"end":{"line":1,"character":1}}"#.into(),
        ),
        ("children", format!("[{}]", symbol("other-child"))),
        ("location", location.clone()),
    ] {
        let mut base = fields();
        if key == "location" {
            base.push(("location", location.clone()));
        }
        let original = base.iter().find(|(k, _)| *k == key).unwrap().1.clone();
        for (duplicate_name, value, reverse) in [
            (key.to_owned(), original.clone(), false),
            (key.to_owned(), other.clone(), false),
            (key.to_owned(), other.clone(), true),
            (escaped(key), original.clone(), false),
        ] {
            let mut pairs = base.clone();
            if reverse {
                pairs.iter_mut().find(|(k, _)| *k == key).unwrap().1 = value;
                pairs.push((&duplicate_name, original.clone()));
            } else {
                pairs.push((&duplicate_name, value));
            }
            let raw = object(&pairs);
            assert_eq!(
                parse(&surrounded(&raw)),
                survivors(),
                "SED-01 must drop node/subtree: {raw}"
            );
        }
    }
    for key in ["uri", "range"] {
        let initial = if key == "uri" {
            format!(r#""{URI}""#)
        } else {
            RANGE.into()
        };
        for spelling in [key.to_owned(), escaped(key)] {
            for value in [
                initial.clone(),
                if key == "uri" {
                    r#""file:///foreign.rs""#.into()
                } else {
                    r#"{"start":{"line":2,"character":0},"end":{"line":2,"character":1}}"#.into()
                },
            ] {
                let loc = object(&[
                    ("uri", format!(r#""{URI}""#)),
                    ("range", RANGE.into()),
                    (&spelling, value),
                ]);
                let raw = format!(r#"{{"name":"bad-flat","kind":12,"location":{loc}}}"#);
                assert_eq!(
                    parse(&surrounded(&raw)),
                    survivors(),
                    "SED-01 flat duplicate: {raw}"
                );
            }
        }
    }
}

// traceability: untraced - SED-02 unique/opaque extension and retained count/depth controls (EX-661).
// mutant: M3 reject repeated unconsumed extension keys; valid complete output disappears.
#[test]
fn sed_02_unique_extensions_and_boundaries() {
    let raw = format!(
        r#"[{{"name":"outer","kind":12,"selectionRange":{RANGE},"x":1,"x":2,"children":[{}]}},{{"name":"flat","kind":12,"location":{{"uri":"{URI}","range":{RANGE},"x":1,"x":1}}}}]"#,
        symbol("child")
    );
    assert_eq!(
        parse(&raw),
        (
            vec![
                expected("outer", 1),
                expected("child", 2),
                expected("flat", 1)
            ],
            false
        )
    );
    // Missing outer range is legacy-compatible; invalid unique kinds still display '?'.
    let raw = format!(
        r#"[{{"name":"unknown","kind":0,"selectionRange":{RANGE}}},{{"name":42,"selectionRange":{RANGE},"children":[{}]}},{{"name":"foreign","location":{{"uri":"file:///foreign.rs","range":{RANGE}}}}} ]"#,
        symbol("child")
    );
    let mut unknown = expected("unknown", 1);
    unknown.kind = "?";
    assert_eq!(parse(&raw), (vec![unknown, expected("child", 2)], false));
    let cluster = "e\u{301}";
    let unicode = format!(
        r#"[{{"name":"{}","selectionRange":{RANGE}}}]"#,
        cluster.repeat(65)
    );
    let mut clipped = expected(&cluster.repeat(64), 1);
    clipped.kind = "?";
    assert_eq!(parse(&unicode), (vec![clipped], false));
    let valid = (0..MAX_LSP_SYMBOLS)
        .map(|n| symbol(&format!("n{n}")))
        .collect::<Vec<_>>();
    let mut bad = fields();
    bad.push(("name", r#""other""#.into()));
    let at_cap = format!("[{},{}]", valid.join(","), object(&bad));
    let (entries, truncated) = parse(&at_cap);
    assert_eq!(
        entries,
        (0..MAX_LSP_SYMBOLS)
            .map(|n| expected(&format!("n{n}"), 1))
            .collect::<Vec<_>>()
    );
    assert!(
        !truncated,
        "an invalid duplicate node does not consume retained-entry credit"
    );
    assert!(parse(&format!("[{},{}]", valid.join(","), symbol("extra"))).1);
    let mut tree = symbol("too-deep");
    for _ in 0..MAX_LSP_SYMBOL_DEPTH {
        tree =
            format!(r#"{{"name":"level","kind":12,"selectionRange":{RANGE},"children":[{tree}]}}"#);
    }
    assert_eq!(
        parse(&format!("[{tree}]")),
        (
            (1..=MAX_LSP_SYMBOL_DEPTH)
                .map(|d| expected("level", d))
                .collect(),
            false
        )
    );
}

fn seed_pending_symbols(client: &mut LspClient, uri: &str, revision: BufferRevision, id: u64) {
    client.pending_symbols = Some(PendingSymbols {
        request_id: id,
        uri: uri.to_owned(),
        revision,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        line_count: 100,
        requested_at: Instant::now(),
    });
}

// traceability: untraced - SED-03 real feed preserves document/projections and drops ambiguous subtrees (EX-661).
// mutant: M4 recurse through children after dropping ambiguous parent; bad-child leaks into result.
#[test]
fn sed_03_atomic_refusal_and_followup() {
    let (mut app, _dir) = crate::editor::tests::create_test_app("alpha e\u{301}\n日本語\n");
    app.handle_key("!");
    app.handle_key("shift+right");
    let before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision(),
        app.editor_state.document.history().applied().len(),
        app.editor_state.document.history().redoable().len(),
        app.cursor_row,
        app.cursor_col,
        app.selection_anchor_row,
        app.selection_anchor_col,
        app.session.resolved_path().to_path_buf(),
    );
    let path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    let uri = file_uri_for(&path);
    let disk = std::fs::read(&path).unwrap();
    let client = &mut app.lsp_client;
    client.state = LspSessionState::Ready;
    client.active_uri = Some(uri.clone());
    client.last_synced_revision = Some(rev);
    let diag = format!(
        r#"{{"method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","version":{},"diagnostics":[{{"range":{RANGE},"message":"keep","severity":2}}]}}}}"#,
        rev.get()
    );
    assert!(client
        .handle_incoming_json(&diag, Some(&path), rev, |_| Some("alpha".into()))
        .is_some());
    let diagnostics = format!("{:?}", client.diagnostics(rev));
    let diag_rev = client.diagnostics_revision;
    client.pending_definition = Some(PendingDefinition {
        request_id: 900,
        uri: uri.clone(),
        revision: rev,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        workspace_root: path.parent().unwrap().into(),
        doc_path: path.clone(),
        requested_at: Instant::now(),
    });
    let pending = format!("{:?}", client.pending_definition);
    let sent = client.sent_messages().to_vec();
    for (id, result, expected_symbols) in [
        (
            77,
            surrounded(&object(&[
                ("name", r#""bad""#.into()),
                ("name", r#""bad""#.into()),
                ("selectionRange", RANGE.into()),
                ("children", format!("[{}]", symbol("bad-child"))),
            ])),
            survivors().0,
        ),
        (
            78,
            format!("[{}]", symbol("followup")),
            vec![expected("followup", 1)],
        ),
    ] {
        seed_pending_symbols(client, &uri, rev, id);
        let response = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
        assert!(client
            .handle_incoming_json(&response, Some(&path), rev, |_| None)
            .is_some());
        assert_eq!(
            client.take_symbols_result(),
            Some(LspSymbolsResult {
                revision: rev,
                symbols: expected_symbols,
                truncated: false
            })
        );
        assert_eq!(format!("{:?}", client.pending_definition), pending);
        assert_eq!(format!("{:?}", client.diagnostics(rev)), diagnostics);
        assert_eq!(client.diagnostics_revision, diag_rev);
        assert_eq!(client.sent_messages(), sent);
    }
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            app.editor_state.document.history().applied().len(),
            app.editor_state.document.history().redoable().len(),
            app.cursor_row,
            app.cursor_col,
            app.selection_anchor_row,
            app.selection_anchor_col,
            app.session.resolved_path().to_path_buf()
        ),
        before
    );
    assert_eq!(std::fs::read(path).unwrap(), disk);
}
