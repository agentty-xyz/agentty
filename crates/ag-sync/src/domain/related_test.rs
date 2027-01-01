//! Which open tasks a new task lists as possibly related, and which pairs of
//! a milestone's open tasks may conflict.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::dependency::Edge;
use ag_sync_types::model::ResearchOutcome;
use ag_sync_types::review::{Lens, Severity};

use super::{
    Basis, FLOOR, Filed, Finished, LIMIT, Listing, Open, PAIRS, PRIOR_LIMIT, Pair, Pairs, Prior,
    Reason, Related, SHARED_WORDS, Strength, Subject, conflicting_pairs, ordered_with,
    possibly_related, prior_findings,
};
use crate::domain::task::TaskStatus;

/// An open task whose vector points at `angle` radians in a plane.
fn at(number: u64, angle: f32) -> Open {
    Open {
        number,
        title: format!("Task {number}"),
        vector: Some(vec![angle.cos(), angle.sin()]),
    }
}

/// An open task whose cosine similarity to [`NEW`] is `cosine`.
fn with_cosine(number: u64, cosine: f32) -> Open {
    Open {
        number,
        title: format!("Task {number}"),
        vector: Some(vec![cosine, (1.0 - cosine * cosine).sqrt()]),
    }
}

/// An open task titled `title` without a vector.
fn titled(number: u64, title: &str) -> Open {
    Open {
        number,
        title: title.to_owned(),
        vector: None,
    }
}

/// The numbers of `related`.
fn numbers(related: &[Related]) -> Vec<u64> {
    related.iter().map(|task| task.number).collect()
}

/// The vector the tests compare with.
const NEW: [f32; 2] = [1.0, 0.0];

/// A new task titled `title` with the vector [`NEW`].
fn embedded(title: &str) -> Subject<'_> {
    Subject {
        title,
        vector: Some(&NEW),
    }
}

/// A new task titled `title` that no model embedded.
fn unembedded(title: &str) -> Subject<'_> {
    Subject {
        title,
        vector: None,
    }
}

/// Lists `open` for `subject` with nothing excluded and no common word.
fn listing(subject: Subject<'_>, open: &[Open]) -> Listing {
    possibly_related(subject, open, &BTreeSet::new(), &BTreeSet::new())
}

/// The tasks [`listing`] lists.
fn listed(subject: Subject<'_>, open: &[Open]) -> Vec<Related> {
    listing(subject, open).related
}

/// The words of `words`, owned.
fn owned(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

/// A graph of the open tasks `tasks` with each pair of `edges`, a task and
/// what it depends on.
fn graph(tasks: &[u64], edges: &[(u64, u64)]) -> OpenGraph {
    OpenGraph {
        edges: edges
            .iter()
            .map(|(task, depends_on)| Edge {
                depends_on: *depends_on,
                task: *task,
            })
            .collect(),
        tasks: tasks.iter().copied().collect(),
    }
}

#[test]
fn the_floor_the_cut_and_the_shared_words_are_the_values_the_evaluation_set_chose() {
    // Arrange
    let floor = FLOOR;

    // Act
    let cut = LIMIT;

    // Assert
    assert!((floor - 0.65).abs() < f64::EPSILON);
    assert_eq!(cut, 3);
    assert_eq!(SHARED_WORDS, 2);
}

#[test]
fn only_tasks_at_or_above_the_floor_are_close() {
    // Arrange
    let open = [with_cosine(1, 0.66), with_cosine(2, 0.64), at(3, 1.5)];

    // Act
    let related = listed(embedded("Task 9"), &open);

    // Assert
    assert_eq!(numbers(&related), [1]);
    assert_eq!(related[0].reason, Reason::CloseInMeaning);
}

#[test]
fn the_most_similar_come_first_then_the_newer_and_at_most_three_are_kept() {
    // Arrange
    let open = [at(1, 0.3), at(2, 0.1), at(3, 0.1), at(4, 0.2), at(5, 0.0)];

    // Act
    let related = listed(embedded("New"), &open);

    // Assert
    assert_eq!(numbers(&related), [5, 3, 2]);
    assert_eq!(related[0].title, "Task 5");
}

#[test]
fn excluded_tasks_are_never_listed_and_the_next_close_one_takes_their_place() {
    // Arrange
    let open = [at(1, 0.0), at(2, 0.1), at(3, 0.2), at(4, 0.3)];
    let excluded: BTreeSet<u64> = [1, 3].into_iter().collect();

    // Act
    let listing = possibly_related(embedded("New"), &open, &excluded, &BTreeSet::new());

    // Assert
    assert_eq!(numbers(&listing.related), [2, 4]);
    assert_eq!(listing.unchecked, 0);
}

#[test]
fn a_vector_of_another_length_or_without_length_is_never_close_and_counts_as_unchecked() {
    // Arrange
    let vector = |number, title: &str, vector: Vec<f32>| Open {
        number,
        title: title.to_owned(),
        vector: Some(vector),
    };
    let open = [
        vector(1, "Login rate limit", vec![1.0, 0.0, 0.0]),
        vector(2, "Relay reconnect backoff", Vec::new()),
        vector(3, "Release notes", vec![0.0, 0.0]),
    ];

    // Act
    let listing = listing(embedded("Relay reconnect jitter"), &open);
    let none = listed(embedded("Relay reconnect backoff"), &[]);

    // Assert
    assert_eq!(numbers(&listing.related), [2], "only by its title words");
    assert_eq!(listing.unchecked, 3);
    assert_eq!(none, Vec::new());
}

#[test]
fn a_task_below_the_floor_is_still_listed_for_the_title_words_it_shares() {
    // Arrange
    let open = [
        Open {
            title: "Relay reconnect backoff".to_owned(),
            ..with_cosine(1, 0.2)
        },
        Open {
            title: "Login rate limit".to_owned(),
            ..with_cosine(2, 0.2)
        },
    ];

    // Act
    let listing = listing(embedded("Relay reconnect jitter"), &open);

    // Assert
    assert_eq!(
        listing.related,
        [Related {
            number: 1,
            reason: Reason::SharesWords(owned(&["relay", "reconnect"])),
            title: "Relay reconnect backoff".to_owned(),
        }]
    );
    assert_eq!(listing.unchecked, 0, "its meaning was compared");
}

#[test]
fn one_word_of_an_open_title_counts_once_toward_the_shared_words() {
    // Arrange
    let open = [titled(1, "Count the tasks")];

    // Act
    let related = listed(unembedded("Show task counts in tasks"), &open);

    // Assert
    assert_eq!(
        related,
        [Related {
            number: 1,
            reason: Reason::SharesWords(owned(&["task", "counts"])),
            title: "Count the tasks".to_owned(),
        }],
        "`tasks` matches `task` alone, and `count` matches `counts`"
    );
    assert_eq!(listed(unembedded("Task tasks"), &open), Vec::new());
}

#[test]
fn without_a_vector_a_task_sharing_two_uncommon_title_words_is_listed_with_them() {
    // Arrange
    let open = [
        titled(1, "Reconnect the relay at once"),
        titled(2, "Relay login command"),
        titled(3, "Release notes"),
    ];
    let common: BTreeSet<String> = ["relay".to_owned()].into_iter().collect();

    // Act
    let related = listed(unembedded("Back off relay reconnects"), &open);
    let without_common = possibly_related(
        unembedded("Back off relay reconnects"),
        &open,
        &BTreeSet::new(),
        &common,
    );

    // Assert
    assert_eq!(
        related,
        [Related {
            number: 1,
            reason: Reason::SharesWords(owned(&["relay", "reconnects"])),
            title: "Reconnect the relay at once".to_owned(),
        }]
    );
    assert_eq!(
        without_common.related,
        Vec::new(),
        "a common word is never shared"
    );
}

#[test]
fn a_task_without_a_vector_is_compared_by_title_even_when_the_new_task_has_one() {
    // Arrange
    let open = [
        titled(1, "Relay reconnect backoff"),
        with_cosine(2, 0.9),
        with_cosine(3, 0.1),
    ];

    // Act
    let listing = listing(embedded("Relay reconnect jitter"), &open);
    let related = listing.related;

    // Assert
    assert_eq!(numbers(&related), [2, 1], "meaning comes before words");
    assert_eq!(listing.unchecked, 1);
    assert_eq!(related[0].reason, Reason::CloseInMeaning);
    assert_eq!(
        related[1].reason,
        Reason::SharesWords(owned(&["relay", "reconnect"]))
    );
}

#[test]
fn tasks_sharing_more_words_come_first_then_the_newer() {
    // Arrange
    let open = [
        titled(1, "Relay reconnect"),
        titled(2, "Relay reconnect backoff"),
        titled(3, "Relay reconnect"),
    ];

    // Act
    let related = listed(unembedded("Relay reconnect backoff jitter"), &open);

    // Assert
    assert_eq!(numbers(&related), [2, 3, 1]);
}

#[test]
fn meaning_is_stronger_than_words_whichever_comes_first() {
    // Arrange
    let meaning = Strength::Meaning(0.7);

    // Act
    let words = Strength::Words(5);

    // Assert
    assert_eq!(meaning.stronger_first(words), Ordering::Less);
    assert_eq!(words.stronger_first(meaning), Ordering::Greater);
}

#[test]
fn the_tasks_ordered_with_a_task_are_those_it_waits_on_and_those_waiting_on_it() {
    // Arrange
    let graph = graph(
        &[1, 2, 3, 4, 5, 6, 7],
        &[(2, 1), (3, 2), (4, 3), (5, 1), (6, 9), (7, 3)],
    );

    // Act
    let ordered = ordered_with(&graph, 3);
    let root = ordered_with(&graph, 1);
    let alone = ordered_with(&graph, 6);

    // Assert
    assert_eq!(ordered, BTreeSet::from([1, 2, 4, 7]));
    assert_eq!(root, BTreeSet::from([2, 3, 4, 5, 7]));
    assert_eq!(
        alone,
        BTreeSet::new(),
        "an edge to a closed task counts for nothing"
    );
}

#[test]
fn a_cycle_never_orders_a_task_with_itself() {
    // Arrange
    let graph = graph(&[1, 2], &[(1, 2), (2, 1)]);

    // Act
    let ordered = ordered_with(&graph, 1);

    // Assert
    assert_eq!(ordered, BTreeSet::from([2]));
}

/// The pairs of `pairs` as their numbers, the older first.
fn pair_numbers(pairs: &Pairs) -> Vec<(u64, u64)> {
    pairs
        .pairs
        .iter()
        .map(|pair| (pair.older, pair.newer))
        .collect()
}

/// The pairs of `tasks` over `graph`, with no task following up another.
fn pairs_of(tasks: &[Open], graph: &OpenGraph, common: &BTreeSet<String>) -> Pairs {
    conflicting_pairs(tasks, &BTreeMap::new(), graph, common)
}

/// An open task titled `title` with the vector [`NEW`].
fn titled_at_new(number: u64, title: &str) -> Open {
    Open {
        vector: Some(NEW.to_vec()),
        ..titled(number, title)
    }
}

#[test]
fn a_pair_ordered_by_a_path_in_either_direction_is_never_listed_and_the_newer_come_first() {
    // Arrange
    let tasks: Vec<Open> = (1..=5).map(|number| at(number, 0.0)).collect();
    let graph = graph(&[1, 2, 3, 4, 5, 9], &[(2, 1), (3, 2), (5, 9), (9, 4)]);

    // Act
    let pairs = pairs_of(&tasks, &graph, &BTreeSet::new());

    // Assert
    assert_eq!(PAIRS, 5);
    assert_eq!(
        pair_numbers(&pairs),
        [(3, 5), (2, 5), (1, 5), (3, 4), (2, 4)],
        "#1, #2 and #3 are a chain, #5 waits on #4 through #9, and (1, 4) is cut"
    );
    assert!(
        pairs
            .pairs
            .iter()
            .all(|pair| pair.reason == Reason::CloseInMeaning)
    );
    assert_eq!(pairs.unchecked, 0);
}

#[test]
fn a_task_and_the_task_it_follows_up_are_never_a_pair() {
    // Arrange
    let tasks: Vec<Open> = [4, 1, 2, 3]
        .into_iter()
        .map(|number| at(number, 0.0))
        .collect();
    let graph = graph(&[1, 2, 3, 4], &[]);
    let follows_up = BTreeMap::from([(2, 1), (3, 4)]);

    // Act
    let pairs = conflicting_pairs(&tasks, &follows_up, &graph, &BTreeSet::new());

    // Assert
    assert_eq!(
        pair_numbers(&pairs),
        [(2, 4), (1, 4), (2, 3), (1, 3)],
        "#2 follows up the older #1, and #3 the newer #4"
    );
    assert_eq!(pairs.unchecked, 0);
}

#[test]
fn without_vectors_pairs_sharing_uncommon_title_words_are_listed_and_counted_unchecked() {
    // Arrange
    let tasks = [
        titled(1, "Relay token keychain"),
        titled(2, "Relay token file"),
        titled(3, "Health route"),
    ];
    let graph = graph(&[1, 2, 3], &[]);

    // Act
    let pairs = pairs_of(&tasks, &graph, &BTreeSet::new());
    let without_common = pairs_of(&tasks, &graph, &BTreeSet::from(["relay".to_owned()]));

    // Assert
    assert_eq!(
        pairs.pairs,
        [Pair {
            older: 1,
            newer: 2,
            reason: Reason::SharesWords(owned(&["relay", "token"])),
        }]
    );
    assert_eq!(pairs.unchecked, 3);
    assert_eq!(without_common.pairs, Vec::new(), "only `token` is uncommon");
    assert_eq!(without_common.unchecked, 3);
}

#[test]
fn a_pair_close_in_meaning_comes_before_one_sharing_words_below_the_floor() {
    // Arrange
    let tasks = [
        titled_at_new(1, "Relay token keychain"),
        Open {
            vector: Some(vec![1.5_f32.cos(), 1.5_f32.sin()]),
            ..titled(2, "Relay token file")
        },
        titled_at_new(3, "Health route"),
        titled(4, "Version route"),
    ];
    let graph = graph(&[1, 2, 3, 4], &[]);

    // Act
    let pairs = pairs_of(&tasks, &graph, &BTreeSet::new());

    // Assert
    assert_eq!(pair_numbers(&pairs), [(1, 3), (1, 2)]);
    assert_eq!(
        pairs.pairs[1].reason,
        Reason::SharesWords(owned(&["relay", "token"]))
    );
    assert_eq!(pairs.unchecked, 3, "#4 has no vector");
}

/// A refuted research task titled `title` whose vector has cosine similarity
/// `cosine` to [`NEW`], and whose findings are `findings`.
fn research(number: u64, title: &str, cosine: Option<f32>, findings: &str) -> Finished {
    Finished {
        basis: Basis::Research {
            findings: findings.to_owned(),
            outcome: ResearchOutcome::Refuted,
        },
        number,
        title: title.to_owned(),
        vector: cosine.map(|cosine| vec![cosine, (1.0 - cosine * cosine).sqrt()]),
    }
}

/// The research tasks [`prior_findings`] lists for `subject`, with nothing
/// excluded and no common word.
fn prior(subject: Subject<'_>, finished: &[Finished]) -> Vec<Prior> {
    prior_findings(subject, finished, &BTreeSet::new(), &BTreeSet::new())
}

/// The numbers of `prior`.
fn prior_numbers(prior: &[Prior]) -> Vec<u64> {
    prior.iter().map(|research| research.number).collect()
}

#[test]
fn a_finished_research_task_close_in_meaning_is_listed_with_its_outcome_and_first_findings_line() {
    // Arrange
    let finished = [research(
        4,
        "Pool the connections",
        Some(0.9),
        "A pool of 8 doubled the latency.\nThe second line is left out.",
    )];

    // Act
    let listed = prior(embedded("Share connections between sessions"), &finished);

    // Assert
    assert_eq!(
        listed,
        [Prior {
            basis: Basis::Research {
                findings: "A pool of 8 doubled the latency.".to_owned(),
                outcome: ResearchOutcome::Refuted,
            },
            number: 4,
            reason: Reason::CloseInMeaning,
            title: "Pool the connections".to_owned(),
        }]
    );
}

#[test]
fn a_finished_research_task_below_the_floor_or_without_shared_words_is_not_listed() {
    // Arrange
    let finished = [
        research(1, "Pool the connections", Some(0.64), ""),
        research(2, "Cache the answers", None, ""),
    ];

    // Act
    let listed = prior(embedded("Share sessions"), &finished);

    // Assert
    assert_eq!(listed, []);
}

#[test]
fn a_finished_research_task_without_a_vector_is_listed_for_the_title_words_it_shares() {
    // Arrange
    let finished = [research(3, "Pool the relay connections", None, "No gain.")];

    // Act
    let listed = prior(unembedded("Reuse relay connections"), &finished);

    // Assert
    assert_eq!(prior_numbers(&listed), [3]);
    assert_eq!(
        listed[0].reason,
        Reason::SharesWords(owned(&["relay", "connections"]))
    );
}

#[test]
fn prior_findings_come_closest_first_then_newer_and_at_most_three_are_kept() {
    // Arrange
    let finished = [
        research(1, "Research task 1", Some(0.7), ""),
        research(2, "Research task 2", Some(0.95), ""),
        research(3, "Research task 3", Some(0.7), ""),
        research(4, "Research task 4", Some(0.8), ""),
    ];

    // Act
    let listed = prior(embedded("Anything"), &finished);

    // Assert
    assert_eq!(PRIOR_LIMIT, 3);
    assert_eq!(prior_numbers(&listed), [2, 4, 3]);
}

#[test]
fn prior_findings_leave_out_the_excluded_and_rank_meaning_before_words() {
    // Arrange
    let finished = [
        research(1, "Pool the relay connections", None, ""),
        research(2, "Unrelated research task title", Some(0.9), ""),
        research(3, "Excluded research task", Some(0.99), ""),
    ];
    let excluded = BTreeSet::from([3]);

    // Act
    let listed = prior_findings(
        embedded("Reuse relay connections"),
        &finished,
        &excluded,
        &BTreeSet::new(),
    );

    // Assert
    assert_eq!(prior_numbers(&listed), [2, 1]);
}

#[test]
fn the_words_common_to_the_project_never_make_a_finished_research_task_a_prior_finding() {
    // Arrange
    let finished = [research(1, "Relay connections research task", None, "")];
    let common = BTreeSet::from(["relay".to_owned()]);

    // Act
    let listed = prior_findings(
        unembedded("Relay connections pool"),
        &finished,
        &BTreeSet::new(),
        &common,
    );

    // Assert
    assert_eq!(listed, []);
}

/// A task a security review filed, canceled for `reason`, whose vector has
/// cosine similarity `cosine` to [`NEW`].
fn filed(
    number: u64,
    title: &str,
    cosine: Option<f32>,
    status: TaskStatus,
    reason: &str,
) -> Finished {
    Filed {
        lens: Lens::Security,
        number,
        severity: Some(Severity::High),
        status,
        summary: reason.to_owned(),
        title: title.to_owned(),
        vector: cosine.map(|cosine| vec![cosine, (1.0 - cosine * cosine).sqrt()]),
    }
    .finished()
}

#[test]
fn a_task_an_earlier_review_filed_is_listed_by_the_rule_of_finished_research_with_its_lens_and_state()
 {
    // Arrange
    let finished = [
        research(1, "Pool the relay connections", None, "No gain."),
        filed(
            2,
            "Patch the relay parser",
            Some(0.9),
            TaskStatus::Canceled,
            "Superseded by a rewrite.\nThe second line is left out.",
        ),
        filed(3, "Rotate the keys", Some(0.3), TaskStatus::Open, ""),
    ];

    // Act
    let listed = prior(embedded("Parse relay frames safely"), &finished);

    // Assert
    assert_eq!(
        listed,
        [Prior {
            basis: Basis::Review {
                lens: Lens::Security,
                severity: Some(Severity::High),
                status: TaskStatus::Canceled,
                summary: "Superseded by a rewrite.".to_owned(),
            },
            number: 2,
            reason: Reason::CloseInMeaning,
            title: "Patch the relay parser".to_owned(),
        }]
    );
}
