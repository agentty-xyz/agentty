//! Checks the models Agentty's live benchmark runs on and delegates to
//! against the harness provider catalog.
//!
//! The benchmark lives in the `agentty` app, which cannot reach the
//! catalog, so this crate owns the model table the benchmark includes, and
//! this target fails when a listed model leaves the catalog, loses tool
//! calls, or stops being the cheaper one, before a live run could.

use ag_harness::catalog::Pricing;
use ag_harness::provider::ModelProvider;

#[path = "support/benchmark_models.rs"]
mod model;

/// Returns the catalog provider `name` selects and the model id it knows
/// `model` by, without the prefix a `ChatGPT` plan model is picked with.
fn cataloged<'model>(name: &str, model: &'model str) -> Option<(ModelProvider, &'model str)> {
    let provider = ModelProvider::all()
        .iter()
        .copied()
        .find(|provider| provider.as_str() == name)?;
    let id = model
        .strip_prefix(provider.as_str())
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(model);

    Some((provider, id))
}

/// Returns the list prices of `model`: its own, or those of the same-named
/// `OpenAI` API model for a `ChatGPT` plan model, which bills a flat fee.
fn list_prices(provider: ModelProvider, model: &str) -> Option<Pricing> {
    provider
        .pricing(model)
        .or_else(|| ModelProvider::OpenAi.pricing(model))
}

#[test]
fn every_benchmark_model_is_cataloged_and_each_smaller_model_is_cheaper() {
    for models in &model::PROVIDER_MODELS {
        // Arrange
        let (provider, default) =
            cataloged(models.provider, models.default).expect("a harness provider");

        // Act
        let default_spec = provider.model_spec(default);
        let default_prices = list_prices(provider, default);

        // Assert
        assert!(
            default_spec.is_some(),
            "{} is not cataloged",
            models.default
        );
        let Some(smaller) = models.smaller else {
            continue;
        };
        let (_, smaller_id) = cataloged(models.provider, smaller).expect("a harness provider");
        let makes_tool_calls = provider
            .model_spec(smaller_id)
            .is_some_and(|spec| spec.capabilities().tool_calls());
        assert!(
            makes_tool_calls,
            "{smaller} is not cataloged with tool calls"
        );
        let prices =
            default_prices
                .zip(list_prices(provider, smaller_id))
                .map(|(default, smaller)| {
                    (
                        smaller.input_per_mtok_micro_usd() < default.input_per_mtok_micro_usd(),
                        smaller.output_per_mtok_micro_usd() < default.output_per_mtok_micro_usd(),
                    )
                });
        assert_eq!(
            prices,
            Some((true, true)),
            "{smaller} is not cheaper than {}",
            models.default
        );
    }
}
