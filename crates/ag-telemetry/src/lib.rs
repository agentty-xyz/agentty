//! Execution spans and opt-in OTLP export. Hosts choose the exporter
//! destination and content-capture policy.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime};

use opentelemetry::global;
pub use opentelemetry::trace::{FutureExt, TraceContextExt};
use opentelemetry::trace::{Link, SpanId, SpanKind, Status, Tracer};
pub use opentelemetry::{Context, KeyValue};

#[cfg(feature = "otlp")]
mod export_failure;
#[cfg(feature = "otlp")]
mod export_failure_notice;
#[cfg(feature = "otlp")]
mod export_routes;
#[cfg(feature = "otlp")]
pub mod otlp;
pub mod usage;

/// Explicit host policy for bounded, sanitized tool-content capture.
/// Attach this value to the execution context; absence disables capture.
/// This does not enable prompt, transcript or reasoning capture.
#[derive(Clone, Copy, Default)]
pub struct CaptureToolContent(pub bool);

/// Records a content-free milestone in the current execution context.
pub fn milestone(name: &'static str) {
    Context::current().span().add_event(name, Vec::new());
}

/// Adds content-free ownership metadata to the current execution span.
pub fn current_attribute(key: &'static str, value: impl Into<opentelemetry::Value>) {
    Context::current()
        .span()
        .set_attribute(KeyValue::new(key, value));
}

/// Records content-free run identity on the current execution span and
/// inherits it into `work`, as [`Span::identify`] does for an owned span.
/// The current span is the one active when the returned future is first
/// polled.
pub async fn identified<T>(attributes: Vec<KeyValue>, work: impl Future<Output = T>) -> T {
    let context = attributes
        .into_iter()
        .fold(Context::current(), |context, attribute| {
            context.span().set_attribute(attribute.clone());

            RunIdentity::inherit(&context, attribute)
        });

    work.with_context(context).await
}

/// Returns the run identity inherited by `context`, with inner values
/// replacing enclosing ones. [`Span::operation`] repeats these attributes on
/// provider operation spans.
pub fn run_identity(context: &Context) -> Vec<KeyValue> {
    context
        .get::<RunIdentity>()
        .map_or_default(|identity| identity.0.clone())
}

/// Terminal outcome of an observed operation.
#[derive(Clone, Copy)]
pub enum Outcome {
    /// The operation completed successfully.
    Completed,
    /// The operation returned a failure.
    Failed,
    /// The operation was canceled or abandoned.
    Canceled,
}

/// Owns one span, ending it even when its future is dropped or unwinds.
pub struct Span {
    completion: OwnedSpanCompletion,
    context: Context,
    error_type: &'static str,
    outcome: Outcome,
}

impl Span {
    /// Starts an independent workflow trace, linking the initiating operation
    /// when called from another trace.
    pub fn root(name: &'static str, attributes: Vec<KeyValue>) -> Self {
        Self::root_at(name, attributes, SystemTime::now())
    }

    /// Starts an independent trace at an observed time, as [`Span::root`]
    /// does, for work measured before deciding to record it.
    pub fn root_at(name: &'static str, attributes: Vec<KeyValue>, start_time: SystemTime) -> Self {
        let current = Context::current();
        let context = current.span().span_context().clone();
        let links = context
            .is_valid()
            .then(|| Link::new(context, Vec::new(), 0))
            .into_iter()
            .collect();

        let policy = current
            .get::<CaptureToolContent>()
            .copied()
            .unwrap_or_default();

        Self::start_at(
            name,
            attributes,
            &Context::new().with_value(policy),
            links,
            start_time,
        )
    }

    /// Starts an interval beneath the currently executing operation. A
    /// completed owned parent starts a new trace linked to that operation.
    pub fn child(name: &'static str) -> Self {
        Self::child_at(name, SystemTime::now())
    }

    /// Starts a child interval at an observed or provider-reported time.
    /// Hosts should bound reconstructed times to the owning operation.
    pub fn child_at(name: &'static str, start_time: SystemTime) -> Self {
        let parent = Context::current();
        let span_context = parent.span().span_context().clone();
        if span_context.is_valid()
            && parent
                .get::<OwnedSpanCompletion>()
                .is_some_and(|completion| {
                    completion.span_id == span_context.span_id()
                        && completion.ended.load(Ordering::Acquire)
                })
        {
            let mut detached = Context::new().with_value(
                parent
                    .get::<CaptureToolContent>()
                    .copied()
                    .unwrap_or_default(),
            );
            if let Some(identity) = parent.get::<RunIdentity>() {
                detached = detached.with_value(identity.clone());
            }

            return Self::start_at(
                name,
                Vec::new(),
                &detached,
                vec![Link::new(span_context, Vec::new(), 0)],
                start_time,
            );
        }

        Self::start_at(name, Vec::new(), &parent, Vec::new(), start_time)
    }

    /// Starts a provider operation, such as a tool call or compaction,
    /// beneath the current operation. See [`Span::operation_at`].
    pub fn operation(name: &'static str) -> Self {
        Self::operation_at(name, SystemTime::now())
    }

    /// Starts a provider operation at an observed or provider-reported time,
    /// repeating the inherited [`run_identity`] so the operation is
    /// attributable without joining its ancestors.
    pub fn operation_at(name: &'static str, start_time: SystemTime) -> Self {
        let span = Self::child_at(name, start_time);
        span.context
            .span()
            .set_attributes(run_identity(&span.context));

        span
    }

    /// Returns a context that can be carried across a queue or task spawn.
    pub fn context(&self) -> Context {
        self.context.clone()
    }

    /// Records an allowlisted attribute. Tool content requires explicit host
    /// opt-in, sanitization and bounds; never pass prompts or reasoning.
    pub fn attribute(&self, key: &'static str, value: impl Into<opentelemetry::Value>) {
        self.context.span().set_attribute(KeyValue::new(key, value));
    }

    /// Records a content-free run identity, such as the harness, session,
    /// purpose, or model, and inherits it into work executed in this span's
    /// context. See [`run_identity`].
    pub fn identify(&mut self, key: &'static str, value: impl Into<opentelemetry::Value>) {
        let attribute = KeyValue::new(key, value);
        self.context.span().set_attribute(attribute.clone());
        self.context = RunIdentity::inherit(&self.context, attribute);
    }

    /// Links an observed workflow phase without changing this span's parent.
    pub fn link(&self, context: &Context) {
        let linked = context.span().span_context().clone();
        if linked.is_valid() && linked != *self.context.span().span_context() {
            self.context.span().add_link(linked, Vec::new());
        }
    }

    /// Records a content-free milestone on this operation.
    pub fn event(&self, name: &'static str) {
        self.context.span().add_event(name, Vec::new());
    }

    /// Ends this interval with an explicit terminal outcome.
    pub fn finish(mut self, outcome: Outcome) {
        self.outcome = outcome;
    }

    /// Ends this interval as failed, recording `error_type` as its bounded,
    /// content-free `error.type` instead of the default `execution`.
    pub fn fail(mut self, error_type: &'static str) {
        self.error_type = error_type;
        self.outcome = Outcome::Failed;
    }

    /// Executes asynchronous work with this span's context.
    pub async fn scope<T>(mut self, work: impl Future<Output = T>) -> T {
        let result = work.with_context(self.context()).await;
        self.outcome = Outcome::Completed;

        result
    }

    /// Executes fallible work, preserving its result and classifying errors
    /// without exporting error messages.
    ///
    /// # Errors
    /// Returns the operation's original error without modification.
    pub async fn run<T, E>(
        mut self,
        work: impl Future<Output = Result<T, E>>,
        classify: impl FnOnce(&E) -> Outcome,
    ) -> Result<T, E> {
        let result = work.with_context(self.context()).await;
        self.outcome = result
            .as_ref()
            .map_or_else(classify, |_| Outcome::Completed);

        result
    }

    fn start(
        name: &'static str,
        attributes: Vec<KeyValue>,
        parent: &Context,
        links: Vec<Link>,
    ) -> Self {
        Self::start_at(name, attributes, parent, links, SystemTime::now())
    }

    fn start_at(
        name: &'static str,
        attributes: Vec<KeyValue>,
        parent: &Context,
        links: Vec<Link>,
        start_time: SystemTime,
    ) -> Self {
        let tracer = global::tracer("ag-telemetry");
        let span = tracer
            .span_builder(name)
            .with_kind(SpanKind::Internal)
            .with_attributes(attributes)
            .with_links(links)
            .with_start_time(start_time)
            .start_with_context(&tracer, parent);

        let context = parent.with_span(span);
        let completion = OwnedSpanCompletion {
            ended: Arc::new(AtomicBool::new(false)),
            span_id: context.span().span_context().span_id(),
        };

        Self {
            context: context.with_value(completion.clone()),
            completion,
            error_type: "execution",
            outcome: Outcome::Canceled,
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let span = self.context.span();
        let outcome = if std::thread::panicking() {
            span.set_status(Status::error(""));
            span.set_attribute(KeyValue::new("error.type", "panic"));
            "failed"
        } else {
            match self.outcome {
                Outcome::Completed => "completed",
                Outcome::Failed => {
                    span.set_status(Status::error(""));
                    span.set_attribute(KeyValue::new("error.type", self.error_type));
                    "failed"
                }
                Outcome::Canceled => "canceled",
            }
        };
        span.set_attribute(KeyValue::new("agentty.outcome", outcome));
        span.end();
        self.completion.ended.store(true, Ordering::Release);
    }
}

/// Run-identifying attributes inherited through execution contexts.
/// Independent roots start without them.
#[derive(Clone, Default)]
struct RunIdentity(Vec<KeyValue>);

impl RunIdentity {
    /// Returns `context` with `attribute` replacing any inherited value for
    /// the same key.
    fn inherit(context: &Context, attribute: KeyValue) -> Context {
        let mut identity = context.get::<Self>().cloned().unwrap_or_default();
        identity.0.retain(|existing| existing.key != attribute.key);
        identity.0.push(attribute);

        context.with_value(identity)
    }
}

/// Completion belongs to one owned span, even when a host replaces the
/// context's span.
#[derive(Clone)]
struct OwnedSpanCompletion {
    ended: Arc<AtomicBool>,
    span_id: SpanId,
}

/// Carries a root workflow and its waiting interval until worker selection.
pub struct QueuedTrace {
    accepted_at: Instant,
    root: Span,
    wait: Span,
}

impl QueuedTrace {
    /// Starts a workflow at acceptance, independently of the accepting task.
    pub fn new(name: &'static str, attributes: Vec<KeyValue>) -> Self {
        let root = Span::root(name, attributes);
        let wait = Span::start("queue.wait", Vec::new(), &root.context(), Vec::new());

        Self {
            accepted_at: Instant::now(),
            root,
            wait,
        }
    }

    /// Adds workflow ownership before execution.
    pub fn attribute(&self, key: &'static str, value: impl Into<opentelemetry::Value>) {
        self.root.attribute(key, value);
    }

    /// Ends waiting and transfers root ownership to the executing worker.
    /// The root records the wait so its duration can be split into queueing
    /// and execution without walking child spans.
    pub fn selected(self) -> Span {
        self.wait.finish(Outcome::Completed);
        self.root.attribute(
            "agentty.queue.wait_ms",
            i64::try_from(self.accepted_at.elapsed().as_millis()).unwrap_or(i64::MAX),
        );

        self.root
    }
}
