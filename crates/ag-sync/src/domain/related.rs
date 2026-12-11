//! The open tasks whose meaning is close to a new task's: the rule behind
//! "Possibly related" in the answer of a creation, which lists them and
//! never refuses on them.

use std::collections::BTreeSet;

use crate::domain::search::cosine;

/// The most tasks a created task lists as possibly related.
pub const LIMIT: usize = 3;

/// The least cosine similarity of an open task's vector to the new task's
/// that makes it possibly related.
pub const FLOOR: f64 = 0.65;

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

/// An open task listed as possibly related to a new one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Related {
    /// The task's number.
    pub number: u64,
    /// The task's title.
    pub title: String,
}

/// Returns at most [`LIMIT`] of `open` whose vector is at least [`FLOOR`]
/// similar to `vector`, the most similar first, then the newer, leaving out
/// the tasks `excluded` names: the new task itself, those the duplicate
/// guard named or the request answered, and those it already links. A
/// vector of another length than `vector` is never close.
pub fn closest(vector: &[f32], open: &[Embedded], excluded: &BTreeSet<u64>) -> Vec<Related> {
    let mut close: Vec<(&Embedded, f64)> = open
        .iter()
        .filter(|task| !excluded.contains(&task.number))
        .filter_map(|task| {
            let similarity = cosine(vector, &task.vector)?;
            (similarity >= FLOOR).then_some((task, similarity))
        })
        .collect();
    close.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then(right.0.number.cmp(&left.0.number))
    });
    close.truncate(LIMIT);

    close
        .into_iter()
        .map(|(task, _)| Related {
            number: task.number,
            title: task.title.clone(),
        })
        .collect()
}

#[cfg(test)]
#[path = "related_test.rs"]
mod tests;
