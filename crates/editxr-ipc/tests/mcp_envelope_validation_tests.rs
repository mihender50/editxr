//! MEV-01..05: top-level MCP envelope validation, virtual in-memory state only.
use editxr_document::{BufferRevision, History};
use editxr_ipc::capability::{AgentRole, CapabilityPolicy};
use editxr_ipc::json::JsonValue;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::transport::McpHandler;

fn server() -> McpServer<InMemoryControlService> {
    McpServer::with_policy(
        InMemoryControlService::new("# Fixture\n\nBody.\n", Some("ws-mev".into())),
        CapabilityPolicy::for_role(AgentRole::Admin),
    )
}
fn envelope() -> JsonValue {
    JsonValue::parse(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#).unwrap()
}
fn set(request: &mut JsonValue, key: &str, value: JsonValue) {
    let JsonValue::Object(fields) = request else {
        panic!("object fixture")
    };
    fields.retain(|(name, _)| name != key);
    fields.push((key.into(), value));
}
fn remove(request: &mut JsonValue, key: &str) {
    let JsonValue::Object(fields) = request else {
        panic!("object fixture")
    };
    fields.retain(|(name, _)| name != key);
}
fn dispatch(
    s: &mut McpServer<InMemoryControlService>,
    request: &JsonValue,
    text: bool,
) -> JsonValue {
    let response = if text {
        s.handle(&request.serialize())
    } else {
        s.dispatch(request)
    };
    JsonValue::parse(&response.expect("response required")).expect("valid response JSON")
}
fn invalid(response: &JsonValue, field: &str, id: &JsonValue) {
    assert_eq!(
        response
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32600),
        "{response:?}"
    );
    assert!(
        response
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(JsonValue::as_str)
            .is_some_and(|m| m.contains(field)),
        "missing named {field}: {response:?}"
    );
    assert_eq!(response.get("id"), Some(id));
}
fn mutation(tool: bool) -> JsonValue {
    let mut request = envelope();
    let args = JsonValue::parse(r#"{"workspace_id":"ws-mev","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"anc_start","affinity":"after"},"text":"CHANGED "}]}"#).unwrap();
    set(
        &mut request,
        "method",
        JsonValue::String(
            if tool {
                "tools/call"
            } else {
                "document.apply_transaction"
            }
            .into(),
        ),
    );
    let params = if tool {
        JsonValue::Object(vec![
            (
                "name".into(),
                JsonValue::String("document_apply_transaction".into()),
            ),
            ("arguments".into(), args),
        ])
    } else {
        args
    };
    set(&mut request, "params", params);
    request
}
fn snapshot(s: &McpServer<InMemoryControlService>) -> (Vec<u8>, BufferRevision, String, History) {
    (
        s.service().state.document.rope().to_bytes(),
        s.service().state.document.revision(),
        s.service().selection_state().unwrap(),
        s.service().state.document.history().clone(),
    )
}

// traceability: untraced - MEV-01 named version refusal before requests or notifications (EX-253).
// mutant: bypass the jsonrpc version guard.
#[test]
fn mev_01_version_refuses_before_notification_handling() {
    for text in [false, true] {
        for version in [
            None,
            Some(JsonValue::Null),
            Some(JsonValue::Bool(true)),
            Some(JsonValue::Number(2.0)),
            Some(JsonValue::String("1.0".into())),
            Some(JsonValue::String(String::new())),
        ] {
            for method in [
                "ping",
                "notifications/initialized",
                "initialized",
                "notifications/cancelled",
            ] {
                let mut s = server();
                let mut r = envelope();
                remove(&mut r, "jsonrpc");
                if let Some(v) = version.clone() {
                    set(&mut r, "jsonrpc", v);
                }
                set(&mut r, "method", JsonValue::String(method.into()));
                if method != "ping" {
                    remove(&mut r, "id");
                }
                let id = r.get("id").cloned().unwrap_or(JsonValue::Null);
                invalid(&dispatch(&mut s, &r, text), "jsonrpc", &id);
            }
        }
    }
}
fn duplicate_refuses(field: &str) {
    for text in [false, true] {
        for identical in [false, true] {
            for tool in [false, true] {
                let mut s = server();
                let before = snapshot(&s);
                let mut r = mutation(tool);
                let value = r.get(field).unwrap().clone();
                let JsonValue::Object(fields) = &mut r else {
                    unreachable!()
                };
                fields.push(("extension".into(), JsonValue::Bool(false)));
                fields.push((
                    field.into(),
                    if identical { value } else { JsonValue::Null },
                ));
                let response = if text {
                    let escaped = match field {
                        "jsonrpc" => r#""\u006asonrpc""#,
                        "id" => r#""\u0069d""#,
                        "method" => r#""m\u0065thod""#,
                        "params" => r#""p\u0061rams""#,
                        _ => unreachable!(),
                    };
                    let wire = r.serialize().replacen(&format!("\"{field}\""), escaped, 1);
                    JsonValue::parse(&s.handle(&wire).expect("duplicate response"))
                        .expect("valid JSON")
                } else {
                    dispatch(&mut s, &r, false)
                };
                assert_eq!(snapshot(&s), before, "duplicate {field} reached mutation");
                invalid(
                    &response,
                    field,
                    &if field == "id" {
                        JsonValue::Null
                    } else {
                        JsonValue::Number(7.0)
                    },
                );
            }
        }
    }
}
// traceability: untraced - MEV-02 duplicate version ambiguity refuses, even identical (EX-253).
// mutant: omit jsonrpc from the duplicate guard.
#[test]
fn mev_02_duplicate_jsonrpc_refuses() {
    duplicate_refuses("jsonrpc");
}
// traceability: untraced - MEV-02 duplicate ids never choose a winner (EX-253).
// mutant: omit id from the duplicate guard.
#[test]
fn mev_02_duplicate_id_refuses_with_null_id() {
    duplicate_refuses("id");
}
// traceability: untraced - MEV-02 duplicate method ambiguity refuses before execution (EX-253).
// mutant: omit method from the duplicate guard.
#[test]
fn mev_02_duplicate_method_refuses() {
    duplicate_refuses("method");
}
// traceability: untraced - MEV-02 duplicate params ambiguity refuses before execution (EX-253).
// mutant: omit params from the duplicate guard.
#[test]
fn mev_02_duplicate_params_refuses() {
    duplicate_refuses("params");
}

// traceability: untraced - MEV-03/04 invalid typed id is refused with null response id (EX-253).
// mutant: accept boolean, array or object ids.
#[test]
fn mev_03_invalid_id_shapes_refuse_with_null_id() {
    for text in [false, true] {
        for id in [
            JsonValue::Bool(false),
            JsonValue::Bool(true),
            JsonValue::Array(vec![]),
            JsonValue::Object(vec![]),
        ] {
            let mut s = server();
            let mut r = mutation(false);
            set(&mut r, "id", id);
            let before = snapshot(&s);
            let response = dispatch(&mut s, &r, text);
            assert_eq!(snapshot(&s), before);
            invalid(&response, "id", &JsonValue::Null);
        }
    }
}
// traceability: untraced - MEV-03 parsed API refuses non-finite f64 ids; these are not valid JSON literals (EX-253).
// mutant: accept all numeric ids without checking finiteness.
#[test]
fn mev_03_nonfinite_parsed_ids_refuse() {
    for n in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut s = server();
        let mut r = mutation(false);
        set(&mut r, "id", JsonValue::Number(n));
        let before = snapshot(&s);
        let response = dispatch(&mut s, &r, false);
        assert_eq!(snapshot(&s), before);
        invalid(&response, "id", &JsonValue::Null);
    }
}
// traceability: untraced - MEV-03 scalar and null params are envelope errors, not method params (EX-253).
// mutant: bypass params shape validation.
#[test]
fn mev_03_scalar_params_refuse() {
    for text in [false, true] {
        for p in [
            JsonValue::Null,
            JsonValue::Bool(true),
            JsonValue::Number(0.0),
            JsonValue::String(String::new()),
        ] {
            let mut s = server();
            let mut r = envelope();
            set(&mut r, "params", p);
            invalid(
                &dispatch(&mut s, &r, text),
                "params",
                &JsonValue::Number(7.0),
            );
        }
    }
}
// traceability: untraced - MEV-04 invalid envelopes cannot mutate canonical state/history or shutdown state (EX-253).
// mutant: dispatch executable mutation before validating its version.
#[test]
fn mev_04_invalid_envelope_preserves_full_state() {
    for text in [false, true] {
        for tool in [false, true] {
            let mut s = server();
            let mut r = mutation(tool);
            let before = snapshot(&s);
            set(&mut r, "jsonrpc", JsonValue::String("1.0".into()));
            let response = dispatch(&mut s, &r, text);
            assert_eq!(snapshot(&s), before, "invalid envelope ran service work");
            invalid(&response, "jsonrpc", &JsonValue::Number(7.0));
            set(&mut r, "jsonrpc", JsonValue::String("2.0".into()));
            let response = dispatch(&mut s, &r, text);
            assert!(response.get("error").is_none(), "{response:?}");
            assert_ne!(snapshot(&s), before, "valid control did not execute");
            let mut shutdown = envelope();
            set(
                &mut shutdown,
                "method",
                JsonValue::String("shutdown".into()),
            );
            remove(&mut shutdown, "jsonrpc");
            invalid(
                &dispatch(&mut s, &shutdown, text),
                "jsonrpc",
                &JsonValue::Number(7.0),
            );
            assert!(!s.is_shutting_down());
        }
    }
}
// traceability: untraced - MEV-03/05 valid id and params boundaries retain existing routing (EX-253).
// mutant: reject fractional ids or array params.
#[test]
fn mev_05_valid_ids_and_structured_params_keep_routing() {
    for text in [false, true] {
        for id in [
            JsonValue::Null,
            JsonValue::String("雪e\u{301}".into()),
            JsonValue::String(String::new()),
            JsonValue::Number(-1.0),
            JsonValue::Number(0.0),
            JsonValue::Number(1.25),
            JsonValue::Number(9_223_372_036_854_774_784.0),
            JsonValue::Number(-9_223_372_036_854_775_808.0),
        ] {
            for params in [
                None,
                Some(JsonValue::Array(vec![])),
                Some(JsonValue::Object(vec![])),
            ] {
                let mut s = server();
                let mut r = envelope();
                set(&mut r, "id", id.clone());
                if let Some(p) = params.clone() {
                    set(&mut r, "params", p);
                }
                if let JsonValue::Object(fields) = &mut r {
                    fields.push(("extension".into(), JsonValue::Bool(true)));
                    fields.push(("extension".into(), JsonValue::Null));
                }
                let response = dispatch(&mut s, &r, text);
                assert!(response.get("error").is_none(), "{response:?}");
                assert_eq!(response.get("id"), Some(&id));
            }
        }
    }
    for text in [false, true] {
        let mut s = server();
        let mut r = envelope();
        set(&mut r, "method", JsonValue::String("tools/call".into()));
        set(&mut r, "params", JsonValue::Array(vec![]));
        assert_eq!(
            dispatch(&mut s, &r, text)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32602)
        );
    }
}
// traceability: untraced - MEV-05 valid control notifications and method validation remain unchanged (EX-253).
// mutant: stop silencing initialized notifications or reject an empty string method as InvalidRequest.
#[test]
fn mev_05_notifications_and_method_controls() {
    for method in [
        "notifications/initialized",
        "initialized",
        "notifications/cancelled",
    ] {
        for text in [false, true] {
            let mut s = server();
            let mut r = envelope();
            remove(&mut r, "id");
            set(&mut r, "method", JsonValue::String(method.into()));
            assert_eq!(
                if text {
                    s.handle(&r.serialize())
                } else {
                    s.dispatch(&r)
                },
                None
            );
        }
    }
    for text in [false, true] {
        let mut s = server();
        let mut r = envelope();
        set(&mut r, "method", JsonValue::String(String::new()));
        assert_eq!(
            dispatch(&mut s, &r, text)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32601)
        );
        for method in [None, Some(JsonValue::Null), Some(JsonValue::Number(1.0))] {
            remove(&mut r, "method");
            if let Some(m) = method {
                set(&mut r, "method", m);
            }
            invalid(
                &dispatch(&mut s, &r, text),
                "method",
                &JsonValue::Number(7.0),
            );
        }
    }
    let mut s = server();
    for r in [JsonValue::Null, JsonValue::Array(vec![])] {
        invalid(&dispatch(&mut s, &r, false), "object", &JsonValue::Null);
    }
}

// traceability: untraced - MEV-03 bound and MEV-04 ambiguous integral ids refuse without dispatch (EX-253).
// mutant: accept finite numeric ids without checking the serializer's integral range.
#[test]
fn mev_03_out_of_range_integral_ids_refuse() {
    // JsonValue stores f64: i64::MAX rounds to 2^63. The positive controls use
    // the greatest representable integer below 2^63 and exactly -2^63; here
    // 2^63 and the next f64 below -2^63 must refuse, without a clamped echo.
    for text in [false, true] {
        for number in [
            9_223_372_036_854_775_808.0,
            -9_223_372_036_854_777_856.0,
            f64::MAX,
            -f64::MAX,
        ] {
            let mut s = server();
            let before = snapshot(&s);
            let mut r = mutation(false);
            let response = if text {
                set(&mut r, "id", JsonValue::String("numeric-id-fixture".into()));
                let wire = r
                    .serialize()
                    .replace("\"numeric-id-fixture\"", &number.to_string());
                JsonValue::parse(&s.handle(&wire).expect("response")).expect("valid response")
            } else {
                set(&mut r, "id", JsonValue::Number(number));
                dispatch(&mut s, &r, false)
            };
            assert_eq!(snapshot(&s), before, "out-of-range id reached service");
            invalid(&response, "id", &JsonValue::Null);
        }
    }
}
