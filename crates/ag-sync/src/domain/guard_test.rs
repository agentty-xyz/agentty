use std::collections::BTreeSet;

use ag_sync_types::model::{TaskKind, TaskState, TaskSummary};

use crate::domain::guard::{
    Blocked, CallBlocked, Guarded, MAX_SIMILAR, OpenTask, blocking, bulk, call_refusal,
    check_named, check_siblings, common_words, compared, exempt, matching, similar, words,
    words_match,
};
use crate::domain::refusal::{CallDuplicates, Refusal};

/// The titles of tasks 2 to 50 of an invented shop project, in the order
/// they were filed: a list whose titles share "step", "order", and "report".
const PLAN_TITLES: [&str; 49] = [
    "Fix the nightly export that skips an order after a retry",
    "Step 6: decide and check order packing readiness",
    "Step 7: dispatch a settled order under its lease",
    "Step 7c: run the courier client with the shop's settings ignored",
    "Step 6d: ship orders under a label the owner consented to",
    "Step 7d: move the manual dispatch and the report fetch onto the isolated runner",
    "Step 31: let a shop switch its scheduler off and on",
    "Step 32: count a scheduler run as a reader of the stock sheet",
    "Step 33: run a scheduled shop's preview runs read-only on a shared lease",
    "Document the stock components in Scheduling and Durable Components",
    "Switch the stock API pages to tables generated from the code",
    "Step 5: check cleaned labels against the catalog before first use",
    "Step 8: open or adopt the draft report of a packed order",
    "Step 10: ask once per shop before shipping orders",
    "Step 12: tell the scheduler where each order's report stands",
    "Step 9: say that waiting reports stay when their order, crate, or shop goes",
    "Step 11: show each order's report in the dispatch view",
    "Step 13: link reports into a pallet through the catalog port",
    "Step 14: sort order reports into pallets from the dispatch's shape",
    "Step 15: link palleted order reports, falling back to hand-set depots",
    "Step 17: share the poll schedule between kinds of couriers",
    "Step 16: move the follow-up list into its own module",
    "Step 18: store what the courier last read and did about an order report",
    "Step 19: poll order reports for state, checks, and conflicts",
    "Step 19b: read a report's checks without its notes, for the newest version only",
    "Step 20: mark ready, change a depot, and report check facts through the catalog port",
    "Step 20b: mark ready, change a target crate, and report check facts at the depot",
    "Step 21: list the follow-up of an order report's checks",
    "Step 22: fix failing checks of an order report with repair runs",
    "Step 23: mark a green order report ready for review",
    "Step 24: free an order crate once its report closed",
    "Step 25: move a crate onto a new depot from a known old depot",
    "Step 27: record a shop crate's move so a crash cannot lose its depot",
    "Step 28: move an order crate whose depot changed",
    "Step 26: list the move of an order crate",
    "Step 29: move an order report to its new depot after the one below it closed",
    "Step 30: resolve a move conflict with a repair run",
    "Step 34: give scheduler writers their own crate by default",
    "Step 35: carry order reports, tiers, and supplies in the shop export service",
    "Step 36: show labels, tiers, regions, reports, and supplies to handheld devices",
    "Step 37: let handheld devices read the shop notes",
    "Step 38: offer the dispatch view's safe actions to handheld devices",
    "Step 1c: refuse courier versions that order calls were not checked against",
    "Step 2b: make cleaned text safe at the depot and keep it from skipping checks",
    "Step 5b: check cleaned labels against the depot before first use",
    "Step 6c: reword an order crate's own entries whose messages are no longer clean",
    "Step 40: keep an order's pick steps on the order, not in the shop chat",
    "Step 41: retry an order's pick without rerunning its run",
    "Step 6b: ship order crates to depot remotes",
];

/// Returns the numbers and titles of [`PLAN_TITLES`], numbered from 2.
fn plan_tasks() -> impl Iterator<Item = (u64, &'static str)> {
    (2..).zip(PLAN_TITLES)
}

/// Returns no common words.
fn no_common() -> BTreeSet<String> {
    BTreeSet::new()
}

#[test]
fn words_are_lowercase_distinct_and_without_short_or_stop_words() {
    // Arrange
    let title = "Add the OAuth login to the CLI, and fix: login_flow #12 für Ärzte";

    // Act
    let words = words(title);

    // Assert
    assert_eq!(
        words,
        [
            "add", "oauth", "login", "cli", "fix", "flow", "für", "ärzte"
        ]
    );
}

#[test]
fn words_match_when_equal_or_one_long_word_starts_another() {
    // Arrange
    let cases = [
        ("login", "login", true),
        ("auth", "authentication", true),
        ("authentication", "auth", true),
        ("cli", "client", false),
        ("test", "tests", true),
        ("search", "research", false),
    ];

    for (left, right, expected) in cases {
        // Act
        let matched = words_match(left, right);

        // Assert
        assert_eq!(matched, expected, "{left} {right}");
    }
}

#[test]
fn matching_counts_the_words_with_a_match() {
    // Arrange
    let new_words = words("rate limit sign-in attempts");
    let other = words("Limit the rate of signing in");

    // Act
    let matched = matching(&new_words, &other);

    // Assert
    assert_eq!(matched, 3);
}

#[test]
fn similar_needs_half_of_the_new_words_and_at_least_two() {
    // Arrange
    let open = [
        (1, "Add search to the CLI"),
        (2, "Rate limit login attempts"),
        (3, "Add login rate limit"),
        (4, "Document the login page"),
    ];

    // Act
    let found = similar("Add rate limits to login", open, &no_common());

    // Assert
    assert_eq!(found, [3, 2]);
}

#[test]
fn similar_takes_one_match_for_a_one_word_title_and_none_for_no_words() {
    // Arrange
    let open = [(1, "Flaky tests"), (2, "Release notes")];

    // Act
    let one_word = similar("Tests", open, &no_common());
    let no_words = similar("Do it", open, &no_common());

    // Assert
    assert_eq!(one_word, [1]);
    assert_eq!(no_words, Vec::<u64>::new());
}

#[test]
fn similar_ranks_by_matches_then_fewer_words_then_newer_and_keeps_five() {
    // Arrange
    let open = [
        (1, "search index"),
        (2, "search index rebuild"),
        (3, "search index"),
        (4, "search index tuning"),
        (5, "search index cache"),
        (6, "search index rebuild cache"),
        (7, "search index rebuild now"),
    ];

    // Act
    let found = similar("search index rebuild", open, &no_common());

    // Assert
    assert_eq!(found.len(), MAX_SIMILAR);
    assert_eq!(found, [7, 2, 6, 3, 1]);
}

#[test]
fn blocking_splits_the_similar_tasks_while_one_is_not_named() {
    // Arrange
    let similar = vec![3, 2, 7];

    // Act
    let unanswered = blocking(similar.clone(), &[]);
    let partly = blocking(similar.clone(), &[2, 9]);
    let answered = blocking(similar, &[2, 3, 7, 9]);
    let nothing = blocking(Vec::new(), &[]);

    // Assert
    assert_eq!(
        unanswered,
        Some(Blocked {
            blocking: vec![3, 2, 7],
            named: Vec::new()
        })
    );
    assert_eq!(
        partly,
        Some(Blocked {
            blocking: vec![3, 7],
            named: vec![2]
        })
    );
    assert_eq!(answered, None);
    assert_eq!(nothing, None);
}

#[test]
fn not_duplicates_names_at_most_fifty_tasks_of_the_project() {
    // Arrange
    let fifty: Vec<u64> = (1..=50).collect();
    let fifty_one: Vec<u64> = (1..=51).collect();

    // Act
    let within = check_named(&fifty, 51);
    let empty = check_named(&[], 1);
    let too_many = check_named(&fifty_one, 100);
    let zero = check_named(&[2, 0], 51);
    let unknown = check_named(&[2, 51, 60], 51);

    // Assert
    assert_eq!(within, Ok(()));
    assert_eq!(empty, Ok(()));
    assert_eq!(
        too_many,
        Err(Refusal::invalid(
            "not_duplicates must name at most 50 tasks"
        ))
    );
    assert_eq!(
        zero,
        Err(Refusal::invalid(
            "not_duplicates must name tasks of this project; there is no #0"
        ))
    );
    assert_eq!(
        unknown,
        Err(Refusal::invalid(
            "not_duplicates must name tasks of this project; there is no #51"
        ))
    );
}

#[test]
fn common_words_are_those_of_more_than_a_fifth_of_at_least_ten_titles() {
    // Arrange
    let mut titles = vec![
        "Plan PR 1: open a pull request",
        "Plan PR 2: merge a pull request",
        "Plan PR 3: close requests",
        "Rebase onto main",
        "Restack a branch",
        "Fix the oven reconnect",
        "Document the seed list",
        "Draw the seed chart",
        "Count the old seeds",
    ];

    // Act
    let nine = common_words(titles.iter().copied());
    titles.push("Answer the history");
    let ten = common_words(titles.iter().copied());
    titles.push("Order the milestones");
    let eleven = common_words(titles.iter().copied());

    // Assert
    assert_eq!(nine, no_common());
    assert_eq!(ten, BTreeSet::from(["plan".to_owned()]));
    assert_eq!(
        eleven,
        BTreeSet::from(["plan".to_owned()]),
        "two titles of eleven are not more than a fifth"
    );
}

#[test]
fn common_words_count_equal_words_only() {
    // Arrange
    let titles = [
        "Open a pull request",
        "Merge a pull request",
        "Name the request",
        "Close requests",
        "Rebase onto main",
        "Restack a branch",
        "Fix the oven reconnect",
        "Document the seed list",
        "Draw the seed chart",
        "Count the old seeds",
    ];

    // Act
    let common = common_words(titles);
    let open = [(4, "Close requests"), (3, "Name the request")];
    let found = similar("Requests", open, &common);
    let today = similar("Requests", open, &no_common());

    // Assert
    assert_eq!(common, BTreeSet::from(["request".to_owned()]));
    assert_eq!(found, [4], "requests is kept, and request is removed");
    assert_eq!(today, [4, 3]);
}

#[test]
fn similar_ignores_common_words_in_both_titles() {
    // Arrange
    let common = BTreeSet::from(["plan".to_owned(), "node".to_owned()]);
    let open = [
        (1, "Plan PR 1: restack a node branch"),
        (2, "Plan PR 2: open a node draft"),
    ];

    // Act
    let shared_only = similar("Plan PR 3: free a node worktree", open, &common);
    let same_work = similar("Plan PR 4: restack the node branch", open, &common);
    let today = similar("Plan PR 3: free a node worktree", open, &no_common());

    // Assert
    assert_eq!(shared_only, Vec::<u64>::new());
    assert_eq!(same_work, [1]);
    assert_eq!(today, [2, 1]);
}

#[test]
fn a_title_of_common_words_only_is_compared_with_every_word() {
    // Arrange
    let common = BTreeSet::from(["plan".to_owned(), "node".to_owned(), "pull".to_owned()]);
    let open = [(1, "Plan the node pull"), (2, "Free a worktree")];

    // Act
    let found = similar("Node pull plan", open, &common);

    // Assert
    assert_eq!(found, [1]);
}

#[test]
fn a_plan_with_shared_words_is_refused_less_often_once_they_are_common() {
    // Arrange
    let mut filed: Vec<(u64, &str)> = Vec::new();
    let mut refused = Vec::new();
    let mut refused_today = 0;

    // Act
    for (number, title) in plan_tasks() {
        let common = common_words(filed.iter().map(|(_, filed)| *filed));
        let found = similar(title, filed.iter().copied(), &common);
        if !similar(title, filed.iter().copied(), &no_common()).is_empty() {
            refused_today += 1;
        }
        if !found.is_empty() {
            refused.push((number, found));
        }
        filed.push((number, title));
    }

    // Assert
    assert_eq!(refused_today, 13);
    assert_eq!(
        refused,
        [
            (28, vec![27]),
            (29, vec![23]),
            (31, vec![28, 27]),
            (35, vec![33, 34, 28]),
            (36, vec![35, 23, 33, 34]),
            (46, vec![13]),
            (50, vec![35, 33, 34, 28]),
        ]
    );
}

#[test]
fn the_reported_pairs_pass_and_a_true_duplicate_is_still_refused() {
    // Arrange
    let common = common_words(PLAN_TITLES);
    let title = |number: u64| PLAN_TITLES[usize::try_from(number - 2).unwrap_or_default()];
    let duplicate = "Step 8: open or adopt a packed order's draft report";

    // Act
    let drafts = similar(title(17), [(14, title(14))], &common);
    let review = similar(title(23), [(7, title(7))], &common);
    let found = similar(duplicate, plan_tasks(), &common);

    // Assert
    assert_eq!(
        common,
        BTreeSet::from(["order", "report", "step"].map(str::to_owned))
    );
    assert_eq!(drafts, Vec::<u64>::new());
    assert_eq!(review, Vec::<u64>::new());
    assert_eq!(found, [14]);
}

/// Returns a task of a call in milestone 1 titled `title`, naming
/// `not_duplicates`, following up `follows_up`, and depending on
/// `depends_on`.
fn guarded<'call>(
    title: &'call str,
    not_duplicates: &'call [u64],
    follows_up: Option<u64>,
    depends_on: &'call [u64],
) -> Guarded<'call> {
    Guarded {
        title,
        not_duplicates,
        follows_up,
        depends_on,
        kind: TaskKind::Task,
        milestone: 1,
        reports: None,
    }
}

/// Returns a task of a call of `kind` in milestone `milestone` titled
/// `title`, naming no task.
fn filed(title: &str, kind: TaskKind, milestone: u64) -> Guarded<'_> {
    Guarded {
        kind,
        milestone,
        ..guarded(title, &[], None, &[])
    }
}

/// Returns open task `number` of milestone `milestone` titled `title`.
const fn open(number: u64, title: &str, milestone: u64) -> OpenTask<'_> {
    OpenTask {
        number,
        title,
        milestone,
        follows_up: None,
        kind: TaskKind::Task,
    }
}

/// Open tasks of a project that the calls below are guarded against.
const OPEN: [OpenTask<'static>; 4] = [
    open(3, "Add login rate limit", 1),
    open(4, "Release notes", 1),
    open(7, "Rate limit login attempts", 1),
    open(8, "Release Notes", 1),
];

#[test]
fn a_call_guards_each_task_with_its_own_not_duplicates() {
    // Arrange
    let named_for_first: &[u64] = &[3, 7];

    // Act
    let refused = bulk(
        &[
            guarded("Rate limits for login", named_for_first, None, &[]),
            guarded("Login rate limits", &[], None, &[]),
            guarded("Write the changelog", &[], None, &[]),
        ],
        &OPEN,
    );

    // Assert
    assert_eq!(
        refused,
        Err(vec![CallBlocked {
            blocking: vec![7, 3],
            equal: Vec::new(),
            named: Vec::new(),
            position: 2,
        }])
    );
}

#[test]
fn an_equal_title_is_listed_apart_unless_it_is_named() {
    // Act
    let refused = bulk(
        &[
            guarded("release notes", &[], None, &[]),
            guarded("RELEASE NOTES", &[8], None, &[]),
        ],
        &OPEN,
    );
    let named = bulk(&[guarded("release notes", &[4, 8], None, &[])], &OPEN);
    let followed = bulk(&[guarded("release notes", &[4], Some(8), &[])], &OPEN);

    // Assert
    assert_eq!(
        refused,
        Err(vec![
            CallBlocked {
                blocking: Vec::new(),
                equal: vec![8, 4],
                named: Vec::new(),
                position: 1,
            },
            CallBlocked {
                blocking: Vec::new(),
                equal: vec![4],
                named: vec![8],
                position: 2,
            },
        ])
    );
    assert_eq!(named, Ok(()));
    assert_eq!(followed, Ok(()));
}

#[test]
fn a_task_it_depends_on_is_never_its_similar_task() {
    // Arrange
    let research = [open(4, "Research the cell-level model", 1)];
    let title = "Plan the cell-level stage from the model research";

    // Act
    let refused = bulk(&[guarded(title, &[], None, &[])], &research);
    let passed = bulk(&[guarded(title, &[], None, &[4])], &research);
    let equal = bulk(&[guarded("release notes", &[], None, &[4, 8])], &OPEN);

    // Assert
    assert_eq!(
        refused,
        Err(vec![CallBlocked {
            blocking: vec![4],
            equal: Vec::new(),
            named: Vec::new(),
            position: 1,
        }])
    );
    assert_eq!(passed, Ok(()));
    assert_eq!(
        equal,
        Err(vec![CallBlocked {
            blocking: Vec::new(),
            equal: vec![8, 4],
            named: Vec::new(),
            position: 1,
        }])
    );
    assert!(exempt(4, None, &[4]));
    assert!(exempt(8, Some(8), &[]));
    assert!(!exempt(3, Some(8), &[4]));
}

/// Open tasks of a small project with one checkpoint per milestone: too few
/// titles for any word to be common.
const STAGES: [OpenTask<'static>; 4] = [
    open(4, "Research the cell-level model", 2),
    open(5, "Plan the digestion stage: break it into tasks", 3),
    open(6, "Plan the hormones stage: break it into tasks", 4),
    open(7, "Plan the organ function stage: break it into tasks", 5),
];

/// Returns `STAGES` as pairs of a number and a title.
fn stage_titles() -> impl Iterator<Item = (u64, &'static str)> {
    STAGES.iter().map(|task| (task.number, task.title))
}

#[test]
fn a_small_project_refuses_template_checkpoints_by_words_alone() {
    // Act
    let common = common_words(STAGES.iter().map(|task| task.title));
    let found = similar(
        "Plan the skin stage: break it into tasks",
        stage_titles(),
        &common,
    );

    // Assert
    assert!(common.is_empty());
    assert_eq!(found, [6, 5, 7]);
}

#[test]
fn a_new_checkpoint_is_compared_only_with_tasks_of_its_milestone() {
    // Act
    let passed = bulk(
        &[
            filed(
                "Plan the skin stage: break it into tasks",
                TaskKind::Checkpoint,
                7,
            ),
            filed(
                "Plan the cell-level stage from the model research",
                TaskKind::Checkpoint,
                7,
            ),
        ],
        &STAGES,
    );

    // Assert
    assert_eq!(passed, Ok(()));
    assert!(compared(TaskKind::Checkpoint, 3, 3));
    assert!(!compared(TaskKind::Checkpoint, 3, 4));
    assert!(compared(TaskKind::Task, 3, 4));
    assert!(compared(TaskKind::Bug, 3, 4));
}

#[test]
fn a_checkpoint_repeating_one_of_its_milestone_is_still_refused() {
    // Act
    let refused = bulk(
        &[filed(
            "Plan the hormones stage tasks",
            TaskKind::Checkpoint,
            4,
        )],
        &STAGES,
    );

    // Assert
    assert_eq!(
        refused,
        Err(vec![CallBlocked {
            blocking: vec![6],
            equal: Vec::new(),
            named: Vec::new(),
            position: 1,
        }])
    );
}

#[test]
fn a_new_task_is_still_compared_with_checkpoints_of_other_milestones() {
    // Act
    let refused = bulk(
        &[filed(
            "Plan the digestion stage: break it into tasks first",
            TaskKind::Task,
            4,
        )],
        &STAGES,
    );

    // Assert
    assert_eq!(
        refused,
        Err(vec![CallBlocked {
            blocking: vec![5, 6, 7],
            equal: Vec::new(),
            named: Vec::new(),
            position: 1,
        }])
    );
}

#[test]
fn an_equal_title_in_another_milestone_is_still_listed() {
    // Act
    let refused = bulk(
        &[filed(
            "plan the digestion stage: break it into tasks",
            TaskKind::Checkpoint,
            6,
        )],
        &STAGES,
    );

    // Assert
    assert_eq!(
        refused,
        Err(vec![CallBlocked {
            blocking: Vec::new(),
            equal: vec![5],
            named: Vec::new(),
            position: 1,
        }])
    );
}

#[test]
fn tasks_of_a_call_are_compared_with_the_open_tasks_alone() {
    // Act: two similar tasks of one call pass, and neither is compared with
    // the other.
    let passed = bulk(
        &[
            guarded("Draw the garden map overview", &[], None, &[]),
            guarded("Draw the garden map drawing", &[], None, &[]),
        ],
        &OPEN,
    );

    // Assert
    assert_eq!(passed, Ok(()));
}

#[test]
fn two_tasks_of_a_call_may_not_share_a_title() {
    // Act
    let shared = check_siblings(&["Draw it", "Rank it", "draw IT", "Draw it"]);
    let distinct = check_siblings(&["Draw it", "Draw it twice"]);

    // Assert
    assert_eq!(
        shared,
        Err(Refusal::invalid(
            "tasks @1 and @3 have the same title; give each task of a call its own title"
        ))
    );
    assert_eq!(distinct, Ok(()));
}

#[test]
fn a_call_refusal_names_each_blocked_task_by_position_and_title() {
    // Arrange
    let summary = |number: u64| TaskSummary {
        research_outcome: None,
        time_box_ends_at_ms: None,
        human_input: None,
        human_input_recorded: None,
        closed_at_ms: None,
        first_claimed_at_ms: None,
        blocked: None,
        broken: None,
        follows_up: None,
        holder: None,
        kind: TaskKind::Task,
        link: None,
        milestone: 1,
        number,
        repository: None,
        state: TaskState::Unclaimed,
        title: format!("Task {number}"),
        updated_at_ms: 0,
        waits_on: None,
        waits_on_milestones: None,
    };
    let blocked = vec![CallBlocked {
        blocking: vec![3, 99],
        equal: vec![8],
        named: vec![7],
        position: 2,
    }];

    // Act
    let refusal = call_refusal(blocked, &["First", "Second"], |number| {
        (number != 99).then(|| summary(number))
    });

    // Assert
    assert_eq!(
        refusal,
        Refusal::PossibleDuplicatesInCall(vec![CallDuplicates {
            blocking: vec![summary(3)],
            equal: vec![summary(8)],
            named: vec![summary(7)],
            position: 2,
            title: "Second".to_owned(),
        }])
    );
}
