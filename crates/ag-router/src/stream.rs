//! Streamed responses: the deltas a caller observes while a response
//! streams, the server-sent event reader both streamed wire protocols share,
//! and their shared transport.

use std::ops::Deref;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;

use crate::http::{
    HttpClientError, HttpTransport, ProviderResponse, SUCCESS_BODY_LIMIT_BYTES, TransportError,
};

/// Longest silence tolerated on an open stream, matching Codex CLI's default
/// stream idle timeout.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_mins(5);
/// Longest time a stream may go without model progress: an event other than
/// a keepalive, such as a comment line, a `ping` event, or an empty delta.
/// Hidden reasoning may send only keepalives for many minutes, so this is
/// far longer than [`STREAM_IDLE_TIMEOUT`]. With it, those two are the only
/// bounds on a streamed response: one that keeps making progress is never
/// cut off by wall-clock time.
const STREAM_PROGRESS_TIMEOUT: Duration = Duration::from_mins(30);

/// One fragment of a response's content, reported to a [`DeltaObserver`]
/// as it streams.
///
/// Fragments of one kind concatenate, in order, to the streamed content of
/// that kind. The completion the request returns stays authoritative: it is
/// decoded from the whole response exactly as an unstreamed one would be,
/// and a response that fails after streaming began returns its error. A
/// response its provider fails inside the stream with a retried failure is
/// discarded and its request sent again: the [`crate::RetryNotice`] of that
/// retry ends the discarded response's fragments, and the retried response
/// reports its own from the start.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ResponseDelta {
    /// Assistant text: the answer, or the text written beside tool calls.
    Text(String),
    /// Provider reasoning text, such as a Responses reasoning summary, a
    /// Chat Completions `reasoning_content`, or Anthropic thinking, whose
    /// blocks are separated by a blank line.
    Reasoning(String),
    /// Arguments of one tool call, as JSON text that is incomplete until
    /// the call's last fragment.
    ToolArguments {
        /// Fragment of the call's arguments.
        arguments: String,
        /// Zero-based position of the call among the response's calls, in
        /// the order the calls started, which is their order in
        /// [`crate::Completion::ToolCalls`].
        index: usize,
    },
}

/// Observer told about each [`ResponseDelta`] of a streamed response as it
/// arrives, such as a host that renders a model's answer while it is
/// written.
///
/// Every protocol streams: Responses, Chat Completions, and Anthropic
/// Messages, whose signed thinking reports as [`ResponseDelta::Reasoning`].
#[async_trait]
pub trait DeltaObserver: Send + Sync {
    /// Reports `delta`; the stream is not read further until this call
    /// returns, and cancelling the request while it runs stops the call.
    ///
    /// The stream's progress timeout restarts only once this call returns,
    /// but the connection may fail as idle once reading resumes after a
    /// pause longer than the stream's idle timeout, so return promptly.
    async fn delta(&self, delta: ResponseDelta);
}

/// Production transport for streamed requests, built on first use and
/// shared by every router, so hosts that build a router per model do not
/// build an HTTP client per router.
static DEFAULT_TRANSPORT: LazyLock<Result<Arc<HttpTransport>, HttpClientError>> =
    LazyLock::new(|| {
        HttpTransport::streaming(STREAM_IDLE_TIMEOUT, STREAM_PROGRESS_TIMEOUT).map(Arc::new)
    });

/// Returns the shared production transport for streamed requests.
///
/// # Errors
/// Returns [`HttpClientError`] when its HTTP client cannot be built.
pub(crate) fn default_transport() -> Result<Arc<HttpTransport>, HttpClientError> {
    DEFAULT_TRANSPORT.clone()
}

/// Returns whether `response` streams server-sent events, rather than the
/// one JSON body of a server that ignored `stream`.
pub(crate) fn is_event_stream(response: &ProviderResponse) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim_start().starts_with("text/event-stream"))
}

/// Returns the characters of `text`, the unit a discarded response's
/// streamed output is sized in: see
/// [`crate::DiscardedResponse::output_chars`].
pub(crate) fn output_chars(text: &str) -> u64 {
    u64::try_from(text.chars().count()).unwrap_or(u64::MAX)
}

/// Reader of one protocol's events that reads each event's data as its
/// [`SseDecoder`] completes it, until the event ending the stream.
pub(crate) trait EventReader {
    /// Returns the decoder of the stream's server-sent events.
    fn decoder(&mut self) -> &mut SseDecoder;

    /// Reads the data of one event, returning whether it ends the stream.
    fn dispatch(&mut self, data: &str) -> Result<bool, TransportError>;

    /// Reads `chunk`, returning whether the event ending the stream arrived;
    /// later events are not read.
    fn push(&mut self, chunk: &[u8]) -> Result<bool, TransportError> {
        for data in self.decoder().push(chunk)? {
            if self.dispatch(&data)? {
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// Reads the event left when the stream closed without its blank line.
    fn close(&mut self) -> Result<(), TransportError> {
        if let Some(data) = std::mem::take(self.decoder()).finish()? {
            self.dispatch(&data)?;
        }

        Ok(())
    }
}

/// Incremental reader of a server-sent event stream that returns the
/// `data` of each event. Each pending line and event stays within the
/// success body limit, so memory is bounded however long the stream runs.
#[derive(Default)]
pub(crate) struct SseDecoder {
    buffer: Vec<u8>,
    data: String,
    events: Vec<String>,
}

impl SseDecoder {
    /// Reads `chunk`, returning the data of each event it completed, in
    /// order; events without data are skipped.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, TransportError> {
        self.buffer.extend_from_slice(chunk);
        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line = self.buffer.drain(..=end).collect::<Vec<_>>();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                self.dispatch();
            } else if let Some(data) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
            }
            if self.data.len() > SUCCESS_BODY_LIMIT_BYTES {
                return Err(TransportError::ResponseBodyTooLarge);
            }
        }
        if self.buffer.len() > SUCCESS_BODY_LIMIT_BYTES {
            return Err(TransportError::ResponseBodyTooLarge);
        }

        Ok(std::mem::take(&mut self.events))
    }

    /// Returns the data of the event left when the stream closed, if any.
    pub(crate) fn finish(mut self) -> Result<Option<String>, TransportError> {
        // A trailing line without its newline cannot complete an event, so
        // reading it only adds its data to the pending event.
        if !self.buffer.is_empty() {
            self.push(b"\n")?;
        }
        self.dispatch();

        Ok(self.events.pop())
    }

    fn dispatch(&mut self) {
        let data = std::mem::take(&mut self.data);
        if !data.is_empty() {
            self.events.push(data);
        }
    }
}

/// The stream closed before its response completed.
#[derive(Debug, thiserror::Error)]
#[error("the response stream closed before the response completed")]
pub(crate) struct StreamClosed;

/// The stream stayed open but made no progress for its progress timeout,
/// so reading it timed out; like a timed-out read, it is not sent again.
#[derive(Debug, thiserror::Error)]
#[error("the response stream timed out after {0:?} without progress")]
pub(crate) struct StreamStalled(pub(crate) Duration);

/// Deadline a stream reader reads its chunks against, restarted each time
/// the reader reports more progress, so a stream that only sends
/// keepalives fails as [`StreamStalled`]; see
/// [`HttpTransport::progress_watch`].
///
/// It times out on Tokio's timer, never on the retry clock a test may make
/// instant, since an instant deadline would stall every stream.
pub(crate) struct ProgressWatch {
    /// The progress timeout and the pending deadline, when the transport
    /// has one.
    deadline: Option<(Duration, Pin<Box<tokio::time::Sleep>>)>,
    /// Progress reported so far.
    progress: u64,
}

impl ProgressWatch {
    /// Creates a watch whose deadline is `progress_timeout` after now, when
    /// given.
    pub(crate) fn new(progress_timeout: Option<Duration>) -> Self {
        Self {
            deadline: progress_timeout
                .map(|timeout| (timeout, Box::pin(tokio::time::sleep(timeout)))),
            progress: 0,
        }
    }

    /// Returns the next chunk of `response`, or `None` at its end, failing
    /// as [`StreamStalled`] when the deadline passes first.
    ///
    /// # Errors
    /// Returns the failure to read the body, or the stall.
    pub(crate) async fn chunk(
        &mut self,
        response: &mut ProviderResponse,
    ) -> Result<Option<impl Deref<Target = [u8]> + use<>>, TransportError> {
        let next = match &mut self.deadline {
            Some((timeout, deadline)) => tokio::select! {
                biased;
                next = response.chunk() => next,
                () = deadline => {
                    return Err(TransportError::transport(StreamStalled(*timeout)));
                }
            },
            None => response.chunk().await,
        };

        next.map_err(TransportError::reqwest)
    }

    /// Restarts the deadline when `progress`, the reader's count of
    /// progress events so far, grew since the last report.
    pub(crate) fn observe(&mut self, progress: u64) {
        if progress == self.progress {
            return;
        }
        self.progress = progress;
        if let Some((timeout, deadline)) = &mut self.deadline {
            *deadline = Box::pin(tokio::time::sleep(*timeout));
        }
    }
}

#[cfg(test)]
#[path = "stream_test.rs"]
mod tests;
