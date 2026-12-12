//! B12-03: registrations inherit active stop bookkeeping; no transport signal is implied.
use super::GlobalStopController;
use editxr_document::ClientId;

fn assert_stopped_admission(ctrl: &GlobalStopController, id: &ClientId) {
    assert_eq!(
        ctrl.verify_mutation_allowed(id, false)
            .unwrap_err()
            .code
            .code(),
        1010
    );
    assert!(ctrl.verify_mutation_allowed(id, true).is_ok());
}

// traceability: untraced - B12-03-01 late registration stop-state bookkeeping (EX-253)
#[test]
fn b12_03_01_late_supported_agent_inherits_active_cancellation() {
    let mut ctrl = GlobalStopController::new();
    let summary = ctrl.stop_agents("human", 41);
    assert!(summary.cancelled_agents.is_empty());
    assert!(summary.unsupported_agents.is_empty());
    let id = ClientId("late-supported".into());
    ctrl.register_agent(id.clone(), true);
    assert!(
        ctrl.agents[&id].cancellation_requested,
        "late registration must inherit the active cancellation without a second stop"
    );
    assert!(ctrl.agents[&id].supports_cancellation);
    assert_eq!(ctrl.agents[&id].client_id, id);
    assert!(ctrl.is_stopped());
    assert_eq!(ctrl.stopped_at_ms, Some(41));
    assert_eq!(ctrl.stopped_by.as_deref(), Some("human"));
    assert_stopped_admission(&ctrl, &id);
}

// traceability: untraced - B12-03-02 same-ID replacement retains active cancellation (EX-253)
#[test]
fn b12_03_02_supported_reregistration_preserves_active_cancellation() {
    let mut ctrl = GlobalStopController::new();
    let id = ClientId("existing-supported".into());
    ctrl.register_agent(id.clone(), true);
    assert!(!ctrl.agents[&id].cancellation_requested);
    let summary = ctrl.stop_agents("human", 42);
    assert_eq!(summary.cancelled_agents, vec![id.clone()]);
    assert!(ctrl.agents[&id].cancellation_requested);
    ctrl.register_agent(id.clone(), true);
    assert!(
        ctrl.agents[&id].cancellation_requested,
        "same-ID replacement must not clear active cancellation"
    );
    assert_eq!(ctrl.agents.len(), 1);
    assert_eq!(ctrl.agents[&id].client_id, id);
    assert!(ctrl.agents[&id].supports_cancellation);
    assert_eq!(ctrl.stopped_at_ms, Some(42));
    assert_eq!(ctrl.stopped_by.as_deref(), Some("human"));
    assert_stopped_admission(&ctrl, &id);
}

// traceability: untraced - B12-03-03 explicit resume and later running registrations (EX-253)
#[test]
fn b12_03_03_resume_clears_markers_and_running_registrations_start_unrequested() {
    let mut ctrl = GlobalStopController::new();
    let existing = ClientId("existing".into());
    ctrl.register_agent(existing.clone(), true);
    ctrl.stop_agents("human", 43);
    assert!(ctrl.agents[&existing].cancellation_requested);
    assert_stopped_admission(&ctrl, &existing);
    assert!(ctrl.resume_agents());
    assert!(!ctrl.agents[&existing].cancellation_requested);
    assert!(!ctrl.is_stopped());
    assert_eq!(ctrl.stopped_at_ms, None);
    assert_eq!(ctrl.stopped_by, None);
    let later = ClientId("running-supported".into());
    ctrl.register_agent(later.clone(), true);
    ctrl.register_agent(existing.clone(), true);
    assert!(ctrl
        .agents
        .values()
        .all(|handle| !handle.cancellation_requested));
    for id in [&existing, &later] {
        assert!(ctrl.verify_mutation_allowed(id, false).is_ok());
        assert!(ctrl.verify_mutation_allowed(id, true).is_ok());
    }
    assert!(!ctrl.resume_agents());
}

// traceability: untraced - B12-03 retained unsupported/replaced capability and human admission controls (EX-253)
#[test]
fn b12_03_unsupported_agents_remain_unrequested_and_fail_closed_while_stopped() {
    let mut ctrl = GlobalStopController::new();
    let unsupported = ClientId("unsupported".into());
    let downgraded = ClientId("capability-changed".into());
    ctrl.register_agent(unsupported.clone(), false);
    ctrl.register_agent(downgraded.clone(), true);
    assert!(ctrl.verify_mutation_allowed(&unsupported, false).is_ok());
    let summary = ctrl.stop_agents("human", 44);
    assert_eq!(summary.cancelled_agents, vec![downgraded.clone()]);
    assert_eq!(summary.unsupported_agents, vec![unsupported.clone()]);
    assert!(ctrl.agents[&downgraded].cancellation_requested);
    ctrl.register_agent(downgraded.clone(), false);
    let late = ClientId("late-unsupported".into());
    ctrl.register_agent(late.clone(), false);
    for id in [&unsupported, &downgraded, &late] {
        assert!(!ctrl.agents[id].supports_cancellation);
        assert!(!ctrl.agents[id].cancellation_requested);
        assert_stopped_admission(&ctrl, id);
    }
    assert!(ctrl.is_stopped());
    assert_eq!(ctrl.stopped_at_ms, Some(44));
}
