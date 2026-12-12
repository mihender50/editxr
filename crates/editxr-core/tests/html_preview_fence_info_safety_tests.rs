//! Fence-info label sanitization and wrapper safety witnesses.
use editxr_core::html_preview::{
    build_preview_plan, build_preview_wrapper, CapturedPreviewSnapshot, PreviewBlock,
    PreviewLimits, CHILD_CSP, WRAPPER_CSP,
};
use editxr_document::BufferRevision;
use std::time::{Duration, Instant};

fn preview(source: &str) -> (Vec<PreviewBlock>, String) {
    let deadline = Instant::now() + Duration::from_secs(300);
    let limits = PreviewLimits::default();
    let snapshot = CapturedPreviewSnapshot {
        document_key: None,
        revision: BufferRevision::from_u64(73),
        source_bytes: source.as_bytes().to_vec(),
    };
    let plan = build_preview_plan(&snapshot.source_bytes, limits, deadline).unwrap();
    let wrapper = build_preview_wrapper(&snapshot, limits, deadline).unwrap();
    (plan.blocks, wrapper.html)
}

fn code_info(blocks: &[PreviewBlock]) -> Option<&str> {
    match blocks {
        [PreviewBlock::Code { info, lines }] => {
            assert_eq!(lines, &["body & <x>"]);
            info.as_deref()
        }
        other => panic!("expected one fenced block, got {other:?}"),
    }
}

fn child(wrapper: &str) -> String {
    assert!(wrapper.contains(WRAPPER_CSP));
    let frame = "<iframe sandbox=\"\" width=\"100%\" height=\"900\" srcdoc=\"";
    let encoded = wrapper
        .split_once(frame)
        .unwrap()
        .1
        .strip_suffix("\"></iframe></body></html>")
        .unwrap();
    let mut result = String::new();
    let mut rest = encoded;
    while let Some((text, tail)) = rest.split_once('&') {
        result.push_str(text);
        let (entity, next) = tail.split_once(';').unwrap();
        result.push(match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "#39" => '\'',
            _ => panic!("unexpected entity {entity}"),
        });
        rest = next;
    }
    result.push_str(rest);
    assert!(result.contains(CHILD_CSP));
    result
}

// traceability: untraced - HFI-01 fence labels are post-v1 preview safety behavior (#669)
#[test]
fn hfi_01_strips_bidi_and_collapses_controls_in_fence_info() {
    for fence in ["```", "~~~"] {
        let source = format!("{fence}a\u{202e}b\x07\x00\x1f\x7f\u{0085}\u{2028}\u{2066} <&\"'\nbody & <x>\n{fence}\n");
        let (blocks, wrapper) = preview(&source);
        assert_eq!(code_info(&blocks), Some("ab <&\"'"));
        let html = child(&wrapper);
        assert!(html.contains("<p><em>Code fence: ab &lt;&amp;&quot;&#39;</em></p>"));
        assert!(html.contains("<pre><code>body &amp; &lt;x&gt;</code></pre>"));
        for bad in [
            '\u{202e}', '\u{2066}', '\x07', '\x00', '\x1f', '\x7f', '\u{0085}', '\u{2028}',
        ] {
            assert!(!wrapper.contains(bad));
            assert!(!html.contains(bad));
        }
    }
}

// traceability: untraced - HFI-02 empty fence label is post-v1 preview safety behavior (#669)
#[test]
fn hfi_02_control_and_bidi_only_fence_info_becomes_none() {
    for fence in ["```", "~~~"] {
        let source = format!("{fence}\u{202e}\x07\t\u{2066}\nbody & <x>\n{fence}\n");
        let (blocks, wrapper) = preview(&source);
        assert_eq!(code_info(&blocks), None);
        let html = child(&wrapper);
        assert!(!html.contains("Code fence:"));
        assert!(html.contains("<pre><code>body &amp; &lt;x&gt;</code></pre>"));
    }
}

// traceability: untraced - HFI-03 grapheme cap is post-v1 preview safety behavior (#669)
#[test]
fn hfi_03_fence_info_grapheme_scalar_cap_at_79_80_81() {
    let at_79 = "é".repeat(79);
    let at_80 = format!("{}e\u{301}", "a".repeat(78));
    let at_81 = format!("{at_80}b");
    for (input, expected) in [
        (&at_79, at_79.clone()),
        (&at_80, at_80.clone()),
        (&at_81, format!("{}…", "a".repeat(78))),
    ] {
        let (blocks, wrapper) = preview(&format!("```{input}\nbody & <x>\n```\n"));
        assert_eq!(code_info(&blocks), Some(expected.as_str()));
        assert!(expected.chars().count() <= 80);
        assert!(child(&wrapper).contains(&format!("<p><em>Code fence: {expected}</em></p>")));
    }
    let (blocks, wrapper) = preview("```rust\nbody & <x>\n```\n");
    assert_eq!(code_info(&blocks), Some("rust"));
    assert!(child(&wrapper).contains("<p><em>Code fence: rust</em></p>"));
}
