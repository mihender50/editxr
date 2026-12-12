//! Unit tests for natural language intent evaluation and deterministic autoformatting.

use crate::intent::{
    execute_intent_transform, IntentError, IntentRequest, JevIntentEvaluator,
    RuleBasedIntentEvaluator, TargetOperation,
};

// traceability: untraced canonical jev roadmap table conversion test
#[test]
fn test_canonical_roadmap_table_conversion() {
    let evaluator = RuleBasedIntentEvaluator::new();
    let prompt = "convert this list into a 3-column table comparing item, cost, and frequency";
    let selected_text = "- Coffee: $5 daily\n- Gym: $50 monthly\n- Internet: $80 monthly";

    let request = IntentRequest::new(prompt, selected_text);
    let outcome = evaluator
        .evaluate_intent(&request)
        .expect("evaluation succeeds");

    assert_eq!(outcome.target_operation, TargetOperation::TableConvert);
    assert!(
        outcome.confidence >= 0.90,
        "expected high confidence for clear table intent"
    );
    assert!(outcome.is_actionable());

    let transformed = execute_intent_transform(outcome.target_operation, prompt, selected_text)
        .expect("transformation succeeds");

    assert!(transformed.contains("| Item | Cost | Frequency |"));
    assert!(transformed.contains("| :--- | :--- | :--- |"));
    assert!(transformed.contains("| Coffee | $5 | daily |"));
    assert!(transformed.contains("| Gym | $50 | monthly |"));
    assert!(transformed.contains("| Internet | $80 | monthly |"));
}

// traceability: untraced fenced code block formatting test
#[test]
fn test_code_fence_formatting() {
    let evaluator = RuleBasedIntentEvaluator::new();
    let prompt = "wrap this in a rust code block";
    let selected_text = "fn main() {\n    println!(\"hello editxr\");\n}";

    let request = IntentRequest::new(prompt, selected_text);
    let outcome = evaluator
        .evaluate_intent(&request)
        .expect("evaluation succeeds");

    assert_eq!(outcome.target_operation, TargetOperation::FormatCode);
    assert!(outcome.confidence >= 0.85);

    let transformed = execute_intent_transform(outcome.target_operation, prompt, selected_text)
        .expect("transformation succeeds");

    assert!(transformed.starts_with("```rust\n"));
    assert!(transformed.contains("println!(\"hello editxr\");"));
    assert!(transformed.ends_with("\n```\n"));
}

// traceability: untraced callout admonition block creation test
#[test]
fn test_callout_admonition_creation() {
    let evaluator = RuleBasedIntentEvaluator::new();
    let prompt = "turn this into a warning callout";
    let selected_text = "Do not force push to protected branches without coordination.";

    let request = IntentRequest::new(prompt, selected_text);
    let outcome = evaluator
        .evaluate_intent(&request)
        .expect("evaluation succeeds");

    assert_eq!(outcome.target_operation, TargetOperation::CreateCallout);
    assert!(outcome.confidence >= 0.85);

    let transformed = execute_intent_transform(outcome.target_operation, prompt, selected_text)
        .expect("transformation succeeds");

    assert!(transformed.starts_with("> [!WARNING]\n"));
    assert!(transformed.contains("> Do not force push to protected branches"));
}

// traceability: untraced heading outline hierarchy restructuring test
#[test]
fn test_heading_structure_transformation() {
    let evaluator = RuleBasedIntentEvaluator::new();
    let prompt = "change these lines to h3 headings";
    let selected_text = "# Overview\n## Architecture\n### Implementation";

    let request = IntentRequest::new(prompt, selected_text);
    let outcome = evaluator
        .evaluate_intent(&request)
        .expect("evaluation succeeds");

    assert_eq!(outcome.target_operation, TargetOperation::HeadingStructure);
    assert!(outcome.confidence >= 0.80);

    let transformed = execute_intent_transform(outcome.target_operation, prompt, selected_text)
        .expect("transformation succeeds");

    assert!(transformed.contains("### Overview\n"));
    assert!(transformed.contains("### Architecture\n"));
    assert!(transformed.contains("### Implementation\n"));
}

// traceability: untraced unmapped non-editor prompt negative test
#[test]
fn test_unmapped_operation_classification() {
    let evaluator = RuleBasedIntentEvaluator::new();
    let prompt = "tell me a joke about text editors";
    let selected_text = "some irrelevant text";

    let request = IntentRequest::new(prompt, selected_text);
    let outcome = evaluator
        .evaluate_intent(&request)
        .expect("evaluation succeeds");

    assert_eq!(outcome.target_operation, TargetOperation::Other);
    assert!(outcome.confidence < 0.50);
    assert!(!outcome.is_actionable());

    let err = execute_intent_transform(outcome.target_operation, prompt, selected_text)
        .expect_err("should reject transform for Other");
    match err {
        IntentError::TransformationFailed(msg) => {
            assert!(msg.contains("cannot transform"));
        }
        _ => panic!("unexpected error variant"),
    }
}

// traceability: untraced empty prompt negative unw test
#[test]
fn test_empty_prompt_rejected_as_invalid_payload() {
    let evaluator = RuleBasedIntentEvaluator::new();
    let request = IntentRequest::new("   ", "some text");
    let err = evaluator
        .evaluate_intent(&request)
        .expect_err("must reject empty prompt");

    match err {
        IntentError::InvalidPayload(msg) => {
            assert!(msg.contains("empty"));
        }
        _ => panic!("unexpected error variant: {err:?}"),
    }
}

// traceability: untraced empty selection table transform negative unw test
#[test]
fn test_empty_selection_table_transform_rejected() {
    let err = execute_intent_transform(TargetOperation::TableConvert, "make a table", "   \n\n  ")
        .expect_err("must reject empty selection");

    match err {
        IntentError::TransformationFailed(msg) => {
            assert!(msg.contains("selected text is empty"));
        }
        _ => panic!("unexpected error variant: {err:?}"),
    }
}
