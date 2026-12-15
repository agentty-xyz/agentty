//! Tests for per-model folding, list pricing, and context fill of harness
//! model requests.

use std::collections::BTreeMap;

use ag_contracts::{
    ApiEquivalentCost, ContextFill, CostBasis, CostEstimate, ModelUsage, PlanLogin, PricedCost,
    TurnUsage,
};
use ag_harness::provider::ModelProvider;
use ag_harness::{Cost, RunEventKind, Usage};
use serde_json::{Value, json};

use crate::agent::native::ModelSelection;
use crate::agent::native::usage::UsageMeter;

/// Returns a `model_request_completed` event answered by `model`.
fn request(model: &Value, cost: &Value, input: u64, unreported_requests: u32) -> RunEventKind {
    serde_json::from_value(json!({
        "type": "model_request_completed",
        "cost": cost,
        "model": model,
        "usage": {
            "input": input,
            "output": 100,
            "cache_read": input / 2,
            "cache_write": null,
            "reasoning": 10,
            "unreported_requests": unreported_requests
        }
    }))
    .expect("run event")
}

/// Returns a meter for a run on `key` with an empty environment.
fn meter(key: &str) -> UsageMeter {
    UsageMeter::new(
        &ModelSelection::from_key(key).expect("known model"),
        &BTreeMap::new(),
        None,
    )
}

/// Returns the context window the harness provider catalog declares for an
/// Anthropic model.
fn anthropic_window(model: &str) -> Option<u64> {
    ModelProvider::Anthropic
        .model_spec(model)
        .and_then(|spec| spec.context_window())
}

/// Returns the cost the harness reports for `usage` answered by the metered
/// model `key`: its tokens at the list prices Agentty registers.
fn harness_cost(key: &str, usage: &Usage) -> Cost {
    let pricing = ModelSelection::from_key(key)
        .and_then(|selection| selection.catalog_spec())
        .and_then(|spec| spec.pricing())
        .expect("list prices");

    Cost::of(usage, pricing)
}

/// Returns the harness cost of the usage [`request`] reports for `input`
/// tokens answered by the metered model `key`.
fn request_cost(key: &str, input: u64) -> Value {
    let mut usage = Usage::default();
    usage.input = input;
    usage.output = 100;
    usage.cache_read = input / 2;

    json!(harness_cost(key, &usage))
}

#[test]
fn run_model_requests_keep_their_harness_cost_and_fill_the_run_window() {
    // Arrange
    let key = "anthropic/claude-opus-5-5";
    let mut meter = meter(key);

    // Act
    meter.observe(&request(
        &Value::Null,
        &request_cost(key, 1_000_000),
        1_000_000,
        0,
    ));
    let usage = meter
        .observe(&request(
            &Value::Null,
            &request_cost(key, 400_000),
            400_000,
            0,
        ))
        .cloned()
        .expect("request folded");

    // Assert
    assert_eq!(
        usage.models,
        [ModelUsage {
            cache_read_tokens: Some(700_000),
            cache_write_tokens: None,
            context: Some(ContextFill {
                last_input_tokens: 400_000,
                peak_input_tokens: 1_000_000,
                window_tokens: anthropic_window("claude-opus-5-5"),
            }),
            cost: Some(CostEstimate::new(CostBasis::ListPrice, 2_944_000)),
            input_tokens: 1_400_000,
            output_tokens: 200,
            reasoning_tokens: Some(20),
            requests: 2,
            ..ModelUsage::new("claude-opus-5-5")
        }]
    );
}

#[test]
/// A request answered with usage after a response that was cut off without
/// any stays reported and priced: the cut-off response adds no unreported
/// request, so the turn's cost is the sum of its requests' costs.
fn a_request_answered_after_a_cut_off_response_keeps_its_cost_and_details() {
    // Arrange
    let key = "anthropic/claude-opus-5-5";
    let cost = request_cost(key, 400_000);
    let resent: RunEventKind = serde_json::from_value(json!({
        "type": "model_request_completed",
        "cost": cost,
        "model": null,
        "usage": {
            "input": 400_000,
            "output": 100,
            "cache_read": 200_000,
            "cache_write": null,
            "reasoning": 10,
            "unreported_requests": 0,
            "unreported_discarded_responses": 1
        }
    }))
    .expect("run event");
    // A request whose only response was cut off, as the harness reports
    // it: no tokens, a zero cost, and the cut-off response.
    let cut_off: RunEventKind = serde_json::from_value(json!({
        "type": "model_request_completed",
        "cost": {"micro_usd": 0, "pricing": "built_in"},
        "model": null,
        "usage": {
            "input": 0,
            "output": 0,
            "cache_read": 0,
            "cache_write": null,
            "reasoning": 0,
            "unreported_requests": 0,
            "unreported_discarded_responses": 1
        }
    }))
    .expect("run event");
    let mut meter = meter(key);

    // Act
    meter.observe(&resent);
    let folded_cut_off = meter.observe(&cut_off).is_some();
    meter.observe(&request(&Value::Null, &cost, 400_000, 0));
    let usage = meter.finish();

    // Assert: the cut-off request folds nothing, so the turn's cost stays
    // the sum of its other requests' costs.
    assert!(!folded_cut_off);
    let per_request = cost["micro_usd"].as_u64().expect("request cost");
    assert_eq!(
        usage.models,
        [ModelUsage {
            cache_read_tokens: Some(400_000),
            cache_write_tokens: None,
            context: Some(ContextFill::of_request(
                400_000,
                anthropic_window("claude-opus-5-5")
            )),
            cost: Some(CostEstimate::new(CostBasis::ListPrice, per_request * 2)),
            input_tokens: 800_000,
            output_tokens: 200,
            reasoning_tokens: Some(20),
            requests: 2,
            ..ModelUsage::new("claude-opus-5-5")
        }]
    );
}

#[test]
/// The harness prices a metered model's request, and the meter keeps that
/// figure, labelling it a list price and an upper bound only when cache
/// reads were priced at the input price. A metered request the harness left
/// without a cost stays without one: the meter prices nothing itself.
fn harness_costs_keep_their_figure_and_gain_their_labels() {
    // Arrange
    // Uncached, cached at a declared cache price, cached without one (an
    // upper bound), and a prompt billed at the long-context tier.
    let cases = [
        ("anthropic/claude-opus-5-5", 1_000, 0, None, false),
        ("anthropic/claude-opus-5-5", 1_000, 400, Some(200), false),
        ("qwen/qwen3.8-max", 1_000, 400, None, true),
        ("anthropic/claude-haiku-5-5", 150_000, 50_000, None, false),
    ];

    for (key, input, cache_read, cache_write, upper_bound) in cases {
        let mut usage = Usage::default();
        usage.input = input;
        usage.output = 100;
        usage.cache_read = cache_read;
        usage.cache_write = cache_write;
        usage.reasoning = 10;
        let cost = harness_cost(key, &usage);
        let folded = |cost: Value| {
            let event = serde_json::from_value(json!({
                "type": "model_request_completed",
                "cost": cost,
                "model": null,
                "usage": usage,
            }))
            .expect("run event");
            let mut meter = meter(key);
            meter.observe(&event);

            meter.finish().models[0].cost
        };

        // Act
        let priced = folded(json!(cost));
        let unpriced = folded(Value::Null);

        // Assert
        assert_eq!(
            priced,
            Some(CostEstimate::charged(PricedCost {
                basis: CostBasis::ListPrice,
                micro_usd: cost.micro_usd,
                upper_bound,
            })),
            "{key}"
        );
        assert_eq!(unpriced, None, "{key}");
    }
}

#[test]
fn summary_requests_keep_their_model_price_and_window() {
    // Arrange
    let mut meter = meter("anthropic/claude-opus-5-5");
    let haiku_window = anthropic_window("claude-haiku-5-5");

    // Act
    meter.observe(&request(
        &json!("anthropic/claude-haiku-5-5"),
        &json!({"micro_usd": 42, "pricing": "host"}),
        2_000,
        0,
    ));
    meter.observe(&request(
        &Value::Null,
        &request_cost("anthropic/claude-opus-5-5", 1_000),
        1_000,
        0,
    ));
    let usage = meter.finish();

    // Assert
    let summary = &usage.models[0];
    assert_eq!(summary.model, "claude-haiku-5-5");
    assert_eq!(
        summary.cost,
        Some(CostEstimate::new(CostBasis::HostPrice, 42))
    );
    assert_eq!(
        summary.context.and_then(|context| context.window_tokens),
        haiku_window
    );
    assert_eq!(usage.models[1].model, "claude-opus-5-5");
    assert_eq!(
        usage.context().map(|context| context.last_input_tokens),
        Some(1_000)
    );
}

/// Returns a `model_request_completed` event of a delegated child answered
/// by `model`.
fn child_request(model: &Value, cost: &Value, input: u64) -> RunEventKind {
    let mut event = json!({
        "type": "model_request_completed",
        "cost": cost,
        "delegate_call_id": "call-1",
        "model": model,
        "usage": {
            "input": input,
            "output": 100,
            "cache_read": 0,
            "cache_write": null,
            "reasoning": 0,
            "unreported_requests": 0
        }
    });

    serde_json::from_value(event.take()).expect("run event")
}

#[test]
fn delegated_requests_count_under_the_model_that_answered_them() {
    // Arrange
    let mut meter = meter("anthropic/claude-opus-5-5");
    let haiku = json!("anthropic/claude-haiku-5-5");
    let harness_cost = json!({"micro_usd": 1_500, "pricing": "built_in"});

    // Act
    meter.observe(&request(&Value::Null, &Value::Null, 20_000, 0));
    meter.observe(&child_request(&haiku, &harness_cost, 3_000));
    meter.observe(&child_request(&haiku, &harness_cost, 4_000));
    meter.observe(&child_request(&Value::Null, &Value::Null, 5_000));
    let usage = meter.finish();

    // Assert
    assert_eq!(usage.models.len(), 2, "one entry per model: {usage:?}");
    let (child_model, lead_model) = (&usage.models[0], &usage.models[1]);
    // The harness priced the child's requests at the child model's prices.
    assert_eq!(child_model.model, "claude-haiku-5-5");
    assert_eq!(child_model.requests, 2);
    assert_eq!(child_model.input_tokens, 7_000);
    assert_eq!(
        child_model.cost,
        Some(CostEstimate::new(CostBasis::ListPrice, 3_000))
    );
    assert_eq!(child_model.context, None);
    // A child on the run's own model counts with the run's requests.
    assert_eq!(lead_model.model, "claude-opus-5-5");
    assert_eq!(lead_model.requests, 2);
    assert_eq!(lead_model.input_tokens, 25_000);
    // The turn's total includes every child request.
    let total = usage.total().expect("total");
    assert_eq!(total.requests, 4);
    assert_eq!(total.input_tokens, 32_000);
    // Only the run's own request says how full the session's context is.
    assert_eq!(
        usage.context().map(|context| context.last_input_tokens),
        Some(20_000)
    );
}

#[test]
/// Records Gemini requests under the bare ids users pick, the Neon one
/// shared with Antigravity, priced and windowed from the Gemini catalog.
fn gemini_requests_keep_their_picked_ids_prices_and_windows() {
    // Arrange
    let neon = "gemini/gemini-4-neon";
    let carbon = "gemini/gemini-4-carbon";
    let mut meter = meter(neon);

    // Act
    meter.observe(&request(
        &json!(carbon),
        &request_cost(carbon, 2_000),
        2_000,
        0,
    ));
    meter.observe(&request(&Value::Null, &request_cost(neon, 1_000), 1_000, 0));
    let usage = meter.finish();

    // Assert
    let gemini_window = ModelProvider::Gemini
        .model_spec("gemini-4-neon")
        .and_then(|spec| spec.context_window());
    assert_eq!(gemini_window, Some(1_048_576));
    for (model_usage, id) in usage
        .models
        .iter()
        .zip(["gemini-4-carbon", "gemini-4-neon"])
    {
        assert_eq!(model_usage.model, id);
        assert_eq!(
            model_usage
                .context
                .and_then(|context| context.window_tokens),
            gemini_window,
            "{id}"
        );
        assert_eq!(
            model_usage
                .cost
                .and_then(CostEstimate::charge)
                .map(|cost| cost.basis),
            Some(CostBasis::ListPrice),
            "{id}"
        );
    }
    assert_eq!(usage.models.len(), 2);
}

#[test]
fn endpoint_reported_costs_price_openai_compatible_requests() {
    // Arrange
    let reported = json!({"micro_usd": 860, "pricing": "endpoint"});
    let host_priced = json!({"micro_usd": 42, "pricing": "host"});
    let cost_of = |cost: &Value, unreported_requests: u32| {
        let mut meter = meter("openai-compatible/qwen3:latest");
        meter.observe(&request(&Value::Null, cost, 1_000, unreported_requests));

        meter.finish().models[0].cost
    };

    // Act
    let costs = [
        cost_of(&reported, 0),
        // The endpoint reported its charge without both token counts.
        cost_of(&reported, 1),
        // A price of unknown token counts is no charge.
        cost_of(&host_priced, 1),
        cost_of(&Value::Null, 0),
    ];

    // Assert
    let endpoint_reported = Some(CostEstimate::new(CostBasis::EndpointReported, 860));
    assert_eq!(costs, [endpoint_reported, endpoint_reported, None, None]);
}

#[test]
fn unreported_requests_keep_only_reported_counts_and_stay_unpriced() {
    // Arrange
    let cases = [
        ("openai-compatible/qwen3:latest", 0, None),
        (
            "anthropic/claude-opus-5-5",
            2_000,
            Some(ContextFill::of_request(
                2_000,
                anthropic_window("claude-opus-5-5"),
            )),
        ),
    ];

    for (key, input, expected_context) in cases {
        let mut meter = meter(key);

        // Act
        let usage = meter
            .observe(&request(&Value::Null, &Value::Null, input, 1))
            .cloned()
            .expect("request folded");

        // Assert
        assert_eq!(
            usage.models,
            [ModelUsage {
                context: expected_context,
                input_tokens: input,
                output_tokens: 100,
                ..ModelUsage::unreported(ModelSelection::model_id_of(key), 1)
            }],
            "{key}"
        );
    }
}

#[test]
/// A turn's reasoning count is known only when the provider reported one
/// for every request, an explicit zero included; otherwise it is unknown
/// rather than zero.
fn reasoning_is_known_only_when_every_request_reported_it() {
    // Arrange
    let key = "anthropic/claude-opus-5-5";
    let reasoned = |reasoning: u64, reasoning_unreported_requests: u32| -> RunEventKind {
        serde_json::from_value(json!({
            "type": "model_request_completed",
            "cost": null,
            "model": null,
            "usage": {
                "input": 1_000,
                "output": 100,
                "cache_read": 0,
                "cache_write": null,
                "reasoning": reasoning,
                "unreported_requests": 0,
                "reasoning_unreported_requests": reasoning_unreported_requests
            }
        }))
        .expect("run event")
    };
    let cases = [
        ("no request reported", [(0, 1), (0, 1)], None),
        ("every request reported", [(5, 0), (3, 0)], Some(8)),
        ("an explicit zero", [(0, 0), (0, 0)], Some(0)),
        ("one request omitted", [(5, 0), (0, 1)], None),
    ];

    for (name, requests, expected) in cases {
        let mut meter = meter(key);

        // Act
        for (reasoning, unreported) in requests {
            meter.observe(&reasoned(reasoning, unreported));
        }
        let usage = meter.finish();

        // Assert
        assert_eq!(usage.models[0].reasoning_tokens, expected, "{name}");
        assert_eq!(usage.models[0].requests, 2, "{name}");
    }
}

#[test]
fn chatgpt_plan_requests_carry_the_api_equivalent_of_their_openai_twin() {
    // Arrange
    let mut twinned = meter("chatgpt/gpt-6.1-sol");
    let mut untwinned = meter("chatgpt/gpt-6.1-terra");

    // Act
    let twinned_cost = twinned
        .observe(&request(&Value::Null, &Value::Null, 10_000, 0))
        .and_then(|usage| usage.models[0].cost);
    let untwinned_usage = untwinned
        .observe(&request(&Value::Null, &Value::Null, 10_000, 0))
        .cloned()
        .expect("request folded");

    // Assert
    // 10,000 input tokens, half of them cached, and 100 output tokens at
    // GPT-6.1 Sol's list prices: 5,000 uncached at $2, 5,000 cached at
    // $0.10, and 100 output at $10 per million tokens. The cached half has a
    // declared price, so the figure is not an upper bound.
    assert_eq!(
        twinned_cost,
        Some(CostEstimate::plan_billed(ApiEquivalentCost {
            cost: PricedCost {
                basis: CostBasis::ListPrice,
                micro_usd: 10_000 + 500 + 1_000,
                upper_bound: false,
            },
            login: Some(PlanLogin::ChatGpt),
        }))
    );
    assert_eq!(untwinned_usage.models[0].model, "chatgpt/gpt-6.1-terra");
    assert_eq!(untwinned_usage.models[0].cost, None);
}

#[test]
fn other_events_fold_nothing() {
    // Arrange
    let mut meter = meter("anthropic/claude-opus-5-5");
    let event: RunEventKind =
        serde_json::from_value(json!({"type": "item_started", "id": 1, "item_kind": "message"}))
            .expect("run event");

    // Act
    let usage = meter.observe(&event);

    // Assert
    assert_eq!(usage, None);
    assert_eq!(meter.finish(), TurnUsage::default());
}
