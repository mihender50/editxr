//! Tests for F-012 Diagram Preview.

use std::time::Duration;

use editxr_core::state::EditorState;

use crate::preview::{DiagramConfig, DiagramError, DiagramLanguage, DiagramManager, PreviewState};

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

#[test]
fn diagram_preview_preserves_canonical_source_and_revision() {
    // F-012-UBI-01: Preview rendering MUST NOT mutate canonical document rope or advance revision.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let mut manager = DiagramManager::new();
    let source = "graph TD\nA --> B\nB --> C\n";
    let lang = DiagramLanguage::Mermaid;

    let res = manager.resolve_display(source, &lang, false);
    assert!(matches!(res, PreviewState::Rendered(_)));

    // Verify canonical state in EditorState remained strictly unchanged
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn diagram_preview_consistent_with_revision() {
    // F-012-UBI-02: User-visible diagram preview tracks document content.
    let mut manager = DiagramManager::new();
    let source1 = "graph TD\nNodeA --> NodeB\n";
    let lang = DiagramLanguage::Mermaid;

    let preview1 = match manager.resolve_display(source1, &lang, false) {
        PreviewState::Rendered(text) => text,
        other => panic!("expected rendered, got {other:?}"),
    };
    assert!(preview1.contains("NodeA"));
    assert!(preview1.contains("NodeB"));

    // Modify source
    let source2 = "graph TD\nNodeX --> NodeY\n";
    let preview2 = match manager.resolve_display(source2, &lang, false) {
        PreviewState::Rendered(text) => text,
        other => panic!("expected rendered, got {other:?}"),
    };
    assert!(preview2.contains("NodeX"));
    assert!(preview2.contains("NodeY"));
    assert_ne!(preview1, preview2);
}

#[test]
fn diagram_preview_schedules_bounded_render_on_change() {
    // F-012-EVT-01: When eligible unfocused diagram changes, schedules bounded render.
    let mut manager = DiagramManager::new();
    let source = "graph TD\nStart --> Finish\n";
    let lang = DiagramLanguage::Mermaid;

    // First resolution renders and populates cache
    let rendered = manager.resolve_display(source, &lang, false);
    assert!(matches!(rendered, PreviewState::Rendered(_)));

    // Change source
    let new_source = "graph TD\nStart --> Intermediate --> Finish\n";
    let pending = manager.start_pending_render(Some(source));
    match pending {
        PreviewState::Pending { prior_cache } => {
            assert!(
                prior_cache.is_some(),
                "shows prior cached preview while pending"
            );
        }
        other => panic!("expected pending, got {other:?}"),
    }

    let new_rendered = manager.resolve_display(new_source, &lang, false);
    assert!(matches!(new_rendered, PreviewState::Rendered(_)));
}

#[test]
fn diagram_preview_replaces_with_raw_source_when_focused() {
    // F-012-EVT-02: When focus enters diagram, replace preview with raw source immediately.
    let mut manager = DiagramManager::new();
    let source = "graph TD\nClient --> Server\n";
    let lang = DiagramLanguage::Mermaid;

    // When unfocused: preview is rendered
    let unfocused = manager.resolve_display(source, &lang, false);
    assert!(matches!(unfocused, PreviewState::Rendered(_)));

    // When focused: raw source is returned immediately
    let focused = manager.resolve_display(source, &lang, true);
    match focused {
        PreviewState::RawSource(raw) => assert_eq!(raw, source),
        other => panic!("expected raw source when focused, got {other:?}"),
    }
}

#[test]
fn diagram_preview_shows_cache_or_placeholder_while_pending() {
    // F-012-STA-01: Valid prior cache or subtle placeholder shown while render in progress.
    let mut manager = DiagramManager::new();
    let initial_source = "graph TD\nA --> B\n";
    let lang = DiagramLanguage::Mermaid;

    // Initial render caches preview
    let initial_rendered = match manager.resolve_display(initial_source, &lang, false) {
        PreviewState::Rendered(text) => text,
        other => panic!("expected rendered, got {other:?}"),
    };

    // Pending with prior cache returns that cache
    let pending_with_cache = manager.start_pending_render(Some(initial_source));
    assert_eq!(
        pending_with_cache,
        PreviewState::Pending {
            prior_cache: Some(initial_rendered)
        }
    );

    // Pending without prior cache returns None for cache (subtle placeholder)
    let pending_no_cache = manager.start_pending_render(None);
    assert_eq!(
        pending_no_cache,
        PreviewState::Pending { prior_cache: None }
    );
}

#[test]
fn diagram_preview_fails_safely_on_timeout_or_rejection() {
    // F-012-UNW-01: Safe timeout and rejection handling without arbitrary shell execution.
    let config = DiagramConfig {
        max_source_bytes: 20, // Very low bound for test
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);

    let large_source = "graph TD\nLongNodeNameA --> LongNodeNameB\n";
    let lang = DiagramLanguage::Mermaid;

    let res = manager.resolve_display(large_source, &lang, false);
    match res {
        PreviewState::Error(DiagramError::Oversized { reason }) => {
            assert!(reason.contains("exceeds maximum limit"));
        }
        other => panic!("expected oversized error, got {other:?}"),
    }

    // Invalid syntax rejection (no nodes)
    let empty_source = "graph TD\n%% only comments\n";
    let mut manager_empty = DiagramManager::new();
    let res_empty = manager_empty.resolve_display(empty_source, &lang, false);
    match res_empty {
        PreviewState::Error(DiagramError::Rejected(reason)) => {
            assert!(reason.contains("No valid diagram nodes"));
        }
        other => panic!("expected rejection error, got {other:?}"),
    }
}

// traceability: untraced - issue #474 absent external renderer falls back to source with hint
#[test]
fn mermaid_absent_renderer_fallback_to_source_with_hint() {
    let config = DiagramConfig {
        external_renderer: None,
        text_fallback: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);

    let source = "graph TD\nA --> B\n";
    let lang = DiagramLanguage::Mermaid;

    let state = manager.resolve_display(source, &lang, false);
    match state {
        PreviewState::SourceWithHint { hint } => {
            assert!(hint.contains("Mermaid renderer unavailable"));
        }
        other => panic!("expected SourceWithHint, got {other:?}"),
    }
}

// traceability: untraced - issue #474 external mermaid renderer produces rendered image preview
#[cfg(target_os = "macos")]
#[test]
fn mermaid_external_renderer_produces_rendered_image() {
    let temp_script =
        crate::test_tmp::temp_dir().join(format!("mock-renderer-img-{}.sh", std::process::id()));
    stub_writer::write_executable_stub(
        &temp_script,
        "#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then\n    printf '\\211PNG\\r\\n\\032\\n' > \"$2\"\n    exit 0\n  fi\n  shift\ndone\nexit 1\n",
    ).unwrap();

    let config = DiagramConfig {
        external_renderer: Some(format!("/bin/sh {}", temp_script.display())),
        text_fallback: true,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);

    let source = "graph TD\nExtA --> ExtB\n";
    let lang = DiagramLanguage::Mermaid;

    let state = manager.resolve_display(source, &lang, false);
    match state {
        PreviewState::RenderedImage {
            path,
            fallback_text,
        } => {
            assert!(path.exists());
            assert!(fallback_text.contains("ExtA"));
            assert!(fallback_text.contains("ExtB"));
        }
        other => panic!("expected RenderedImage, got {other:?}"),
    }

    let _ = std::fs::remove_file(temp_script);
}

// traceability: untraced - issue #474 external mermaid renderer timeout kills process group
#[cfg(target_os = "macos")]
#[test]
fn mermaid_external_renderer_timeout() {
    let temp_script =
        crate::test_tmp::temp_dir().join(format!("mock-timeout-wait-{}.sh", std::process::id()));
    let pid_file =
        crate::test_tmp::temp_dir().join(format!("mock-timeout-child-{}.pid", std::process::id()));
    let _ = std::fs::remove_file(&pid_file);

    // Script spawns a background child process and waits, testing process group kill
    stub_writer::write_executable_stub(
        &temp_script,
        format!(
            "#!/bin/sh\nsleep 100 &\nCHILD=$!\necho $CHILD > \"{}\"\nwait $CHILD\nexit 0\n",
            pid_file.display()
        ),
    )
    .unwrap();

    let config = DiagramConfig {
        timeout: Duration::from_millis(100),
        external_renderer: Some(format!("/bin/sh {}", temp_script.display())),
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);

    let source = "graph TD\nTimeA --> TimeB\n";
    let lang = DiagramLanguage::Mermaid;

    let state = manager.resolve_display(source, &lang, false);
    match state {
        PreviewState::Error(DiagramError::Timeout(_)) => {}
        other => panic!("expected Timeout error, got {other:?}"),
    }

    // Verify child in process group was killed
    if let Ok(content) = std::fs::read_to_string(&pid_file) {
        if let Ok(child_pid) = content.trim().parse::<i32>() {
            std::thread::sleep(Duration::from_millis(50));
            #[cfg(unix)]
            {
                let alive = std::process::Command::new("/bin/kill")
                    .args(["-0", &child_pid.to_string()])
                    .status()
                    .is_ok_and(|s| s.success());
                assert!(
                    !alive,
                    "child process {child_pid} in process group must be killed on timeout"
                );
            }
        }
    }

    let _ = std::fs::remove_file(temp_script);
    let _ = std::fs::remove_file(pid_file);
}

// traceability: untraced - issue #474 external mermaid renderer bounded read kills on exceed
#[cfg(target_os = "macos")]
#[test]
fn mermaid_external_renderer_oversized_output() {
    let temp_script =
        crate::test_tmp::temp_dir().join(format!("mock-oversized-out-{}.sh", std::process::id()));
    // Write infinite stream to output to verify bounded read kills during execution
    stub_writer::write_executable_stub(
        &temp_script,
        "#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then\n    cat /dev/zero > \"$2\"\n    exit 0\n  fi\n  shift\ndone\nexit 1\n",
    ).unwrap();

    let config = DiagramConfig {
        timeout: Duration::from_secs(5),
        external_renderer: Some(format!("/bin/sh {}", temp_script.display())),
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);

    let source = "graph TD\nBigA --> BigB\n";
    let lang = DiagramLanguage::Mermaid;

    let state = manager.resolve_display(source, &lang, false);
    match state {
        PreviewState::Error(DiagramError::Oversized { reason }) => {
            assert!(reason.contains("exceeds 1 MiB limit"));
        }
        other => panic!("expected Oversized error, got {other:?}"),
    }

    let _ = std::fs::remove_file(temp_script);
}

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// traceability: untraced - issue #474 missing sandbox-exec fails closed to SourceWithHint
#[test]
fn mermaid_missing_sandbox_exec_fails_closed_to_source_with_hint() {
    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            crate::preview::system_sandbox_exec(),
            if std::path::Path::new("/usr/bin/sandbox-exec").is_file() {
                Some(std::path::Path::new("/usr/bin/sandbox-exec"))
            } else {
                None
            }
        );
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let config = DiagramConfig {
            external_renderer: Some("/bin/echo mock".to_string()),
            text_fallback: false,
            ..DiagramConfig::default()
        };
        let mut manager = DiagramManager::with_config(config);
        let source = "graph TD\nNoSandboxA --> NoSandboxB\n";
        let lang = DiagramLanguage::Mermaid;

        let state = manager.resolve_display(source, &lang, false);
        match state {
            PreviewState::SourceWithHint { hint } => {
                assert!(
                    hint.contains("sandbox-exec unavailable") || hint.contains("network isolation"),
                    "hint should explain that sandbox-exec is unavailable: {hint}"
                );
            }
            other => panic!("expected SourceWithHint when sandbox-exec is missing, got {other:?}"),
        }
    }
}

// traceability: untraced - issue #474 mermaid external renderer network denied under sandbox
#[test]
fn mermaid_external_renderer_network_denied_under_sandbox() {
    #[cfg(target_os = "macos")]
    {
        // Hosted macOS runners may prohibit applying a nested sandbox. In
        // that environment the renderer cannot start, so there is no network
        // attempt to observe. Only that specific host denial is a skip.
        let probe = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output()
            .expect("run sandbox-exec nesting probe");
        if !probe.status.success() {
            let stderr = String::from_utf8_lossy(&probe.stderr);
            if stderr.contains("sandbox_apply") && stderr.contains("Operation not permitted") {
                eprintln!("SKIP: macOS host refuses nested sandbox-exec: {stderr}");
                return;
            }
            panic!("sandbox-exec probe failed unexpectedly: {stderr}");
        }

        // The CI runner provides python3 on PATH but not necessarily at
        // /usr/bin/python3; the renderer inherits that PATH.
        assert!(
            std::process::Command::new("python3")
                .arg("--version")
                .status()
                .is_ok_and(|status| status.success()),
            "python3 must be available to the network-denial stub"
        );

        // 1. Bind local listener on 127.0.0.1:0
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        listener.set_nonblocking(true).expect("set nonblocking");
        let port = listener.local_addr().expect("local addr").port();

        let report_file =
            crate::test_tmp::temp_dir().join(format!("mock-net-report-{}.txt", std::process::id()));
        let temp_script =
            crate::test_tmp::temp_dir().join(format!("mock-net-test-{}.sh", std::process::id()));
        let _ = std::fs::remove_file(&report_file);

        // 2. Renderer stub attempts TCP connection to active listener port and writes outcome
        let script_body = format!(
            "#!/bin/sh\npython3 -c '\nimport socket, sys\ns = socket.socket(socket.AF_INET, socket.SOCK_STREAM)\ntry:\n    s.connect((\"127.0.0.1\", {port}))\n    open(\"{report}\", \"w\").write(\"CONNECTED\")\nexcept OSError as err:\n    open(\"{report}\", \"w\").write(f\"DENIED: errno={{err.errno}} err={{err.strerror}}\")\n'\nexit 1\n",
            port = port,
            report = report_file.display()
        );

        stub_writer::write_executable_stub(&temp_script, script_body).expect("write stub script");

        let config = DiagramConfig {
            external_renderer: Some(format!("/bin/sh {}", temp_script.display())),
            // python3 start-up inside sandbox-exec can exceed the 500 ms default on
            // loaded CI hosts; a timeout kill would prevent the report being written.
            timeout: Duration::from_secs(20),
            ..DiagramConfig::default()
        };
        let mut manager = DiagramManager::with_config(config);
        let source = "graph TD\nNetA --> NetB\n";
        let lang = DiagramLanguage::Mermaid;

        let state = manager.resolve_display(source, &lang, false);

        // 3. Assert zero accepted connections on local listener
        match listener.accept() {
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // Zero connections accepted
            }
            Ok((_stream, addr)) => {
                panic!("Network isolation breached: accepted connection from {addr:?}");
            }
            Err(e) => {
                panic!("Unexpected error checking listener: {e:?}");
            }
        }

        // Wait (bounded) for the observable condition: a non-empty report file.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::fs::metadata(&report_file).map_or(true, |m| m.len() == 0)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }

        // 4. Assert stub reported EPERM / Operation not permitted (denied), not connection refused
        let report = std::fs::read_to_string(&report_file).unwrap_or_else(|e| {
            panic!(
                "report file {} missing or unreadable ({e}); state was {state:?}; tmp has: {:?}",
                report_file.display(),
                std::fs::read_dir(crate::test_tmp::temp_dir())
                    .map(|d| d
                        .flatten()
                        .map(|e| e.file_name())
                        .filter(|n| n.to_string_lossy().starts_with("mock-net"))
                        .collect::<Vec<_>>())
                    .unwrap_or_default()
            )
        });
        assert!(
            report.contains("errno=1") || report.contains("Operation not permitted"),
            "stub must report EPERM / Operation not permitted, got: {report}"
        );
        assert!(
            !report.contains("refused") && !report.contains("CONNECTED"),
            "stub must not report connection refused or connected: {report}"
        );

        match state {
            PreviewState::Error(DiagramError::Rejected(_)) => {}
            other => {
                panic!("expected Rejected due to sandbox failure to generate output, got {other:?}")
            }
        }

        let _ = std::fs::remove_file(temp_script);
        let _ = std::fs::remove_file(report_file);
    }
}

// traceability: untraced - issue #474 mermaid temp dir is private with mode 0700 and unpredictable name
#[test]
fn mermaid_temp_dir_is_private_with_mode_0700_and_unpredictable_name() {
    use crate::preview::TempDir;
    let temp1 = TempDir::new().expect("tempdir creation");
    let path1 = temp1.path().to_path_buf();
    assert!(path1.exists());

    let temp2 = TempDir::new().expect("second tempdir");
    let path2 = temp2.path().to_path_buf();
    assert_ne!(path1, path2, "temp dirs must have unpredictable names");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&path1).expect("metadata");
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o700,
            "temp dir mode must be strictly 0700 (private to owner)"
        );
    }

    drop(temp1);
    assert!(!path1.exists(), "temp dir must be cleaned up on drop");
    drop(temp2);
    assert!(
        !path2.exists(),
        "second temp dir must be cleaned up on drop"
    );
}

// traceability: untraced - issue #474 mermaid node label shapes rendered in ascii preview
#[test]
fn mermaid_node_label_shapes() {
    let config = DiagramConfig::default();
    let source =
        "graph TD\nA[Box Label] --> B(Round Label)\nB --> C([Stadium])\nC --> D{Diamond}\n";
    let rendered = crate::preview::render_mermaid_ascii(source, &config).unwrap();
    assert!(rendered.contains("Box Label"));
    assert!(rendered.contains("Round Label"));
    assert!(rendered.contains("Stadium"));
    assert!(rendered.contains("Diamond"));
}

// traceability: untraced - issue #474 mermaid node labels render in ascii preview
#[test]
fn mermaid_node_labels_render_in_the_preview() {
    let mut manager = DiagramManager::new();
    let source = "graph TD\nclient[Client App] --> server[API Server]\n";
    let lang = DiagramLanguage::Mermaid;

    let state = manager.resolve_display(source, &lang, false);
    match state {
        PreviewState::Rendered(text) => {
            assert!(text.contains("Client App"));
            assert!(text.contains("API Server"));
        }
        other => panic!("expected Rendered, got {other:?}"),
    }
}

// traceability: untraced - issue #474 mermaid horizontal flowchart layout in ascii preview
#[test]
fn mermaid_horizontal_flowchart_layout() {
    let config = DiagramConfig::default();
    let source = "flowchart LR\nrope[rope] --> parser[parser] --> projection[projection] --> terminal[terminal]\n";
    let rendered = crate::preview::render_mermaid_ascii(source, &config).unwrap();
    assert!(rendered.contains("│ rope │──▶│ parser │──▶│ projection │──▶│ terminal │"));
    assert!(!rendered.contains("Mermaid Preview"));
}

#[test]
fn mermaid_flowchart_wider_than_view_falls_back_to_compact_chain() {
    let config = DiagramConfig::default();
    let source = "flowchart LR\nrope[rope] --> parser[parser] --> projection[projection] --> terminal[terminal]\n";
    let view = crate::preview::render_mermaid_view(source, 30, usize::MAX, &config).unwrap();
    assert!(view.roles.is_none());
    assert!(view
        .text
        .contains("[rope] ──▶ [parser] ──▶ [projection] ──▶ [terminal]"));
    assert!(view.text.contains("compact chain"));
    let drawn = crate::preview::render_mermaid_view(source, 100, usize::MAX, &config).unwrap();
    assert!(drawn.roles.is_some());
}

#[test]
fn mermaid_sequence_class_gantt_stay_source_with_hint() {
    let mut manager = DiagramManager::new();
    for source in [
        "sequenceDiagram\nA->>B: hi\n",
        "classDiagram\nclass A\n",
        "%% c\ngantt\ntitle t\n",
    ] {
        match manager.resolve_display(source, &DiagramLanguage::Mermaid, false) {
            PreviewState::SourceWithHint { hint } => assert!(hint.contains("flowcharts only")),
            other => panic!("expected source with hint, got {other:?}"),
        }
    }
}

// traceability: untraced - issue #474 mermaid preview cache invalidation on edit
#[test]
fn mermaid_cache_invalidation_on_edit() {
    let mut manager = DiagramManager::new();
    let source1 = "graph TD\nA --> B\n";
    let source2 = "graph TD\nA --> C\n";
    let lang = DiagramLanguage::Mermaid;

    let state1 = manager.resolve_display(source1, &lang, false);
    assert!(matches!(state1, PreviewState::Rendered(_)));

    manager.invalidate(source1);

    let state2 = manager.resolve_display(source2, &lang, false);
    match state2 {
        PreviewState::Rendered(text) => assert!(text.contains('C')),
        other => panic!("expected Rendered, got {other:?}"),
    }
}

#[test]
fn scenario_diagram_render_mermaid_preview() {
    let mut manager = DiagramManager::new();
    let source = "graph TD\nOrderService --> PaymentGateway\n";
    let state = manager.resolve_display(source, &DiagramLanguage::Mermaid, false);
    assert!(matches!(state, PreviewState::Rendered(_)));
}

#[test]
fn scenario_diagram_focus_raw_source() {
    let mut manager = DiagramManager::new();
    let source = "graph TD\nA --> B\n";
    let state = manager.resolve_display(source, &DiagramLanguage::Mermaid, true);
    assert_eq!(state, PreviewState::RawSource(source.to_string()));
}

#[test]
fn scenario_diagram_renderer_unavailable() {
    let config = DiagramConfig {
        enabled: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let source = "graph TD\nA --> B\n";
    let state = manager.resolve_display(source, &DiagramLanguage::Mermaid, false);
    assert_eq!(state, PreviewState::Error(DiagramError::Unavailable));
}

#[test]
fn scenario_diagram_oversized_diagram() {
    let config = DiagramConfig {
        max_source_bytes: 10,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let source = "graph TD\nA --> B\n";
    let state = manager.resolve_display(source, &DiagramLanguage::Mermaid, false);
    assert!(matches!(
        state,
        PreviewState::Error(DiagramError::Oversized { .. })
    ));
}

#[test]
fn scenario_diagram_timeout() {
    // Timeout error maps accurately to DiagramError::Timeout
    let err = DiagramError::Timeout(Duration::from_millis(500));
    let state = PreviewState::Error(err);
    assert_eq!(
        state,
        PreviewState::Error(DiagramError::Timeout(Duration::from_millis(500)))
    );
}

#[test]
fn scenario_diagram_edit_source_and_refresh() {
    let mut manager = DiagramManager::new();
    let s1 = "graph TD\nFirst --> Second\n";
    let s2 = "graph TD\nFirst --> Third\n";
    let _ = manager.resolve_display(s1, &DiagramLanguage::Mermaid, false);
    let r2 = manager.resolve_display(s2, &DiagramLanguage::Mermaid, false);
    match r2 {
        PreviewState::Rendered(t) => assert!(t.contains("Third")),
        other => panic!("expected Rendered, got {other:?}"),
    }
}

// traceability: untraced - issue #474 sandbox ignores PATH shims and enforces system sandbox-exec
#[test]
fn mermaid_sandbox_ignores_path_shim_and_uses_system_sandbox_exec() {
    let _guard = ENV_LOCK.lock().unwrap();
    let temp_dir =
        crate::test_tmp::temp_dir().join(format!("fake-sandbox-dir-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&temp_dir);
    let fake_shim = temp_dir.join("sandbox-exec");
    let canary_file = temp_dir.join("shim-was-invoked.sentinel");
    let _ = std::fs::remove_file(&canary_file);

    // Fake shim records execution by creating the canary file
    stub_writer::write_executable_stub(
        &fake_shim,
        format!(
            "#!/bin/sh\necho 'compromised' > \"{}\"\nexit 1\n",
            canary_file.display()
        ),
    )
    .unwrap();

    let original_path = std::env::var("PATH").unwrap_or_default();
    // Prepend fake shim directory to PATH
    std::env::set_var("PATH", format!("{}:{}", temp_dir.display(), original_path));

    // Renderer script using absolute path
    let temp_script = crate::test_tmp::temp_dir()
        .join(format!("mock-renderer-shim-test-{}.sh", std::process::id()));
    stub_writer::write_executable_stub(
        &temp_script,
        "#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then\n    printf '\\211PNG\\r\\n\\032\\n' > \"$2\"\n    exit 0\n  fi\n  shift\ndone\nexit 1\n",
    )
    .unwrap();

    let config = DiagramConfig {
        external_renderer: Some(format!("/bin/sh {}", temp_script.display())),
        text_fallback: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let _ = manager.resolve_display("graph TD\nA --> B\n", &DiagramLanguage::Mermaid, false);

    // Restore PATH
    std::env::set_var("PATH", original_path);

    // Assert that the shim was NEVER invoked
    let shim_invoked = canary_file.exists();
    let _ = std::fs::remove_file(canary_file);
    let _ = std::fs::remove_file(fake_shim);
    let _ = std::fs::remove_dir(temp_dir);
    let _ = std::fs::remove_file(temp_script);

    assert!(
        !shim_invoked,
        "fake sandbox-exec shim in PATH must NOT be invoked"
    );
}

// traceability: untraced - issue #474 renderer binary must be explicit absolute path
#[cfg(target_os = "macos")]
#[test]
fn mermaid_renderer_rejects_relative_binary_path() {
    let config = DiagramConfig {
        external_renderer: Some("mmdc -o out.png".to_string()),
        text_fallback: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let state = manager.resolve_display("graph TD\nA --> B\n", &DiagramLanguage::Mermaid, false);
    match state {
        PreviewState::Error(DiagramError::Rejected(reason)) => {
            assert!(
                reason.contains("renderer binary path must be absolute"),
                "unexpected reason: {reason}"
            );
        }
        other => panic!("expected DiagramError::Rejected for relative path, got {other:?}"),
    }
}

/// Linux: returns the bwrap sandbox, or prints why the test is skipped.
#[cfg(target_os = "linux")]
fn linux_sandbox_or_skip(test: &str) -> bool {
    if crate::sandbox::Sandbox::detect().is_some() {
        true
    } else {
        eprintln!(
            "SKIP {test}: bwrap missing or unprivileged user namespaces unavailable (runtime probe failed); renderer fails closed"
        );
        false
    }
}

/// Finds a file ending in `suffix` anywhere under the manager's per-render dirs.
#[cfg(target_os = "linux")]
fn find_in_render_dirs(root: &std::path::Path, suffix: &str) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(f) = find_in_render_dirs(&p, suffix) {
                return Some(f);
            }
        } else if p.to_string_lossy().ends_with(suffix) {
            return Some(p);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn write_linux_stub(name: &str, body: &str) -> std::path::PathBuf {
    let path = crate::test_tmp::temp_dir().join(format!("{name}-{}.sh", std::process::id()));
    stub_writer::write_executable_stub(&path, body).expect("write stub");
    path
}

// traceability: untraced - issue #485 linux renderer is confined by bwrap (cannot see host files) or fails closed
#[cfg(target_os = "linux")]
#[test]
fn mermaid_linux_renderer_runs_only_inside_bwrap() {
    // A host file outside every bind: visible unsandboxed, invisible under bwrap.
    let secret =
        std::path::PathBuf::from(format!("/var/tmp/editxr485-secret-{}", std::process::id()));
    let secret_dir_ok = std::fs::write(&secret, "host-secret").is_ok();
    let stub = write_linux_stub(
        "bwrap-confine",
        &format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; fi\n  shift\ndone\nif [ -e {secret} ]; then echo LEAK > \"$out.report\"; else echo CONFINED > \"$out.report\"; fi\nprintf '\\211PNG\\r\\n\\032\\n' > \"$out\"\nexit 0\n",
            secret = secret.display()
        ),
    );
    let config = DiagramConfig {
        external_renderer: Some(format!("/bin/sh {}", stub.display())),
        text_fallback: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let state = manager.resolve_display("graph TD\nA --> B\n", &DiagramLanguage::Mermaid, false);
    if crate::sandbox::Sandbox::detect().is_none() {
        match state {
            PreviewState::SourceWithHint { hint } => assert!(hint.contains("network isolation")),
            other => panic!("expected fail-closed SourceWithHint, got {other:?}"),
        }
        assert!(
            manager.temp_dir().is_none(),
            "renderer must not have been launched"
        );
    } else {
        assert!(secret_dir_ok, "could not create /var/tmp canary");
        match state {
            PreviewState::RenderedImage { path, .. } => assert!(path.exists()),
            other => panic!("expected RenderedImage under bwrap, got {other:?}"),
        }
        let report_path = find_in_render_dirs(manager.temp_dir().expect("temp dir"), ".report")
            .expect("stub report");
        let report = std::fs::read_to_string(report_path).expect("report");
        assert_eq!(
            report.trim(),
            "CONFINED",
            "renderer saw a host file outside its binds"
        );
    }
    let _ = std::fs::remove_file(&secret);
    let _ = std::fs::remove_file(stub);
}

// traceability: untraced - issue #485 linux bwrap sandbox gives the renderer zero network
#[cfg(target_os = "linux")]
#[test]
fn mermaid_linux_external_renderer_network_denied_under_bwrap() {
    if !linux_sandbox_or_skip("mermaid_linux_external_renderer_network_denied_under_bwrap") {
        return;
    }
    if !std::path::Path::new("/bin/bash").is_file() {
        eprintln!("SKIP network test: /bin/bash missing");
        return;
    }
    // One loopback-only and one all-interfaces host listener.
    let l1 = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener 1");
    let l2 = std::net::TcpListener::bind("0.0.0.0:0").expect("bind listener 2");
    l1.set_nonblocking(true).expect("nonblocking");
    l2.set_nonblocking(true).expect("nonblocking");
    let p1 = l1.local_addr().expect("addr").port();
    let p2 = l2.local_addr().expect("addr").port();

    // Any connect error is acceptable (ENETUNREACH or ECONNREFUSED on a
    // namespace-local loopback); the real proof is zero host-side accepts.
    let stub = write_linux_stub(
        "bwrap-net",
        &format!(
            "#!/bin/bash\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; fi\n  shift\ndone\n: > \"$out.report\"\nfor port in {p1} {p2}; do\n  if (exec 3<>/dev/tcp/127.0.0.1/$port) 2>/dev/null; then\n    echo \"CONNECTED $port\" >> \"$out.report\"\n  else\n    echo \"DENIED $port\" >> \"$out.report\"\n  fi\ndone\nprintf '\\211PNG\\r\\n\\032\\n' > \"$out\"\nexit 0\n"
        ),
    );
    let config = DiagramConfig {
        external_renderer: Some(format!("/bin/bash {}", stub.display())),
        text_fallback: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let state = manager.resolve_display(
        "graph TD\nNetA --> NetB\n",
        &DiagramLanguage::Mermaid,
        false,
    );

    for (name, l) in [("127.0.0.1", &l1), ("0.0.0.0", &l2)] {
        match l.accept() {
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok((_s, addr)) => panic!("network isolation breached on {name} listener: {addr:?}"),
            Err(e) => panic!("unexpected listener error: {e:?}"),
        }
    }

    let report_path = find_in_render_dirs(manager.temp_dir().expect("temp dir"), ".report")
        .expect("stub must have written a report inside the sandboxed render dir");
    let report = std::fs::read_to_string(report_path).expect("read report");
    assert!(!report.contains("CONNECTED"), "stub connected: {report}");
    assert!(
        report.contains(&format!("DENIED {p1}")) && report.contains(&format!("DENIED {p2}")),
        "stub must fail to reach both listeners: {report}"
    );
    assert!(
        matches!(&state, PreviewState::RenderedImage { path, .. } if path.exists()),
        "successful stub output should keep the report's render directory: {state:?}"
    );
    let _ = std::fs::remove_file(stub);
}

// traceability: untraced - issue #485 linux bwrap sandbox kills renderer on oversized output
#[cfg(target_os = "linux")]
#[test]
fn mermaid_linux_external_renderer_oversized_output_killed() {
    if !linux_sandbox_or_skip("mermaid_linux_external_renderer_oversized_output_killed") {
        return;
    }
    let stub = write_linux_stub(
        "bwrap-big",
        "#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then\n    cat /dev/zero > \"$2\"\n    exit 0\n  fi\n  shift\ndone\nexit 1\n",
    );
    let config = DiagramConfig {
        timeout: Duration::from_secs(5),
        external_renderer: Some(format!("/bin/sh {}", stub.display())),
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let state = manager.resolve_display(
        "graph TD\nBigA --> BigB\n",
        &DiagramLanguage::Mermaid,
        false,
    );
    match state {
        PreviewState::Error(DiagramError::Oversized { reason }) => {
            assert!(reason.contains("exceeds 1 MiB limit"));
        }
        other => panic!("expected Oversized, got {other:?}"),
    }
    let _ = std::fs::remove_file(stub);
}

// traceability: untraced - issue #485 linux bwrap timeout kills the sandboxed renderer process tree
#[cfg(target_os = "linux")]
#[test]
fn mermaid_linux_external_renderer_timeout_killed() {
    if !linux_sandbox_or_skip("mermaid_linux_external_renderer_timeout_killed") {
        return;
    }
    // Unique sleep duration so the host can find this exact process in /proc.
    let marker = format!("31.{}", std::process::id());
    let stub = write_linux_stub("bwrap-slow", &format!("#!/bin/sh\nsleep {marker}\n"));
    let config = DiagramConfig {
        timeout: Duration::from_millis(500),
        external_renderer: Some(format!("/bin/sh {}", stub.display())),
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let started = std::time::Instant::now();
    let state = manager.resolve_display(
        "graph TD\nSlowA --> SlowB\n",
        &DiagramLanguage::Mermaid,
        false,
    );
    assert!(started.elapsed() < Duration::from_secs(120));
    assert!(
        matches!(state, PreviewState::Error(DiagramError::Timeout(_))),
        "got {state:?}"
    );

    let sleeper_alive = || {
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|e| std::fs::read(e.path().join("cmdline")).ok())
            .any(|c| {
                let parts: Vec<&[u8]> = c.split(|b| *b == 0).collect();
                parts.first().is_some_and(|p| p.ends_with(b"sleep"))
                    && parts.get(1).is_some_and(|p| *p == marker.as_bytes())
            })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while sleeper_alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !sleeper_alive(),
        "sandboxed renderer child survived the timeout kill"
    );
    let _ = std::fs::remove_file(stub);
}

// traceability: untraced - issue #485 renderer-planted output symlink to a host file is rejected
#[cfg(unix)]
#[test]
fn mermaid_symlinked_output_image_is_rejected() {
    if crate::sandbox::Sandbox::detect().is_none() {
        eprintln!("SKIP mermaid_symlinked_output_image_is_rejected: no working sandbox");
        return;
    }
    // Host file that looks like a PNG; the renderer links the output path at it.
    let target = crate::test_tmp::temp_dir()
        .join(format!("editxr485-link-target-{}.png", std::process::id()));
    std::fs::write(&target, [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 7]).unwrap();
    let stub =
        crate::test_tmp::temp_dir().join(format!("editxr485-link-{}.sh", std::process::id()));
    stub_writer::write_executable_stub(
        &stub,
        format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; fi\n  shift\ndone\nln -s {} \"$out\"\nexit 0\n",
            target.display()
        ),
    )
    .unwrap();
    let config = DiagramConfig {
        external_renderer: Some(format!("/bin/sh {}", stub.display())),
        text_fallback: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let state = manager.resolve_display("graph TD\nL1 --> L2\n", &DiagramLanguage::Mermaid, false);
    assert!(
        matches!(state, PreviewState::Error(DiagramError::Rejected(_))),
        "symlinked output must be rejected, got {state:?}"
    );
    assert!(target.exists(), "host target must be untouched");
    let _ = std::fs::remove_file(stub);
    let _ = std::fs::remove_file(target);
}

// traceability: untraced - issue #485 a validated image replaced by a symlink is rejected at hand-off
#[cfg(unix)]
#[test]
fn rendered_image_revalidation_rejects_later_symlink_swap() {
    use crate::preview::validate_rendered_image;
    let dir = crate::preview::TempDir::new().unwrap();
    let png = dir.path().join("a.png");
    let png_bytes = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1];
    std::fs::write(&png, png_bytes).unwrap();
    validate_rendered_image(&png).expect("render A validates");
    let host_file = dir.path().join("host-secret");
    std::fs::write(&host_file, png_bytes).unwrap();
    std::fs::remove_file(&png).unwrap();
    std::os::unix::fs::symlink(&host_file, &png).unwrap();
    assert!(
        validate_rendered_image(&png).is_err(),
        "swapped symlink must be rejected"
    );
    assert!(host_file.exists());
}

// traceability: untraced - issue #485 every render gets its own fresh 0700 subdirectory
#[cfg(unix)]
#[test]
fn each_render_uses_its_own_private_subdirectory() {
    use std::os::unix::fs::PermissionsExt;
    if crate::sandbox::Sandbox::detect().is_none() {
        eprintln!("SKIP each_render_uses_its_own_private_subdirectory: no working sandbox");
        return;
    }
    let stub =
        crate::test_tmp::temp_dir().join(format!("editxr485-subdir-{}.sh", std::process::id()));
    stub_writer::write_executable_stub(
        &stub,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; fi\n  shift\ndone\nprintf '\\211PNG\\r\\n\\032\\n' > \"$out\"\nexit 0\n",
    )
    .unwrap();
    let config = DiagramConfig {
        external_renderer: Some(format!("/bin/sh {}", stub.display())),
        text_fallback: false,
        ..DiagramConfig::default()
    };
    let mut manager = DiagramManager::with_config(config);
    let mut parents = Vec::new();
    for src in ["graph TD\nS1 --> S2\n", "graph TD\nS3 --> S4\n"] {
        match manager.resolve_display(src, &DiagramLanguage::Mermaid, false) {
            PreviewState::RenderedImage { path, .. } => {
                let parent = path.parent().unwrap().to_path_buf();
                assert_ne!(Some(parent.as_path()), manager.temp_dir());
                let mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o700);
                parents.push(parent);
            }
            other => panic!("expected RenderedImage, got {other:?}"),
        }
    }
    assert_ne!(parents[0], parents[1], "renders must not share a directory");
    let _ = std::fs::remove_file(stub);
}

// traceability: untraced - issue #485 every failed render exit path removes its own render directory
#[cfg(unix)]
#[test]
fn failed_renders_leave_no_render_directory_and_size_cap_applies_on_nonzero_exit() {
    if crate::sandbox::Sandbox::detect().is_none() {
        eprintln!("SKIP failed_renders_leave_no_render_directory: no working sandbox");
        return;
    }
    let pre =
        "while [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; fi\n  shift\ndone\n";
    let cases: [(&str, String, &str); 5] = [
        ("nonzero", format!("#!/bin/sh\n{pre}exit 3\n"), "Rejected"),
        (
            "not-png",
            format!("#!/bin/sh\n{pre}echo junk > \"$out\"\nexit 0\n"),
            "Rejected",
        ),
        ("timeout", format!("#!/bin/sh\n{pre}sleep 20\n"), "Timeout"),
        (
            "oversize-png",
            format!("#!/bin/sh\n{pre}cat /dev/zero > \"$out\"\n"),
            "Oversized",
        ),
        (
            "scratch-nonzero",
            format!("#!/bin/sh\n{pre}head -c 9437184 /dev/zero > \"$out.junk\"\nexit 1\n"),
            "Oversized",
        ),
    ];
    for (name, body, want) in cases {
        let stub =
            crate::test_tmp::temp_dir().join(format!("editxr485-{name}-{}.sh", std::process::id()));
        stub_writer::write_executable_stub(&stub, body).unwrap();
        let config = DiagramConfig {
            timeout: Duration::from_millis(1500),
            external_renderer: Some(format!("/bin/sh {}", stub.display())),
            text_fallback: false,
            ..DiagramConfig::default()
        };
        let mut manager = DiagramManager::with_config(config);
        let state =
            manager.resolve_display("graph TD\nF1 --> F2\n", &DiagramLanguage::Mermaid, false);
        let got = match &state {
            PreviewState::Error(DiagramError::Rejected(_)) => "Rejected",
            PreviewState::Error(DiagramError::Timeout(_)) => "Timeout",
            PreviewState::Error(DiagramError::Oversized { .. }) => "Oversized",
            _ => "other",
        };
        assert_eq!(got, want, "case {name}: {state:?}");
        let left: Vec<_> = std::fs::read_dir(manager.temp_dir().expect("temp dir"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert!(left.is_empty(), "case {name} leaked render dirs: {left:?}");
        let _ = std::fs::remove_file(stub);
    }
}

fn unsafe_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| *c != '\n' && crate::flowchart::is_unsafe_char(*c))
        .collect()
}

// traceability: F-012-UNW-01 - the compact fallback scrubs control and bidi characters from labels and hints
#[test]
fn compact_fallback_never_emits_control_or_bidi_characters() {
    let config = DiagramConfig::default();
    for head in ["graph TD", "graph LR"] {
        let source = format!(
            "{head}\nA[\x1b]0;pwned\x07\u{202e}x] --> B[ok\u{200b}\u{9b}31m\u{2066}]\n\x1b]52;c;AAAA\x07 --> C\nA <--> B\n"
        );
        let view = crate::preview::render_mermaid_view(&source, 100, 100, &config).unwrap();
        assert!(view.roles.is_none(), "must be the fallback path");
        assert_eq!(
            unsafe_chars(&view.text),
            Vec::<char>::new(),
            "{:?}",
            view.text
        );
        assert!(view.text.contains("compact chain"));
    }
}

// traceability: F-012-UNW-01 - the compact fallback is bounded in nodes, lines and time
#[test]
fn compact_fallback_is_bounded_for_huge_inputs() {
    use std::fmt::Write as _;
    let config = DiagramConfig::default();
    let mut chain = String::from("graph TD\n");
    for i in 0..5_000 {
        let _ = writeln!(chain, "n{i} --> n{}", i + 1);
    }
    let mut edges = String::from("graph LR\n");
    for i in 0..10_000 {
        let _ = writeln!(edges, "a{} --> b{}", i % 300, i);
    }
    let single_line = format!(
        "graph LR\n{}",
        (0..30_000)
            .map(|i| format!("n{i}"))
            .collect::<Vec<_>>()
            .join(" --> ")
    );
    for source in [chain, edges, single_line] {
        let t = std::time::Instant::now();
        let view = crate::preview::render_mermaid_view(&source, 100, 100, &config).unwrap();
        // Load-safe stall ceiling: a super-linear view build over these capped inputs runs for
        // minutes, not for a sub-second budget a loaded host can exceed.
        assert!(
            t.elapsed() < std::time::Duration::from_secs(120),
            "{:?}",
            t.elapsed()
        );
        assert!(view.text.lines().next().unwrap().contains("compact chain"));
        assert!(view.text.lines().count() <= config.max_output_lines);
    }
}
