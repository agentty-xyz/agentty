//! The embedding boundary: the model that turns a task's text into a vector,
//! chosen by composition, what of a task is embedded, and the background
//! worker that fills the vectors. Nothing on a write's path calls a model.

use std::error::Error;
use std::fmt::{self, Display, Formatter};

use async_trait::async_trait;
use tokio::sync::oneshot;

use crate::domain::guard;

/// How many numbers the fake's vectors hold.
const FAKE_DIMENSIONS: usize = 64;

/// A model that embeds text, one text at a time: the engine's permit lets no
/// second text in until the model returns. A model that computes does so off
/// the runtime's threads, as `ag-router`'s local provider does.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Returns the model's stable identifier, its name and revision, which
    /// every vector it makes is stored with.
    fn model(&self) -> &str;

    /// Returns the L2-normalized vector of `text`.
    ///
    /// # Errors
    ///
    /// Returns [`EmbedError`] when the model fails on `text`; the error
    /// never holds the text.
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError>;
}

/// Runs `work` on a thread of its own and returns what it returned, or
/// `None` when it panicked or no thread could start. A computation that cannot
/// be interrupted, such as loading a model, runs off the runtime's blocking
/// threads, which the runtime waits for when the process ends; nothing waits
/// for this thread, and a caller that stops waiting leaves it to finish alone.
pub async fn on_own_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("embedding".into())
        .spawn(move || {
            let _ = sender.send(work());
        });
    spawned.ok()?;

    receiver.await.ok()
}

/// The model failed on a text. It names no text, because it is logged.
#[derive(Debug, Eq, PartialEq)]
pub struct EmbedError;

impl Display for EmbedError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("the embedding model failed")
    }
}

impl Error for EmbedError {}

/// A deterministic stand-in for a model, for local runs and tests: each of
/// the text's words, split as [`guard::words`] splits a title, adds one to
/// the number its FNV-1a hash picks, and the sum is normalized. A text without
/// such a word counts as the one word of all of it.
pub struct FakeEmbedder;

impl FakeEmbedder {
    /// The identifier its vectors are stored with.
    pub const MODEL: &str = "fake-words@1";
}

#[async_trait]
impl Embedder for FakeEmbedder {
    fn model(&self) -> &str {
        Self::MODEL
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let mut words = guard::words(text);
        if words.is_empty() {
            words.push(text.to_lowercase());
        }
        let mut vector = vec![0.0_f32; FAKE_DIMENSIONS];
        for word in &words {
            let slot = usize::from(fnv1a(word).to_le_bytes()[0]) % FAKE_DIMENSIONS;
            vector[slot] += 1.0;
        }
        let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();

        Ok(vector.into_iter().map(|value| value / norm).collect())
    }
}

/// Returns the 64-bit FNV-1a hash of `word`, which no Rust release changes.
fn fnv1a(word: &str) -> u64 {
    word.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// What of a task is embedded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Source {
    /// The task's acceptance criteria, in order.
    pub acceptance_criteria: Vec<String>,
    /// The task's brief.
    pub brief: String,
    /// The outcome of finished work or the reason of a cancellation, once
    /// it has one.
    pub summary: Option<String>,
    /// The task's title.
    pub title: String,
}

impl Source {
    /// Returns the text to embed: the title, any acceptance criteria in
    /// order, the brief, and any summary, each on its own line.
    pub fn text(&self) -> String {
        let mut text = self.title.clone();
        for criterion in &self.acceptance_criteria {
            text.push('\n');
            text.push_str(criterion);
        }
        text.push('\n');
        text.push_str(&self.brief);
        if let Some(summary) = &self.summary {
            text.push('\n');
            text.push_str(summary);
        }

        text
    }
}

/// Where a task, or a recorded decision, stands in the order the worker
/// embeds in: oldest first, then by project key in byte order, then by number.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Position {
    /// When the task was created or the decision made, in Unix epoch
    /// milliseconds.
    pub created_at_ms: u64,
    /// The key of its project.
    pub project: String,
    /// The task's number, or the `seq` that names the decision.
    pub number: u64,
}

/// A task whose vector is missing or of another model, with the text it
/// has now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pending {
    /// Where the task stands in the order.
    pub position: Position,
    /// The text the task has now.
    pub source: Source,
}

/// A live recorded decision whose vector is missing or of another model, with
/// its question, which is all of it that is embedded and never changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingDecision {
    /// Where the decision stands in the order.
    pub position: Position,
    /// The question it answers.
    pub question: String,
}
