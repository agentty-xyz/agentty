//! Cataloged model that answers some of a session's requests in place of
//! the session's model: compaction checkpoints and in-turn round summaries,
//! or the children of `delegate` calls.

use std::cmp;
use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::calibration::ContextCalibration;
use crate::catalog::{ModelHandle, ModelId, Pricing};
use crate::context::{ContextBudget, ContextEstimator};
use crate::engine::Engine;
use crate::model::{Model, ModelRequest, ReasoningEffort};

/// Context budget and estimator the host set explicitly, which size every
/// provider request, including an auxiliary model's, in place of a declared
/// profile.
#[derive(Clone, Default)]
pub(crate) struct SizingOverrides {
    pub(crate) context_budget: Option<ContextBudget>,
    pub(crate) context_estimator: Option<Arc<dyn ContextEstimator>>,
}

/// A cataloged model that answers in place of the session's, with its
/// request budget, estimator, reasoning depth, prices, maximum output, and
/// concurrency cap, and a calibration of its own, so its usage never
/// calibrates the session model's estimates. Clones share the calibration.
#[derive(Clone)]
pub(crate) struct AuxiliaryModel {
    /// Permits of the model's own concurrency cap, shared by every harness
    /// built from its catalog; `None` without a cap.
    pub(crate) concurrency: Option<Arc<Semaphore>>,
    pub(crate) context_budget: ContextBudget,
    pub(crate) context_calibration: ContextCalibration,
    pub(crate) context_estimator: Arc<dyn ContextEstimator>,
    /// Cataloged context window in tokens, reported with each request.
    pub(crate) context_window: Option<u64>,
    pub(crate) id: ModelId,
    /// Cataloged maximum output, which bounds a request's budget estimate.
    pub(crate) max_output: Option<u64>,
    pub(crate) model: Arc<dyn Model>,
    /// Prices of the model, which give each of its requests its cost.
    pub(crate) pricing: Option<Pricing>,
    /// Reasoning depth of every request the model answers; `None` leaves
    /// the provider's default.
    pub(crate) reasoning_effort: Option<ReasoningEffort>,
}

impl AuxiliaryModel {
    /// Returns the model `handle` resolved, asked for `reasoning_effort`
    /// and sized by the host's explicit `overrides`, else by its declared
    /// profile, else by the session's `context_budget` and
    /// `context_estimator`; an explicit budget larger than the declared one
    /// gives way to it.
    pub(crate) fn new(
        handle: &ModelHandle,
        overrides: &SizingOverrides,
        context_budget: ContextBudget,
        context_estimator: &Arc<dyn ContextEstimator>,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> Self {
        let profile_estimator = handle
            .profile()
            .map(|profile| Arc::new(profile.estimator()) as Arc<dyn ContextEstimator>);
        let context_estimator = overrides
            .context_estimator
            .clone()
            .or(profile_estimator)
            .unwrap_or_else(|| Arc::clone(context_estimator));
        // An explicit budget may lower the model's declared window but
        // never raise it past what the model accepts.
        let context_budget = match (overrides.context_budget, handle.context_budget()) {
            (Some(explicit), Some(declared)) => {
                cmp::min_by_key(explicit, declared, |budget| budget.max_request_weight())
            }
            (explicit, declared) => explicit.or(declared).unwrap_or(context_budget),
        };
        let spec = handle.spec();

        Self {
            concurrency: handle.concurrency(),
            context_budget,
            context_calibration: ContextCalibration::default(),
            context_estimator,
            context_window: spec.context_window(),
            id: handle.id().clone(),
            max_output: spec.max_output(),
            model: handle.model(),
            pricing: spec.pricing(),
            reasoning_effort,
        }
    }

    /// Returns `engine` with this model as the one that answers its turn:
    /// sized by and calibrating its own estimates at its own reasoning
    /// depth, metered by its own concurrency cap, and priced at its prices.
    pub(crate) fn answering<'a>(&'a self, engine: Engine<'a>) -> Engine<'a> {
        Engine {
            concurrency: self.concurrency.as_deref(),
            context_budget: self.context_budget,
            context_calibration: &self.context_calibration,
            context_estimator: &self.context_estimator,
            context_window: self.context_window,
            max_output: self.max_output,
            model: &self.model,
            model_id: Some(&self.id),
            model_reasoning_effort: self.reasoning_effort,
            pricing: self.pricing,
            ..engine
        }
    }

    /// Returns `request` at this model's reasoning depth and in its own
    /// structured-output mode, replacing the depth the request asked of the
    /// session's model and any fallback mode the turn switched to, which
    /// this model may not accept.
    pub(crate) fn request(&self, request: &ModelRequest) -> ModelRequest {
        request
            .clone()
            .with_optional_reasoning_effort(self.reasoning_effort)
            .with_model_structured_output()
    }
}

#[cfg(test)]
#[path = "auxiliary_model_test.rs"]
mod tests;
