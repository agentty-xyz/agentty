//! What the log and the model picker show when a local model server cannot
//! be queried.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use wiremock::MockServer;

use super::{ModelSelection, harness_models, running_model};

/// A log kept in memory.
#[derive(Clone, Default)]
struct MemoryLog(Arc<Mutex<Vec<u8>>>);

impl MemoryLog {
    /// Returns a log of what this thread logs until the guard is dropped.
    fn capture() -> (Self, tracing::subscriber::DefaultGuard) {
        let log = Self::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);

        (log, guard)
    }

    /// Returns what was logged.
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);

        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl io::Write for MemoryLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);

        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Returns what looking up the window of a model at `base_url` logs, after
/// checking that the turn goes on without one.
async fn lookup_log(base_url: String) -> String {
    window_lookup_log(&BTreeMap::from([(
        "OPENAI_COMPATIBLE_BASE_URL".to_string(),
        base_url,
    )]))
    .await
}

/// Returns what [`lookup_log`] does under `environment`.
async fn window_lookup_log(environment: &BTreeMap<String, String>) -> String {
    let selection = ModelSelection::resolve("openai-compatible/vendor/model", environment)
        .expect("served model");
    let (log, _guard) = MemoryLog::capture();

    let running = running_model(&selection, environment).await;

    assert_eq!(running, Ok(None));

    log.text()
}

#[tokio::test]
async fn a_failed_window_lookup_logs_the_origin_of_the_server() {
    // Arrange
    let server = MockServer::start().await;

    // Act
    let log = lookup_log(format!("{}/unnamed-path/v1", server.uri())).await;

    // Assert
    assert!(log.contains("context window lookup failed"), "{log}");
    assert!(
        log.contains(&format!("{} returned HTTP 404", server.uri())),
        "{log}"
    );
    assert!(!log.contains("unnamed"), "{log}");
}

#[tokio::test]
async fn a_refused_base_url_is_not_queried_logged_or_listed() {
    // Arrange
    let server = MockServer::start().await;
    let address = server.address();
    let base_urls = [
        format!("http://unnamed-user:unnamed-word@{address}/v1"),
        format!("http://{address}/v1?name=unnamed-query"),
        format!("http://{address}/v1#unnamed-fragment"),
    ];

    for base_url in base_urls {
        // Act
        let log = lookup_log(base_url.clone()).await;
        let environment = BTreeMap::from([("OPENAI_COMPATIBLE_BASE_URL".to_string(), base_url)]);
        let models = format!("{:?}", harness_models(&environment, |_| false).await);

        // Assert
        assert!(
            log.contains("without credentials, query, or fragment"),
            "{log}"
        );
        assert!(!log.contains("unnamed"), "{log}");
        assert!(!models.contains("unnamed"), "{models}");
        assert!(!models.contains("OpenAiCompatible"), "{models}");
    }
    let requests = server.received_requests().await.expect("recorded requests");
    assert!(requests.is_empty(), "{requests:?}");
}

#[tokio::test]
async fn a_key_for_another_machine_over_plain_http_is_refused_everywhere() {
    // Arrange: the server's address in a form that reaches it but is no
    // loopback address.
    let server = MockServer::start().await;
    let environment = BTreeMap::from([
        (
            "OPENAI_COMPATIBLE_API_KEY".to_string(),
            "unnamed-key".to_string(),
        ),
        (
            "OPENAI_COMPATIBLE_BASE_URL".to_string(),
            format!("http://0.0.0.0:{}/v1", server.address().port()),
        ),
    ]);
    let selection = ModelSelection::resolve("openai-compatible/vendor/model", &environment)
        .expect("served model");

    // Act
    let log = window_lookup_log(&environment).await;
    let (listing_log, guard) = MemoryLog::capture();
    let models = format!("{:?}", harness_models(&environment, |_| false).await);
    drop(guard);
    let listing_log = listing_log.text();
    let turn = selection
        .client(&environment)
        .err()
        .expect("a turn is refused");

    // Assert
    for text in [&log, &listing_log, &turn] {
        assert!(text.contains("OPENAI_COMPATIBLE_BASE_URL"), "{text}");
        assert!(text.contains("SSH tunnel"), "{text}");
        assert!(!text.contains("unnamed"), "{text}");
    }
    assert!(
        turn.ends_with("Fix OPENAI_COMPATIBLE_BASE_URL before starting Agentty."),
        "{turn}"
    );
    assert!(!models.contains("OpenAiCompatible"), "{models}");
    let requests = server.received_requests().await.expect("recorded requests");
    assert!(requests.is_empty(), "{requests:?}");
}
