//! Opt-in recording of provider exchanges to a directory, for diagnosis:
//! each request as sent and its response as received, numbered in order,
//! without the secrets its headers and endpoint carry.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use crate::provider_spec;

/// Text written in place of a withheld header value.
const REDACTED: &str = "<redacted>";

/// Request headers whose value is withheld even when it is not marked
/// sensitive.
const SECRET_HEADERS: [&str; 6] = [
    "api-key",
    "authorization",
    "cookie",
    "proxy-authorization",
    "set-cookie",
    "x-api-key",
];

/// Response headers recorded by name; every header not listed here and not
/// matching [`RESPONSE_HEADER_MARKERS`] is withheld.
const RESPONSE_HEADERS: [&str; 7] = [
    "cf-ray",
    "content-type",
    "date",
    "openai-processing-ms",
    "retry-after",
    "retry-after-ms",
    "x-should-retry",
];

/// Parts of a name that mark a recorded response header: a request
/// identifier or a rate limit, such as `x-request-id` or
/// `anthropic-ratelimit-tokens-reset`.
const RESPONSE_HEADER_MARKERS: [&str; 3] = ["ratelimit", "request-id", "requestid"];

/// Recorders of this process by directory, so every router recording into
/// one directory numbers its exchanges in one sequence.
static RECORDERS: LazyLock<Mutex<HashMap<PathBuf, Arc<ExchangeRecorder>>>> =
    LazyLock::new(Mutex::default);

/// Reports a recording failure.
type Reporter = Box<dyn Fn(&str) + Send + Sync>;

/// Writer of the exchanges recorded into one directory.
///
/// The first failure to write is reported once and ends the recording, so a
/// directory that cannot be written costs each later request nothing.
pub(crate) struct ExchangeRecorder {
    directory: PathBuf,
    has_failed: AtomicBool,
    /// Number of the next exchange.
    next: AtomicU64,
    report: Reporter,
}

impl ExchangeRecorder {
    /// Returns this process's recorder into `directory`, which reports a
    /// failure on standard error.
    pub(crate) fn shared(directory: PathBuf) -> Arc<Self> {
        let mut recorders = RECORDERS.lock().unwrap_or_else(PoisonError::into_inner);
        let recorder = recorders
            .entry(directory.clone())
            .or_insert_with(|| Arc::new(Self::new(directory, Box::new(report_to_stderr))));

        Arc::clone(recorder)
    }

    /// Creates a recorder into `directory` that reports a failure to
    /// `report`, numbering its exchanges after those the directory holds.
    pub(crate) fn new(directory: PathBuf, report: Reporter) -> Self {
        let recorded = fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let (number, _) = name.to_str()?.split_once('-')?;

                number.parse::<u64>().ok()
            })
            .max()
            .unwrap_or(0);

        Self {
            directory,
            has_failed: AtomicBool::new(false),
            next: AtomicU64::new(recorded + 1),
            report,
        }
    }

    /// Starts the next exchange by writing its request: the `endpoint`
    /// without credentials or query, the `headers` without secret values,
    /// and the `payload` as it is sent. Returns `None` once recording
    /// failed.
    pub(crate) fn begin(
        self: &Arc<Self>,
        endpoint: &str,
        headers: &HeaderMap,
        payload: &Value,
    ) -> Option<Exchange> {
        self.attempt(|| {
            fs::create_dir_all(&self.directory)?;
            let exchange = Exchange {
                body: None,
                number: self.next.fetch_add(1, Ordering::Relaxed),
                recorder: Arc::clone(self),
            };
            let head = json!({
                "endpoint": provider_spec::redacted_base_url(endpoint),
                "headers": recorded_headers(headers, |name, value| {
                    Some(request_header(name, value))
                }),
            });
            let mut head_file = exchange.create("request-head.json")?;
            serde_json::to_writer_pretty(&mut head_file, &head)?;
            head_file.flush()?;
            let mut payload_file = exchange.create("request.json")?;
            serde_json::to_writer(&mut payload_file, payload)?;
            payload_file.flush()?;

            Ok(exchange)
        })
    }

    /// Runs `write` unless recording failed, and returns what it wrote; its
    /// failure is reported if it is the first and ends the recording.
    fn attempt<Written>(&self, write: impl FnOnce() -> io::Result<Written>) -> Option<Written> {
        if self.has_failed.load(Ordering::Relaxed) {
            return None;
        }

        match write() {
            Ok(written) => Some(written),
            Err(error) => {
                // Only the failure that ends the recording is reported, even
                // when another request fails to write at the same moment.
                let is_first = !self.has_failed.swap(true, Ordering::Relaxed);
                let message = format!(
                    "Recording provider exchanges to `{}` stopped: {error}",
                    self.directory.display()
                );
                is_first.then(|| (self.report)(&message));

                None
            }
        }
    }
}

/// One recorded exchange: a request and the response to it, or the failure
/// that left it without one.
pub(crate) struct Exchange {
    /// File the response body is appended to as it is read.
    body: Option<File>,
    number: u64,
    recorder: Arc<ExchangeRecorder>,
}

impl Exchange {
    /// Records `error` as the failure that left the request unanswered.
    pub(crate) fn fail(&self, error: &dyn Display) {
        self.recorder
            .attempt(|| self.write_response_head(&json!({"error": error.to_string()})));
    }

    /// Records the `status` and the diagnostic `headers` of the response,
    /// and opens the file its body is appended to.
    pub(crate) fn respond(&mut self, status: u16, headers: &HeaderMap) {
        self.body = self.recorder.attempt(|| {
            let head = json!({
                "headers": recorded_headers(headers, response_header),
                "status": status,
            });
            self.write_response_head(&head)?;
            let name = format!("response.{}", body_extension(headers));

            File::create(self.path(&name))
        });
    }

    /// Appends `chunk` to the recorded response body.
    pub(crate) fn append(&mut self, chunk: &[u8]) {
        self.body = self.body.take().and_then(|mut body| {
            self.recorder
                .attempt(|| body.write_all(chunk).map(|()| body))
        });
    }

    fn write_response_head(&self, head: &Value) -> io::Result<()> {
        let mut file = self.create("response-head.json")?;
        serde_json::to_writer_pretty(&mut file, head)?;

        file.flush()
    }

    /// Creates this exchange's file ending in `suffix`.
    fn create(&self, suffix: &str) -> io::Result<BufWriter<File>> {
        File::create(self.path(suffix)).map(BufWriter::new)
    }

    /// Returns the path of this exchange's file ending in `suffix`.
    fn path(&self, suffix: &str) -> PathBuf {
        self.recorder
            .directory
            .join(format!("{:04}-{suffix}", self.number))
    }
}

/// Writes `message` to standard error.
fn report_to_stderr(message: &str) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

/// Returns `headers` as a JSON object of the values `recorded` returns,
/// joining repeated headers with `, `.
fn recorded_headers(
    headers: &HeaderMap,
    recorded: fn(&HeaderName, &HeaderValue) -> Option<String>,
) -> Value {
    let mut values = BTreeMap::<&str, Vec<String>>::new();
    for (name, value) in headers {
        if let Some(value) = recorded(name, value) {
            values.entry(name.as_str()).or_default().push(value);
        }
    }

    values
        .into_iter()
        .map(|(name, values)| (name.to_string(), Value::String(values.join(", "))))
        .collect()
}

/// Returns the recorded value of a request header: a placeholder for a
/// value marked sensitive, as every authentication and extra header of a
/// specification is, and for the [`SECRET_HEADERS`].
fn request_header(name: &HeaderName, value: &HeaderValue) -> String {
    if value.is_sensitive() || SECRET_HEADERS.contains(&name.as_str()) {
        return REDACTED.to_string();
    }

    header_text(value)
}

/// Returns the value of a response header that helps a diagnosis, or `None`
/// for any other, which is withheld.
fn response_header(name: &HeaderName, value: &HeaderValue) -> Option<String> {
    let name = name.as_str();
    let is_recorded = RESPONSE_HEADERS.contains(&name)
        || RESPONSE_HEADER_MARKERS
            .iter()
            .any(|marker| name.contains(marker));

    is_recorded.then(|| header_text(value))
}

fn header_text(value: &HeaderValue) -> String {
    String::from_utf8_lossy(value.as_bytes()).into_owned()
}

/// Returns the extension of the file holding a response body, by the
/// content type in `headers`: `sse` for server-sent events, `json`, or
/// `txt`.
fn body_extension(headers: &HeaderMap) -> &'static str {
    let content_type = headers.get(CONTENT_TYPE).map_or_default(header_text);
    if content_type.contains("event-stream") {
        return "sse";
    }
    if content_type.contains("json") {
        return "json";
    }

    "txt"
}

#[cfg(test)]
#[path = "exchange_test.rs"]
mod tests;
