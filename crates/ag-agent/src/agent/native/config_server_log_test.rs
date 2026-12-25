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
    let environment = BTreeMap::from([("OPENAI_COMPATIBLE_BASE_URL".to_string(), base_url)]);
    let selection = ModelSelection::resolve("openai-compatible/vendor/model", &environment)
        .expect("served model");
    let log = MemoryLog::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let running = running_model(&selection, &environment).await;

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
