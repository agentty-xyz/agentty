//! Cost arithmetic in micro-USD, per-turn usage accumulation, and session
//! totals over known, unknown, and unpriced turns.

use std::time::Duration;

use serde_json::json;

use super::{Cost, StoredTurnUsage, TurnUsage, UsageTotals};
use crate::catalog::{Pricing, PricingSource};
use crate::lifecycle::ModelResponseType;
use crate::model::{CompletionMetadata, CompletionUsage, DiscardedResponse};
use crate::run::Usage;
use crate::turn::{ModelRequestActivity, TurnOutcome, TurnReport};

/// Returns usage of `input` and `output` tokens, `cache_read` of them read
/// from the provider's cache.
fn usage(input: u64, cache_read: u64, output: u64) -> Usage {
    Usage {
        input,
        output,
        cache_read,
        ..Usage::default()
    }
}

/// Returns a request whose provider reported `input` and `output` tokens,
/// none of them reasoning.
fn request(input: u64, output: u64) -> ModelRequestActivity {
    let usage = CompletionUsage::default()
        .with_input_tokens(Some(input))
        .with_output_tokens(Some(output))
        .with_reasoning_tokens(Some(0));

    ModelRequestActivity::new(
        Some(CompletionMetadata::new("stop").with_usage(Some(usage))),
        Duration::ZERO,
        ModelResponseType::Output,
    )
}

#[test]
fn cost_bills_uncached_input_cached_input_and_output_at_their_prices() {
    // Arrange
    let pricing = Pricing::new(3_000_000, 15_000_000).with_cache_read(300_000);
    let mut tokens = usage(1_000, 400, 300);
    tokens.reasoning = 100;

    // Act
    let cost = Cost::of(&tokens, pricing);

    // Assert
    // 600 uncached input at $3, 400 cached at $0.30, and 300 output at $15
    // per million tokens; reasoning is already part of the output.
    assert_eq!(cost.micro_usd, 1_800 + 120 + 4_500);
    assert_eq!(cost.pricing, PricingSource::Host);
}

#[test]
fn cost_of_a_long_prompt_bills_every_token_at_the_long_context_prices() {
    // Arrange
    let pricing = Pricing::new(100_000, 500_000)
        .with_cache_read(10_000)
        .with_long_context(
            100_000,
            Pricing::new(500_000, 2_500_000).with_cache_read(50_000),
        );

    // Act
    let short = Cost::of(&usage(100_000, 60_000, 1_000), pricing);
    // Cache reads count toward the prompt, which then bills in full at the
    // long-context prices.
    let long = Cost::of(&usage(100_001, 60_000, 1_000), pricing);

    // Assert
    // 40,000 uncached at $0.10, 60,000 cached at $0.01, and 1,000 output at
    // $0.50 per million tokens.
    assert_eq!(short.micro_usd, 4_000 + 600 + 500);
    // 40,001 uncached at $0.50, 60,000 cached at $0.05, and 1,000 output at
    // $2.50 per million tokens.
    assert_eq!(long.micro_usd, 20_001 + 3_000 + 2_500);
}

#[test]
fn cost_without_cache_prices_bills_cached_input_at_the_input_price() {
    // Arrange
    let pricing = Pricing::built_in(1_000_000, 2_000_000);
    let mut written = usage(1_000, 400, 0);
    written.cache_write = Some(200);

    // Act
    let read = Cost::of(&usage(1_000, 400, 10), pricing);
    let write = Cost::of(&written, pricing.with_cache_write(5_000_000));

    // Assert
    assert_eq!(read.micro_usd, 1_000 + 20);
    assert_eq!(read.pricing, PricingSource::BuiltIn);
    assert_eq!(write.micro_usd, 400 + 400 + 1_000);
    assert_eq!(write.pricing, PricingSource::Host);
}

#[test]
fn cost_rounds_to_the_nearest_micro_usd_with_halves_up() {
    // Arrange
    let one_token = usage(1, 0, 0);

    // Act
    let micro_usd = [499_999, 500_000, 1_499_999, 1_500_000]
        .map(|price| Cost::of(&one_token, Pricing::new(price, 0)).micro_usd);

    // Assert
    assert_eq!(micro_usd, [0, 1, 1, 2]);
}

#[test]
fn cost_saturates_instead_of_overflowing() {
    // Arrange
    let most = usage(u64::MAX, 0, u64::MAX);
    let exact = usage(u64::MAX, 0, 0);

    // Act
    let saturated = Cost::of(&most, Pricing::new(u64::MAX, u64::MAX));
    let fitting = Cost::of(&exact, Pricing::new(1_000_000, 0));
    let summed = fitting.saturating_add(fitting);

    // Assert
    assert_eq!(saturated.micro_usd, u64::MAX);
    assert_eq!(fitting.micro_usd, u64::MAX);
    assert_eq!(summed.micro_usd, u64::MAX);
}

#[test]
fn cost_of_cache_reads_beyond_the_input_count_bills_no_uncached_input() {
    // Arrange
    let inconsistent = usage(10, 50, 0);

    // Act
    let cost = Cost::of(
        &inconsistent,
        Pricing::new(1_000_000, 0).with_cache_read(100_000),
    );

    // Assert
    assert_eq!(cost.micro_usd, 5);
}

#[test]
fn report_cost_sums_each_requests_own_cost_and_needs_every_price() {
    // Arrange
    let pricing = Pricing::new(500_000, 0);
    let summary_pricing = Pricing::new(2_000_000, 0);
    let priced_at = |pricing: Option<Pricing>| {
        let activity = request(1, 0);
        let usage = Usage::from_report(&TurnReport::new(
            Duration::ZERO,
            vec![activity.clone()],
            Vec::new(),
        ));

        activity.with_answerer(None, pricing.map(|pricing| Cost::of(&usage, pricing)))
    };
    let report =
        |requests: Vec<ModelRequestActivity>| TurnReport::new(Duration::ZERO, requests, Vec::new());
    let mixed = report(vec![
        priced_at(Some(pricing)),
        priced_at(Some(pricing)),
        priced_at(Some(summary_pricing)),
    ]);
    let partly_unpriced = report(vec![priced_at(Some(pricing)), priced_at(None)]);

    // Act
    let priced = Cost::of_report(&mixed, Some(pricing));
    let unpriced_run = Cost::of_report(&mixed, None);
    let unpriced_request = Cost::of_report(&partly_unpriced, Some(pricing));
    let nothing = Cost::of_report(&report(Vec::new()), Some(pricing));

    // Assert
    assert_eq!(priced.map(|cost| cost.micro_usd), Some(4));
    assert_eq!(unpriced_run, None);
    assert_eq!(unpriced_request, None);
    assert_eq!(nothing.map(|cost| cost.micro_usd), Some(0));
}

/// Returns the metadata of a response that reported `input` tokens and,
/// when its endpoint reported one, the `cost_micro_usd` it charged.
fn charged(input: u64, cost_micro_usd: Option<u64>) -> CompletionUsage {
    CompletionUsage::default()
        .with_cost_micro_usd(cost_micro_usd)
        .with_input_tokens(Some(input))
        .with_output_tokens(Some(0))
}

#[test]
fn an_endpoint_reported_cost_prices_only_a_model_without_prices() {
    // Arrange
    let pricing = Pricing::new(1_000_000, 0);
    let answer = |usage: CompletionUsage| CompletionMetadata::new("stop").with_usage(Some(usage));
    let reported = answer(charged(1_000, Some(860)));
    let unreported = answer(charged(1_000, None));
    // Two responses were discarded before the answer; one of them and the
    // answer reported a charge.
    let retried = answer(charged(1_000, Some(860)))
        .with_discarded_usage(vec![charged(500, Some(40)), charged(500, None)]);
    let endpoint = |micro_usd: u64| {
        Some(Cost {
            micro_usd,
            pricing: PricingSource::Endpoint,
        })
    };

    // Act
    let priced_model = Cost::of_completion(Some(&reported), Some(pricing));
    let priced_retry = Cost::of_completion(Some(&retried), Some(pricing));
    let unpriced_model = Cost::of_completion(Some(&reported), None);
    let summed = Cost::of_completion(Some(&retried), None);
    let list_priced = Cost::of_completion(Some(&unreported), Some(pricing));
    let unknown = Cost::of_completion(Some(&unreported), None);
    let unanswered = Cost::of_completion(None, None);

    // Assert
    // A model with prices bills its tokens, discarded responses included,
    // whatever its endpoint reported.
    let host = |micro_usd: u64| Some((micro_usd, PricingSource::Host));
    let source = |cost: Option<Cost>| cost.map(|cost| (cost.micro_usd, cost.pricing));
    assert_eq!(source(priced_model), host(1_000));
    assert_eq!(source(priced_retry), host(2_000));
    assert_eq!(source(list_priced), host(1_000));
    assert_eq!(unpriced_model, endpoint(860));
    assert_eq!(summed, endpoint(900));
    assert_eq!(unknown, None);
    assert_eq!(unanswered, None);
}

#[test]
fn requests_with_an_endpoint_reported_cost_sum_without_the_run_models_prices() {
    // Arrange
    let pricing = Pricing::new(1_000_000, 0);
    let request = |cost_micro_usd: Option<u64>, pricing: Option<Pricing>| {
        let completion =
            CompletionMetadata::new("stop").with_usage(Some(charged(1_000, cost_micro_usd)));
        let cost = Cost::of_completion(Some(&completion), pricing);

        ModelRequestActivity::new(Some(completion), Duration::ZERO, ModelResponseType::Output)
            .with_answerer(None, cost)
    };
    let reported = [request(Some(860), None), request(Some(40), None)];
    // A summary model with prices answered the second request.
    let mixed = [request(Some(860), None), request(None, Some(pricing))];
    let partly_unknown = [request(Some(860), None), request(None, None)];
    let source = |cost: Option<Cost>| cost.map(|cost| (cost.micro_usd, cost.pricing));

    // Act
    let unpriced_run = Cost::of_requests(&reported, None);
    let priced_run = Cost::of_requests(&reported, Some(pricing));
    let mixed = Cost::of_requests(&mixed, None);
    let partly_unknown = Cost::of_requests(&partly_unknown, Some(pricing));

    // Assert
    assert_eq!(source(unpriced_run), Some((900, PricingSource::Endpoint)));
    assert_eq!(source(priced_run), Some((900, PricingSource::Endpoint)));
    assert_eq!(source(mixed), Some((1_860, PricingSource::Mixed)));
    assert_eq!(partly_unknown, None);
}

#[test]
fn cost_serializes_as_micro_usd_and_a_snake_case_source() -> Result<(), serde_json::Error> {
    // Arrange
    let cost = Cost::of(&usage(1_000, 0, 0), Pricing::built_in(1_000_000, 0));

    // Act
    let encoded = serde_json::to_value(cost)?;
    let decoded: Cost = serde_json::from_value(encoded.clone())?;

    // Assert
    assert_eq!(encoded, json!({"micro_usd": 1_000, "pricing": "built_in"}));
    assert_eq!(decoded, cost);

    Ok(())
}

#[test]
fn turn_usage_starts_at_zero_and_settles_from_a_stored_outcome() {
    // Arrange
    let pricing = Pricing::new(1_000_000, 2_000_000);
    let recorded = TurnUsage {
        cost: Some(Cost::of(&usage(5, 0, 0), pricing)),
        usage: usage(5, 0, 0),
    };
    let outcome = TurnOutcome::new(
        json!({}),
        TurnReport::new(
            Duration::ZERO,
            vec![request(100, 10), request(200, 20)],
            Vec::new(),
        ),
    );

    // Act
    let priced = TurnUsage::new(Some(pricing));
    let unpriced = TurnUsage::new(None);
    let kept = TurnUsage::settled(Some(recorded), Some(&outcome));
    let derived = TurnUsage::settled(None, Some(&outcome));
    let unknown = TurnUsage::settled(None, None);

    // Assert
    assert_eq!(priced.cost.map(|cost| cost.micro_usd), Some(0));
    assert_eq!(priced.usage, Usage::default());
    assert_eq!(unpriced, TurnUsage::default());
    assert_eq!(kept, Some(recorded));
    assert_eq!(
        derived,
        Some(TurnUsage {
            cost: None,
            usage: usage(300, 0, 30),
        }),
        "a turn stored before usage was recorded reads its outcome, unpriced"
    );
    assert_eq!(unknown, None);
}

#[test]
fn request_usage_sums_every_request_and_is_zero_without_one() {
    // Arrange
    let requests = [request(1, 2), request(3, 4)];

    // Act
    let summed = Usage::from_requests(&requests);
    let none = Usage::from_requests(&[]);

    // Assert
    assert_eq!(summed, usage(4, 0, 6));
    assert_eq!(none, Usage::default());
}

#[test]
fn request_usage_keeps_cache_writes_only_when_every_request_reports_them() {
    // Arrange
    let written = |cache_write| {
        CompletionUsage::default()
            .with_cache_hit_tokens(Some(5))
            .with_cache_miss_tokens(Some(5))
            .with_input_tokens(Some(10))
            .with_output_tokens(Some(1))
            .with_total_tokens(Some(11))
            .with_cache_write_tokens(cache_write)
    };

    // Act
    let reported = Usage::from_request(Some(&written(Some(5))));
    let summed = reported.saturating_add(Usage::from_request(Some(&written(Some(3)))));
    let unknown = reported.saturating_add(Usage::from_request(Some(&written(None))));

    // Assert
    assert_eq!(reported.cache_write, Some(5));
    assert_eq!(summed.cache_write, Some(8));
    assert_eq!(unknown.cache_write, None);
}

#[test]
fn request_usage_counts_the_requests_that_reported_no_reasoning() {
    // Arrange
    let reasoned = |reasoning| {
        Usage::from_request(Some(
            &CompletionUsage::default()
                .with_input_tokens(Some(10))
                .with_output_tokens(Some(8))
                .with_reasoning_tokens(reasoning),
        ))
    };
    let counts = |usage: Usage| (usage.reasoning, usage.reasoning_unreported_requests);

    // Act
    let omitted = reasoned(None).saturating_add(reasoned(None));
    let reported = reasoned(Some(5)).saturating_add(reasoned(Some(3)));
    let zero = reasoned(Some(0));
    let mixed = reasoned(Some(5)).saturating_add(reasoned(None));
    let without_usage = Usage::from_request(None);

    // Assert
    assert_eq!(counts(omitted), (0, 2));
    assert_eq!(counts(reported), (8, 0));
    assert_eq!(counts(zero), (0, 0));
    assert_eq!(counts(mixed), (5, 1));
    assert_eq!(counts(without_usage), (0, 1));
}

#[test]
fn completion_usage_counts_the_responses_discarded_before_it() {
    // Arrange
    let reported = |input| {
        CompletionUsage::default()
            .with_input_tokens(Some(input))
            .with_output_tokens(Some(1))
            .with_reasoning_tokens(Some(0))
    };
    let answered = CompletionMetadata::new("stop")
        .with_usage(Some(reported(40)))
        .with_discarded_usage(vec![reported(30), reported(20)]);
    let failed = CompletionMetadata::new("error").with_discarded_usage(vec![reported(30)]);
    let unreported = CompletionMetadata::new("stop");
    let silent = CompletionMetadata::new("stop").with_discarded_usage(vec![reported(30)]);

    // Act
    let answered = Usage::from_completion(Some(&answered));
    let failed = Usage::from_completion(Some(&failed));
    let silent = Usage::from_completion(Some(&silent));
    let unreported = Usage::from_completion(Some(&unreported));
    let unanswered = Usage::from_completion(None);

    // Assert
    assert_eq!(answered, usage(90, 0, 3));
    // A failure without a response of its own is not an unreported request.
    assert_eq!(failed, usage(30, 0, 1));
    // An answer without usage keeps the request's charge unknown, whatever
    // its discarded responses reported.
    assert_eq!(silent.unreported_requests, 1);
    assert_eq!(silent.input, 30);
    assert_eq!(unreported.unreported_requests, 1);
    assert_eq!(unanswered, unreported);
}

#[test]
fn a_discarded_response_without_usage_counts_as_unreported_never_as_zero() {
    // Arrange: a request whose first response was cut off after 120
    // characters without usage and whose second answered; a request that
    // ended with such a response; and a request answered at once.
    let reported = CompletionUsage::default()
        .with_input_tokens(Some(1_000))
        .with_output_tokens(Some(100))
        .with_reasoning_tokens(Some(0));
    let cut_off = DiscardedResponse::new(None, Some(120));
    let retried = CompletionMetadata::new("stop")
        .with_usage(Some(reported))
        .with_discarded_responses(vec![cut_off]);
    let ended = CompletionMetadata::new("error").with_discarded_responses(vec![cut_off]);
    let clean = CompletionMetadata::new("stop").with_usage(Some(reported));
    let pricing = Pricing::new(1_000_000, 2_000_000);
    let activity = |completion: CompletionMetadata| {
        let cost = Cost::of_completion(Some(&completion), Some(pricing));

        ModelRequestActivity::new(Some(completion), Duration::ZERO, ModelResponseType::Output)
            .with_answerer(None, cost)
    };
    let requests = [activity(retried), activity(ended), activity(clean)];

    // Act
    let unreported: Vec<_> = requests
        .iter()
        .map(ModelRequestActivity::unreported_responses)
        .collect();
    let total = Usage::from_requests(&requests);
    let cost = Cost::of_requests(&requests, Some(pricing));
    let totals = UsageTotals::from_turns(&[Some(TurnUsage { cost, usage: total })]);

    // Assert: the answered request stays reported and priced, with its
    // cut-off response counted apart, and the request that ended without
    // any usage adds only its cut-off response.
    assert_eq!(unreported, [1, 1, 0]);
    let ended = Usage::from_completion(requests[1].completion());
    assert!(ended.is_only_unreported_discarded());
    let retried = Usage::from_completion(requests[0].completion());
    assert_eq!((retried.input, retried.output), (1_000, 100));
    assert_eq!(retried.unreported_requests, 0);
    assert_eq!(retried.reasoning_unreported_requests, 0);
    assert_eq!(retried.unreported_discarded_responses, 1);
    assert!(!retried.is_only_unreported_discarded());
    assert_eq!(requests[0].cost().map(|cost| cost.micro_usd), Some(1_200));
    assert_eq!((total.input, total.output), (2_000, 200));
    assert_eq!(total.unreported_requests, 0);
    assert_eq!(total.reasoning_unreported_requests, 0);
    assert_eq!(total.unreported_discarded_responses, 2);
    assert_eq!(requests[1].cost().map(|cost| cost.micro_usd), Some(0));
    assert_eq!(cost.map(|cost| cost.micro_usd), Some(2_400));
    assert_eq!(totals.cost, cost);
    assert_eq!(totals.usage.unreported_discarded_responses, 2);
}

#[test]
fn a_request_without_an_answer_counts_its_discarded_responses_alone() {
    // Arrange
    let reported = CompletionUsage::default()
        .with_input_tokens(Some(30))
        .with_output_tokens(Some(1))
        .with_reasoning_tokens(Some(0));
    let cut_off = DiscardedResponse::new(None, Some(9));
    let failed = DiscardedResponse::new(Some(reported), Some(4));
    let counts = |finish_reason: &str, discarded: Vec<DiscardedResponse>| {
        let completion = CompletionMetadata::new(finish_reason).with_discarded_responses(discarded);
        let usage = Usage::from_completion(Some(&completion));

        (
            usage.input,
            usage.unreported_requests,
            usage.unreported_discarded_responses,
            Usage::unreported_responses(Some(&completion)),
        )
    };

    // Act
    let partly_reported = counts("error", vec![failed, cut_off]);
    let never_reported = counts("error", vec![cut_off, cut_off]);
    let silent_answer = counts("stop", vec![cut_off]);

    // Assert: what one response reported stays known beside the cut-off
    // one; without any, the request adds only its cut-off responses. An
    // answer without usage is an unreported request beside them.
    assert_eq!(partly_reported, (30, 0, 1, 1));
    assert_eq!(never_reported, (0, 0, 2, 2));
    assert_eq!(silent_answer, (0, 1, 1, 2));
    let unreported_answer = CompletionMetadata::new("stop").with_discarded_responses(vec![cut_off]);
    assert!(!Usage::from_completion(Some(&unreported_answer)).is_only_unreported_discarded());
    assert!(!Usage::default().is_only_unreported_discarded());
}

#[test]
fn a_request_recorded_earlier_reports_its_unreported_responses() -> Result<(), serde_json::Error> {
    // Arrange: requests as earlier reports recorded them: one answered with
    // usage after a discarded response that reported usage, and one rejected
    // without a response.
    let answered = json!({
        "completion": {
            "discarded_usage": [{"cache_hit": null, "cache_miss": null, "input": 30,
                "output": 1, "reasoning": null, "total": null}],
            "finish_reason": "stop",
            "response_id": null,
            "response_model": null,
            "system_fingerprint": null,
            "usage": {"cache_hit": null, "cache_miss": null, "input": 40, "output": 2,
                "reasoning": null, "total": null}
        },
        "duration": {"secs": 1, "nanos": 0},
        "response_type": "Output"
    });
    let rejected = json!({
        "completion": null,
        "cost": {"micro_usd": 0, "pricing": "built_in"},
        "duration": {"secs": 13, "nanos": 0},
        "rejected_output": true,
        "response_type": "Output"
    });

    // Act
    let answered: ModelRequestActivity = serde_json::from_value(answered)?;
    let rejected: ModelRequestActivity = serde_json::from_value(rejected)?;

    // Assert
    assert_eq!(answered.unreported_responses(), 0);
    let discarded: Vec<_> = answered
        .completion()
        .into_iter()
        .flat_map(CompletionMetadata::discarded_responses)
        .collect();
    assert_eq!(discarded.len(), 1);
    assert_eq!(discarded[0].output_chars(), None);
    assert_eq!(Usage::from_completion(answered.completion()).input, 70);
    assert!(rejected.rejected_output());
    assert_eq!(rejected.unreported_responses(), 1);

    Ok(())
}

#[test]
fn cost_sums_keep_a_shared_source_and_mix_different_ones() {
    // Arrange
    let host = Cost::of(&usage(1_000, 0, 0), Pricing::new(1_000_000, 0));
    let built_in = Cost::of(&usage(1_000, 0, 0), Pricing::built_in(1_000_000, 0));

    // Act
    let same = host.saturating_add(host);
    let mixed = host.saturating_add(built_in);

    // Assert
    assert_eq!((same.micro_usd, same.pricing), (2_000, PricingSource::Host));
    assert_eq!(
        (mixed.micro_usd, mixed.pricing),
        (2_000, PricingSource::Mixed)
    );
}

#[test]
fn stored_usage_decodes_its_golden_record_and_round_trips_every_source()
-> Result<(), serde_json::Error> {
    // Arrange
    let golden = r#"{"cache_read":200,"cache_write":null,"cost":{"micro_usd":3960,"pricing":"host"},"input":1000,"output":100,"reasoning":40,"unreported_requests":0}"#;
    let current = r#"{"cache_read":200,"cache_write":null,"cost":{"micro_usd":3960,"pricing":"host"},"input":1000,"output":100,"reasoning":40,"reasoning_unreported_requests":0,"unreported_discarded_responses":0,"unreported_requests":0}"#;
    let mut tokens = usage(1_000, 200, 100);
    tokens.reasoning = 40;
    let mut unreasoned = usage(1_000, 200, 100);
    unreasoned.reasoning_unreported_requests = 2;
    unreasoned.unreported_discarded_responses = 3;
    let expected = TurnUsage {
        cost: Some(Cost {
            micro_usd: 3_960,
            pricing: PricingSource::Host,
        }),
        usage: tokens,
    };
    let sources = [
        PricingSource::BuiltIn,
        PricingSource::Endpoint,
        PricingSource::Host,
        PricingSource::Mixed,
    ];
    let mut turns: Vec<TurnUsage> = sources
        .into_iter()
        .map(|pricing| TurnUsage {
            cost: Some(Cost {
                micro_usd: 1,
                pricing,
            }),
            usage: tokens,
        })
        .collect();
    turns.push(TurnUsage::default());
    turns.push(TurnUsage {
        cost: None,
        usage: unreasoned,
    });

    // Act
    let decoded = TurnUsage::from(serde_json::from_str::<StoredTurnUsage>(golden)?);
    let encoded = serde_json::to_string(&StoredTurnUsage::from(&expected))?;
    let round_trips = turns
        .iter()
        .map(|turn| {
            let stored = serde_json::to_string(&StoredTurnUsage::from(turn))?;

            Ok(TurnUsage::from(serde_json::from_str::<StoredTurnUsage>(
                &stored,
            )?))
        })
        .collect::<Result<Vec<_>, serde_json::Error>>()?;

    // Assert
    assert_eq!(decoded, expected, "records written so far keep decoding");
    assert_eq!(encoded, current, "the stored record only gains fields");
    assert_eq!(round_trips, turns);

    Ok(())
}

#[test]
fn usage_sum_keeps_cache_writes_only_when_both_are_known() {
    // Arrange
    let mut known = usage(10, 0, 0);
    known.cache_write = Some(4);

    // Act
    let both = known.saturating_add(known);
    let one = known.saturating_add(usage(10, 0, 0));

    // Assert
    assert_eq!(both.cache_write, Some(8));
    assert_eq!(one.cache_write, None);
}

#[test]
fn totals_count_unknown_and_unpriced_turns_and_sum_the_rest() {
    // Arrange
    let pricing = Pricing::new(1_000_000, 0);
    let mut cached = usage(100, 0, 5);
    cached.cache_write = Some(7);
    let priced = TurnUsage {
        cost: Some(Cost::of(&cached, pricing)),
        usage: cached,
    };
    let unpriced = TurnUsage {
        cost: None,
        usage: usage(20, 0, 1),
    };
    let listed = TurnUsage {
        cost: Some(Cost::of(&cached, Pricing::built_in(1_000_000, 0))),
        usage: cached,
    };
    let turns = [Some(priced), None, Some(unpriced), Some(priced)];

    // Act
    let totals = UsageTotals::from_turns(&turns);
    let only_unpriced = UsageTotals::from_turns(&[Some(TurnUsage {
        cost: None,
        usage: cached,
    })]);
    let mixed = UsageTotals::from_turns(&[Some(priced), Some(listed)]);

    // Assert
    assert_eq!(totals.turns, 4);
    assert_eq!(totals.unknown_turns, 1);
    assert_eq!(totals.unpriced_turns, 1);
    assert_eq!(
        totals.cost,
        Some(Cost {
            micro_usd: 200,
            pricing: PricingSource::Host,
        })
    );
    assert_eq!(totals.usage, usage(220, 0, 11));
    assert_eq!(only_unpriced.usage.cache_write, Some(7));
    assert_eq!(
        only_unpriced.cost, None,
        "no priced turn is no cost, not zero"
    );
    assert_eq!(
        mixed.cost.map(|cost| (cost.micro_usd, cost.pricing)),
        Some((200, PricingSource::Mixed))
    );
    assert_eq!(UsageTotals::from_turns(&[]), UsageTotals::default());
}
