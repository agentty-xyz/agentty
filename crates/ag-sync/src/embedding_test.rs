//! The fake model and what of a task is embedded.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use super::{EmbedError, Embedder, FakeEmbedder, Source, on_own_thread};

/// Returns the cosine similarity of two normalized vectors.
fn cosine(left: &[f32], right: &[f32]) -> f32 {
    left.iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum()
}

#[tokio::test]
async fn the_fake_is_deterministic_normalized_and_closer_for_shared_words() -> Result<(), EmbedError>
{
    // Arrange
    let fake = FakeEmbedder;

    // Act
    let reconnect = fake.embed("Fix the oven reconnect loop").await?;
    let again = fake.embed("fix THE oven, reconnect loop!").await?;
    let close = fake.embed("Oven reconnect backoff").await?;
    let far = fake.embed("Render the roadmap page").await?;

    // Assert
    assert_eq!(fake.model(), "fake-words@1");
    assert_eq!(reconnect.len(), 64);
    assert_eq!(reconnect, again);
    assert!((cosine(&reconnect, &reconnect) - 1.0).abs() < 1e-6);
    assert!(cosine(&reconnect, &close) > cosine(&reconnect, &far));

    Ok(())
}

#[tokio::test]
async fn a_text_without_words_counts_as_one_word() -> Result<(), EmbedError> {
    // Arrange
    let fake = FakeEmbedder;

    // Act
    let short = fake.embed("UI").await?;
    let same = fake.embed("ui").await?;

    // Assert
    assert!((cosine(&short, &short) - 1.0).abs() < 1e-6);
    assert_eq!(short, same);
    assert_eq!(short.iter().filter(|value| **value > 0.0).count(), 1);

    Ok(())
}

#[test]
fn the_text_orders_title_acceptance_criteria_brief_and_summary_on_their_own_lines() {
    // Arrange
    let open = Source {
        acceptance_criteria: Vec::new(),
        brief: "Retry with backoff.".to_owned(),
        summary: None,
        title: "Fix reconnects".to_owned(),
    };
    let with_criteria = Source {
        acceptance_criteria: vec!["Tests pass".to_owned(), "Logs stay quiet".to_owned()],
        ..open.clone()
    };
    let done = Source {
        summary: Some("Landed in #12.".to_owned()),
        ..with_criteria.clone()
    };

    // Act
    let open_text = open.text();
    let criteria_text = with_criteria.text();
    let done_text = done.text();

    // Assert
    assert_eq!(open_text, "Fix reconnects\nRetry with backoff.");
    assert_eq!(
        criteria_text,
        "Fix reconnects\nTests pass\nLogs stay quiet\nRetry with backoff."
    );
    assert_eq!(
        done_text,
        "Fix reconnects\nTests pass\nLogs stay quiet\nRetry with backoff.\nLanded in #12."
    );
}

#[test]
fn a_model_failure_names_no_text() {
    // Act & Assert
    assert_eq!(EmbedError.to_string(), "the embedding model failed");
}

#[tokio::test]
async fn work_on_its_own_thread_answers_its_result_or_nothing_when_it_panics() {
    // Act
    let answered = on_own_thread(|| 42).await;
    let panicked = on_own_thread(|| -> u8 { std::panic::resume_unwind(Box::new("crashed")) }).await;

    // Assert
    assert_eq!((answered, panicked), (Some(42), None));
}

/// Starts work on its own thread that runs until `release` answers, and
/// returns once it started, without waiting for it, as the service does
/// when it stops mid-embedding.
#[tokio::main]
async fn stop_while_working(release: mpsc::Receiver<()>) -> bool {
    let (started_tx, started_rx) = oneshot::channel();
    let working = tokio::spawn(on_own_thread(move || {
        let _ = started_tx.send(());
        let _ = release.recv();
    }));
    let started = started_rx.await.is_ok();
    working.abort();

    started
}

#[test]
fn the_runtime_ends_without_waiting_for_work_on_its_own_thread() {
    // Arrange
    let (release_tx, release_rx) = mpsc::channel();
    let _releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        let _ = release_tx.send(());
    });
    let began = Instant::now();

    // Act
    let started = stop_while_working(release_rx);
    let elapsed = began.elapsed();

    // Assert
    assert!(started);
    assert!(elapsed < Duration::from_secs(5), "waited {elapsed:?}");
}
