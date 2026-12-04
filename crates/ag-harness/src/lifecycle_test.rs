//! Lifecycle observability unit tests for event ordering, observer panic
//! isolation, reentrant delivery, and stable telemetry names.

use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Barrier, Condvar, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use super::{
    ContextSummaryErrorType, ContextSummaryTrigger, LifecycleEmitter, LifecycleEvent,
    LifecycleEventKind, LifecycleId, LifecycleObserver, LifecycleObserverSet,
    LifecycleOperationGuard, ModelResponseType, ToolErrorType, ToolUnavailableReason,
    TurnErrorType,
};
use crate::catalog::Pricing;
use crate::error::ErrorKind;
use crate::limit::LimitKind;
use crate::model::{
    CompletionMetadata, CompletionUsage, ModelError, ModelErrorType, ProviderStatus,
};

fn completion_metadata() -> CompletionMetadata {
    CompletionMetadata::new("stop")
}

fn emit_tool_terminal_events(emitter: &LifecycleEmitter, turn_id: LifecycleId) {
    let mut completed_tool = emitter
        .request_tool(
            "provider-completed".to_string(),
            "read".to_string(),
            Some(turn_id),
        )
        .expect("tool should be observed");
    completed_tool.started();
    completed_tool.completed(None);
    emitter
        .request_tool(
            "provider-denied".to_string(),
            "read".to_string(),
            Some(turn_id),
        )
        .expect("tool should be observed")
        .denied(ToolUnavailableReason::Denied);
    emitter
        .request_tool(
            "provider-failed".to_string(),
            "read".to_string(),
            Some(turn_id),
        )
        .expect("tool should be observed")
        .failed(ToolErrorType::Execution);
    drop(
        emitter
            .request_tool(
                "provider-cancelled".to_string(),
                "read".to_string(),
                Some(turn_id),
            )
            .expect("tool should be observed"),
    );
}

#[test]
fn model_response_types_have_stable_display_names() {
    // Arrange
    let response_types = [
        ModelResponseType::Output,
        ModelResponseType::ToolCall,
        ModelResponseType::Truncated,
    ];

    // Act
    let display_names = response_types.map(|response_type| response_type.to_string());

    // Assert
    assert_eq!(display_names, ["output", "tool call", "truncated"]);
}

fn recording_emitter() -> (LifecycleEmitter, Arc<Mutex<Vec<LifecycleEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let emitter = LifecycleEmitter::new(move |event| {
        observed_events
            .lock()
            .expect("event recorder should not be poisoned")
            .push(event);
    });

    (emitter, events)
}

struct CountingOperationGuard {
    active_scopes: Arc<AtomicUsize>,
    panics_on_drop: bool,
}

impl LifecycleOperationGuard for CountingOperationGuard {}

impl Drop for CountingOperationGuard {
    fn drop(&mut self) {
        self.active_scopes.fetch_sub(1, AtomicOrdering::SeqCst);
        if self.panics_on_drop {
            std::panic::resume_unwind(Box::new("operation guard drop failed"));
        }
    }
}

struct ScopeObserver {
    active_scopes: Arc<AtomicUsize>,
    panics_on_drop: bool,
    panics_on_enter: bool,
}

impl LifecycleObserver for ScopeObserver {
    fn observe(&self, _event: LifecycleEvent) {}

    fn enter_operation(
        &self,
        _operation_id: LifecycleId,
    ) -> Option<Box<dyn LifecycleOperationGuard>> {
        if self.panics_on_enter {
            std::panic::resume_unwind(Box::new("operation scope failed"));
        }
        self.active_scopes.fetch_add(1, AtomicOrdering::SeqCst);

        Some(Box::new(CountingOperationGuard {
            active_scopes: Arc::clone(&self.active_scopes),
            panics_on_drop: self.panics_on_drop,
        }))
    }
}

#[tokio::test]
async fn observer_set_composes_operation_scopes_and_isolates_all_panics() {
    // Arrange
    let active_scopes = Arc::new(AtomicUsize::new(0));
    let observers = LifecycleObserverSet::new(ScopeObserver {
        active_scopes: Arc::clone(&active_scopes),
        panics_on_drop: false,
        panics_on_enter: true,
    })
    .with_observer(ScopeObserver {
        active_scopes: Arc::clone(&active_scopes),
        panics_on_drop: false,
        panics_on_enter: false,
    })
    .with_observer(ScopeObserver {
        active_scopes: Arc::clone(&active_scopes),
        panics_on_drop: true,
        panics_on_enter: false,
    });
    let emitter = LifecycleEmitter::new(observers);
    let request = emitter
        .start_model_request(None, 0, None, None)
        .expect("model request should be observed");

    // Act
    let active_during_operation = request
        .scope(async {
            tokio::task::yield_now().await;

            active_scopes.load(AtomicOrdering::SeqCst)
        })
        .await;

    // Assert
    assert_eq!(active_during_operation, 2);
    assert_eq!(active_scopes.load(AtomicOrdering::SeqCst), 0);
    request.completed(None, ModelResponseType::Output);
}

#[tokio::test]
async fn direct_operation_scope_panic_does_not_change_control_flow() {
    // Arrange
    let active_scopes = Arc::new(AtomicUsize::new(0));
    let emitter = LifecycleEmitter::new(ScopeObserver {
        active_scopes,
        panics_on_drop: false,
        panics_on_enter: true,
    });
    let request = emitter
        .start_model_request(None, 0, None, None)
        .expect("model request should be observed");

    // Act
    let output = request.scope(async { 42 }).await;

    // Assert
    assert_eq!(output, 42);
    request.completed(None, ModelResponseType::Output);
}

#[tokio::test]
async fn direct_operation_guard_drop_panic_does_not_change_control_flow() {
    // Arrange
    let active_scopes = Arc::new(AtomicUsize::new(0));
    let emitter = LifecycleEmitter::new(ScopeObserver {
        active_scopes: Arc::clone(&active_scopes),
        panics_on_drop: true,
        panics_on_enter: false,
    });
    let request = emitter
        .start_model_request(None, 0, None, None)
        .expect("model request should be observed");

    // Act
    let output = request.scope(async { 42 }).await;

    // Assert
    assert_eq!(output, 42);
    assert_eq!(active_scopes.load(AtomicOrdering::SeqCst), 0);
    request.completed(None, ModelResponseType::Output);
}

#[test]
fn observer_set_preserves_order_during_reentrant_delivery() {
    // Arrange
    let emitter_holder = Arc::new(Mutex::new(None::<LifecycleEmitter>));
    let first_emitter = Arc::clone(&emitter_holder);
    let deliveries = Arc::new(Mutex::new(Vec::new()));
    let first_deliveries = Arc::clone(&deliveries);
    let second_deliveries = Arc::clone(&deliveries);
    let observers = LifecycleObserverSet::new(move |event: LifecycleEvent| {
        let sequence = event.sequence();
        first_deliveries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((0, sequence));
        if sequence == 0 {
            first_emitter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .expect("emitter should be available to its observer")
                .emit(LifecycleEventKind::TurnStarted {
                    turn_id: LifecycleId(1),
                });
        }
    })
    .with_observer(move |event: LifecycleEvent| {
        second_deliveries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((1, event.sequence()));
    });
    let emitter = LifecycleEmitter::new(observers);
    *emitter_holder
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(emitter.clone());

    // Act
    emitter.emit(LifecycleEventKind::TurnStarted {
        turn_id: LifecycleId(0),
    });

    // Assert
    assert_eq!(
        *deliveries.lock().unwrap_or_else(PoisonError::into_inner),
        vec![(0, 0), (1, 0), (0, 1), (1, 1)]
    );
}

#[test]
fn observer_set_isolates_each_observer_panic() {
    // Arrange
    let deliveries = Arc::new(Mutex::new(Vec::new()));
    let recorded_deliveries = Arc::clone(&deliveries);
    let observers = LifecycleObserverSet::new(|_| {
        std::panic::resume_unwind(Box::new("observer failed"));
    })
    .with_observer(move |event: LifecycleEvent| {
        recorded_deliveries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.sequence());
    });
    let emitter = LifecycleEmitter::new(observers);

    // Act
    emitter.emit(LifecycleEventKind::TurnStarted {
        turn_id: LifecycleId(0),
    });
    emitter.emit(LifecycleEventKind::TurnStarted {
        turn_id: LifecycleId(1),
    });

    // Assert
    assert_eq!(
        *deliveries.lock().unwrap_or_else(PoisonError::into_inner),
        vec![0, 1]
    );
}

#[test]
fn emits_ordered_terminal_events_for_every_operation() {
    // Arrange
    let (emitter, events) = recording_emitter();
    let turn_id = LifecycleId(41);

    // Act
    emitter
        .start_turn()
        .expect("turn should be observed")
        .completed();
    emitter
        .start_turn()
        .expect("turn should be observed")
        .failed(TurnErrorType::RepositoryRequired, ErrorKind::Config);
    drop(emitter.start_turn().expect("turn should be observed"));
    emitter
        .start_model_request(None, 0, None, Some(turn_id))
        .expect("model request should be observed")
        .completed(Some(completion_metadata()), ModelResponseType::Output);
    emitter
        .start_model_request(None, 1, None, Some(turn_id))
        .expect("model request should be observed")
        .failed(&ModelError::classified_request(
            ModelErrorType::Provider,
            ProviderStatus {
                attempts: Some(3),
                http_status: Some(503),
                retry_wait: Some(Duration::from_millis(2_250)),
                ..ProviderStatus::default()
            },
            std::io::Error::other("unavailable").into(),
        ));
    drop(
        emitter
            .start_model_request(None, 2, None, Some(turn_id))
            .expect("model request should be observed"),
    );
    emit_tool_terminal_events(&emitter, turn_id);

    // Assert
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert_eq!(
        events
            .iter()
            .map(LifecycleEvent::sequence)
            .collect::<Vec<_>>(),
        (0..events.len() as u64).collect::<Vec<_>>()
    );
    assert_eq!(
        events[0].kind(),
        &LifecycleEventKind::TurnStarted {
            turn_id: LifecycleId(0),
        }
    );
    assert!(matches!(
        events[2].kind(),
        LifecycleEventKind::TurnStarted { turn_id } if turn_id.get() == 1
    ));
    assert!(matches!(
        events[5].kind(),
        LifecycleEventKind::TurnFailed {
            error_type: TurnErrorType::Cancelled,
            ..
        }
    ));
    assert!(matches!(
        events[9].kind(),
        LifecycleEventKind::ModelRequestFailed {
            attempts: Some(3),
            error_type: ModelErrorType::Provider,
            http_status: Some(503),
            retry_wait: Some(wait),
            ..
        } if *wait == Duration::from_millis(2_250)
    ));
    assert!(matches!(
        events[11].kind(),
        LifecycleEventKind::ModelRequestCancelled { .. }
    ));
    assert!(matches!(
        events[14].kind(),
        LifecycleEventKind::ToolCompleted { .. }
    ));
    assert!(matches!(
        events[16].kind(),
        LifecycleEventKind::ToolDenied {
            reason: ToolUnavailableReason::Denied,
            ..
        }
    ));
    assert!(matches!(
        events[18].kind(),
        LifecycleEventKind::ToolFailed {
            error_type: ToolErrorType::Execution,
            ..
        }
    ));
    assert!(matches!(
        events[20].kind(),
        LifecycleEventKind::ToolFailed {
            error_type: ToolErrorType::Cancelled,
            ..
        }
    ));
}

#[test]
fn disabled_emitter_allocates_no_lifecycle_state() {
    // Arrange
    let emitter = LifecycleEmitter::default();

    // Act
    let turn = emitter.start_turn();
    let model_request = emitter.start_model_request(None, 0, None, None);
    let tool = emitter.request_tool("provider-call".to_string(), "read".to_string(), None);
    emitter.emit(LifecycleEventKind::TurnStarted {
        turn_id: LifecycleId(0),
    });

    // Assert
    assert!(!emitter.is_enabled());
    assert!(turn.is_none());
    assert!(model_request.is_none());
    assert!(tool.is_none());
}

#[test]
fn observer_panics_do_not_change_control_flow() {
    // Arrange
    let emitter = LifecycleEmitter::new(|_| {
        std::panic::resume_unwind(Box::new("observer failed"));
    });

    // Act
    let turn = emitter.start_turn().expect("turn should still start");
    turn.completed();

    // Assert
    assert!(emitter.is_enabled());
}

#[test]
fn serializes_concurrent_observer_delivery() {
    // Arrange
    let release_first = Arc::new((Mutex::new(false), Condvar::new()));
    let observer_release = Arc::clone(&release_first);
    let (delivered, delivery) = mpsc::channel();
    let emitter = LifecycleEmitter::new(move |event: LifecycleEvent| {
        delivered
            .send(event.sequence())
            .expect("delivery receiver should remain available");
        if event.sequence() == 0 {
            let (released, ready) = &*observer_release;
            let released = released.lock().unwrap_or_else(PoisonError::into_inner);
            let _released = ready
                .wait_while(released, |released| !*released)
                .unwrap_or_else(PoisonError::into_inner);
        }
    });
    let first_emitter = emitter.clone();
    let second_emitter = emitter;
    let second_ready = Arc::new(Barrier::new(2));
    let thread_ready = Arc::clone(&second_ready);

    // Act
    let first = thread::spawn(move || {
        first_emitter.emit(LifecycleEventKind::TurnStarted {
            turn_id: LifecycleId(0),
        });
    });
    assert_eq!(
        delivery
            .recv_timeout(Duration::from_secs(1))
            .expect("first event should enter the observer"),
        0
    );
    let second = thread::spawn(move || {
        thread_ready.wait();
        second_emitter.emit(LifecycleEventKind::TurnStarted {
            turn_id: LifecycleId(1),
        });
    });
    second_ready.wait();
    let concurrent_delivery = delivery.recv_timeout(Duration::from_millis(100));
    let (released, ready) = &*release_first;
    *released.lock().unwrap_or_else(PoisonError::into_inner) = true;
    ready.notify_one();
    first.join().expect("first emitter should finish");
    second.join().expect("second emitter should finish");

    // Assert
    assert!(concurrent_delivery.is_err());
    assert_eq!(
        delivery
            .recv_timeout(Duration::from_secs(1))
            .expect("second event should follow the first"),
        1
    );
}

#[test]
fn supports_reentrant_observer_delivery() {
    // Arrange
    let emitter_holder = Arc::new(Mutex::new(None::<LifecycleEmitter>));
    let observer_emitter = Arc::clone(&emitter_holder);
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer_events = Arc::clone(&events);
    let emitter = LifecycleEmitter::new(move |event: LifecycleEvent| {
        let sequence = event.sequence();
        observer_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(sequence);
        if sequence == 0 {
            observer_emitter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .expect("emitter should be available to its observer")
                .emit(LifecycleEventKind::TurnStarted {
                    turn_id: LifecycleId(1),
                });
        }
    });
    *emitter_holder
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(emitter.clone());

    // Act
    emitter.emit(LifecycleEventKind::TurnStarted {
        turn_id: LifecycleId(0),
    });

    // Assert
    assert_eq!(
        *events.lock().unwrap_or_else(PoisonError::into_inner),
        vec![0, 1]
    );
}

#[test]
fn starts_tool_execution_timer_after_started_observer() {
    // Arrange
    let observer_time = Arc::new(Mutex::new(None));
    let recorded_time = Arc::clone(&observer_time);
    let emitter = LifecycleEmitter::new(move |event: LifecycleEvent| {
        if matches!(event.kind(), LifecycleEventKind::ToolStarted { .. }) {
            *recorded_time.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        }
    });
    let turn_id = LifecycleId(0);
    let mut tool = emitter
        .request_tool(
            "provider-call".to_string(),
            "read".to_string(),
            Some(turn_id),
        )
        .expect("tool should be observed");

    // Act
    tool.started();
    let execution_started_at = tool.started_at;
    tool.completed(None);

    // Assert
    let observer_time = observer_time
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .expect("started observer should record its time");
    assert!(execution_started_at >= observer_time);
}

#[test]
fn context_summaries_emit_one_terminal_event_each() {
    // Arrange
    let (emitter, events) = recording_emitter();
    let turn_id = Some(LifecycleId(7));

    // Act
    emitter
        .start_context_summary(ContextSummaryTrigger::Proactive, turn_id)
        .expect("summary should be observed")
        .completed(4);
    emitter
        .start_context_summary(ContextSummaryTrigger::ContextOverflow, turn_id)
        .expect("summary should be observed")
        .failed(ContextSummaryErrorType::Rejected);
    drop(
        emitter
            .start_context_summary(ContextSummaryTrigger::Proactive, None)
            .expect("summary should be observed"),
    );
    let disabled = LifecycleEmitter::default()
        .start_context_summary(ContextSummaryTrigger::Proactive, turn_id)
        .is_none();

    // Assert
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert!(matches!(
        events[0].kind(),
        LifecycleEventKind::ContextSummaryStarted {
            trigger: ContextSummaryTrigger::Proactive,
            turn_id: Some(LifecycleId(7)),
            ..
        }
    ));
    assert!(matches!(
        events[1].kind(),
        LifecycleEventKind::ContextSummaryCompleted {
            summarized_tool_calls: 4,
            ..
        }
    ));
    assert!(matches!(
        events[3].kind(),
        LifecycleEventKind::ContextSummaryFailed {
            error_type: ContextSummaryErrorType::Rejected,
            ..
        }
    ));
    assert!(matches!(
        events[5].kind(),
        LifecycleEventKind::ContextSummaryFailed {
            error_type: ContextSummaryErrorType::Cancelled,
            turn_id: None,
            ..
        }
    ));
    assert_eq!(events.len(), 6);
    assert!(disabled);
}

#[test]
fn completed_requests_carry_the_answering_models_cost_and_window() {
    // Arrange
    let (emitter, events) = recording_emitter();
    let pricing = Pricing::built_in(1_000_000, 2_000_000);
    let reported = CompletionMetadata::new("stop").with_usage(Some(
        CompletionUsage::default()
            .with_input_tokens(Some(10))
            .with_output_tokens(Some(5)),
    ));
    let cached = CompletionMetadata::new("stop").with_usage(Some(
        CompletionUsage::default()
            .with_cache_hit_tokens(Some(4))
            .with_input_tokens(Some(10))
            .with_output_tokens(Some(5)),
    ));
    let cache_priced = Pricing::built_in_cached(1_000_000, 2_000_000, 100_000, Some(1_000_000));
    // The endpoint reported what it charged, with cache reads and, in the
    // second, without its token counts.
    let charged = CompletionMetadata::new("stop").with_usage(Some(
        CompletionUsage::default()
            .with_cache_hit_tokens(Some(4))
            .with_cost_micro_usd(Some(7))
            .with_input_tokens(Some(10))
            .with_output_tokens(Some(5)),
    ));
    let charged_uncounted = CompletionMetadata::new("stop").with_usage(Some(
        CompletionUsage::default().with_cost_micro_usd(Some(7)),
    ));
    let cases = [
        // A model with prices ignores the reported amount.
        (Some(pricing), Some(charged.clone()), Some((20, true))),
        (None, Some(charged), Some((7, false))),
        (None, Some(charged_uncounted), Some((7, false))),
        (Some(pricing), Some(reported.clone()), Some((20, false))),
        // Cache reads priced at the undeclared cache-read price, the input
        // price, make the cost an upper bound.
        (Some(pricing), Some(cached.clone()), Some((20, true))),
        (Some(cache_priced), Some(cached), Some((16, false))),
        (Some(pricing), Some(completion_metadata()), None),
        (Some(pricing), None, None),
        (None, Some(reported), None),
    ];

    // Act
    for (pricing, completion, _) in &cases {
        emitter
            .start_model_request(None, 0, None, None)
            .expect("model request should be observed")
            .with_model_spec(*pricing, Some(1_000))
            .completed(completion.clone(), ModelResponseType::Output);
    }

    // Assert
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    let completed = events
        .iter()
        .filter_map(|event| match event.kind() {
            LifecycleEventKind::ModelRequestCompleted {
                context_window,
                cost,
                cost_upper_bound,
                ..
            } => Some((
                *context_window,
                cost.map(|cost| (cost.micro_usd, *cost_upper_bound)),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        cases
            .iter()
            .map(|(_, _, cost)| (Some(1_000), *cost))
            .collect::<Vec<_>>()
    );
}

#[test]
fn context_summary_kinds_have_stable_telemetry_values() {
    // Arrange
    let triggers = [
        ContextSummaryTrigger::Proactive,
        ContextSummaryTrigger::ContextOverflow,
    ];
    let errors = [
        ContextSummaryErrorType::Cancelled,
        ContextSummaryErrorType::InvalidOutput,
        ContextSummaryErrorType::Model,
        ContextSummaryErrorType::Rejected,
        ContextSummaryErrorType::BudgetExhausted,
    ];

    // Act
    let trigger_values = triggers.map(ContextSummaryTrigger::as_str);
    let error_values = errors.map(ContextSummaryErrorType::as_str);

    // Assert
    assert_eq!(trigger_values, ["proactive", "context_overflow"]);
    assert_eq!(
        error_values,
        [
            "cancelled",
            "context_summary_invalid_output",
            "context_summary_model_error",
            "context_summary_rejected",
            "context_summary_budget_exhausted"
        ]
    );
}

#[test]
fn turn_error_types_have_stable_telemetry_values() {
    // Arrange
    let labels = [
        TurnErrorType::Cancelled,
        TurnErrorType::Model(ModelErrorType::Provider),
        TurnErrorType::Tool,
        TurnErrorType::ApprovalTimeout,
        TurnErrorType::ContextBudget,
        TurnErrorType::RepeatedToolCalls,
        TurnErrorType::RemovedResultsRefetched,
        TurnErrorType::RunLimit(LimitKind::ModelRequests),
        TurnErrorType::RunLimit(LimitKind::ToolCalls),
        TurnErrorType::RunLimit(LimitKind::Tokens),
        TurnErrorType::RunLimit(LimitKind::WallTime),
        TurnErrorType::RunLimit(LimitKind::Cost),
        TurnErrorType::BudgetLedger(LimitKind::Cost),
        TurnErrorType::BudgetLedger(LimitKind::Tokens),
        TurnErrorType::BudgetLedger(LimitKind::ModelRequests),
        TurnErrorType::BudgetLedger(LimitKind::ToolCalls),
        TurnErrorType::BudgetLedger(LimitKind::WallTime),
        TurnErrorType::BudgetLedger(LimitKind::WindowQuota),
        TurnErrorType::RunLimit(LimitKind::WindowQuota),
        TurnErrorType::RepositoryRequired,
        TurnErrorType::ComparisonRepositoryMismatch,
        TurnErrorType::Session,
        TurnErrorType::SandboxUnavailable,
    ];

    // Act
    let values = labels.map(TurnErrorType::as_str);

    // Assert
    assert_eq!(
        values,
        [
            "cancelled",
            "provider_error",
            "tool_execution_error",
            "approval_timeout",
            "context_budget_exceeded",
            "repeated_tool_calls",
            "removed_results_refetched",
            "run_limit_model_requests",
            "run_limit_tool_calls",
            "run_limit_tokens",
            "run_limit_wall_time",
            "budget_ledger_cost",
            "budget_ledger_cost",
            "budget_ledger_tokens",
            "budget_ledger_model_requests",
            "budget_ledger_tool_calls",
            "budget_ledger_wall_time",
            "budget_ledger_window_quota",
            "budget_ledger_window_quota",
            "repository_required",
            "comparison_repository_mismatch",
            "session_error",
            "sandbox_unavailable",
        ]
    );
}

#[test]
fn tool_error_kinds_have_stable_telemetry_values() {
    // Act
    let values = [ToolErrorType::Cancelled, ToolErrorType::Execution].map(ToolErrorType::as_str);

    // Assert
    assert_eq!(values, ["cancelled", "tool_execution_error"]);
}
