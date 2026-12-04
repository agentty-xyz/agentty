//! Opt-in recording of provider exchanges to a directory, for diagnosis:
//! each request as sent and its response as received, numbered in order,
//! without the secrets its headers and endpoint carry.
//!
//! Requests only queue what is recorded; one writer thread per recorder
//! does every file operation, in a directory of its own that only the user
//! can access.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

/// Records a recorder queues before its writer must have written one. A
/// request and each chunk of a response are one record each, so this bounds
/// the memory a slow disk can hold back.
const QUEUE_CAPACITY: usize = 1_024;

/// Text written in place of a withheld header value.
const REDACTED: &str = "<redacted>";

/// Request headers whose value is written: protocol constants and the
/// cache-affinity key the request body carries too. Every other request
/// header is written with its value withheld.
const REQUEST_HEADERS: [&str; 6] = [
    "accept",
    "anthropic-beta",
    "anthropic-version",
    "content-type",
    "session-id",
    "user-agent",
];

/// Response headers recorded by name; every header not listed here and not
/// matching [`RESPONSE_HEADER_MARKERS`] is left out.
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
/// one directory shares one writer and one numbering.
static RECORDERS: LazyLock<Mutex<HashMap<PathBuf, Arc<ExchangeRecorder>>>> =
    LazyLock::new(Mutex::default);

/// Reports why a recording ended.
pub(crate) type Reporter = Arc<dyn Fn(&str) + Send + Sync>;

/// Queue of the exchanges recorded into one directory.
///
/// The first failure, to write or to keep up, is reported once and ends the
/// recording, so a directory that cannot be written costs each later
/// request nothing. Records are written some time after they are queued:
/// [`Self::flush`] waits for them. A process keeps the recorders it shares
/// until it exits, so only a recorder built on its own is ever dropped,
/// which waits for its writer to finish what is queued.
pub(crate) struct ExchangeRecorder {
    /// Number of the next exchange.
    next: AtomicU64,
    /// Records awaiting the writer; `None` only while dropping.
    queue: Option<SyncSender<Record>>,
    recording: Arc<Recording>,
    writer: Option<JoinHandle<()>>,
}

impl ExchangeRecorder {
    /// Returns this process's recorder into `directory`, creating it with
    /// `report` and a run directory named by the current time and the
    /// process id when the process has none yet.
    pub(crate) fn shared(directory: PathBuf, report: Reporter) -> Arc<Self> {
        let mut recorders = RECORDERS.lock().unwrap_or_else(PoisonError::into_inner);
        let recorder = recorders.entry(directory.clone()).or_insert_with(|| {
            let started = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let run = format!("{started}-{}", std::process::id());

            Arc::new(Self::new(directory, &run, report))
        });

        Arc::clone(recorder)
    }

    /// Creates a recorder whose writer thread writes into the new
    /// directory `run` of `directory` and that reports its end to `report`.
    pub(crate) fn new(directory: PathBuf, run: &str, report: Reporter) -> Self {
        let (queue, records) = mpsc::sync_channel(QUEUE_CAPACITY);
        let recording = Arc::new(Recording::new(directory, report));
        let writer = Writer {
            bodies: HashMap::new(),
            directory: recording.directory.join(run),
            is_prepared: false,
            recording: Arc::clone(&recording),
        };
        // The queue closes only after the writer reported why it stopped.
        let writer = thread::spawn(move || writer.run(&records));

        Self::queueing(queue, recording, Some(writer))
    }

    /// Creates a recorder that queues its records to `queue`, which
    /// `writer` drains.
    fn queueing(
        queue: SyncSender<Record>,
        recording: Arc<Recording>,
        writer: Option<JoinHandle<()>>,
    ) -> Self {
        Self {
            next: AtomicU64::new(1),
            queue: Some(queue),
            recording,
            writer,
        }
    }

    /// Starts the next exchange by queueing its request: the origin of
    /// `endpoint`, the `route` the router appended to the provider's base
    /// URL, the `headers` with only known-safe values, and the `payload` as
    /// it is sent. Returns `None` once the recording ended.
    pub(crate) fn begin(
        self: &Arc<Self>,
        endpoint: &str,
        route: Option<&str>,
        headers: &HeaderMap,
        payload: &Value,
    ) -> Option<Exchange> {
        if self.recording.has_failed.load(Ordering::Relaxed) {
            return None;
        }
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        self.queue(|| Record::Request {
            body: serde_json::to_vec(payload).unwrap_or_default(),
            head: json!({
                "headers": recorded_headers(headers, |name, value| {
                    Some(request_header(name, value))
                }),
                "origin": origin(endpoint),
                "route": route,
            }),
            number,
        });

        Some(Exchange {
            number,
            recorder: Arc::clone(self),
        })
    }

    /// Queues the record `record` returns, unless the recording ended. A
    /// full queue ends the recording instead of holding the request back.
    fn queue(&self, record: impl FnOnce() -> Record) {
        if self.recording.has_failed.load(Ordering::Relaxed) {
            return;
        }
        let is_queued = self
            .queue
            .as_ref()
            .is_some_and(|queue| queue.try_send(record()).is_ok());
        if is_queued {
            self.recording.queued.fetch_add(1, Ordering::Relaxed);
        } else {
            self.recording
                .fail(&"writing fell behind the requests being recorded");
        }
    }

    /// Waits until every record queued so far is written, the writer ended,
    /// or `timeout` passed. Returns whether nothing queued so far is left
    /// to write. A recording that ended because writing fell behind still
    /// has its queued records written, so only the writer's own end stops
    /// the wait.
    pub(crate) fn flush(&self, timeout: Duration) -> bool {
        let queued = self.recording.queued.load(Ordering::Relaxed);
        let progress = self.recording.lock_progress();
        let is_pending =
            |progress: &mut Progress| progress.written < queued && !progress.is_writer_done;
        let (_progress, wait) = self
            .recording
            .has_progressed
            .wait_timeout_while(progress, timeout, is_pending)
            .unwrap_or_else(PoisonError::into_inner);

        !wait.timed_out()
    }
}

/// Waits until every recorder of this process wrote the exchanges recorded
/// so far, for at most `timeout` in all. Returns whether they all did, or
/// stopped because they could not write; a process that asked for no
/// recording has nothing to wait for.
///
/// Records are written by a thread of their own after the request they
/// belong to returned, so a process that exits right after its last
/// response calls this first to keep that exchange. The wait blocks the
/// calling thread.
pub fn flush_exchange_recordings(timeout: Duration) -> bool {
    let started = Instant::now();
    let recorders = RECORDERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .cloned()
        .collect::<Vec<_>>();

    // The first recorder left behind has used up the time of the others.
    recorders
        .iter()
        .all(|recorder| recorder.flush(timeout.saturating_sub(started.elapsed())))
}

impl Drop for ExchangeRecorder {
    fn drop(&mut self) {
        // Closing the queue lets the writer finish once it wrote the rest.
        drop(self.queue.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// What a recorder and its writer share: where the recording goes and
/// whether it ended.
struct Recording {
    /// Directory the recording was asked into, which holds the writer's own.
    directory: PathBuf,
    has_failed: AtomicBool,
    /// Signalled when [`Self::progress`] changes.
    has_progressed: Condvar,
    /// How far the writer is.
    progress: Mutex<Progress>,
    /// Records queued so far.
    queued: AtomicU64,
    report: Reporter,
}

/// How far a recording's writer is.
#[derive(Default)]
struct Progress {
    /// Whether the writer ended, so that it writes nothing more.
    is_writer_done: bool,
    /// Records the writer is done with, written or not.
    written: u64,
}

impl Recording {
    /// Returns a recording into `directory` that nothing was queued for.
    fn new(directory: PathBuf, report: Reporter) -> Self {
        Self {
            directory,
            has_failed: AtomicBool::new(false),
            has_progressed: Condvar::new(),
            progress: Mutex::default(),
            queued: AtomicU64::new(0),
            report,
        }
    }

    /// Ends the recording for `reason`, reporting it unless the recording
    /// had ended already.
    fn fail(&self, reason: &dyn Display) {
        let is_first = !self.has_failed.swap(true, Ordering::Relaxed);
        let message = format!(
            "Recording provider exchanges to `{}` stopped: {reason}",
            self.directory.display()
        );
        is_first.then(|| (self.report)(&message));
    }

    /// Counts one more record the writer is done with.
    fn advance(&self) {
        self.lock_progress().written += 1;
        self.has_progressed.notify_all();
    }

    /// Marks the writer as ended.
    fn finish(&self) {
        self.lock_progress().is_writer_done = true;
        self.has_progressed.notify_all();
    }

    /// Locks the writer's progress, which a panicking holder cannot leave
    /// broken.
    fn lock_progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One recorded exchange: a request and the response to it, or the failure
/// that left it without one.
pub(crate) struct Exchange {
    number: u64,
    recorder: Arc<ExchangeRecorder>,
}

impl Exchange {
    /// Records `error` as the failure that left the request unanswered.
    pub(crate) fn fail(&self, error: &dyn Display) {
        self.recorder.queue(|| Record::Failure {
            error: error.to_string(),
            number: self.number,
        });
    }

    /// Records the `status` and the diagnostic `headers` of the response,
    /// and opens the file its body is appended to.
    pub(crate) fn respond(&self, status: u16, headers: &HeaderMap) {
        self.recorder.queue(|| Record::Response {
            extension: body_extension(headers),
            head: json!({
                "headers": recorded_headers(headers, response_header),
                "status": status,
            }),
            number: self.number,
        });
    }

    /// Appends `chunk` to the recorded response body.
    pub(crate) fn append(&self, chunk: &[u8]) {
        self.recorder.queue(|| Record::Chunk {
            bytes: chunk.to_vec(),
            number: self.number,
        });
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.recorder.queue(|| Record::End {
            number: self.number,
        });
    }
}

/// One step of an exchange, queued for the writer.
enum Record {
    /// The request of a new exchange.
    Request {
        body: Vec<u8>,
        head: Value,
        number: u64,
    },
    /// The failure that left a request unanswered.
    Failure { error: String, number: u64 },
    /// The status and headers of a response, whose body follows in chunks.
    Response {
        extension: &'static str,
        head: Value,
        number: u64,
    },
    /// The next bytes of a response body.
    Chunk { bytes: Vec<u8>, number: u64 },
    /// The end of an exchange, whose response body is closed.
    End { number: u64 },
}

/// Writer of one recorder's records, run on its own thread.
struct Writer {
    /// Open response bodies by exchange number.
    bodies: HashMap<u64, File>,
    /// Directory of this recorder's files.
    directory: PathBuf,
    is_prepared: bool,
    recording: Arc<Recording>,
}

impl Writer {
    /// Writes `records` until their queue closes or one cannot be written,
    /// which ends the recording: what is queued after it is dropped with
    /// the queue, and the open response bodies are closed.
    fn run(mut self, records: &Receiver<Record>) {
        let failure = records.iter().find_map(|record| {
            let failure = self.write(record).err();
            self.recording.advance();

            failure
        });
        if let Some(error) = failure {
            self.recording.fail(&error);
        }
        self.recording.finish();
    }

    fn write(&mut self, record: Record) -> io::Result<()> {
        match record {
            Record::Request { body, head, number } => {
                self.prepare()?;
                self.write_json(number, "request-head.json", &head)?;

                self.create(number, "request.json")?.write_all(&body)
            }
            Record::Failure { error, number } => {
                self.write_json(number, "response-head.json", &json!({"error": error}))
            }
            Record::Response {
                extension,
                head,
                number,
            } => {
                self.write_json(number, "response-head.json", &head)?;
                let body = self.create(number, &format!("response.{extension}"))?;
                self.bodies.insert(number, body);

                Ok(())
            }
            Record::Chunk { bytes, number } => self
                .bodies
                .get_mut(&number)
                .map_or(Ok(()), |body| body.write_all(&bytes)),
            Record::End { number } => {
                self.bodies.remove(&number);

                Ok(())
            }
        }
    }

    /// Creates, before the first file, the directory the recording was
    /// asked into, unless it exists, and this writer's own directory in it,
    /// which must be new. Both are created for the user alone, and a
    /// directory other users can access is refused, as is a path through
    /// `..`, which names another directory than it reads as.
    fn prepare(&mut self) -> io::Result<()> {
        if self.is_prepared {
            return Ok(());
        }
        let directory = &self.recording.directory;
        if directory
            .components()
            .any(|part| part == Component::ParentDir)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the directory is named through `..`; name it by its own path",
            ));
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.recursive(true).create(&self.recording.directory)?;
        ensure_private(&self.recording.directory)?;
        builder.recursive(false).create(&self.directory)?;
        self.is_prepared = true;

        Ok(())
    }

    fn write_json(&self, number: u64, suffix: &str, value: &Value) -> io::Result<()> {
        let text = serde_json::to_vec_pretty(value)?;

        self.create(number, suffix)?.write_all(&text)
    }

    /// Creates the file of exchange `number` ending in `suffix` for the
    /// user alone. A name that exists already, as a file or as a link, is
    /// never opened.
    fn create(&self, number: u64, suffix: &str) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);

        options.open(self.directory.join(format!("{number:04}-{suffix}")))
    }
}

/// Writes `message` to standard error.
pub(crate) fn report_to_stderr(message: &str) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

/// Refuses a `directory` that users other than its owner can access.
#[cfg(unix)]
fn ensure_private(directory: &Path) -> io::Result<()> {
    if fs::metadata(directory)?.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "other users can access the directory; remove their access or name a directory that \
             does not exist yet",
        ));
    }

    Ok(())
}

/// Accepts every `directory` where permissions are not Unix modes.
#[cfg(not(unix))]
fn ensure_private(_directory: &Path) -> io::Result<()> {
    Ok(())
}

/// Returns the scheme, host, and port of `endpoint`, without its
/// credentials, path, or query, any of which may carry a key.
fn origin(endpoint: &str) -> String {
    url::Url::parse(endpoint).map_or_else(
        |_| "<invalid>".to_string(),
        |url| url.origin().ascii_serialization(),
    )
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

/// Returns the recorded value of a request header: its value for the
/// [`REQUEST_HEADERS`], and a placeholder for every other.
fn request_header(name: &HeaderName, value: &HeaderValue) -> String {
    if REQUEST_HEADERS.contains(&name.as_str()) {
        return header_text(value);
    }

    REDACTED.to_string()
}

/// Returns the value of a response header that helps a diagnosis, or `None`
/// for any other, which is left out.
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
