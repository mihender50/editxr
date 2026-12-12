//! B13-03 composition witnesses; no serializer or preview policy change.
use editxr_core::html_preview::{
    build_preview_plan, build_preview_wrapper, serialize_preview_wrapper, CapturedPreviewSnapshot,
    PreviewError, PreviewLimits, CHILD_CSP, WRAPPER_CSP,
};
use editxr_core::state::DocumentKey;
use editxr_document::BufferRevision;
use std::time::{Duration, Instant};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(300)
}

fn snapshot(text: &str) -> CapturedPreviewSnapshot {
    CapturedPreviewSnapshot {
        document_key: Some(DocumentKey {
            editor_instance_id: 0x669,
            open_generation: 17,
        }),
        revision: BufferRevision::from_u64(73),
        source_bytes: format!("```\n{text}\n```\n").into_bytes(),
    }
}

// Independent single-pass decoder: it never calls the producer's escape helper and
// deliberately does not recursively decode an ampersand introduced by one entity.
fn decode_entities(raw: &str) -> String {
    let mut decoded = String::new();
    let mut tail = raw;
    while let Some((before, after)) = tail.split_once('&') {
        decoded.push_str(before);
        let (entity, rest) = after.split_once(';').expect("terminated HTML entity");
        decoded.push(match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "#39" => '\'',
            _ => panic!("unexpected entity: {entity}"),
        });
        tail = rest;
    }
    decoded.push_str(tail);
    decoded
}

fn child_document(wrapper: &str) -> String {
    assert_eq!(wrapper.matches("<iframe").count(), 1);
    assert_eq!(wrapper.matches("</iframe>").count(), 1);
    let frame = "<iframe sandbox=\"\" width=\"100%\" height=\"900\" srcdoc=\"";
    let (outer, attribute) = wrapper.split_once(frame).expect("one empty-sandbox iframe");
    assert!(outer.contains(&format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{WRAPPER_CSP}\">"
    )));
    assert!(outer.contains("snapshot of revision 73"));
    let attribute = attribute
        .strip_suffix("\"></iframe></body></html>")
        .expect("no markup after the single frame");
    assert!(
        !attribute.contains(['<', '>', '"', '\'']),
        "srcdoc must have a second escaping layer, not raw child markup"
    );
    decode_entities(attribute)
}

fn hostile_text() -> &'static str {
    "漢é e\u{301} 👩\u{200d}💻 &amp; & <script>alert(\"x\")</script> </iframe><iframe src=\"evil\"> ' \" onload=\"x\""
}

// traceability: untraced - B13-03-01/03 final wrapper byte boundary composition with ASCII control, no catalog/reach change (#669)
#[test]
fn final_wrapper_byte_boundary_accepts_exact_bytes_and_refuses_one_less() {
    assert!(hostile_text().len() > hostile_text().chars().count());
    for text in [hostile_text(), "plain ASCII & < > \" ' boundary control"] {
        let captured = snapshot(text);
        let original = captured.clone();
        let generous = PreviewLimits::default();
        let complete =
            build_preview_wrapper(&captured, generous, deadline()).expect("normal budget");
        let child = child_document(&complete.html);
        let bytes = complete.html.len();
        assert!(
            child.len() < bytes - 1,
            "child fits the final wrapper's refusing bound"
        );
        let plan = build_preview_plan(&captured.source_bytes, generous, deadline()).unwrap();
        for limit in [bytes, bytes + 1] {
            let limits = PreviewLimits {
                max_wrapper_bytes: limit,
                ..generous
            };
            let accepted = build_preview_wrapper(&captured, limits, deadline()).unwrap();
            assert_eq!(
                accepted, complete,
                "inclusive byte cap preserves full wrapper"
            );
            assert_eq!(
                serialize_preview_wrapper(&plan, captured.revision, limits, deadline()).unwrap(),
                complete.html
            );
        }
        let limit = bytes - 1;
        let limits = PreviewLimits {
            max_wrapper_bytes: limit,
            ..generous
        };
        assert_eq!(
            build_preview_wrapper(&captured, limits, deadline()),
            Err(PreviewError::WrapperTooLarge { limit }),
            "final escaped wrapper, not just the child, must fit B-1"
        );
        assert_eq!(
            serialize_preview_wrapper(&plan, captured.revision, limits, deadline()),
            Err(PreviewError::WrapperTooLarge { limit })
        );
        assert_eq!(
            captured, original,
            "build and refusal preserve captured bytes/revision/key"
        );
    }
}

// traceability: untraced - B13-03-02/03 captured identity, CSPs and inert double-escaped text (#669)
#[test]
fn hostile_wrapper_preserves_captured_revision_and_exact_inert_child_text() {
    let captured = snapshot(hostile_text());
    let original = captured.clone();
    let rendered = build_preview_wrapper(&captured, PreviewLimits::default(), deadline()).unwrap();
    assert_eq!(rendered.revision, captured.revision);
    assert_eq!(rendered.document_key, captured.document_key);
    let child = child_document(&rendered.html);
    let (head, rest) = child.split_once("<body>").expect("child body");
    assert!(head.contains(&format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{CHILD_CSP}\">"
    )));
    assert!(head.contains("snapshot of revision 73"));
    let (before, code) = rest.split_once("<pre><code>").expect("fenced-code payload");
    assert!(before.contains("read-only static snapshot of revision 73"));
    let code = code
        .strip_suffix("</code></pre></body></html>")
        .expect("only inert code payload");
    assert!(
        !code.contains(['<', '>']),
        "payload cannot introduce raw markup"
    );
    assert_eq!(decode_entities(code), hostile_text());
    for forbidden in ["<script", "<iframe", "<img", "onload=\""] {
        assert!(
            !child.contains(forbidden),
            "no payload element or raw attribute break: {forbidden}"
        );
    }
    assert_eq!(captured, original);
}
