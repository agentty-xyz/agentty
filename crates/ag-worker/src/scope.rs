//! Inherited run ownership scopes for child model calls and scoped run
//! clients.

use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::Poll;

use ag_contracts::{OneShotError, OneShotRequest, OneShotSubmission, UsagePurpose};
use ag_telemetry::{CaptureToolContent, Context, FutureExt as _, TraceContextExt as _};
use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::RunClient;

tokio::task_local! {
    static CURRENT: RunContext;
}

/// Ownership inherited by child model calls, independently of queue ordering.
#[derive(Clone, Default)]
pub struct RunScope {
    /// Cancellation source added by this scope; enclosing tokens remain active.
    pub cancellation: Option<CancellationToken>,
    /// Enclosing workflow operation or logical run.
    pub parent_id: Option<String>,
    /// Owning project, including work outside a session.
    pub project_id: Option<i64>,
    /// Human-readable execution purpose.
    pub purpose: Option<String>,
    /// Owning session, when applicable.
    pub session_id: Option<String>,
    /// Work the run's usage is recorded under for its session; runs without
    /// one, or without a session, record none. [`UsagePurpose::Other`] is a
    /// default: a named purpose replaces it, whether a nested scope, a
    /// wrapping client, or the scope submitting through a client names it.
    pub usage_purpose: Option<UsagePurpose>,
}

/// Captured ownership and every independently cancelable enclosing scope.
#[derive(Clone, Default)]
pub(crate) struct RunContext {
    pub(crate) phase_trace: Option<Context>,
    pub(crate) scope: RunScope,
    pub(crate) trace: Context,
    cancellations: Vec<CancellationToken>,
    resources: Vec<Arc<dyn Send + Sync>>,
}

impl RunContext {
    fn new(scope: RunScope) -> Self {
        Self {
            phase_trace: None,
            cancellations: scope.cancellation.iter().cloned().collect(),
            resources: Vec::new(),
            scope,
            trace: Context::current(),
        }
    }

    pub(crate) fn current() -> Self {
        CURRENT
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Self::new(RunScope::default()))
    }

    fn inherited(mut self) -> Self {
        let parent = Self::current();
        self.phase_trace = self.phase_trace.or(parent.phase_trace);
        let capture_policy = self
            .trace
            .get::<CaptureToolContent>()
            .or_else(|| parent.trace.get::<CaptureToolContent>())
            .copied();
        if !self.trace.span().span_context().is_valid() {
            self.trace = parent.trace;
        }
        self.phase_trace = self.phase_trace.filter(|phase| {
            phase.span().span_context().trace_id() == self.trace.span().span_context().trace_id()
        });
        if let Some(policy) = capture_policy {
            self.trace = self.trace.with_value(policy);
        }
        self.cancellations.extend(parent.cancellations);
        self.resources.extend(parent.resources);
        self.scope = RunScope {
            cancellation: self.scope.cancellation.or(parent.scope.cancellation),
            parent_id: self.scope.parent_id.or(parent.scope.parent_id),
            project_id: self.scope.project_id.or(parent.scope.project_id),
            purpose: self.scope.purpose.or(parent.scope.purpose),
            session_id: self.scope.session_id.or(parent.scope.session_id),
            usage_purpose: Self::named_usage_purpose(
                self.scope.usage_purpose,
                parent.scope.usage_purpose,
            ),
        };

        self
    }

    /// Returns the usage purpose of a scope merged over its enclosing one:
    /// its own, unless that is absent or the catch-all
    /// [`UsagePurpose::Other`] while the enclosing scope has one.
    ///
    /// A client captured for a session carries the catch-all, and a submission
    /// merges that client over the scope submitting through it. Preferring a
    /// named purpose keeps title or commit work labeled on either side.
    fn named_usage_purpose(
        own: Option<UsagePurpose>,
        enclosing: Option<UsagePurpose>,
    ) -> Option<UsagePurpose> {
        match (own, enclosing) {
            (None | Some(UsagePurpose::Other), Some(_)) => enclosing,
            _ => own,
        }
    }

    /// Retains a resource in every child submitted from this context until
    /// that child finishes cleanup and terminal bookkeeping.
    pub(crate) fn retain(&mut self, resource: Arc<dyn Send + Sync>) {
        self.resources.push(resource);
    }

    /// Whether any enclosing token was canceled.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancellations
            .iter()
            .any(CancellationToken::is_cancelled)
    }

    /// Waits for any enclosing token without spawning propagation tasks.
    pub(crate) async fn cancelled(&self) {
        let mut cancellations: Vec<_> = self
            .cancellations
            .iter()
            .map(|token| Box::pin(token.cancelled()))
            .collect();
        poll_fn(|context| {
            if cancellations
                .iter_mut()
                .any(|future| future.as_mut().poll(context).is_ready())
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

#[cfg(test)]
#[path = "scope_test.rs"]
mod tests;

/// Executes host work with inherited run ownership. Spawned tasks must carry a
/// scoped client explicitly; Tokio task-local values do not cross task spawns.
pub async fn in_scope<T>(scope: RunScope, work: impl Future<Output = T>) -> T {
    let context = RunContext::new(scope).inherited();
    CURRENT
        .scope(context.clone(), work.with_context(context.trace))
        .await
}

/// Attaches a host resource to inherited utility-worker scopes. `RunWorker`
/// retains it after submission through cancellation cleanup and terminal
/// bookkeeping, even when the submitting caller stops waiting.
pub async fn with_execution_resource<T>(
    resource: impl Send + Sync + 'static,
    work: impl Future<Output = T>,
) -> T {
    let mut context = RunContext::current();
    context.resources.push(Arc::new(resource));

    in_context(context, work).await
}

/// Retains all enclosing cancellation sources and trace state across a
/// worker-owned task spawn.
pub(crate) async fn in_context<T>(context: RunContext, work: impl Future<Output = T>) -> T {
    CURRENT
        .scope(context.clone(), work.with_context(context.trace))
        .await
}

/// Captures ownership for a utility client passed to another task or workflow.
/// Child submissions execute directly under worker supervision, never behind
/// a waiting parent in the session command queue.
/// Clients captured without a span inherit the submitting scope's span.
/// An explicit captured tool-content policy is retained independently;
/// otherwise the submitting scope supplies it.
pub fn scoped_client(client: Arc<dyn RunClient>, scope: RunScope) -> Arc<dyn RunClient> {
    Arc::new(ScopedClient {
        client,
        context: RunContext::new(scope).inherited(),
    })
}

struct ScopedClient {
    client: Arc<dyn RunClient>,
    context: RunContext,
}

#[async_trait]
impl RunClient for ScopedClient {
    async fn submit(&self, request: OneShotRequest) -> Result<OneShotSubmission, OneShotError> {
        let submitting = Context::current();
        let mut context = self.context.clone().inherited();
        let phase = submitting.span().span_context().clone();
        let owner = context.trace.span().span_context().clone();
        if phase.is_valid() && phase.trace_id() == owner.trace_id() && phase != owner {
            context.phase_trace = Some(submitting);
        }
        CURRENT
            .scope(
                context.clone(),
                self.client.submit(request).with_context(context.trace),
            )
            .await
    }
}
