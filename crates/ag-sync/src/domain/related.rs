//! The open tasks whose idea may conflict with a new task's: the rule behind
//! "Possibly related" in the answer of a creation, which lists them and
//! never refuses on them, and behind the pairs of a milestone's open tasks
//! that its read lists as possibly conflicting.
//!
//! The same rule lists the prior findings of a new task: the finished research
//! tasks of the project, of any milestone, and, for a task that follows up a
//! review, the tasks earlier reviews filed, open or closed, whose meaning is
//! close to the new task's or whose titles share uncommon words with it. A
//! finished research task or an earlier finding is never a parallel neighbor
//! and no dependency orders it, so only what the request settled is left out.
//!
//! A candidate is a parallel neighbor of the new task: an open task that no
//! dependency orders with it in either direction, since a task ordered with
//! it lands before or after it and builds on it. Among those, a task is
//! possibly related when its meaning is close to the new task's, or when
//! their titles share uncommon words. Two open tasks of a milestone are a
//! possibly conflicting pair by the same rule.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::dependency::Edge;
use ag_sync_types::model::ResearchOutcome;
use ag_sync_types::review::{Lens, Severity};

use crate::domain::guard::{self, words_match};
use crate::domain::search::cosine;
use crate::domain::task::TaskStatus;
use crate::domain::text::first_line;

/// The most tasks a created task lists as possibly related.
pub const LIMIT: usize = 3;

/// The least cosine similarity of an open task's vector to the new task's
/// that makes it possibly related.
pub const FLOOR: f64 = 0.65;

/// The fewest uncommon title words a task must share with the new task to
/// be possibly related by its title.
pub const SHARED_WORDS: usize = 2;

/// The most earlier findings a created task lists as prior findings.
pub const PRIOR_LIMIT: usize = 3;

/// The most pairs of a milestone's open tasks that its read lists as
/// possibly conflicting.
pub const PAIRS: usize = 5;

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

/// What an earlier finding is, which decides what a list says of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Basis {
    /// A finished research task.
    Research {
        /// The research task's findings: the summary it finished with.
        findings: String,
        /// What the research task found out about its hypothesis.
        outcome: ResearchOutcome,
    },
    /// A task that follows up a review: an earlier finding of a lens.
    Review {
        /// The lens the review looked through.
        lens: Lens,
        /// How serious the review recorded the finding; none until the
        /// review finished, since its record holds the severities.
        severity: Option<Severity>,
        /// Where the task stands: open, done, or canceled.
        status: TaskStatus,
        /// What the task did, or why it was canceled, once it is closed.
        summary: String,
    },
}

/// A task that follows up a review, as a store reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Filed {
    /// The lens the review looked through.
    pub lens: Lens,
    /// The task's number.
    pub number: u64,
    /// How serious the review recorded the finding; none until the review
    /// finished, since its record holds the severities.
    pub severity: Option<Severity>,
    /// Where the task stands: open, done, or canceled.
    pub status: TaskStatus,
    /// What the task did, or why it was canceled, once it is closed.
    pub summary: String,
    /// The task's title.
    pub title: String,
    /// The task's vector of the model that embedded the new task, if it has
    /// one.
    pub vector: Option<Vec<f32>>,
}

impl Filed {
    /// Returns the task as an earlier finding a new task is compared with.
    pub fn finished(self) -> Finished {
        Finished {
            basis: Basis::Review {
                lens: self.lens,
                severity: self.severity,
                status: self.status,
                summary: self.summary,
            },
            number: self.number,
            title: self.title,
            vector: self.vector,
        }
    }
}

/// An earlier finding a new task is compared with: a finished research task, or
/// a task an earlier review filed.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    /// The finding's number.
    pub number: u64,
    /// What the finding is.
    pub basis: Basis,
    /// The finding's title.
    pub title: String,
    /// The finding's vector of the model that embedded the new task, if it
    /// has one.
    pub vector: Option<Vec<f32>>,
}

impl Basis {
    /// Returns the basis with only the first line of its findings or
    /// summary, as a list shows it.
    fn first_line(&self) -> Self {
        match self {
            Self::Research { findings, outcome } => Self::Research {
                findings: first_line(findings).to_owned(),
                outcome: *outcome,
            },
            Self::Review {
                lens,
                severity,
                status,
                summary,
            } => Self::Review {
                lens: *lens,
                severity: *severity,
                status: *status,
                summary: first_line(summary).to_owned(),
            },
        }
    }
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
    /// and its title shares these uncommon words of the other task's title,
    /// the new task's or the older task's of a pair, at least
    /// [`SHARED_WORDS`].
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

/// An earlier finding listed as a prior finding of a new task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Prior {
    /// The finding's number.
    pub number: u64,
    /// Why it is listed.
    pub reason: Reason,
    /// What the finding is, with the first line of its findings or summary.
    pub basis: Basis,
    /// The finding's title.
    pub title: String,
}

/// The open tasks listed for a new task, how many candidates were compared
/// by title alone, and the earlier findings listed as its prior findings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Listing {
    /// The earlier findings listed by [`prior_findings`], at most
    /// [`PRIOR_LIMIT`]; [`possibly_related`] leaves them empty.
    pub prior: Vec<Prior>,
    /// The tasks listed, at most [`LIMIT`].
    pub related: Vec<Related>,
    /// How many candidates' meaning could not be compared with the new
    /// task's, because one of the two has no vector, so that only their
    /// titles were.
    pub unchecked: usize,
}

/// Two open tasks of a milestone that no dependency orders and whose ideas
/// may conflict.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pair {
    /// The number of the older task.
    pub older: u64,
    /// The number of the newer task.
    pub newer: u64,
    /// Why the two are listed.
    pub reason: Reason,
}

/// The pairs listed for a milestone, and how many pairs were compared by
/// title alone.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Pairs {
    /// The pairs listed, at most [`PAIRS`].
    pub pairs: Vec<Pair>,
    /// How many pairs that no dependency orders had their meaning left
    /// uncompared, because one of the two has no vector, so that only their
    /// titles were.
    pub unchecked: usize,
}

/// How strongly a candidate matched, for ordering: meaning first, by
/// similarity, then shared words, by how many.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Strength {
    /// The cosine similarity of the two vectors.
    Meaning(f64),
    /// How many words the two share.
    Words(usize),
}

impl Strength {
    /// Orders the stronger first.
    pub(crate) fn stronger_first(self, other: Self) -> Ordering {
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
    let new_words = uncommon_words(subject.title, common);
    let mut unchecked = 0;
    let mut listed: Vec<(&Open, Strength, Reason)> = open
        .iter()
        .filter(|task| !excluded.contains(&task.number))
        .filter_map(|task| {
            let (checked, matched) = compare(
                (subject.vector, &new_words),
                (task.vector.as_deref(), uncommon_words(&task.title, common)),
            );
            if !checked {
                unchecked += 1;
            }
            let (strength, reason) = matched?;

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
        prior: Vec::new(),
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

/// Returns at most [`PRIOR_LIMIT`] of the earlier findings `finished`, the
/// finished research tasks and, for a task that follows up a review, the tasks
/// earlier reviews filed, that bear on `subject`, leaving out the tasks
/// `excluded` names, which the request already links or settled.
///
/// A research task is listed by the rule of [`possibly_related`]: its cosine
/// similarity to the new task is at least [`FLOOR`], or its title shares at
/// least [`SHARED_WORDS`] uncommon words with the new title, leaving out
/// `common`. Research close in meaning comes first, the most similar first,
/// then those sharing the most words; the newer first among equals. Nothing
/// here refuses a task: a research task whose meaning cannot be compared is
/// judged by its title alone.
pub fn prior_findings(
    subject: Subject<'_>,
    finished: &[Finished],
    excluded: &BTreeSet<u64>,
    common: &BTreeSet<String>,
) -> Vec<Prior> {
    let new_words = uncommon_words(subject.title, common);
    let mut listed: Vec<(&Finished, Strength, Reason)> = finished
        .iter()
        .filter(|research| !excluded.contains(&research.number))
        .filter_map(|research| {
            let (_, matched) = compare(
                (subject.vector, &new_words),
                (
                    research.vector.as_deref(),
                    uncommon_words(&research.title, common),
                ),
            );
            let (strength, reason) = matched?;

            Some((research, strength, reason))
        })
        .collect();
    listed.sort_by(|left, right| {
        left.1
            .stronger_first(right.1)
            .then(right.0.number.cmp(&left.0.number))
    });
    listed.truncate(PRIOR_LIMIT);

    listed
        .into_iter()
        .map(|(research, _, reason)| Prior {
            number: research.number,
            reason,
            basis: research.basis.first_line(),
            title: research.title.clone(),
        })
        .collect()
}

/// Returns the pairs of `tasks`, open tasks of one milestone that a caller
/// bounds, that may conflict: at most [`PAIRS`] of them, and how many pairs
/// were compared by title alone.
///
/// A pair is two tasks that no dependency path of `graph` orders, in either
/// direction, and neither of which follows up the other by `follows_up`,
/// which maps a task to the task it follows up. The two are compared as
/// [`possibly_related`] compares a new task with an open one: close in
/// meaning, or sharing at least [`SHARED_WORDS`] uncommon title words,
/// leaving out `common`. Pairs close in meaning come first, the most
/// similar first, then those sharing the most words; the pair with the
/// newer task first among equals.
pub fn conflicting_pairs(
    tasks: &[Open],
    follows_up: &BTreeMap<u64, u64>,
    graph: &OpenGraph,
    common: &BTreeSet<String>,
) -> Pairs {
    let mut tasks: Vec<&Open> = tasks.iter().collect();
    tasks.sort_by_key(|task| task.number);
    let follows = |task: &Open, other: &Open| follows_up.get(&task.number) == Some(&other.number);
    let waits_on = following(graph, |edge| (edge.task, edge.depends_on));
    let reached: Vec<BTreeSet<u64>> = tasks
        .iter()
        .map(|task| reach(&waits_on, task.number))
        .collect();
    let words: Vec<Vec<String>> = tasks
        .iter()
        .map(|task| uncommon_words(&task.title, common))
        .collect();
    let mut unchecked = 0;
    let mut listed: Vec<(usize, usize, Strength, Reason)> = Vec::new();
    for (older, older_task) in tasks.iter().enumerate() {
        for (newer, newer_task) in tasks.iter().enumerate().skip(older + 1) {
            if reached[older].contains(&newer_task.number)
                || reached[newer].contains(&older_task.number)
                || follows(older_task, newer_task)
                || follows(newer_task, older_task)
            {
                continue;
            }
            let (checked, matched) = compare(
                (older_task.vector.as_deref(), &words[older]),
                (newer_task.vector.as_deref(), words[newer].clone()),
            );
            if !checked {
                unchecked += 1;
            }
            if let Some((strength, reason)) = matched {
                listed.push((older, newer, strength, reason));
            }
        }
    }
    listed.sort_by(|left, right| {
        left.2
            .stronger_first(right.2)
            .then(right.1.cmp(&left.1))
            .then(right.0.cmp(&left.0))
    });
    listed.truncate(PAIRS);

    Pairs {
        pairs: listed
            .into_iter()
            .map(|(older, newer, _, reason)| Pair {
                older: tasks[older].number,
                newer: tasks[newer].number,
                reason,
            })
            .collect(),
        unchecked,
    }
}

/// Returns the words of `title` outside `common`.
pub(crate) fn uncommon_words(title: &str, common: &BTreeSet<String>) -> Vec<String> {
    guard::without(&guard::words(title), common)
}

/// Compares a task of `vector` and uncommon title words `words` with
/// another of `other_vector` and `other_words`: whether their meaning was
/// compared, and how and why they match, if they do. They match when their
/// cosine similarity is at least [`FLOOR`], and otherwise when their titles
/// share at least [`SHARED_WORDS`] words.
fn compare(
    (vector, words): (Option<&[f32]>, &[String]),
    (other_vector, other_words): (Option<&[f32]>, Vec<String>),
) -> (bool, Option<(Strength, Reason)>) {
    let similarity = match (vector, other_vector) {
        (Some(vector), Some(other)) => cosine(vector, other),
        _ => None,
    };
    let matched = similarity
        .filter(|similarity| *similarity >= FLOOR)
        .map(|similarity| (Strength::Meaning(similarity), Reason::CloseInMeaning))
        .or_else(|| shares_words(words, other_words));

    (similarity.is_some(), matched)
}

/// Returns the words of `new_words` that match a word of `theirs`, when
/// there are at least [`SHARED_WORDS`] of them. Each word of `theirs`
/// matches at most one word of `new_words`, so that one word never counts
/// twice.
pub(crate) fn shares_words(
    new_words: &[String],
    mut theirs: Vec<String>,
) -> Option<(Strength, Reason)> {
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
    let waits_on = following(graph, |edge| (edge.task, edge.depends_on));
    let waited_by = following(graph, |edge| (edge.depends_on, edge.task));
    let mut ordered = reach(&waits_on, number);
    ordered.extend(reach(&waited_by, number));
    ordered.remove(&number);

    ordered
}

/// Returns, for each open task of `graph`, the open tasks an edge between
/// two open tasks leads it to, by `step`, which turns an edge into the task
/// it leads from and the task it leads to.
fn following(graph: &OpenGraph, step: impl Fn(&Edge) -> (u64, u64)) -> BTreeMap<u64, Vec<u64>> {
    let mut next: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for edge in &graph.edges {
        if graph.tasks.contains(&edge.task) && graph.tasks.contains(&edge.depends_on) {
            let (from, to) = step(edge);
            next.entry(from).or_default().push(to);
        }
    }

    next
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
