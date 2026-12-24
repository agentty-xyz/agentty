//! The decisions of a project whose question is similar to a new one: the
//! rule behind "Earlier decisions" in the answers of a claim and of a recorded
//! decision, which shows them as information and never refuses on them.
//!
//! A question is one short line, so it has a floor of its own, lower than the
//! one that compares whole tasks. `question_pairs.tsv` holds the pairs the
//! floor was chosen on, with the similarity the local model gives each.

use std::collections::BTreeSet;

use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord};

use crate::domain::guard;
use crate::domain::related::{Strength, shares_words, uncommon_words};
use crate::domain::search::cosine;

/// The most earlier decisions an answer lists.
pub const EARLIER_DECISIONS: usize = 3;

/// The most characters the list of earlier decisions takes in an answer, its
/// introduction included.
pub const EARLIER_CHARS: usize = 1_400;

/// The most characters of an earlier decision's question an answer shows; a
/// rule's is shown whole.
pub const EARLIER_QUESTION_CHARS: usize = 120;

/// The most characters of the first line of an earlier decision's choice an
/// answer shows; a rule's text is shown whole.
pub const EARLIER_CHOICE_CHARS: usize = 160;

/// The most live decisions a question is compared with, the newest, besides
/// every live rule.
pub const COMPARED_DECISIONS: usize = 500;

/// How many days an agent's decision is listed for; a rule and a person's
/// decision are listed whatever their age.
pub const AGENT_DECISION_DAYS: u64 = 90;

/// The least cosine similarity of two questions' vectors that makes them
/// similar.
pub const QUESTION_FLOOR: f64 = 0.60;

/// Words that most questions share whatever they are about, besides those a
/// title comparison leaves out.
const QUESTION_WORDS: [&str; 16] = [
    "could", "did", "does", "how", "may", "might", "must", "need", "shall", "what", "where",
    "which", "who", "whose", "why", "would",
];

/// Which decisions of a project a question is compared with, as a store reads
/// them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EarlierQuery<'model> {
    /// The oldest an agent's decision may be, in Unix epoch milliseconds.
    pub agents_since_ms: u64,
    /// The most decisions it answers besides the rules.
    pub limit: usize,
    /// The model whose vectors it answers, or none to answer no vector.
    pub model: Option<&'model str>,
    /// The task whose own decisions it leaves out.
    pub task: u64,
}

impl<'model> EarlierQuery<'model> {
    /// Returns the query for a question of task `task` asked at `now_ms`, with
    /// the vectors `model` made.
    pub fn new(task: u64, model: Option<&'model str>, now_ms: u64) -> Self {
        Self {
            agents_since_ms: now_ms.saturating_sub(AGENT_DECISION_DAYS * 24 * 60 * 60 * 1_000),
            limit: COMPARED_DECISIONS,
            model,
            task,
        }
    }

    /// Returns whether the query answers `record`, its limit aside.
    pub fn matches(&self, record: &DecisionRecord) -> bool {
        record.ended_seq.is_none()
            && record.task != Some(self.task)
            && (record.basis != DecisionBasis::Agent || record.at_ms >= self.agents_since_ms)
    }
}

/// A live decision a question is compared with.
#[derive(Clone, Debug, PartialEq)]
pub struct Compared {
    /// The decision.
    pub decision: DecisionRecord,
    /// The vector of its question, if the asked model made one.
    pub vector: Option<Vec<f32>>,
}

/// Returns those of `compared` whose question is similar to `question`, whose
/// vector is `vector` if a model embedded it: rules first, then a person's
/// decisions, then an agent's, in each group the closest first and the newer
/// first among equals. An answer lists the first [`EARLIER_DECISIONS`] that fit
/// in it.
///
/// Two questions are similar when the cosine similarity of their vectors is at
/// least [`QUESTION_FLOOR`]. When the two cannot be compared, because one has
/// no vector, they are similar when they share at least
/// [`SHARED_WORDS`](crate::domain::related::SHARED_WORDS) words, leaving out
/// question words and the [`guard::common_words`] of the compared questions, a
/// question that several decisions answer counted once. When nothing else is
/// left of `question`, because it is often asked in other words, its common
/// words count.
pub fn similar(
    question: &str,
    vector: Option<&[f32]>,
    compared: Vec<Compared>,
) -> Vec<DecisionRecord> {
    let question_words = BTreeSet::from(QUESTION_WORDS.map(str::to_owned));
    let asked: BTreeSet<&str> = compared
        .iter()
        .map(|earlier| earlier.decision.question.as_str())
        .collect();
    let mut left_out = guard::common_words(asked);
    left_out.extend(question_words.iter().cloned());
    let mut words = uncommon_words(question, &left_out);
    if words.is_empty() {
        left_out = question_words;
        words = uncommon_words(question, &left_out);
    }
    let mut listed: Vec<(Strength, DecisionRecord)> = compared
        .into_iter()
        .filter_map(|earlier| {
            let similarity = vector
                .zip(earlier.vector.as_deref())
                .and_then(|(vector, other)| cosine(vector, other));
            let strength = match similarity {
                Some(similarity) => {
                    (similarity >= QUESTION_FLOOR).then_some(Strength::Meaning(similarity))
                }
                None => shares_words(
                    &words,
                    uncommon_words(&earlier.decision.question, &left_out),
                )
                .map(|(strength, _)| strength),
            }?;

            Some((strength, earlier.decision))
        })
        .collect();
    listed.sort_by(|(left_strength, left), (right_strength, right)| {
        group(left.basis)
            .cmp(&group(right.basis))
            .then(left_strength.stronger_first(*right_strength))
            .then(right.seq.cmp(&left.seq))
    });

    listed.into_iter().map(|(_, decision)| decision).collect()
}

/// Returns where a decision on `basis` stands in the list: what the owner
/// approved, then what a person answered, then what an agent chose.
fn group(basis: DecisionBasis) -> u8 {
    match basis {
        DecisionBasis::Rule => 0,
        DecisionBasis::Person => 1,
        DecisionBasis::Agent => 2,
    }
}

#[cfg(test)]
#[path = "earlier_decision_test.rs"]
mod tests;
