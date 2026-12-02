//! Auxiliary model request tests.

use std::num::NonZeroU64;
use std::sync::Arc;

use serde_json::json;

use crate::auxiliary_model::AuxiliaryModel;
use crate::calibration::ContextCalibration;
use crate::catalog::ModelId;
use crate::context::{ContextBudget, HeuristicContextEstimator};
use crate::model::{MockModel, ModelRequest, ReasoningEffort};
use crate::request_option::StructuredOutputMode;
use crate::schema_contract::OutputSchema;

#[test]
fn summary_requests_drop_the_turns_fallback_mode_and_reasoning_depth() {
    // Arrange
    let summary = AuxiliaryModel {
        concurrency: None,
        context_budget: ContextBudget::new(NonZeroU64::new(1_000).expect("nonzero budget")),
        context_calibration: ContextCalibration::default(),
        context_estimator: Arc::new(HeuristicContextEstimator::DEFAULT),
        context_window: None,
        id: ModelId::new("host/cheap"),
        max_output: None,
        model: Arc::new(MockModel::new()),
        pricing: None,
        reasoning_effort: Some(ReasoningEffort::Low),
    };
    let schema = OutputSchema::new(json!({"type": "object"})).expect("valid schema");
    let mut request = ModelRequest::new("summarize", schema)
        .with_optional_reasoning_effort(Some(ReasoningEffort::High));
    request.set_structured_output(StructuredOutputMode::JsonSchema);

    // Act
    let summary_request = summary.request(&request);

    // Assert
    assert_eq!(summary_request.structured_output(), None);
    assert_eq!(
        summary_request.model_reasoning_effort(),
        Some(ReasoningEffort::Low)
    );
    assert_eq!(
        request.structured_output(),
        Some(StructuredOutputMode::JsonSchema)
    );
}
