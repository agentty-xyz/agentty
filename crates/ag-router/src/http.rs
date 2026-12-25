//! Shared HTTP transport for provider wire APIs: provider headers, retries
//! under the provider's [`RetryPolicy`], bounded bodies, and context-overflow
//! classification.

use std::error::Error;
use std::fmt::Write as _;
use std::ops::Deref;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::HeaderMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use thiserror::Error;

use crate::base_url::is_direct_url;
use crate::exchange::{Exchange, ExchangeRecorder};
use crate::retry::{RetryKind, RetryNotice, RetryObserver, RetryPolicy};
use crate::stream::{ProgressWatch, StreamClosed};
use crate::{model, rate_limit, schema as schema_contract};

pub(crate) const ERROR_BODY_LIMIT_BYTES: usize = 4 * 1024;
const JSON_STRING_MAX_EXPANSION: usize = 6;
pub(crate) const RESPONSE_ENVELOPE_LIMIT_BYTES: usize = 64 * 1024;
pub(crate) const SUCCESS_BODY_LIMIT_BYTES: usize = schema_contract::RESPONSE_CONTENT_LIMIT_BYTES
    * JSON_STRING_MAX_EXPANSION
    + RESPONSE_ENVELOPE_LIMIT_BYTES;

/// How long a stream is read on after its provider reported a failure
/// inside it, for the usage of the failed response.
const STREAM_FAILURE_GRACE: Duration = Duration::from_secs(3);

/// Lowercase markers that, in an unsuccessful response body from any
/// OpenAI-compatible provider, mean the request input exceeded the model's
/// context window: the `context_length_exceeded` code and "maximum
/// context length" message of the `OpenAI` API.
const CONTEXT_OVERFLOW_MARKERS: [&str; 2] = ["context_length_exceeded", "maximum context length"];

/// Returns whether an unsuccessful response rejected the request because its
/// input exceeds the model's context window: any `413`, or a `400` or `422`
/// whose body carries a shared or one of `provider_markers`.
pub(crate) fn is_context_overflow(
    status: reqwest::StatusCode,
    body: &str,
    provider_markers: &[String],
) -> bool {
    if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE {
        return true;
    }
    if !matches!(
        status,
        reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNPROCESSABLE_ENTITY
    ) {
        return false;
    }

    has_context_overflow_marker(body, provider_markers)
}

/// Lowercase markers that, in a `429` body, mean the account's quota or
/// credit is spent rather than its request rate exceeded: the
/// `insufficient_quota` code and "exceeded your current quota" message of
/// the `OpenAI` API, and the `exceeded_current_quota_error` type of the
/// Moonshot (Kimi) API.
const QUOTA_EXCEEDED_MARKERS: [&str; 3] = [
    "insufficient_quota",
    "exceeded your current quota",
    "exceeded_current_quota",
];

/// Returns whether an unsuccessful response reports a spent quota or
/// credit balance, which waiting does not fix: any `402`, or a `429` whose
/// body carries a quota marker.
pub(crate) fn is_quota_exceeded(status: reqwest::StatusCode, body: &str) -> bool {
    if status == reqwest::StatusCode::PAYMENT_REQUIRED {
        return true;
    }
    if status != reqwest::StatusCode::TOO_MANY_REQUESTS {
        return false;
    }

    let body = body.to_lowercase();

    QUOTA_EXCEEDED_MARKERS
        .iter()
        .any(|marker| body.contains(marker))
}

/// Returns whether `text`, read case-insensitively, carries a shared or one
/// of the lowercase `provider_markers` of a context-window overflow.
pub(crate) fn has_context_overflow_marker(text: &str, provider_markers: &[String]) -> bool {
    let text = text.to_lowercase();

    CONTEXT_OVERFLOW_MARKERS
        .iter()
        .copied()
        .chain(provider_markers.iter().map(String::as_str))
        .any(|marker| text.contains(marker))
}

/// One provider-authenticated JSON `POST` and the policy that retries it.
pub(crate) struct ProviderRequest {
    endpoint: String,
    headers: HeaderMap,
    observer: Option<Arc<dyn RetryObserver>>,
    payload: Value,
    retry: RetryPolicy,
    /// Path the router appended to the provider's base URL, which a
    /// recording names in place of the whole endpoint.
    route: Option<&'static str>,
}

impl ProviderRequest {
    /// Creates a request from provider-owned headers, such as its
    /// authentication, and payload data, retried by the default policy.
    pub(crate) fn new(headers: HeaderMap, endpoint: String, payload: Value) -> Self {
        Self {
            endpoint,
            headers,
            observer: None,
            payload,
            retry: RetryPolicy::default(),
            route: None,
        }
    }

    /// Names `route` as the path the router appended to the provider's base
    /// URL to form the endpoint.
    #[must_use]
    pub(crate) fn with_route(mut self, route: &'static str) -> Self {
        self.route = Some(route);

        self
    }

    /// Retries this request under `retry`, reporting each retry to
    /// `observer`.
    #[must_use]
    pub(crate) fn with_retry(
        mut self,
        retry: RetryPolicy,
        observer: Option<Arc<dyn RetryObserver>>,
    ) -> Self {
        self.observer = observer;
        self.retry = retry;

        self
    }

    /// Returns the headers sent before the JSON content type.
    pub(crate) fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Returns the provider request endpoint.
    pub(crate) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Returns the serialized provider request body.
    pub(crate) fn payload(&self) -> &Value {
        &self.payload
    }
}

/// Failure to build the HTTP client a [`crate::Router`] sends its requests
/// through, such as when the system provides no CA certificates to verify
/// servers with, as in a container image that ships none.
#[derive(Clone, Debug, Error)]
#[error("cannot build the HTTP client for model requests: {reason}")]
pub struct HttpClientError {
    reason: String,
}

impl HttpClientError {
    /// Describes `error` and every source below it.
    pub(crate) fn new(error: &reqwest::Error) -> Self {
        let mut reason = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            reason.push_str(": ");
            reason.push_str(&cause.to_string());
            source = cause.source();
        }

        Self { reason }
    }
}

/// Reqwest transport that retries each request under its [`RetryPolicy`]
/// and bounds every response body it reads.
pub(crate) struct HttpTransport {
    /// Client of every endpoint but those of `direct_client`, through the
    /// configured proxy, if any.
    client: reqwest::Client,
    clock: RetryClock,
    /// Client without a proxy, for the endpoints [`is_direct_url`] accepts.
    direct_client: reqwest::Client,
    /// Recorder each exchange is written to, when recording is on.
    recorder: Option<Arc<ExchangeRecorder>>,
    bound: RequestBound,
}

/// How an [`HttpTransport`] bounds the time one request may take.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RequestBound {
    /// The whole request, body included, of an unstreamed response.
    Whole(Duration),
    /// Only silence and the absence of progress, for a streamed response:
    /// see [`HttpTransport::streaming`].
    Progress {
        /// Longest silence on the connection.
        idle: Duration,
        /// Longest time without model progress.
        progress: Duration,
    },
}

impl HttpTransport {
    /// Returns a transport sharing this one's clients that writes every
    /// exchange, each attempt of a retried request apart, to `recorder`.
    pub(crate) fn recording(&self, recorder: Arc<ExchangeRecorder>) -> Self {
        Self {
            client: self.client.clone(),
            clock: self.clock,
            direct_client: self.direct_client.clone(),
            recorder: Some(recorder),
            bound: self.bound,
        }
    }

    /// Creates a transport for streamed responses, which no wall-clock time
    /// bounds: a response that keeps making progress is read to its end,
    /// however long it runs. A request fails when no response arrives within
    /// `idle_timeout` of sending, or when the body stays silent for
    /// `idle_timeout` between chunks; a stream reader watching it through
    /// [`Self::progress_watch`] also fails it once `progress_timeout` passes
    /// without model progress, so keepalives alone do not hold a stalled
    /// stream open forever.
    ///
    /// # Errors
    /// Returns [`HttpClientError`] when the HTTP client cannot be built.
    pub(crate) fn streaming(
        idle_timeout: Duration,
        progress_timeout: Duration,
    ) -> Result<Self, HttpClientError> {
        Self::build(
            reqwest::Client::builder,
            RequestBound::Progress {
                idle: idle_timeout,
                progress: progress_timeout,
            },
        )
    }

    /// Creates a transport for unstreamed responses, whose requests each
    /// time out after `request_timeout`, body included, waiting out retries
    /// on the system clock, and whose clients come from `builder`, with the
    /// redirect policy of [`Self::client`].
    ///
    /// # Errors
    /// Returns [`HttpClientError`] when the HTTP client cannot be built.
    pub(crate) fn with_builder(
        builder: impl Fn() -> reqwest::ClientBuilder,
        request_timeout: Duration,
    ) -> Result<Self, HttpClientError> {
        Self::build(builder, RequestBound::Whole(request_timeout))
    }

    /// Creates a transport whose requests `bound` bounds and whose
    /// clients come from `builder`, reading each response under the idle
    /// timeout of a streaming bound.
    fn build(
        builder: impl Fn() -> reqwest::ClientBuilder,
        bound: RequestBound,
    ) -> Result<Self, HttpClientError> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let bounded_builder = || match bound {
            RequestBound::Progress { idle, .. } => builder().read_timeout(idle),
            RequestBound::Whole(_) => builder(),
        };

        Ok(Self {
            client: Self::client(bounded_builder())?,
            clock: RetryClock::system(),
            direct_client: Self::client(bounded_builder().no_proxy())?,
            recorder: None,
            bound,
        })
    }

    /// Returns the watch a stream reader reads its chunks through, which
    /// fails the stream once it makes no progress for the progress timeout
    /// of a streaming transport; under a whole-request bound it never fires.
    pub(crate) fn progress_watch(&self) -> ProgressWatch {
        let progress_timeout = match self.bound {
            RequestBound::Progress { progress, .. } => Some(progress),
            RequestBound::Whole(_) => None,
        };

        ProgressWatch::new(progress_timeout)
    }

    /// Reads the bounded body of a successful `response` that did not
    /// stream, such as the one JSON body of a server that ignored `stream`,
    /// and decodes it. Through a streaming transport, whose idle timeout a
    /// server trickling bytes keeps from firing, the whole read must finish
    /// within the progress timeout, the time a stream may go without
    /// progress; a whole-request bound already covers it otherwise.
    ///
    /// # Errors
    /// Returns a transport, size, decoding, or timeout failure.
    pub(crate) async fn decode_body<Response: DeserializeOwned>(
        &self,
        response: &mut ProviderResponse,
    ) -> Result<Response, TransportError> {
        let RequestBound::Progress { progress, .. } = self.bound else {
            return decode_success_body(response).await;
        };

        tokio::time::timeout(progress, decode_success_body(response))
            .await
            .unwrap_or_else(|_| Err(TransportError::transport(BodyTimedOut(progress))))
    }

    /// Returns the time an error body read through a streaming transport
    /// may take in total: its idle timeout, shorter than the progress
    /// timeout, since an error body is small and bounded to
    /// [`ERROR_BODY_LIMIT_BYTES`]. A whole-request bound already covers the
    /// read otherwise.
    fn error_body_bound(&self) -> Option<Duration> {
        match self.bound {
            RequestBound::Progress { idle, .. } => Some(idle),
            RequestBound::Whole(_) => None,
        }
    }

    /// Builds a client that follows no redirect, so authentication and
    /// extra headers, which may carry keys, never reach another host; a
    /// `3xx` fails as an HTTP error.
    fn client(builder: reqwest::ClientBuilder) -> Result<reqwest::Client, HttpClientError> {
        builder
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| HttpClientError::new(&error))
    }

    /// Returns the client that sends to `endpoint`. The transport serves the
    /// endpoints of many providers, so each request picks its own.
    fn client_for(&self, endpoint: &str) -> &reqwest::Client {
        if is_direct_url(endpoint) {
            &self.direct_client
        } else {
            &self.client
        }
    }

    /// Sends `request` and returns its successful response with the body
    /// unread, retrying the failures its [`RetryPolicy`] retries and
    /// reporting each retry to its observer before waiting. A `429` whose
    /// body reports a spent quota is returned without a retry; any other
    /// `429` is waited out until its limit resets, within the policy's
    /// bounds, and fails carrying the reset it reported in full.
    ///
    /// `retries` counts the call's retries so far, so a stream sent again
    /// after [`Self::retry_stream`] keeps spending one budget, and keeps
    /// when the latest attempt was sent, which
    /// [`Self::mark_output`] measures from. A request that timed out, whole
    /// or idle, is reported without a retry, since a reasoning model that ran
    /// out the bound would likely run it out again. Dropping the returned
    /// future, as cancellation does, stops a pending wait.
    ///
    /// # Errors
    /// Returns a transport or HTTP failure.
    pub(crate) async fn send(
        &self,
        request: &ProviderRequest,
        retries: &mut RetryCount,
    ) -> Result<ProviderResponse, TransportError> {
        let policy = &request.retry;
        loop {
            retries.first_output = None;
            retries.sent_at = Some((self.clock.instant)());
            let exchange = self.recorder.as_ref().and_then(|recorder| {
                recorder.begin(
                    request.endpoint(),
                    request.route,
                    request.headers(),
                    request.payload(),
                )
            });
            let mut builder = self
                .client_for(request.endpoint())
                .post(request.endpoint())
                .headers(request.headers().clone());
            if let RequestBound::Whole(request_timeout) = self.bound {
                builder = builder.timeout(request_timeout);
            }
            let response = builder
                .json(request.payload())
                .send()
                .await
                .map_err(reqwest::Error::without_url);
            if let (Some(exchange), Err(error)) = (&exchange, &response) {
                exchange.fail(error);
            }
            let mut response = match response {
                Ok(response) => ProviderResponse::new(response, exchange),
                Err(error)
                    if !error.is_timeout() && retries.allows(policy, RetryKind::Connection) =>
                {
                    self.wait_connection_retry(request, retries).await;

                    continue;
                }
                Err(error) => return Err(TransportError::reqwest(error)),
            };

            if let Err(source) = response.response.error_for_status_ref() {
                let status = response.status();
                let now = (self.clock.now)();
                let headers = std::mem::take(response.response.headers_mut());
                let body = error_body_summary(&mut response, self.error_body_bound()).await;
                drop(response);
                let retry_after = if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    rate_limit::reset(&headers, &body, now)
                } else {
                    policy.retry_after(&headers, now)
                };

                if !is_quota_exceeded(status, &body)
                    && self
                        .wait_status_retry(request, retries, status, retry_after)
                        .await
                {
                    continue;
                }

                // Query parameters may carry keys, so no error names the URL.
                return Err(TransportError::Http {
                    body,
                    retry_after,
                    source: source.without_url(),
                    status,
                });
            }
            if response.status().is_redirection() {
                return Err(TransportError::Redirected(response.status()));
            }

            return Ok(response);
        }
    }

    /// Decides whether to send `request` again after `failure` ended its
    /// stream, `before_output` when none of its output had arrived.
    ///
    /// A failure the provider reported inside the stream, such as an
    /// Anthropic `overloaded_error` event, is retried as an unsuccessful
    /// response with the status it stands for, whatever output arrived
    /// before it: the caller discards that response, and the retry reported
    /// to the request's observer tells a host to drop the deltas it was
    /// given. A stream that dropped or closed early, but did not time out,
    /// is retried as a connection failure, only before any output. The
    /// request's [`RetryPolicy`] and the call's `retries` decide, and a
    /// retry is reported to the request's observer and waited out first.
    pub(crate) async fn retry_stream(
        &self,
        request: &ProviderRequest,
        failure: &TransportError,
        before_output: bool,
        retries: &mut RetryCount,
    ) -> bool {
        match failure {
            TransportError::StreamFailed {
                code,
                kind,
                message,
                status: Some(status),
                ..
            } => {
                let description = stream_failure_description(
                    code.as_deref(),
                    kind.as_deref(),
                    message.as_deref(),
                );
                !is_quota_exceeded(*status, &description)
                    && self
                        .wait_status_retry(request, retries, *status, None)
                        .await
            }
            TransportError::Transport(source)
                if before_output
                    && is_dropped_stream(source.as_ref())
                    && retries.allows(&request.retry, RetryKind::Connection) =>
            {
                self.wait_connection_retry(request, retries).await;

                true
            }
            _ => false,
        }
    }

    /// Decides as [`Self::retry_stream`] does whether to send `request`
    /// again after `failure` ended its stream, which had streamed
    /// `output_chars` characters of output, none of it `before_output`, and
    /// keeps the response it ended in `discarded` when the provider may
    /// have charged for it and nothing else will say so.
    ///
    /// A response sent again is kept when its provider reported usage with
    /// the failure, or when its output had started, with unknown usage. So
    /// is the response of a failure that ends the call, when its output had
    /// started and it reported no usage, such as a stream that dropped
    /// after content or was stopped for repeating itself; one that reported
    /// usage keeps it in the failure's own metadata instead.
    pub(crate) async fn discard_stream(
        &self,
        request: &ProviderRequest,
        failure: &TransportError,
        (before_output, output_chars): (bool, u64),
        discarded: &mut Vec<model::DiscardedResponse>,
        retries: &mut RetryCount,
    ) -> bool {
        let sent_again = self
            .retry_stream(request, failure, before_output, retries)
            .await;
        let usage = failure.discarded_usage();
        if (sent_again && usage.is_some()) || (usage.is_none() && output_chars > 0) {
            discarded.push(model::DiscardedResponse::new(usage, Some(output_chars)));
        }

        sent_again
    }

    /// Records, once `started` holds, when the output of the response to
    /// the latest attempt of the call counted by `retries` started: the
    /// time since that attempt was sent, kept from the first report on.
    pub(crate) fn mark_output(&self, retries: &mut RetryCount, started: bool) {
        if started && retries.first_output.is_none() {
            retries.first_output = retries
                .sent_at
                .map(|sent_at| (self.clock.instant)().saturating_duration_since(sent_at));
        }
    }

    /// Counts one more connection retry of `request`, then reports and
    /// waits it out.
    async fn wait_connection_retry(&self, request: &ProviderRequest, retries: &mut RetryCount) {
        retries.connection += 1;
        let delay = request.retry.connection_delay((self.clock.jitter)());
        retries.wait += delay;

        self.wait(request, retries.total(), delay, RetryKind::Connection, None)
            .await;
    }

    /// Returns whether `request` is retried after `status`, whose response
    /// asked to wait `retry_after`; when it is, counts one more retry, then
    /// reports and waits it out.
    async fn wait_status_retry(
        &self,
        request: &ProviderRequest,
        retries: &mut RetryCount,
        status: reqwest::StatusCode,
        retry_after: Option<Duration>,
    ) -> bool {
        let Some(kind) = RetryKind::of_status(status) else {
            return false;
        };
        let sample = (self.clock.jitter)();
        let Some(delay) = retries.spend_status(&request.retry, kind, retry_after, sample) else {
            return false;
        };
        retries.wait += delay;
        self.wait(request, retries.total(), delay, kind, Some(status.as_u16()))
            .await;

        true
    }

    /// Reports retry `attempt` of `request` to its observer, then waits
    /// `delay`.
    async fn wait(
        &self,
        request: &ProviderRequest,
        attempt: u32,
        delay: Duration,
        kind: RetryKind,
        status: Option<u16>,
    ) {
        if let Some(observer) = &request.observer {
            observer
                .retrying(RetryNotice {
                    after: delay,
                    attempt,
                    kind,
                    status,
                })
                .await;
        }

        (self.clock.sleep)(delay).await;
    }

    /// Returns the wait that bounds reading on a stream after its provider
    /// reported a failure inside it: what follows may carry the failed
    /// response's usage, but a server that keeps the connection open must
    /// not hold the failure back until the stream's idle timeout.
    pub(crate) fn stream_failure_grace(&self) -> tokio::time::Sleep {
        (self.clock.sleep)(STREAM_FAILURE_GRACE)
    }
}

/// Response to one [`ProviderRequest`], whose body is read in chunks and,
/// when its transport records exchanges, written to the recording as it is
/// read.
pub(crate) struct ProviderResponse {
    exchange: Option<Exchange>,
    response: reqwest::Response,
}

impl ProviderResponse {
    /// Wraps `response`, recording its status and headers to `exchange`.
    fn new(response: reqwest::Response, exchange: Option<Exchange>) -> Self {
        if let Some(exchange) = &exchange {
            exchange.respond(response.status().as_u16(), response.headers());
        }

        Self { exchange, response }
    }

    /// Returns the next chunk of the body, or `None` at its end.
    ///
    /// # Errors
    /// Returns the failure to read the body.
    pub(crate) async fn chunk(
        &mut self,
    ) -> Result<Option<impl Deref<Target = [u8]> + use<>>, reqwest::Error> {
        let chunk = self.response.chunk().await?;
        if let (Some(exchange), Some(chunk)) = (&self.exchange, &chunk) {
            exchange.append(chunk);
        }

        Ok(chunk)
    }

    /// Returns the declared length of the body, if any.
    pub(crate) fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    /// Returns the response headers.
    pub(crate) fn headers(&self) -> &HeaderMap {
        self.response.headers()
    }

    /// Returns the response status.
    pub(crate) fn status(&self) -> reqwest::StatusCode {
        self.response.status()
    }
}

/// Retries one call has spent so far: a request and every time its stream
/// is sent again spend one budget. It also measures how the call's request
/// is delivered, which [`Self::delivered`] records.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct RetryCount {
    connection: u32,
    /// Attempts of the call's earlier requests, which spent budgets of
    /// their own.
    earlier_attempts: u32,
    /// Time from sending the latest attempt until its response's output
    /// started, once it did.
    first_output: Option<Duration>,
    /// Rate-limit retries, which wait on their own budget.
    rate_limit: u32,
    /// Time waited on rate limits whose backoff set the wait: they
    /// reported no reset, or one closer than the backoff.
    rate_limit_backoff_wait: Duration,
    /// Time waited on rate limits so far, with or without a reported reset.
    rate_limit_wait: Duration,
    /// When the latest attempt was sent, once one was.
    sent_at: Option<Instant>,
    /// Retries of server errors and overloads.
    status: u32,
    /// Time waited before retries of every kind.
    wait: Duration,
}

impl RetryCount {
    /// Returns `generated`, the outcome of the call this counted, with how
    /// its request was delivered in the metadata of its response: the
    /// attempts sent, the time waited between them, and how long the last
    /// one took to start its output. A request failure keeps the same on
    /// itself, and gains no metadata for it.
    pub(crate) fn delivered(
        self,
        generated: Result<model::GeneratedResponse, model::ModelError>,
    ) -> Result<model::GeneratedResponse, model::ModelError> {
        let delivery = model::Delivery {
            attempts: self.earlier_attempts + self.total() + 1,
            retry_wait: self.wait,
            time_to_first_output: self.first_output,
        };

        match generated {
            Ok(response) => Ok(response.with_delivery(delivery)),
            Err(error) => Err(error.with_delivery(delivery)),
        }
    }

    /// Returns the count of the same call sending another request in place
    /// of the one counted so far: its retry budgets start over, and the
    /// attempts and waits spent so far stay counted as the call's.
    pub(crate) fn resent(self) -> Self {
        Self {
            earlier_attempts: self.earlier_attempts + self.total() + 1,
            wait: self.wait,
            ..Self::default()
        }
    }

    /// Returns whether `policy` allows one more retry of `kind`.
    fn allows(self, policy: &RetryPolicy, kind: RetryKind) -> bool {
        policy.allows(kind, self.status, self.connection)
    }

    /// Counts one more retry of an unsuccessful status of `kind`, whose
    /// response asked to wait `retry_after`, and returns its wait spread by
    /// `sample`; `None`, counting nothing, when `policy` does not retry it.
    fn spend_status(
        &mut self,
        policy: &RetryPolicy,
        kind: RetryKind,
        retry_after: Option<Duration>,
        sample: f64,
    ) -> Option<Duration> {
        if !self.allows(policy, kind) {
            return None;
        }
        if kind == RetryKind::RateLimited {
            let delay = policy.rate_limit_delay(
                self.rate_limit,
                self.rate_limit_wait,
                self.rate_limit_backoff_wait,
                retry_after,
                sample,
            )?;
            if policy.is_rate_limit_backoff(self.rate_limit, retry_after, sample) {
                self.rate_limit_backoff_wait += delay;
            }
            self.rate_limit += 1;
            self.rate_limit_wait += delay;

            return Some(delay);
        }
        let delay = policy.status_delay(self.status, retry_after, sample);
        self.status += 1;

        Some(delay)
    }

    /// Returns the retries spent, of every kind.
    fn total(self) -> u32 {
        self.connection + self.rate_limit + self.status
    }
}

/// Time and randomness a transport's retries read: an injected boundary,
/// so tests wait, jitter, and measure deterministically.
#[derive(Clone, Copy)]
pub(crate) struct RetryClock {
    /// Returns the monotonic time an attempt's first output is measured
    /// against.
    pub(crate) instant: fn() -> Instant,
    /// Returns a jitter sample in `[0, 1)`.
    pub(crate) jitter: fn() -> f64,
    /// Returns the wall-clock time an HTTP-date `Retry-After` is read
    /// against.
    pub(crate) now: fn() -> SystemTime,
    /// Waits out one retry delay.
    pub(crate) sleep: fn(Duration) -> tokio::time::Sleep,
}

impl RetryClock {
    /// Returns the system clock, Tokio's timer, and a fast random source.
    pub(crate) fn system() -> Self {
        Self {
            instant: Instant::now,
            jitter: fastrand::f64,
            now: SystemTime::now,
            sleep: tokio::time::sleep,
        }
    }
}

/// Deserializes an optional field leniently: a value of another shape reads
/// as absent instead of failing the whole response.
pub(crate) fn deserialize_optional<'de, DeserializerType, ValueType>(
    deserializer: DeserializerType,
) -> Result<Option<ValueType>, DeserializerType::Error>
where
    DeserializerType: Deserializer<'de>,
    ValueType: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;

    Ok(serde_json::from_value(value).ok())
}

/// Returns whether `source` failed a stream by dropping its connection or
/// closing it early, rather than by timing out: a timed-out read would
/// likely time out again.
fn is_dropped_stream(source: &(dyn Error + Send + Sync + 'static)) -> bool {
    if source.is::<StreamClosed>() {
        return true;
    }

    source
        .downcast_ref::<reqwest::Error>()
        .is_some_and(|error| !error.is_timeout())
}

/// Reads the bounded error body of `response` into one line, giving up on
/// the rest once `bound`, when given, passes, so a server trickling bytes
/// cannot hold the request open.
async fn error_body_summary(response: &mut ProviderResponse, bound: Option<Duration>) -> String {
    let mut body = Vec::new();
    let mut is_truncated = false;
    let mut deadline = bound.map(|bound| (bound, Box::pin(tokio::time::sleep(bound))));
    let read_error = loop {
        let next = match &mut deadline {
            Some((bound, deadline)) => tokio::select! {
                biased;
                next = response.chunk() => next,
                () = deadline => break Some(BodyTimedOut(*bound).to_string()),
            },
            None => response.chunk().await,
        };
        let chunk = match next {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break None,
            Err(error) => break Some(error.without_url().to_string()),
        };

        let remaining = ERROR_BODY_LIMIT_BYTES.saturating_sub(body.len());

        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            is_truncated = true;

            break None;
        }

        body.extend_from_slice(&chunk);
    };

    let mut summary = String::from_utf8_lossy(&body)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if is_truncated {
        summary.push_str(" ...");
    }
    if let Some(error) = read_error {
        if !summary.is_empty() {
            summary.push(' ');
        }
        let _ = write!(&mut summary, "[error body read failed: {error}]");
    }

    summary
}

/// A whole body read through a streaming transport, which no whole-request
/// timeout bounds, did not finish in time.
#[derive(Debug, Error)]
#[error("the response body did not finish within {0:?}")]
pub(crate) struct BodyTimedOut(pub(crate) Duration);

/// Reads the bounded body of a successful `response` and decodes it.
///
/// # Errors
/// Returns a transport, size, or decoding failure.
pub(crate) async fn decode_success_body<Response: DeserializeOwned>(
    response: &mut ProviderResponse,
) -> Result<Response, TransportError> {
    let body = success_body(response).await?;

    serde_json::from_slice(&body).map_err(TransportError::InvalidResponse)
}

/// HTTP status each transient failure a provider reports inside a stream
/// stands for, by its numeric `code` or by the name in its `code` or
/// `type`: a rate limit, a server error, an overload, or an upstream
/// timeout, which the same failure of an unstreamed request answers with.
const STREAM_FAILURE_STATUSES: [(&str, u16); 16] = [
    ("429", 429),
    ("500", 500),
    ("502", 502),
    ("503", 503),
    ("504", 504),
    ("529", 529),
    ("api_error", 500),
    ("internal_server_error", 500),
    ("overloaded", 529),
    ("overloaded_error", 529),
    ("rate_limit_error", 429),
    ("rate_limit_exceeded", 429),
    ("server_error", 500),
    ("service_unavailable", 503),
    ("timeout", 504),
    ("timeout_error", 504),
];

/// What a failure says when its provider ended the response for
/// [`model::STREAM_FAILURE_REASON`] and reported no error.
const UNEXPLAINED_FAILURE_MESSAGE: &str =
    "the provider ended the response with an error and gave no detail";

/// Returns the HTTP status that the `code` of a failure reported inside a
/// stream stands for, or its `kind`, the error's `type`, when it has no
/// code, or `None` when that names no transient failure. A code always
/// decides, so a failure whose code is not transient is never retried for
/// its type.
pub(crate) fn stream_failure_status(
    code: Option<&str>,
    kind: Option<&str>,
) -> Option<reqwest::StatusCode> {
    let name = code.or(kind)?;

    STREAM_FAILURE_STATUSES
        .iter()
        .find(|(known, _)| *known == name)
        .and_then(|(_, status)| reqwest::StatusCode::from_u16(*status).ok())
}

/// Returns the text of a failure reported inside a stream in which quota
/// and context-overflow markers are looked for: its `code`, its `kind`,
/// the error's `type`, and its `message`.
pub(crate) fn stream_failure_description(
    code: Option<&str>,
    kind: Option<&str>,
    message: Option<&str>,
) -> String {
    format!(
        "{} {} {}",
        code.unwrap_or_default(),
        kind.unwrap_or_default(),
        message.unwrap_or_default()
    )
}

/// Classifies a failure `provider` reported inside a stream it had already
/// begun answering, such as an input over the context window, by its
/// `code`, its `kind`, and its `message`.
pub(crate) fn streamed_failure(
    provider: &str,
    overflow_markers: &[String],
    (code, kind): (Option<String>, Option<&str>),
    message: Option<String>,
) -> model::ModelError {
    let description = stream_failure_description(code.as_deref(), kind, message.as_deref());
    let error_type = if has_context_overflow_marker(&description, overflow_markers) {
        model::ModelErrorType::ContextOverflow
    } else {
        model::ModelErrorType::Provider
    };

    model::ModelError::classified_request(
        error_type,
        None,
        Box::new(StreamedFailure {
            code: code.unwrap_or_else(|| "unknown".to_string()),
            message: schema_contract::bounded_diagnostic(message.unwrap_or_default()),
            provider: provider.to_string(),
        }),
    )
}

/// Classifies a failure `provider` reported inside a stream it had already
/// begun answering, by the HTTP `status` its error type names, exactly as an
/// unsuccessful response with that status and the failure's `code`, `kind`,
/// and `message` as its body: an Anthropic `overloaded_error` fails as a
/// `529` does, a `request_too_large` as a context-window overflow, and a
/// `billing_error` as a spent quota.
pub(crate) fn streamed_rejection(
    provider: &str,
    overflow_markers: &[String],
    status: reqwest::StatusCode,
    (code, kind): (String, Option<&str>),
    message: Option<String>,
) -> model::ModelError {
    let description = stream_failure_description(Some(&code), kind, message.as_deref());
    let rejection = model::ProviderRejection {
        context_overflow: is_context_overflow(status, &description, overflow_markers),
        quota_exceeded: is_quota_exceeded(status, &description),
        retry_after: None,
    };

    model::ModelError::streamed_rejection(
        status.as_u16(),
        rejection,
        Box::new(StreamedFailure {
            code,
            message: schema_contract::bounded_diagnostic(message.unwrap_or_default()),
            provider: provider.to_string(),
        }),
    )
}

/// A response that failed after its stream began.
#[derive(Debug, Error)]
#[error("{provider} response failed with `{code}`: {message}")]
struct StreamedFailure {
    code: String,
    message: String,
    provider: String,
}

async fn success_body(response: &mut ProviderResponse) -> Result<Vec<u8>, TransportError> {
    let limit = u64::try_from(SUCCESS_BODY_LIMIT_BYTES).unwrap_or(u64::MAX);
    if response
        .content_length()
        .is_some_and(|content_length| content_length > limit)
    {
        return Err(TransportError::ResponseBodyTooLarge);
    }

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(TransportError::reqwest)? {
        append_success_chunk(&mut body, &chunk)?;
    }

    Ok(body)
}

fn append_success_chunk(body: &mut Vec<u8>, chunk: &[u8]) -> Result<(), TransportError> {
    let remaining = SUCCESS_BODY_LIMIT_BYTES.saturating_sub(body.len());
    if chunk.len() > remaining {
        return Err(TransportError::ResponseBodyTooLarge);
    }

    body.extend_from_slice(chunk);

    Ok(())
}

/// Failure produced by a provider transport.
#[derive(Debug, Error)]
pub(crate) enum TransportError {
    #[error("model API returned HTTP {status}: {body}")]
    Http {
        body: String,
        /// Wait the final response asked for: its `Retry-After` capped by
        /// the policy, or a `429`'s reported reset in full.
        retry_after: Option<Duration>,
        #[source]
        source: reqwest::Error,
        status: reqwest::StatusCode,
    },
    #[error("model API returned an invalid response: {0}")]
    InvalidResponse(#[source] serde_json::Error),
    /// A redirect, which the transport never follows; its target is not
    /// named, since a request's keys must not leave the configured host.
    #[error("model API answered with redirect HTTP {0}, which is not followed")]
    Redirected(reqwest::StatusCode),
    #[error("model API response body exceeds the size limit")]
    ResponseBodyTooLarge,
    /// The streamed answer started repeating itself, so reading stopped;
    /// see [`crate::repetition::RepetitionGuard`].
    #[error("model API stream started repeating itself")]
    RepetitiveOutput,
    /// A failure the provider reported inside a stream it had begun
    /// answering, classified by [`streamed_rejection`] when its error `code`
    /// names an HTTP `status`, or else by [`streamed_failure`].
    #[error("model API stream reported a failure")]
    StreamFailed {
        code: Option<String>,
        /// The error's `type`, when it reports one beside its `code`.
        kind: Option<String>,
        message: Option<String>,
        status: Option<reqwest::StatusCode>,
        /// Usage the provider reported for the failed response.
        usage: Option<Box<model::CompletionUsage>>,
    },
    #[error("model API transport failed: {0}")]
    Transport(#[source] Box<dyn Error + Send + Sync>),
}

impl TransportError {
    pub(crate) fn transport(error: impl Error + Send + Sync + 'static) -> Self {
        Self::Transport(Box::new(error))
    }

    /// Wraps a client failure without its URL, whose query parameters may
    /// carry keys.
    pub(crate) fn reqwest(error: reqwest::Error) -> Self {
        Self::transport(error.without_url())
    }

    /// Returns the failure of a response its provider ended for
    /// [`model::STREAM_FAILURE_REASON`] without reporting an error, with the
    /// `usage` reported for it: nothing says what failed, so it is retried
    /// and classified as the server error it most likely is.
    pub(crate) fn unexplained_failure(usage: Option<model::CompletionUsage>) -> Self {
        Self::StreamFailed {
            code: Some(model::STREAM_FAILURE_REASON.to_string()),
            kind: None,
            message: Some(UNEXPLAINED_FAILURE_MESSAGE.to_string()),
            status: Some(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
            usage: usage.map(Box::new),
        }
    }

    /// Returns the usage of the response this failure discards when its
    /// request is sent again: what a provider reported with a failure
    /// inside its stream.
    pub(crate) fn discarded_usage(&self) -> Option<model::CompletionUsage> {
        match self {
            Self::StreamFailed { usage, .. } => usage.as_deref().copied(),
            _ => None,
        }
    }

    /// Classifies this failure for `provider`, recognizing a context-window
    /// overflow by the shared markers and `overflow_markers`.
    pub(crate) fn into_model_error(
        self,
        provider: &str,
        overflow_markers: &[String],
    ) -> model::ModelError {
        match self {
            Self::Http {
                body,
                retry_after,
                source,
                status,
            } => {
                let classification = model::ProviderRejection {
                    context_overflow: is_context_overflow(status, &body, overflow_markers),
                    quota_exceeded: is_quota_exceeded(status, &body),
                    retry_after,
                };

                model::ModelError::provider_request(provider, body, source, status, classification)
            }
            error @ Self::InvalidResponse(_) => model::ModelError::classified_request(
                model::ModelErrorType::InvalidProviderResponse,
                None,
                error.into(),
            ),
            error @ Self::Redirected(status) => model::ModelError::classified_request(
                model::ModelErrorType::Provider,
                Some(status.as_u16()),
                error.into(),
            ),
            Self::ResponseBodyTooLarge => model::ModelError::ResponseBodyTooLarge,
            Self::RepetitiveOutput => model::ModelError::RepetitiveOutput,
            Self::StreamFailed {
                code,
                kind,
                message,
                status,
                usage,
            } => {
                // A failure without a code is named by its type.
                let (code, kind) = match code {
                    Some(code) => (Some(code), kind),
                    None => (kind, None),
                };
                let kind = kind.as_deref();
                let error = match (code, status) {
                    (Some(code), Some(status)) => streamed_rejection(
                        provider,
                        overflow_markers,
                        status,
                        (code, kind),
                        message,
                    ),
                    (code, _) => {
                        streamed_failure(provider, overflow_markers, (code, kind), message)
                    }
                };
                // A failed response that reported usage keeps it, so the
                // request is still charged what it cost.
                match usage {
                    Some(usage) => error.with_metadata(
                        model::CompletionMetadata::new(model::STREAM_FAILURE_REASON)
                            .with_usage(Some(*usage)),
                    ),
                    None => error,
                }
            }
            error @ Self::Transport(_) => model::ModelError::classified_request(
                model::ModelErrorType::Transport,
                None,
                error.into(),
            ),
        }
    }
}

#[cfg(test)]
#[path = "http_test.rs"]
mod tests;

#[cfg(test)]
#[path = "http_retry_test.rs"]
mod retry_tests;

#[cfg(test)]
#[path = "http_delivery_test.rs"]
mod delivery_tests;

#[cfg(test)]
#[path = "http_support_test.rs"]
pub(crate) mod test_support;
