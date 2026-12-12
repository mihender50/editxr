//! Lifecycle tests (spec §19A.9).
//!
//! The ordering is the normative content, so the tests that matter are the ones
//! that try to leave the order. Each diagnostic is rendered and its content
//! asserted, per `crew/RULE-rendered-diagnostics.md`.

use crate::lifecycle::{FailurePolicy, Lifecycle, LifecycleError, ShutdownStep, StartupStep};

fn started() -> Lifecycle {
    let mut l = Lifecycle::new();
    for step in StartupStep::ALL {
        l.advance_startup(step).expect("in order");
    }
    l
}

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn the_specified_startup_order_runs_to_completion() {
    let mut l = Lifecycle::new();
    assert_eq!(l.next_startup(), Some(StartupStep::LoadConfiguration));

    for step in StartupStep::ALL {
        assert_eq!(l.next_startup(), Some(step), "§19A.9 order");
        l.advance_startup(step).expect("in order");
    }
    assert!(l.startup_complete());
    assert_eq!(l.next_startup(), None, "there is no seventh step");
}

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn the_specified_shutdown_order_runs_to_completion() {
    let mut l = started();
    for step in ShutdownStep::ALL {
        assert_eq!(l.next_shutdown(), Some(step), "§19A.9 order");
        l.advance_shutdown(step).expect("in order");
    }
    assert!(l.shutdown_complete());
    assert_eq!(l.next_shutdown(), None, "there is no sixth step");
}

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn a_skipped_startup_step_is_refused_and_the_message_names_both_steps() {
    let mut l = Lifecycle::new();
    l.advance_startup(StartupStep::LoadConfiguration)
        .expect("first");

    // Skipping capability policy to reach the transport is the interesting
    // violation: it is the one that would start a transport under no policy.
    let err = l
        .advance_startup(StartupStep::InitializeTransport)
        .expect_err("step 3 cannot follow step 1");
    assert_eq!(
        err,
        LifecycleError::StartupOutOfOrder {
            attempted: StartupStep::InitializeTransport,
            expected: StartupStep::InitializeCapabilityPolicy,
        }
    );

    let rendered = err.to_string();
    assert!(
        rendered.contains("startup step 3 (initialize transport) was attempted"),
        "the attempted step is named and numbered: {rendered:?}"
    );
    assert!(
        rendered.contains("requires startup step 2 (initialize capability policy) next"),
        "and so is the required one: {rendered:?}"
    );
    assert!(
        rendered.contains("No step ran"),
        "and the reader learns nothing half-happened: {rendered:?}"
    );

    assert_eq!(
        l.startup_reached(),
        Some(StartupStep::LoadConfiguration),
        "the refusal recorded nothing"
    );
}

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn shutdown_before_startup_completes_is_refused_and_counts_what_was_reached() {
    let mut l = Lifecycle::new();
    l.advance_startup(StartupStep::LoadConfiguration)
        .expect("first");
    l.advance_startup(StartupStep::InitializeCapabilityPolicy)
        .expect("second");

    let err = l
        .advance_shutdown(ShutdownStep::StopAcceptingRequests)
        .expect_err("startup is not complete");
    assert_eq!(
        err,
        LifecycleError::ShutdownBeforeStartupComplete { reached: 2 }
    );

    let rendered = err.to_string();
    assert!(
        rendered.contains("only 2 of 6 startup steps reached"),
        "both figures are in the sentence: {rendered:?}"
    );
    assert!(
        rendered.contains("No shutdown step ran"),
        "got {rendered:?}"
    );
    assert_eq!(l.shutdown_reached(), None, "the refusal recorded nothing");
}

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn a_skipped_shutdown_step_is_refused_with_both_steps_named() {
    let mut l = started();
    l.advance_shutdown(ShutdownStep::StopAcceptingRequests)
        .expect("first");

    // Stopping the transport before rejecting uncommitted mutations is the
    // violation with teeth: it drops the connection that would have carried
    // the rejections.
    let err = l
        .advance_shutdown(ShutdownStep::StopTransport)
        .expect_err("step 4 cannot follow step 1");
    assert_eq!(
        err,
        LifecycleError::ShutdownOutOfOrder {
            attempted: ShutdownStep::StopTransport,
            expected: ShutdownStep::DrainInFlightReads,
        }
    );

    let rendered = err.to_string();
    assert!(
        rendered.contains("shutdown step 4 (stop transport) was attempted"),
        "got {rendered:?}"
    );
    assert!(
        rendered.contains(
            "requires shutdown step 2 (cancel or drain bounded in-flight read operations) next"
        ),
        "got {rendered:?}"
    );
}

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn startup_cannot_resume_once_shutdown_has_begun() {
    let mut l = started();
    l.advance_shutdown(ShutdownStep::StopAcceptingRequests)
        .expect("shutdown begins");

    let err = l
        .advance_startup(StartupStep::LoadConfiguration)
        .expect_err("a shutting-down server does not restart in place");
    assert_eq!(err, LifecycleError::StartupAfterShutdown);

    let rendered = err.to_string();
    assert!(
        rendered.contains("after shutdown began"),
        "got {rendered:?}"
    );
    assert!(
        rendered.contains("A new server is a new lifecycle"),
        "the reader is told what to do instead: {rendered:?}"
    );
}

// --- §19A.9: MCP failure SHALL NOT terminate the editor -------------------

// traceability: untraced - this policy-only scaffold cannot establish F-017-STA-01 editor usability while MCP is degraded
#[test]
fn optional_mcp_failure_cannot_terminate_the_editor_core() {
    let lifecycle = Lifecycle::new();
    assert_eq!(lifecycle.failure_policy(), FailurePolicy::Survivable);
    assert!(
        !lifecycle.failure_policy().terminates_editor(),
        "v3 normative annex: no optional integration failure is fatal to the editor core"
    );
}

// --- the steps whose substance does not exist yet -------------------------

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn the_steps_with_no_owning_surface_say_so_in_code() {
    // This pins the declaration for the current scaffold. It does not detect
    // later implementation work elsewhere; that work must update the metadata.
    assert!(StartupStep::LoadConfiguration.substance_exists());
    assert!(StartupStep::InitializeCapabilityPolicy.substance_exists());
    assert!(StartupStep::InitializeTransport.substance_exists());

    assert!(!StartupStep::AdvertiseCapabilities.substance_exists());
    assert!(!StartupStep::RegisterWithEventLoop.substance_exists());
    assert!(!StartupStep::SurfaceStateInStatusBar.substance_exists());

    let pending = StartupStep::ALL
        .into_iter()
        .filter(|s| !s.substance_exists())
        .count();
    assert_eq!(
        pending, 3,
        "three of six startup steps await their owning wave"
    );
}

// traceability: untraced - §19A.9's ordered startup/shutdown sequences have no F- requirement in this manifest; F-017's rows cover tool invocation, degradation and limits, not lifecycle order
#[test]
fn every_step_is_numbered_as_the_spec_numbers_it() {
    for (i, step) in StartupStep::ALL.into_iter().enumerate() {
        assert_eq!(
            usize::from(step.position()),
            i + 1,
            "§19A.9 numbers its startup list from 1 and the display text quotes it"
        );
    }
    for (i, step) in ShutdownStep::ALL.into_iter().enumerate() {
        assert_eq!(usize::from(step.position()), i + 1);
    }
}
