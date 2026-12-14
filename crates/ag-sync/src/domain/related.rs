//! The open tasks whose idea may conflict with a new task's: the rule behind
//! "Possibly related" in the answer of a creation, which lists them and
//! never refuses on them.
//!
//! A candidate is a parallel neighbor of the new task: an open task that no
//! dependency orders with it in either direction, since a task ordered with
//! it lands before or after it and builds on it. Among those, a task is
//! possibly related when its meaning is close to the new task's, or when
//! their titles share uncommon words.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::checkpoint::OpenGraph;

use crate::domain::guard::{self, words_match};
use crate::domain::search::cosine;

/// The most tasks a created task lists as possibly related.
pub const LIMIT: usize = 3;

/// The least cosine similarity of an open task's vector to the new task's
/// that makes it possibly related.
pub const FLOOR: f64 = 0.65;

/// The fewest uncommon title words a task must share with the new task to
/// be possibly related by its title.
pub const SHARED_WORDS: usize = 2;

/// An open task with a vector of the model that embedded the new task.
#[derive(Clone, Debug, PartialEq)]
pub struct Embedded {
    /// The task's number.
    pub number: u64,
    /// The task's title.
    pub title: String,
    /// The task's vector.
    pub vector: Vec<f32>,
}

/// An open task a new task is compared with.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    /// The task's number.
    pub number: u64,
    /// The task's title.
    pub title: String,
    /// The task's vector of the model that embedded the new task, if it has
    /// one.
    pub vector: Option<Vec<f32>>,
}

/// The new task a list is made for.
#[derive(Clone, Copy, Debug)]
pub struct Subject<'text> {
    /// Its title.
    pub title: &'text str,
    /// Its vector, or `None` when no model embedded it.
    pub vector: Option<&'text [f32]>,
}

/// Why an open task is listed as possibly related.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reason {
    /// Its vector is at least [`FLOOR`] similar to the new task's.
    CloseInMeaning,
    /// It is not close in meaning, or its meaning could not be compared,
    /// and its title shares these uncommon words of the new task's title, at
    /// least [`SHARED_WORDS`].
    SharesWords(Vec<String>),
}

/// An open task listed as possibly related to a new one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Related {
    /// The task's number.
    pub number: u64,
    /// Why it is listed.
    pub reason: Reason,
    /// The task's title.
    pub title: String,
}

/// The open tasks listed for a new task, and how many candidates were
/// compared by title alone.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Listing {
    /// The tasks listed, at most [`LIMIT`].
    pub related: Vec<Related>,
    /// How many candidates' meaning could not be compared with the new
    /// task's, because one of the two has no vector, so that only their
    /// titles were.
    pub unchecked: usize,
}

/// How strongly a candidate matched, for ordering: meaning first, by
/// similarity, then shared words, by how many.
#[derive(Clone, Copy, Debug)]
enum Strength {
    Meaning(f64),
    Words(usize),
}

impl Strength {
    /// Orders the stronger first.
    fn stronger_first(self, other: Self) -> Ordering {
        match (self, other) {
            (Self::Meaning(left), Self::Meaning(right)) => right.total_cmp(&left),
            (Self::Words(left), Self::Words(right)) => right.cmp(&left),
            (Self::Meaning(_), Self::Words(_)) => Ordering::Less,
            (Self::Words(_), Self::Meaning(_)) => Ordering::Greater,
        }
    }
}

/// Returns at most [`LIMIT`] of `open` that may conflict with `subject`,
/// leaving out the tasks `excluded` names: the new task itself, those
/// ordered with it, and those the duplicate guard named or the request
/// already links, and counts the candidates compared by title alone.
///
/// A candidate is listed when its cosine similarity to the new task is at
/// least [`FLOOR`]; a vector of another length is never close. Otherwise it
/// is listed when its title shares at least [`SHARED_WORDS`] words of the
/// new title, each word of its title matching at most one, matched as the
/// duplicate guard matches them, leaving out `common`, the project's
/// [`guard::common_words`]. Tasks close in meaning come first, the most
/// similar first, then those sharing the most words; the newer first among
/// equals.
pub fn possibly_related(
    subject: Subject<'_>,
    open: &[Open],
    excluded: &BTreeSet<u64>,
    common: &BTreeSet<String>,
) -> Listing {
    let new_words = guard::without(&guard::words(subject.title), common);
    let mut unchecked = 0;
    let mut listed: Vec<(&Open, Strength, Reason)> = open
        .iter()
        .filter(|task| !excluded.contains(&task.number))
        .filter_map(|task| {
            let similarity = match (subject.vector, task.vector.as_deref()) {
                (Some(vector), Some(other)) => cosine(vector, other),
                _ => None,
            };
            if similarity.is_none() {
                unchecked += 1;
            }
            let (strength, reason) = similarity
                .filter(|similarity| *similarity >= FLOOR)
                .map(|similarity| (Strength::Meaning(similarity), Reason::CloseInMeaning))
                .or_else(|| shares_words(&new_words, &task.title, common))?;

            Some((task, strength, reason))
        })
        .collect();
    listed.sort_by(|left, right| {
        left.1
            .stronger_first(right.1)
            .then(right.0.number.cmp(&left.0.number))
    });
    listed.truncate(LIMIT);

    Listing {
        related: listed
            .into_iter()
            .map(|(task, _, reason)| Related {
                number: task.number,
                reason,
                title: task.title.clone(),
            })
            .collect(),
        unchecked,
    }
}

/// Returns the words of `new_words` that match a word of `title` outside
/// `common`, when there are at least [`SHARED_WORDS`] of them. Each word of
/// `title` matches at most one word of `new_words`, so that one word never
/// counts twice.
fn shares_words(
    new_words: &[String],
    title: &str,
    common: &BTreeSet<String>,
) -> Option<(Strength, Reason)> {
    let mut theirs = guard::without(&guard::words(title), common);
    let mut shared: Vec<String> = Vec::new();
    for word in new_words {
        if let Some(position) = theirs.iter().position(|other| words_match(word, other)) {
            theirs.swap_remove(position);
            shared.push(word.clone());
        }
    }
    if shared.len() < SHARED_WORDS {
        return None;
    }

    Some((Strength::Words(shared.len()), Reason::SharesWords(shared)))
}

/// Returns the open tasks of `graph` that a dependency path orders with
/// task `number`, in either direction: those it waits on, directly or
/// through others, and those that wait on it. The path runs only through
/// open tasks, and `number` itself is not among them.
pub fn ordered_with(graph: &OpenGraph, number: u64) -> BTreeSet<u64> {
    let mut waits_on: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut waited_by: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for edge in &graph.edges {
        if graph.tasks.contains(&edge.task) && graph.tasks.contains(&edge.depends_on) {
            waits_on.entry(edge.task).or_default().push(edge.depends_on);
            waited_by
                .entry(edge.depends_on)
                .or_default()
                .push(edge.task);
        }
    }
    let mut ordered = reach(&waits_on, number);
    ordered.extend(reach(&waited_by, number));
    ordered.remove(&number);

    ordered
}

/// Returns every task `next` leads to from `start`.
fn reach(next: &BTreeMap<u64, Vec<u64>>, start: u64) -> BTreeSet<u64> {
    let mut reached = BTreeSet::new();
    let mut pending = vec![start];
    while let Some(task) = pending.pop() {
        for following in next.get(&task).into_iter().flatten() {
            if reached.insert(*following) {
                pending.push(*following);
            }
        }
    }

    reached
}

#[cfg(test)]
#[path = "related_test.rs"]
mod tests;
