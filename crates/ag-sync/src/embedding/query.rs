//! The embedding of a search's query, on the request: through the engine's
//! one permit, within a time limit, and never a reason to refuse a search.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::time::Instant;

use crate::domain::search::Semantic;
use crate::embedding::engine::{Engine, Missed};

/// How long a search waits for its query's vector, the permit included.
pub const TIME_LIMIT: Duration = Duration::from_secs(2);

/// Why a search got no vector of its query, so it ranks by word match alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// No model is configured, or the configured one did not load.
    Off,
    /// The model is still loading.
    Loading,
    /// The model did not answer in time: it was busy or slow.
    TimedOut,
    /// The model failed on the query.
    Failed,
}

impl Unavailable {
    /// Returns what is the matter, in words that complete "the embedding
    /// model".
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Off => "is off",
            Self::Loading => "is still loading",
            Self::TimedOut => "did not answer in time",
            Self::Failed => "failed on the query",
        }
    }
}

/// Where a search gets the vector of its query: the engine, once the model
/// has loaded.
pub struct Queries {
    /// Unset while the model loads, `None` when there is none to wait for.
    engine: OnceLock<Option<Arc<Engine>>>,
    time_limit: Duration,
}

impl Queries {
    /// Returns a source that waits for a model to load, and gives each query
    /// `time_limit` once it has.
    pub fn loading(time_limit: Duration) -> Self {
        Self {
            engine: OnceLock::new(),
            time_limit,
        }
    }

    /// Returns a source with no model.
    pub fn off(time_limit: Duration) -> Self {
        let queries = Self::loading(time_limit);
        queries.give_up();

        queries
    }

    /// Starts embedding queries with `engine`.
    pub fn ready(&self, engine: Arc<Engine>) {
        let _ = self.engine.set(Some(engine));
    }

    /// Stops waiting for a model that did not load.
    pub fn give_up(&self) {
        let _ = self.engine.set(None);
    }

    /// Returns the identifier of the model that embeds, which the stored
    /// vectors it compares with were made by, without embedding anything.
    ///
    /// # Errors
    ///
    /// Returns [`Unavailable::Loading`] while the model loads, and
    /// [`Unavailable::Off`] when there is none.
    pub fn model(&self) -> Result<String, Unavailable> {
        match self.engine.get() {
            None => Err(Unavailable::Loading),
            Some(None) => Err(Unavailable::Off),
            Some(Some(engine)) => Ok(engine.model().to_owned()),
        }
    }

    /// Returns the vector of `query`, with the model that made it.
    ///
    /// # Errors
    ///
    /// Returns why there is none.
    pub async fn embed(&self, query: &str) -> Result<Semantic, Unavailable> {
        self.embed_within(query, self.time_limit).await
    }

    /// Returns the vector of each of `texts`, in order, with the model that
    /// made it, all within one time limit: a text that the limit ends before
    /// the model reaches it is [`Unavailable::TimedOut`], as is one it ends
    /// during.
    pub async fn embed_all(&self, texts: &[String]) -> Vec<Result<Semantic, Unavailable>> {
        let deadline = Instant::now() + self.time_limit;
        let mut vectors = Vec::with_capacity(texts.len());
        for text in texts {
            let left = deadline.saturating_duration_since(Instant::now());
            vectors.push(if left.is_zero() {
                Err(Unavailable::TimedOut)
            } else {
                self.embed_within(text, left).await
            });
        }

        vectors
    }

    /// Returns the vector of `text`, waiting at most `limit` for it.
    async fn embed_within(&self, text: &str, limit: Duration) -> Result<Semantic, Unavailable> {
        let engine = match self.engine.get() {
            None => return Err(Unavailable::Loading),
            Some(None) => return Err(Unavailable::Off),
            Some(Some(engine)) => engine,
        };
        let vector = engine
            .embed(text.to_owned(), limit)
            .await
            .map_err(|missed| match missed {
                Missed::Failed => Unavailable::Failed,
                Missed::TimedOut => Unavailable::TimedOut,
            })?;

        Ok(Semantic {
            model: engine.model().to_owned(),
            vector,
        })
    }
}

#[cfg(test)]
#[path = "query_test.rs"]
mod tests;
