//! The duplicate guard: the comparison that finds open tasks whose titles
//! say the same thing as a new one, and open bugs that report the same
//! failure of finished work. It is a pure function of the titles, milestones,
//! kinds and follow-ups, so every store gives the same answer.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::limit::NOT_DUPLICATES_MAX;
use ag_sync_types::model::{TaskKind, TaskSummary};

use crate::domain::refusal::{CallDuplicates, Refusal};

/// Most similar tasks the guard answers.
pub const MAX_SIMILAR: usize = 5;

/// Shortest word, in characters, that the comparison keeps.
const MIN_WORD_CHARS: usize = 3;

/// Shortest words, in characters, that may match by prefix.
const MIN_PREFIX_CHARS: usize = 4;

/// Fewest open titles from which a word can be common to a project.
const COMMON_MIN_TITLES: usize = 10;

/// A word is common to a project when it is a word of more than one in
/// this many of its open titles.
const COMMON_SHARE: usize = 5;

/// Words too common to tell two titles apart. Words shorter than
/// [`MIN_WORD_CHARS`] are dropped anyway.
const STOP_WORDS: [&str; 32] = [
    "about", "after", "all", "and", "any", "are", "but", "can", "for", "from", "has", "have",
    "into", "its", "new", "not", "now", "our", "out", "should", "than", "that", "the", "then",
    "this", "too", "use", "was", "when", "will", "with", "you",
];

/// Returns the distinct words of `text` the comparison uses, in order of
/// first appearance: lowercased, split on everything that is not a letter
/// or a digit, without words shorter than three characters and without
/// stop words.
pub fn words(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for word in text
        .split(|character: char| !character.is_alphanumeric())
        .map(str::to_lowercase)
    {
        let kept = word.chars().count() >= MIN_WORD_CHARS
            && !STOP_WORDS.contains(&word.as_str())
            && !words.contains(&word);
        if kept {
            words.push(word);
        }
    }

    words
}

/// Returns whether two words match: they are equal, or both have at least
/// four characters and one starts with the other.
pub fn words_match(left: &str, right: &str) -> bool {
    let long_enough = |word: &str| word.chars().count() >= MIN_PREFIX_CHARS;

    left == right
        || (long_enough(left)
            && long_enough(right)
            && (left.starts_with(right) || right.starts_with(left)))
}

/// Returns how many of `words` match some word of `other`.
pub fn matching(words: &[String], other: &[String]) -> usize {
    words
        .iter()
        .filter(|word| other.iter().any(|candidate| words_match(word, candidate)))
        .count()
}

/// Returns the words common to a project whose open tasks have `titles`:
/// once there are at least ten titles, each word that is, by equality, a
/// word of more than a fifth of them. Fewer titles have no common word.
pub fn common_words<'title>(titles: impl IntoIterator<Item = &'title str>) -> BTreeSet<String> {
    let mut titles_with: BTreeMap<String, usize> = BTreeMap::new();
    let mut count = 0;
    for title in titles {
        count += 1;
        for word in words(title) {
            *titles_with.entry(word).or_default() += 1;
        }
    }
    if count < COMMON_MIN_TITLES {
        return BTreeSet::new();
    }

    titles_with
        .into_iter()
        .filter(|(_, with)| COMMON_SHARE * with > count)
        .map(|(word, _)| word)
        .collect()
}

/// Returns the numbers of the open tasks among `candidates`, pairs of a
/// number and a title, whose titles are similar to `title`: at least half of
/// the new title's words match words of theirs, and at least two do, or one
/// when the new title has a single word. Words in `common`, the project's
/// [`common_words`], are removed from both titles first, unless every word
/// of the new title is common, when nothing is removed. At most
/// [`MAX_SIMILAR`] are answered, best first: more of the new words matched,
/// then fewer words of their own, then newer.
pub fn similar<'title>(
    title: &str,
    candidates: impl IntoIterator<Item = (u64, &'title str)>,
    common: &BTreeSet<String>,
) -> Vec<u64> {
    let none = BTreeSet::new();
    let all_words = words(title);
    let distinct = without(&all_words, common);
    let (new_words, common) = if distinct.is_empty() {
        (all_words, &none)
    } else {
        (distinct, common)
    };
    let needed = if new_words.len() == 1 { 1 } else { 2 };
    let mut similar: Vec<(usize, usize, u64)> = candidates
        .into_iter()
        .filter_map(|(number, candidate)| {
            let candidate_words = without(&words(candidate), common);
            let matched = matching(&new_words, &candidate_words);

            (matched >= needed && 2 * matched >= new_words.len()).then_some((
                matched,
                candidate_words.len(),
                number,
            ))
        })
        .collect();
    similar.sort_by(|left, right| rank(*left, *right));

    similar
        .into_iter()
        .take(MAX_SIMILAR)
        .map(|(_, _, number)| number)
        .collect()
}

/// Checks a creation's `not_duplicates` in a project whose next task
/// number is `next_number`: at most [`NOT_DUPLICATES_MAX`] numbers, each
/// of a task of the project, open or closed, so a task that closed after a
/// refusal named it still passes.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `not_duplicates` for too many
/// numbers, or for the first that is no task of the project.
pub fn check_named(not_duplicates: &[u64], next_number: u64) -> Result<(), Refusal> {
    if not_duplicates.len() > NOT_DUPLICATES_MAX {
        return Err(Refusal::invalid(format!(
            "not_duplicates must name at most {NOT_DUPLICATES_MAX} tasks"
        )));
    }
    match not_duplicates
        .iter()
        .find(|number| **number == 0 || **number >= next_number)
    {
        Some(number) => Err(Refusal::invalid(format!(
            "not_duplicates must name tasks of this project; there is no #{number}"
        ))),
        None => Ok(()),
    }
}

/// Decides a guarded creation from `similar`, the most similar open tasks
/// best first: `None` when `not_duplicates` names every one of them, and
/// otherwise the ones it does not name and the ones it names, each best
/// first.
pub fn blocking(similar: Vec<u64>, not_duplicates: &[u64]) -> Option<Blocked> {
    let (named, blocking): (Vec<u64>, Vec<u64>) = similar
        .into_iter()
        .partition(|number| not_duplicates.contains(number));

    (!blocking.is_empty()).then_some(Blocked { blocking, named })
}

/// Decides a guarded creation of one task, `new`, against `open`, the
/// project's open tasks: `None` when its `not_duplicates` names every open
/// task that may be the same work, and otherwise the ones it does not name
/// and the ones it names. The open bugs that report the same failure as it
/// come first, by [`same_failure`], then the similar tasks, best first, of
/// which [`exempt`] and [`compared`] leave some out.
pub fn single(new: &Guarded<'_>, open: &[OpenTask<'_>]) -> Option<Blocked> {
    let common = common_words(open.iter().map(|task| task.title));

    blocking(may_repeat(new, open, &common), new.not_duplicates)
}

/// Returns the numbers of the open bugs among `open` that report the failure
/// `new` reports: those that follow up the same finished task, the oldest
/// first, whatever their titles say. One failure is one repair, so only
/// `not_duplicates` lets a second one pass, not a dependency on the first.
fn same_failure(new: &Guarded<'_>, open: &[OpenTask<'_>]) -> Vec<u64> {
    let Some(reports) = new.reports else {
        return Vec::new();
    };
    let mut same: Vec<u64> = open
        .iter()
        .filter(|open| open.kind == TaskKind::Bug && open.follows_up == Some(reports))
        .map(|open| open.number)
        .collect();
    same.sort_unstable();

    same
}

/// Returns the numbers of the open tasks among `open` that `new` may repeat:
/// those of [`same_failure`], then the similar ones that are not among them.
fn may_repeat(new: &Guarded<'_>, open: &[OpenTask<'_>], common: &BTreeSet<String>) -> Vec<u64> {
    let mut numbers = same_failure(new, open);
    let candidates = open
        .iter()
        .filter(|open| {
            compared(new.kind, new.milestone, open.milestone)
                && !exempt(open.number, new.follows_up, new.depends_on)
        })
        .map(|open| (open.number, open.title));
    for number in similar(new.title, candidates, common) {
        if !numbers.contains(&number) {
            numbers.push(number);
        }
    }

    numbers
}

/// Returns whether the open task `number` is left out of the similar tasks
/// of a new task that follows up `follows_up` and depends on the tasks
/// `depends_on`: a new task is never a duplicate of the task it follows up
/// or of a task it waits on, since the dependency already says they are
/// different steps.
pub fn exempt(number: u64, follows_up: Option<u64>, depends_on: &[u64]) -> bool {
    Some(number) == follows_up || depends_on.contains(&number)
}

/// Returns whether a new task of `kind` filed under milestone `milestone`
/// is compared with an open task of milestone `open_milestone`. A
/// checkpoint stands for its milestone's unplanned work, so a new
/// checkpoint is compared only with the open tasks of its own milestone;
/// any other new task is compared with every open task, checkpoints of
/// other milestones included, since it may be work one of them holds.
pub fn compared(kind: TaskKind, milestone: u64, open_milestone: u64) -> bool {
    kind != TaskKind::Checkpoint || milestone == open_milestone
}

/// A new task as the duplicate guard reads it.
#[derive(Clone, Copy, Debug)]
pub struct Guarded<'call> {
    /// Its cleaned title.
    pub title: &'call str,
    /// The numbers it names as not duplicates.
    pub not_duplicates: &'call [u64],
    /// The number of the task it follows up, if any.
    pub follows_up: Option<u64>,
    /// The numbers of the existing tasks it depends on.
    pub depends_on: &'call [u64],
    /// Its kind.
    pub kind: TaskKind,
    /// The number of the milestone it is filed under.
    pub milestone: u64,
    /// The number of the finished task whose failure it reports, by
    /// [`crate::domain::repair::reported`]; none for any other new task.
    pub reports: Option<u64>,
}

/// An open task of the project as the duplicate guard reads it.
#[derive(Clone, Copy, Debug)]
pub struct OpenTask<'open> {
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: &'open str,
    /// The number of its milestone.
    pub milestone: u64,
    /// The number of the task it follows up, if any.
    pub follows_up: Option<u64>,
    /// Its kind.
    pub kind: TaskKind,
}

/// Applies the duplicate guard to the tasks of one `create_tasks` call,
/// `new`, each a title, its own `not_duplicates`, the task it follows up,
/// the existing tasks it depends on, its kind and its milestone, against
/// `open`, the project's open tasks read once before the call: each task is
/// compared with those alone, never with another task of the call, and its
/// `not_duplicates` exempt nothing for another. The task it follows up
/// never counts as its duplicate, and the tasks it depends on never count
/// as its similar tasks, by [`exempt`]. A new checkpoint's similar tasks
/// are only those of its own milestone, by [`compared`], while the common
/// words are those of every open title. An open task whose title equals a
/// new one's without regard to case, one it depends on or of another
/// milestone included, is answered apart in [`CallBlocked::equal`] unless
/// the task names it or follows it up. The open bugs that report the same
/// failure as a task of the call come first among its similar tasks, by
/// [`same_failure`].
///
/// # Errors
///
/// Returns every blocked task of the call, by position.
pub fn bulk(new: &[Guarded<'_>], open: &[OpenTask<'_>]) -> Result<(), Vec<CallBlocked>> {
    let common = common_words(open.iter().map(|task| task.title));
    let blocked: Vec<CallBlocked> = new
        .iter()
        .enumerate()
        .filter_map(|(index, task)| {
            let Guarded {
                title,
                not_duplicates,
                follows_up,
                ..
            } = *task;
            let folded = title.to_lowercase();
            let mut equal: Vec<u64> = open
                .iter()
                .filter(|open| {
                    Some(open.number) != follows_up
                        && open.title.to_lowercase() == folded
                        && !not_duplicates.contains(&open.number)
                })
                .map(|open| open.number)
                .collect();
            equal.sort_unstable_by(|left, right| right.cmp(left));
            let (named, blocking): (Vec<u64>, Vec<u64>) = may_repeat(task, open, &common)
                .into_iter()
                .filter(|number| !equal.contains(number))
                .partition(|number| not_duplicates.contains(number));

            (!blocking.is_empty() || !equal.is_empty()).then_some(CallBlocked {
                blocking,
                equal,
                named,
                position: index + 1,
            })
        })
        .collect();

    if blocked.is_empty() {
        Ok(())
    } else {
        Err(blocked)
    }
}

/// Refuses two tasks of one call whose `titles`, already cleaned, are
/// equal without regard to case.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the first two positions that share a
/// title.
pub fn check_siblings(titles: &[&str]) -> Result<(), Refusal> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for (index, title) in titles.iter().enumerate() {
        if let Some(first) = seen.insert(title.to_lowercase(), index + 1) {
            return Err(Refusal::invalid(format!(
                "tasks @{first} and @{} have the same title; give each task of a call its own \
                 title",
                index + 1
            )));
        }
    }

    Ok(())
}

/// Refuses two tasks of one `create_tasks` call that report one failure:
/// `reports` holds, for each task of the call in order, the finished task
/// whose failure it reports, by [`crate::domain::repair::reported`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the first two positions that report
/// the failure of one finished task, and how to file a separate defect.
pub fn check_reported(reports: &[Option<u64>]) -> Result<(), Refusal> {
    let mut seen: BTreeMap<u64, usize> = BTreeMap::new();
    for (index, reported) in reports.iter().enumerate() {
        let Some(number) = reported else {
            continue;
        };
        if let Some(first) = seen.insert(*number, index + 1) {
            return Err(Refusal::invalid(format!(
                "tasks @{first} and @{} are bugs that both follow up #{number}: file one bug for \
                 one failure; when the second is a separate defect, file it in a later call with \
                 the number of the first in not_duplicates",
                index + 1
            )));
        }
    }

    Ok(())
}

/// Returns the refusal of a `create_tasks` call whose tasks, titled
/// `titles` in order, the guard held as `blocked`, with each named task as
/// `summary` answers it; a task it cannot answer is left out.
pub fn call_refusal(
    blocked: Vec<CallBlocked>,
    titles: &[&str],
    summary: impl Fn(u64) -> Option<TaskSummary>,
) -> Refusal {
    let summaries = |numbers: Vec<u64>| -> Vec<TaskSummary> {
        numbers.into_iter().filter_map(&summary).collect()
    };

    Refusal::PossibleDuplicatesInCall(
        blocked
            .into_iter()
            .map(|blocked| CallDuplicates {
                blocking: summaries(blocked.blocking),
                equal: summaries(blocked.equal),
                named: summaries(blocked.named),
                position: blocked.position,
                title: titles
                    .get(blocked.position - 1)
                    .copied()
                    .unwrap_or_default()
                    .to_owned(),
            })
            .collect(),
    )
}

/// A task of a `create_tasks` call that the duplicate guard refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallBlocked {
    /// The similar open tasks its `not_duplicates` did not name, best
    /// first, without those of `equal`.
    pub blocking: Vec<u64>,
    /// The open tasks whose title equals its own, newest first, that its
    /// `not_duplicates` did not name.
    pub equal: Vec<u64>,
    /// The similar open tasks its `not_duplicates` named, best first.
    pub named: Vec<u64>,
    /// Its position in the call, counted from 1.
    pub position: usize,
}

/// The similar tasks that refuse a guarded creation, each list best first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Blocked {
    /// Those the request did not name as not duplicates.
    pub blocking: Vec<u64>,
    /// Those the request named.
    pub named: Vec<u64>,
}

/// Returns `words` without those in `common`.
pub fn without(words: &[String], common: &BTreeSet<String>) -> Vec<String> {
    words
        .iter()
        .filter(|word| !common.contains(*word))
        .cloned()
        .collect()
}

/// Orders similar tasks best first.
fn rank(left: (usize, usize, u64), right: (usize, usize, u64)) -> Ordering {
    let (left_matched, left_words, left_number) = left;
    let (right_matched, right_words, right_number) = right;

    right_matched
        .cmp(&left_matched)
        .then(left_words.cmp(&right_words))
        .then(right_number.cmp(&left_number))
}

#[cfg(test)]
#[path = "guard_test.rs"]
mod tests;

#[cfg(test)]
#[path = "guard_repair_test.rs"]
mod repair_tests;
