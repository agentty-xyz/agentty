//! Task search: candidates for the work an agent is about to start, which
//! the agent then judges.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::model::TaskKind;

use crate::domain::refusal::Refusal;
use crate::domain::task::{Task, TaskStatus};
use crate::domain::{guard, text};

/// Most characters of a search query.
pub const QUERY_MAX_CHARS: usize = 200;

/// Matches answered when the caller names no limit.
pub const DEFAULT_LIMIT: usize = 10;

/// Most matches one search answers.
pub const MAX_LIMIT: usize = 50;

/// The most tasks the semantic list holds.
pub const SEMANTIC_LIMIT: usize = 50;

/// How the word-match list and the semantic list fuse into one ranking:
/// reciprocal rank fusion, in which a task scores, for each list that holds
/// it, that list's weight over `k` plus its position in the list counted
/// from 1, and a word-match score is also scaled by how much of the query
/// the task matches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fusion {
    /// The constant `k` added to a position: the larger, the flatter.
    pub rank_constant: f64,
    /// The least cosine similarity of a task to the query that puts it in
    /// the semantic list.
    pub floor: f64,
    /// What a position in the word-match list is worth.
    pub lexical: f64,
    /// What a position in the semantic list is worth.
    pub semantic: f64,
    /// The power of the share of the query's words that a task matches, by
    /// which its word-match score is multiplied: a task that matches few of
    /// them, which is what a reworded query finds by chance, weighs little,
    /// and one that matches all of them weighs fully.
    pub coverage: f64,
}

impl Fusion {
    /// The values the evaluation set chose.
    pub const CHOSEN: Self = Self {
        rank_constant: 45.0,
        floor: 0.2,
        lexical: 1.0,
        semantic: 1.0,
        coverage: 2.0,
    };
}

/// The query as a vector of the model that made it.
#[derive(Clone, Debug, PartialEq)]
pub struct Semantic {
    /// The model's stable identifier; only vectors of this model compare.
    pub model: String,
    /// The vector of the query.
    pub vector: Vec<f32>,
}

/// Which tasks a search looks at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Open tasks only.
    Open,
    /// Done and canceled tasks only.
    Closed,
    /// Every task.
    All,
}

impl Scope {
    /// Returns whether a task stored as `status` is in scope.
    pub fn admits(self, status: TaskStatus) -> bool {
        match self {
            Self::Open => status == TaskStatus::Open,
            Self::Closed => status != TaskStatus::Open,
            Self::All => true,
        }
    }
}

/// A validated search.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchQuery {
    /// The kind of task it looks at, or every kind.
    pub kind: Option<TaskKind>,
    /// The most matches to return.
    pub limit: usize,
    /// The query's letters and digits, lowercased and joined by single
    /// spaces: a task whose title reads the same ranks first.
    pub phrase: String,
    /// The repository whose tasks it looks at, or every task, named or not.
    pub repository: Option<String>,
    /// Which tasks to search.
    pub scope: Scope,
    /// The query's vector, when a model embedded it: tasks that have a
    /// vector of that model then rank by meaning too.
    pub semantic: Option<Semantic>,
    /// The query's words, by the duplicate guard's word rules.
    pub words: Vec<String>,
}

impl SearchQuery {
    /// Returns the search for `query` in `scope`, answering at most `limit`
    /// tasks, or [`DEFAULT_LIMIT`].
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `query` when it is too long or
    /// has no word of at least three letters or digits, and naming `limit`
    /// when it is outside 1 to [`MAX_LIMIT`].
    pub fn new(query: &str, scope: Scope, limit: Option<u64>) -> Result<Self, Refusal> {
        let query = text::line("query", query, QUERY_MAX_CHARS)?;
        let words = guard::words(&query);
        if words.is_empty() {
            return Err(Refusal::invalid(
                "query must hold a word of at least three letters or digits that is not a stop \
                 word",
            ));
        }

        Ok(Self {
            kind: None,
            limit: bounded_limit("limit", limit, DEFAULT_LIMIT, MAX_LIMIT)?,
            phrase: phrase(&query),
            repository: None,
            scope,
            semantic: None,
            words,
        })
    }

    /// Returns at most `limit` of `tasks` in scope, best first, as
    /// [`Self::rank_with`] ranks them with [`Fusion::CHOSEN`]. Every store
    /// ranks with it, so they answer alike.
    pub fn rank<'text>(&self, tasks: impl IntoIterator<Item = Searchable<'text>>) -> Ranking {
        self.rank_with(&Fusion::CHOSEN, tasks)
    }

    /// Returns at most `limit` of `tasks` in scope, best first, fusing two
    /// lists as `fusion` says.
    ///
    /// The word-match list holds the tasks that match at least one of the
    /// query's words in their title, brief, or summary, in the order of more
    /// of the words matched, then more of those matched in the title, then
    /// newer. The words the project's open titles share, as the duplicate
    /// guard counts them, do not count: they are the topic of the whole
    /// project, not of the work. They are removed from the query and from
    /// the words of each task, so a form of one, such as `plans` for `plan`,
    /// does not match it by prefix. A query of such words only keeps all of
    /// them, and nothing is removed from the tasks.
    ///
    /// The semantic list exists when the query has a vector. It holds the
    /// tasks in scope whose vector is as long as the query's and whose
    /// cosine similarity to it is at least the floor, most similar first,
    /// then newer, at most [`SEMANTIC_LIMIT`]. Callers pass only vectors of
    /// the query's model.
    ///
    /// A task whose title is the query, as [`SearchQuery::phrase`] reads
    /// both, ranks before every other task, however a brief quotes it.
    ///
    /// A task scores the sum of its weighted positions in the lists that
    /// hold it, the word-match one scaled by [`Fusion::coverage`], and ranks
    /// by that, then by its place in the word-match list, then newer.
    /// Without a semantic list that is the word-match order, with a task
    /// whose title is the query first.
    pub fn rank_with<'text>(
        &self,
        fusion: &Fusion,
        tasks: impl IntoIterator<Item = Searchable<'text>>,
    ) -> Ranking {
        let tasks: Vec<Searchable<'text>> = tasks.into_iter().collect();
        let common = guard::common_words(
            tasks
                .iter()
                .filter(|task| task.status == TaskStatus::Open)
                .map(|task| task.title),
        );
        let distinct = guard::without(&self.words, &common);
        let (words, common) = if distinct.is_empty() {
            (self.words.clone(), BTreeSet::new())
        } else {
            (distinct, common)
        };
        let admitted: Vec<&Searchable<'text>> = tasks
            .iter()
            .filter(|task| {
                self.scope.admits(task.status)
                    && self.kind.is_none_or(|kind| kind == task.kind)
                    && self.repository.as_deref().is_none_or(|wanted| {
                        task.repository
                            .is_some_and(|named| ag_sync_types::repository::same(named, wanted))
                    })
            })
            .collect();
        let mut matches: Vec<Match> = admitted
            .iter()
            .map(|task| Match::of(&words, &common, task))
            .filter(|found| found.matched > 0)
            .collect();
        matches.sort_by_key(|found| Reverse((found.matched, found.in_title, found.number)));

        let exact: BTreeSet<u64> = admitted
            .iter()
            .filter(|task| phrase(task.title) == self.phrase)
            .map(|task| task.number)
            .collect();
        let mut candidates: BTreeMap<u64, Candidate> = BTreeMap::new();
        let asked = f64::from(u32::try_from(words.len()).unwrap_or(u32::MAX));
        for (index, found) in matches.into_iter().enumerate() {
            let covered = (f64::from(u32::try_from(found.matched).unwrap_or(u32::MAX)) / asked)
                .powf(fusion.coverage);
            candidates.insert(
                found.number,
                Candidate {
                    exact: exact.contains(&found.number),
                    found,
                    lexical: Some(index),
                    score: fusion.lexical * covered / (fusion.rank_constant + position(index)),
                },
            );
        }
        for (index, number) in self.close(fusion, &admitted).into_iter().enumerate() {
            let weighted = fusion.semantic / (fusion.rank_constant + position(index));
            candidates
                .entry(number)
                .and_modify(|candidate| {
                    candidate.found.close = true;
                    candidate.score += weighted;
                })
                .or_insert(Candidate {
                    exact: false,
                    found: Match {
                        close: true,
                        in_title: 0,
                        matched: 0,
                        number,
                    },
                    lexical: None,
                    score: weighted,
                });
        }
        let mut ranked: Vec<Candidate> = candidates.into_values().collect();
        ranked.sort_by(|left, right| {
            right
                .exact
                .cmp(&left.exact)
                .then(right.score.total_cmp(&left.score))
                .then(
                    left.lexical
                        .unwrap_or(usize::MAX)
                        .cmp(&right.lexical.unwrap_or(usize::MAX)),
                )
                .then(right.found.number.cmp(&left.found.number))
        });
        ranked.truncate(self.limit);

        Ranking {
            matches: ranked
                .into_iter()
                .map(|candidate| candidate.found)
                .collect(),
            words: words.len(),
        }
    }

    /// Returns the numbers of the semantic list, best first.
    fn close(&self, fusion: &Fusion, admitted: &[&Searchable<'_>]) -> Vec<u64> {
        let Some(semantic) = &self.semantic else {
            return Vec::new();
        };
        let mut close: Vec<(u64, f64)> = admitted
            .iter()
            .filter_map(|task| {
                let similarity = cosine(&semantic.vector, task.vector?)?;
                (similarity >= fusion.floor).then_some((task.number, similarity))
            })
            .collect();
        close.sort_by(|left, right| right.1.total_cmp(&left.1).then(right.0.cmp(&left.0)));
        close.truncate(SEMANTIC_LIMIT);

        close.into_iter().map(|(number, _)| number).collect()
    }
}

/// Returns the position counted from 1 of the item at `index`.
fn position(index: usize) -> f64 {
    f64::from(u32::try_from(index + 1).unwrap_or(u32::MAX))
}

/// Returns the cosine similarity of two vectors, or `None` when they differ
/// in length, are empty, or either has no length.
pub fn cosine(left: &[f32], right: &[f32]) -> Option<f64> {
    if left.len() != right.len() || left.is_empty() {
        return None;
    }
    let (mut dot, mut left_square, mut right_square) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (left, right) in left.iter().zip(right) {
        let (left, right) = (f64::from(*left), f64::from(*right));
        dot += left * right;
        left_square += left * left;
        right_square += right * right;
    }
    let lengths = (left_square * right_square).sqrt();

    (lengths > 0.0).then_some(dot / lengths)
}

/// Returns the letters and digits of `text`, lowercased and joined by single
/// spaces.
fn phrase(text: &str) -> String {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A task on its way through the fusion.
struct Candidate {
    /// Whether its title is the query.
    exact: bool,
    found: Match,
    /// Its place in the word-match list counted from 0, when it is in it.
    lexical: Option<usize>,
    score: f64,
}

/// A task a search answers and why it ranks where it does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Match {
    /// Whether it is in the semantic list: its meaning is close to the
    /// query's.
    pub close: bool,
    /// How many of the query's words match words of its title, brief, or
    /// summary; none when only its meaning is close.
    pub matched: usize,
    /// How many of those match words of its title.
    pub in_title: usize,
    /// The matching task's number.
    pub number: u64,
}

impl Match {
    /// Returns how `task` matches `words`, ignoring the `common` words of
    /// the task.
    fn of(words: &[String], common: &BTreeSet<String>, task: &Searchable<'_>) -> Self {
        let title = guard::without(&guard::words(task.title), common);
        let text = format!(
            "{} {} {}",
            task.title,
            task.brief,
            task.summary.unwrap_or_default()
        );

        Self {
            close: false,
            matched: guard::matching(words, &guard::without(&guard::words(&text), common)),
            in_title: guard::matching(words, &title),
            number: task.number,
        }
    }
}

/// The answer of a ranking: the matches, best first, and how many words
/// of the query counted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ranking {
    /// The matches, best first.
    pub matches: Vec<Match>,
    /// The query's words that counted: those the project's titles do not
    /// share, or all of them when every one is shared.
    pub words: usize,
}

/// What a search reads of a task, so a store can rank tasks without
/// loading them whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Searchable<'text> {
    /// The task's brief.
    pub brief: &'text str,
    /// The task's kind.
    pub kind: TaskKind,
    /// The task's number.
    pub number: u64,
    /// The repository it names, if any.
    pub repository: Option<&'text str>,
    /// The task's status.
    pub status: TaskStatus,
    /// The task's summary, once it has one.
    pub summary: Option<&'text str>,
    /// The task's title.
    pub title: &'text str,
    /// Its vector of the query's model, when it has one.
    pub vector: Option<&'text [f32]>,
}

impl<'text> Searchable<'text> {
    /// Returns what a search reads of `task`.
    pub fn of(task: &'text Task) -> Self {
        Self {
            brief: &task.brief,
            kind: task.kind,
            number: task.number,
            repository: task.repository.as_deref(),
            status: task.status,
            summary: task.summary.as_deref(),
            title: &task.title,
            vector: None,
        }
    }

    /// Returns what a search reads of the task with `vector`.
    #[must_use]
    pub fn with_vector(self, vector: Option<&'text [f32]>) -> Self {
        Self { vector, ..self }
    }
}

/// Returns `limit` of the field `field`, which must be 1 to `max`, or
/// `default` when the caller names none.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `field` when `limit` is outside 1 to
/// `max`.
pub fn bounded_limit(
    field: &str,
    limit: Option<u64>,
    default: usize,
    max: usize,
) -> Result<usize, Refusal> {
    let Some(limit) = limit else {
        return Ok(default);
    };
    match usize::try_from(limit) {
        Ok(limit) if (1..=max).contains(&limit) => Ok(limit),
        _ => Err(Refusal::invalid(format!("{field} must be 1 to {max}"))),
    }
}

#[cfg(test)]
#[path = "search_test.rs"]
mod tests;
