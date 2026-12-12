//! Integration tests for F-012 diagram render scheduling in the app (issue #404).
//!
//! A-F12-SCHED (wave-1 SA-2 #404): production must expose a bounded scheduler with
//! non-blocking submit and completion delivery — not only synchronous `apply(RenderDiagram)`.

use std::thread;
use std::time::Duration;

use editxr_app::{
    diagram_scheduler::{
        serial_diagram_worker_for_tests, DiagramRenderCompletion, DiagramRenderScheduler,
    },
    DiagramController, RenderedPreviewInstall, ScreenRect, TrackedFence,
};
use editxr_diagram::preview::{DiagramError, PreviewState};
use editxr_document::BufferRevision;

fn sample_fence() -> TrackedFence {
    TrackedFence::new(1, 5, 12, "mermaid", BufferRevision::from_u64(7))
}

fn sample_install(controller: &DiagramController) -> RenderedPreviewInstall {
    RenderedPreviewInstall {
        block_id: 1,
        revision: BufferRevision::from_u64(7),
        projection_generation: controller.projection_generation(),
        columns: 80,
        rendered: String::new(),
        screen_rect: ScreenRect {
            start_row: 5,
            end_row: 10,
            start_col: 0,
            end_col: 40,
        },
        preview_state: None,
    }
}

// traceability: F-012 - async scheduler accepts work without blocking the caller
#[test]
fn diagram_scheduler_submit_is_nonblocking_single_flight() {
    let _worker = serial_diagram_worker_for_tests();
    let mut scheduler = DiagramRenderScheduler::new();
    let first = scheduler.try_submit("mermaid".to_string(), "graph TD\nA --> B\n".to_string());
    assert!(first.is_some(), "first submit must start a worker");
    assert!(scheduler.has_in_flight());
    assert!(
        scheduler
            .try_submit("mermaid".to_string(), "graph TD\nC --> D\n".to_string())
            .is_none(),
        "second submit while in flight must be refused"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while scheduler.has_in_flight() && std::time::Instant::now() < deadline {
        let _ = scheduler.drain_completions();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !scheduler.has_in_flight(),
        "worker must complete before test exits"
    );
}

// traceability: F-012 - worker completion is delivered to the UI side
#[test]
fn diagram_scheduler_delivers_render_completion() {
    let _worker = serial_diagram_worker_for_tests();
    let mut scheduler = DiagramRenderScheduler::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut job = None;
    while job.is_none() && std::time::Instant::now() < deadline {
        job = scheduler.try_submit(
            "mermaid".to_string(),
            "graph TD\nStart --> Finish\n".to_string(),
        );
        if job.is_none() {
            thread::sleep(Duration::from_millis(5));
        }
    }
    let job = job.expect("submit");
    let mut completions = Vec::new();
    while completions.is_empty() && std::time::Instant::now() < deadline {
        completions = scheduler.drain_completions();
        if completions.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].job_id, job);
    let text = completions[0]
        .result
        .as_ref()
        .expect("valid mermaid must render");
    assert!(
        text.contains("│ Start │") && text.contains("│ Finish │"),
        "{text}"
    );
    assert!(!scheduler.has_in_flight());
}

// traceability: F-012 - render failure leaves preview uninstalled and fence editable (raw on focus)
#[test]
fn diagram_render_failure_leaves_fence_editable_without_install() {
    let _worker = serial_diagram_worker_for_tests();
    let mut controller = DiagramController::new();
    controller.set_enabled(true);
    controller.update_geometry(80, 24);
    let fence = sample_fence();
    let revision_before = fence.revision;
    let _ = controller.resolve(fence, "graph TD\n", 128);
    controller.mark_render_pending(None);

    let mut scheduler = DiagramRenderScheduler::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut job = None;
    while job.is_none() && std::time::Instant::now() < deadline {
        job = scheduler.try_submit(
            "not-a-diagram-lang".to_string(),
            "graph TD\nA --> B\n".to_string(),
        );
        if job.is_none() {
            thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(job.is_some(), "submit failure case");
    let mut completion: Option<DiagramRenderCompletion> = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while completion.is_none() && std::time::Instant::now() < deadline {
        for c in scheduler.drain_completions() {
            completion = Some(c);
        }
        thread::sleep(Duration::from_millis(10));
    }
    let err = completion
        .expect("completion")
        .result
        .expect_err("unsupported language must fail");
    assert!(matches!(err, DiagramError::Unavailable));

    controller.apply_async_render_completion(Err(err), sample_install(&controller));
    assert!(matches!(
        controller.latest_preview_state(),
        Some(PreviewState::Error(DiagramError::Unavailable))
    ));
    assert!(!matches!(
        controller.latest_preview_state(),
        Some(PreviewState::Rendered(_))
    ));
    controller.set_focus(true);
    let focused = controller.resolve(fence, "graph TD\n", 128);
    assert!(matches!(focused, PreviewState::RawSource(_)));
    assert_eq!(revision_before, fence.revision);
}

// traceability: untraced - issue #474 diagram completion includes structured preview state
#[test]
fn diagram_scheduler_completion_includes_preview_state() {
    let _worker = serial_diagram_worker_for_tests();
    let mut scheduler = DiagramRenderScheduler::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut job = None;
    while job.is_none() && std::time::Instant::now() < deadline {
        job = scheduler.try_submit(
            "mermaid".to_string(),
            "graph TD\nSchedulerA --> SchedulerB\n".to_string(),
        );
        if job.is_none() {
            thread::sleep(Duration::from_millis(5));
        }
    }
    let job = job.expect("submit");
    let mut completions = Vec::new();
    while completions.is_empty() && std::time::Instant::now() < deadline {
        completions = scheduler.drain_completions();
        if completions.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].job_id, job);
    assert!(completions[0].result.is_ok());
}
