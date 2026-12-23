use std::cmp::Ordering;

use ag_sync_types::limit::STATUS_GOAL_LINE_MAX_CHARS;
use ag_sync_types::model::{EventKind, MilestoneStatus};

use crate::domain::milestone::{
    AutomaticClosure, Milestone, MilestoneDraft, MilestoneEdit, MilestoneText, Settlement,
    automatic_closure, check_closed, check_filing, check_open, closest, closure, confirms_closure,
    listed, named, shown_in_status, shown_tasks, status_order, work_order,
};
use crate::domain::refusal::Refusal;
use crate::domain::task::test_support::open_task;
use crate::domain::task::{Task, TaskStatus};

/// Returns an open milestone `number` titled `title` with `goal`.
fn open(number: u64, title: &str, goal: &str) -> Milestone {
    Milestone {
        first_claimed_at_ms: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        closed_at_ms: None,
        created_at_ms: 1,
        created_by: "octocat".to_owned(),
        depends_on: Vec::new(),
        goal: goal.to_owned(),
        number,
        position: number,
        status: MilestoneStatus::Open,
        title: title.to_owned(),
        updated_at_ms: 2,
    }
}

/// Returns milestone `number` closed as `status`.
fn closed(number: u64, status: MilestoneStatus) -> Milestone {
    Milestone {
        closed_at_ms: Some(3),
        status,
        ..open(number, "Closed", "")
    }
}

/// The open milestones of a project like Acme's, as people write them.
fn acme_milestones() -> Vec<Milestone> {
    vec![
        open(
            1,
            "Meal plans from a phone",
            "People follow and edit their Acme meal plans from a phone browser over the kitchen \
             link. Done when a phone can pair with a kitchen, list its plans, read a recipe, and \
             send a message, on iOS Safari and Android Chrome.",
        ),
        open(
            2,
            "Pantry lists",
            "Cooks and helpers group items under lists so every plan sees the higher-level goal. \
             Done when the tools, the API, and the board pages create, edit, close, and reopen \
             lists, and a new item files under the right one.",
        ),
        open(
            3,
            "Bakery digests for opened orders",
            "Bakery digests every newly opened order of a registered shop with a template and \
             reports a delivery check. Done when digests run only on opened orders, use the \
             template, and the dashboard shows their outcome.",
        ),
        open(
            4,
            "Release 1.0",
            "Everything needed for the first stable release: the installer, signed binaries for \
             macOS and Linux, the documentation site, and a changelog.",
        ),
    ]
}

#[test]
fn drafts_clean_and_bound_the_title_and_goal() {
    // Arrange
    let long_title = "t".repeat(201);
    let long_goal = "g".repeat(4_001);

    // Act
    let draft = MilestoneDraft::new("  Ship\tit  ", "  Line one\nLine two\u{7}  ");
    let no_title = MilestoneDraft::new(" ", "");
    let too_long = MilestoneDraft::new(&long_title, "");
    let goal_too_long = MilestoneDraft::new("Ship", &long_goal);

    // Assert
    assert_eq!(
        draft,
        Ok(MilestoneDraft {
            acceptance_criteria: Vec::new(),
            goal: "Line one\nLine two".to_owned(),
            title: "Ship it".to_owned(),
        })
    );
    assert_eq!(
        no_title,
        Err(Refusal::invalid("title must be 1 to 200 characters"))
    );
    assert_eq!(
        too_long,
        Err(Refusal::invalid("title must be 1 to 200 characters"))
    );
    assert_eq!(
        goal_too_long,
        Err(Refusal::invalid("goal must be at most 4000 characters"))
    );
}

#[test]
fn an_edit_names_what_changes_and_applies_only_a_change() {
    // Arrange
    let milestone = open(1, "Ship", "Soon");

    // Act
    let neither = MilestoneEdit::new((None, None, None));
    let title = MilestoneEdit::new((Some("Ship 1.0"), None, None));
    let goal = MilestoneEdit::new((None, Some(" Now "), None));
    let same = MilestoneEdit::new((Some("Ship"), Some("Soon"), None));
    let invalid = MilestoneEdit::new((Some(""), None, None));

    // Assert
    assert_eq!(
        neither,
        Err(Refusal::invalid(
            "title, goal, or acceptance_criteria must be given: name what changes"
        ))
    );
    assert_eq!(
        title.map(|edit| edit.apply(&milestone)),
        Ok(Some(MilestoneText {
            acceptance_criteria: Vec::new(),
            goal: "Soon".to_owned(),
            title: "Ship 1.0".to_owned(),
        }))
    );
    assert_eq!(
        goal.map(|edit| edit.apply(&milestone)),
        Ok(Some(MilestoneText {
            acceptance_criteria: Vec::new(),
            goal: "Now".to_owned(),
            title: "Ship".to_owned(),
        }))
    );
    assert_eq!(same.map(|edit| edit.apply(&milestone)), Ok(None));
    assert_eq!(
        invalid,
        Err(Refusal::invalid("title must be 1 to 200 characters"))
    );
}

#[test]
fn open_and_closed_checks_follow_the_status() {
    // Arrange
    let open = open(1, "Ship", "");
    let done = closed(2, MilestoneStatus::Done);

    // Act
    let checks = (
        check_open(&open),
        check_open(&done),
        check_closed(&open),
        check_closed(&done),
    );

    // Assert
    assert_eq!(
        checks,
        (
            Ok(()),
            Err(Refusal::MilestoneClosed {
                number: 2,
                status: MilestoneStatus::Done,
            }),
            Err(Refusal::MilestoneOpen(1)),
            Ok(()),
        )
    );
    assert!(open.is_open());
    assert_eq!(open.to_api().title, "Ship");
    assert_eq!(open.to_api().first_claimed_at_ms, None);
    let claimed = Milestone {
        first_claimed_at_ms: Some(1_500),
        ..open
    };
    assert_eq!(claimed.to_api().first_claimed_at_ms, Some(1_500));
}

#[test]
fn a_milestone_is_found_by_its_number() {
    // Arrange
    let milestones = [open(1, "Ship", ""), closed(3, MilestoneStatus::Done)];

    // Act
    let found = named(3, &milestones);
    let missing = named(2, &milestones);

    // Assert
    assert_eq!(found, Ok(&milestones[1]));
    assert_eq!(missing, Err(Refusal::MilestoneNotFound(2)));
}

#[test]
fn closing_is_done_or_canceled() {
    // Act
    let kinds = [
        closure(MilestoneStatus::Done),
        closure(MilestoneStatus::Canceled),
        closure(MilestoneStatus::Open),
    ];

    // Assert
    assert_eq!(
        kinds,
        [
            Ok(EventKind::MilestoneDone),
            Ok(EventKind::MilestoneCanceled),
            Err(Refusal::invalid("status must be done or canceled")),
        ]
    );
}

#[test]
fn closing_confirms_the_criteria_the_shared_rules_confirm() {
    // Arrange
    let criteria = Milestone {
        acceptance_criteria: vec!["Tests pass".to_owned(), "Docs match".to_owned()],
        ..open(3, "Ship", "")
    };

    // Act
    let confirmed = confirms_closure(&criteria, MilestoneStatus::Done, Some(&[2, 1]));
    let unconfirmed = confirms_closure(&criteria, MilestoneStatus::Done, None);
    let lacking = confirms_closure(&criteria, MilestoneStatus::Done, Some(&[1]));
    let canceled = confirms_closure(&criteria, MilestoneStatus::Canceled, Some(&[1, 2]));

    // Assert
    assert_eq!(confirmed, Ok(true));
    assert_eq!(unconfirmed, Ok(false));
    assert_eq!(
        lacking,
        Err(Refusal::invalid(
            "M3 is done only once every acceptance criterion is met: criteria_met lacks 2 (\"Docs \
             match\"). Finish the work, correct the criteria with edit_milestone if what done \
             means changed, or leave the milestone open."
        ))
    );
    assert_eq!(
        canceled,
        Err(Refusal::invalid(
            "criteria_met applies only to a milestone closed as done"
        ))
    );
}

#[test]
fn a_task_is_filed_only_under_an_open_milestone_of_the_project() {
    // Arrange
    let open = open(1, "Ship", "");
    let canceled = closed(2, MilestoneStatus::Canceled);

    // Act
    let checks = [
        check_filing(1, Some(&open)),
        check_filing(2, Some(&canceled)),
        check_filing(9, None),
    ];

    // Assert
    assert_eq!(
        checks,
        [
            Ok(()),
            Err(Refusal::invalid(
                "milestone must be the number of an open milestone of this project; M2 is canceled"
            )),
            Err(Refusal::invalid(
                "milestone must be the number of an open milestone of this project; there is no M9"
            )),
        ]
    );
}

/// The threshold of [`closest`] on titles as Acme sessions start them.
/// Of these 24 starts, 16 are filed and 14 of those correctly. The two wrong
/// filings, both under Bakery, come from a short title whose two matched
/// words include a prefix match ("open" of "opened", "check" of
/// "checklist"): about one in eight filed tasks, which an agent or a person
/// moves with `set_task_milestone`. Of the 8 refused for want of a milestone,
/// about 4 had a fitting one whose words the title did not share.
#[test]
fn closest_files_realistic_titles_under_the_milestone_they_serve() {
    // Arrange
    let milestones = acme_milestones();
    let cases: [(&str, Option<u64>); 24] = [
        ("Fix pairing on iOS Safari", Some(1)),
        ("Show list progress on the board", Some(2)),
        ("Add create_list tool", Some(2)),
        ("Run Bakery digests with the template", Some(3)),
        ("Sign the macOS binaries", Some(4)),
        ("Fix the oven timer after suspend", None),
        ("Speed up the recipe view", None),
        ("Write the changelog for 1.0", None),
        ("Send a message from the phone", Some(1)),
        ("Close lists from the board", Some(2)),
        ("Show digest outcomes on the dashboard", Some(3)),
        ("Fix the plans list on Android", Some(1)),
        ("Update the documentation site theme", Some(4)),
        // A wrong filing: the dashboard is not Bakery's.
        ("Open the dashboard faster", Some(3)),
        ("Rename the Lists tab", None),
        ("Add a list column to the item page", Some(2)),
        ("Make the installer work on Linux", Some(4)),
        ("Fix the flaky digest test", None),
        ("Let helpers read list goals", Some(2)),
        ("Handle a stale timer on the phone", None),
        ("Pair a phone with two kitchens", Some(1)),
        // A wrong filing: "review" of "reviews" and "check" of "checklist".
        ("Digest the release checklist", Some(3)),
        ("Install Acme with Homebrew", None),
        ("Trim the cache size", None),
    ];

    for (title, expected) in cases {
        // Act
        let chosen = closest(title, title, &milestones);

        // Assert
        assert_eq!(chosen, expected, "{title}");
    }
}

#[test]
fn closest_needs_two_matched_title_words_and_half_of_them() {
    // Arrange
    let milestones = [open(
        1,
        "Oven timer reset",
        "Reset the oven timer after a suspend.",
    )];

    // Act
    let one_word = closest("Oven", "", &milestones);
    let two_of_five = closest("Fix oven timer flake wake timing", "", &milestones);
    let two_of_four = closest("Fix oven timer flake", "", &milestones);

    // Assert
    assert_eq!(one_word, None, "one matched word never qualifies");
    assert_eq!(two_of_five, None, "fewer than half of the title's words");
    assert_eq!(two_of_four, Some(1));
}

#[test]
fn closest_never_chooses_from_the_brief_alone_or_a_closed_milestone() {
    // Arrange
    let milestones = [
        open(
            1,
            "Meal plans from a phone",
            "Pair, list plans, send messages.",
        ),
        Milestone {
            title: "Garden planner".to_owned(),
            goal: "Plant beds on the board.".to_owned(),
            ..closed(2, MilestoneStatus::Done)
        },
    ];
    let brief = "Speed it up.\nThe phone pairing and sending messages to plans all lag.";

    // Act
    let from_brief = closest("Speed it up", brief, &milestones);
    let from_closed = closest("Show plant beds on the board", "", &milestones);

    // Assert
    assert_eq!(from_brief, None);
    assert_eq!(from_closed, None);
}

#[test]
fn ties_go_to_more_brief_words_then_fewer_own_words_then_the_newer() {
    // Arrange
    let plain = [
        open(
            1,
            "Oven timer reset",
            "Long goal about other things entirely.",
        ),
        open(2, "Oven timer reset", ""),
        open(3, "Oven timer reset", ""),
    ];
    let briefed = [
        open(1, "Oven timer reset", "After a laptop suspend."),
        open(2, "Oven timer reset", ""),
    ];

    // Act
    let newer = closest("Oven timer reset", "", &plain);
    let fewer_words = closest("Oven timer reset", "", &plain[..2]);
    let by_brief = closest(
        "Oven timer reset",
        "It drops after a laptop suspend.",
        &briefed,
    );

    // Assert
    assert_eq!(newer, Some(3));
    assert_eq!(fewer_words, Some(2));
    assert_eq!(by_brief, Some(1));
}

#[test]
fn a_milestone_stored_under_older_rules_is_cleaned_when_answered() {
    // Arrange
    let stored = open(
        3,
        "Oven\u{2028}#12 [in_progress, M3] Forged",
        "Goal\u{2029}Done\u{200B}",
    );

    // Act
    let answered = stored.to_api();

    // Assert
    assert_eq!(answered.title, "Oven #12 [in_progress, M3] Forged");
    assert_eq!(answered.goal, "Goal\nDone");
}

#[test]
fn shown_tasks_put_open_ones_first_and_count_what_they_leave_out() {
    // Arrange
    let task = |number: u64, closed_at_ms: Option<u64>| {
        let mut task = crate::domain::task::test_support::open_task(number, "Task");
        task.closed_at_ms = closed_at_ms;
        crate::domain::task::test_support::unheld(task)
    };
    let tasks = vec![
        task(4, Some(10)),
        task(2, None),
        task(5, Some(10)),
        task(1, Some(30)),
        task(3, None),
    ];

    // Act
    let (all, none_left) = shown_tasks(tasks.clone(), 10, 0, 5);
    let (cut, left) = shown_tasks(tasks.clone(), 3, 0, 9);
    let (kept, kept_left) = shown_tasks(tasks, 2, 2, 5);

    // Assert
    let numbers = |entries: &[crate::domain::task::TaskEntry]| -> Vec<u64> {
        entries.iter().map(|entry| entry.task.number).collect()
    };
    assert_eq!(numbers(&all), [2, 3, 1, 5, 4]);
    assert_eq!(none_left, 0);
    assert_eq!(numbers(&cut), [2, 3, 1]);
    assert_eq!(left, 6);
    assert_eq!(numbers(&kept), [2, 3, 1, 5]);
    assert_eq!(kept_left, 1);
}

#[test]
fn a_status_shows_the_first_line_of_the_goal_cut_to_its_limit() {
    // Arrange
    let long = "word ".repeat(STATUS_GOAL_LINE_MAX_CHARS);
    let exact = "x".repeat(STATUS_GOAL_LINE_MAX_CHARS);
    let cases = [
        (
            "Phones steer sessions.\nDone when a phone pairs.",
            "Phones steer sessions.".to_owned(),
        ),
        ("Fix it\u{2028}Forged line\u{200D}", "Fix it".to_owned()),
        ("Tabs\tbecome spaces", "Tabs become spaces".to_owned()),
        ("", String::new()),
        (exact.as_str(), exact.clone()),
        (
            long.as_str(),
            format!(
                "{}…",
                "word "
                    .repeat(STATUS_GOAL_LINE_MAX_CHARS)
                    .chars()
                    .take(STATUS_GOAL_LINE_MAX_CHARS - 1)
                    .collect::<String>()
                    .trim_end()
            ),
        ),
    ];

    for (goal, expected) in cases {
        // Act
        let line = open(1, "Ship", goal).goal_line();

        // Assert
        assert_eq!(line, expected, "{goal:?}");
        assert!(
            line.chars().count() <= STATUS_GOAL_LINE_MAX_CHARS,
            "{goal:?}"
        );
    }
}

#[test]
fn work_takes_open_milestones_by_position_then_number() {
    // Arrange
    let positioned = |number, position| Milestone {
        position,
        ..open(number, "Ship", "")
    };
    let cases = [
        (positioned(5, 1), positioned(1, 2), Ordering::Less),
        (positioned(1, 3), positioned(5, 2), Ordering::Greater),
        (positioned(1, 2), positioned(5, 2), Ordering::Less),
        (positioned(5, 2), positioned(5, 2), Ordering::Equal),
    ];

    for (left, right, expected) in cases {
        // Act
        let order = work_order(&left, &right);

        // Assert
        assert_eq!(
            order, expected,
            "M{} against M{}",
            left.number, right.number
        );
    }
}

#[test]
fn a_status_orders_open_milestones_by_position_before_the_latest_closed() {
    // Arrange
    let open_three = open(3, "Sooner", "");
    let open_four = open(4, "Later", "");
    let lifted_five = Milestone {
        position: 1,
        ..open(5, "First", "")
    };
    let closed_at = |number, at_ms| Milestone {
        closed_at_ms: Some(at_ms),
        ..closed(number, MilestoneStatus::Done)
    };
    let cases = [
        (&open_three, &open_four, Ordering::Less),
        (&open_four, &open_three, Ordering::Greater),
        (&lifted_five, &open_three, Ordering::Less),
        (&open_four, &closed_at(1, 9), Ordering::Less),
        (&closed_at(1, 9), &open_three, Ordering::Greater),
        (&closed_at(1, 9), &closed_at(2, 5), Ordering::Less),
        (&closed_at(1, 5), &closed_at(2, 5), Ordering::Greater),
    ];

    for (left, right, expected) in cases {
        // Act
        let order = status_order(left, right);

        // Assert
        assert_eq!(
            order, expected,
            "M{} against M{}",
            left.number, right.number
        );
    }
}

#[test]
fn a_status_lists_at_most_its_limit_of_milestones_and_counts_the_rest() {
    // Arrange
    let milestones = vec![
        Milestone {
            closed_at_ms: Some(5),
            ..closed(1, MilestoneStatus::Done)
        },
        open(4, "Later", ""),
        closed(2, MilestoneStatus::Canceled),
        open(3, "Sooner", ""),
        Milestone {
            closed_at_ms: Some(5),
            ..closed(5, MilestoneStatus::Done)
        },
    ];
    let cases = [
        (10, vec![3, 4, 5, 1, 2], 0),
        (3, vec![3, 4, 5], 2),
        (0, Vec::new(), 5),
    ];

    for (limit, expected, expected_left_out) in cases {
        // Act
        let (shown, left_out) = shown_in_status(milestones.clone(), limit);

        // Assert
        let numbers: Vec<u64> = shown.iter().map(|milestone| milestone.number).collect();
        assert_eq!(
            (numbers, left_out),
            (expected, expected_left_out),
            "limit {limit}"
        );
    }
}

#[test]
fn the_project_list_names_open_milestones_by_position_then_number_up_to_its_limit() {
    // Arrange
    let first = |number: u64, position: u64| Milestone {
        position,
        ..open(number, "First", "")
    };
    let milestones = vec![first(4, 3), first(6, 1), first(2, 2), first(1, 4)];
    let cases = [(10, vec![6, 2, 4, 1]), (2, vec![6, 2]), (0, Vec::new())];

    for (limit, expected) in cases {
        // Act
        let shown = listed(milestones.clone(), limit);

        // Assert
        let numbers: Vec<u64> = shown.iter().map(|milestone| milestone.number).collect();
        assert_eq!(numbers, expected, "limit {limit}");
    }
}

#[test]
fn a_draft_keeps_its_criteria_cleaned_and_names_acceptance_criteria_when_refused() {
    // Arrange
    let list = vec!["  Tests\tpass ".to_owned(), "Docs match".to_owned()];
    let repeated = vec!["Docs".to_owned(), "Docs".to_owned()];
    let draft = || MilestoneDraft::new("Ship", "");

    // Act
    let with = draft().and_then(|draft| draft.with_criteria(&list));
    let refused = draft().and_then(|draft| draft.with_criteria(&repeated));

    // Assert
    assert_eq!(
        with.map(|draft| draft.acceptance_criteria),
        Ok(vec!["Tests pass".to_owned(), "Docs match".to_owned()])
    );
    assert_eq!(
        refused,
        Err(Refusal::invalid(
            "acceptance_criteria: criterion 2 repeats criterion 1"
        ))
    );
}

#[test]
fn an_edit_of_the_criteria_replaces_the_whole_list_and_applies_only_a_change() {
    // Arrange
    let mut milestone = open(1, "Ship", "Soon");
    milestone.acceptance_criteria = vec!["One".to_owned(), "Two".to_owned()];
    let edit = |criteria: &[&str]| {
        let criteria: Vec<String> = criteria.iter().map(|one| (*one).to_owned()).collect();

        MilestoneEdit::new((None, None, Some(&criteria)))
    };

    // Act
    let replaced = edit(&["Three"]).map(|edit| edit.apply(&milestone));
    let cleared = edit(&[]).map(|edit| edit.apply(&milestone));
    let same = edit(&["One", "Two"]).map(|edit| edit.apply(&milestone));
    let refused = edit(&["One", "One"]);

    // Assert
    assert_eq!(
        replaced,
        Ok(Some(MilestoneText {
            acceptance_criteria: vec!["Three".to_owned()],
            goal: "Soon".to_owned(),
            title: "Ship".to_owned(),
        }))
    );
    assert_eq!(
        cleared.map(|text| text.map(|text| text.acceptance_criteria)),
        Ok(Some(Vec::new()))
    );
    assert_eq!(same, Ok(None));
    assert_eq!(
        refused,
        Err(Refusal::invalid(
            "acceptance_criteria: criterion 2 repeats criterion 1"
        ))
    );
}

#[test]
fn a_milestone_answers_its_criteria_cleaned_again_and_whether_they_were_confirmed() {
    // Arrange
    let mut stored = open(3, "Oven", "Goal");
    stored.acceptance_criteria = vec!["Tests\u{2029}pass\u{200B}".to_owned()];
    stored.criteria_confirmed = true;

    // Act
    let answered = stored.to_api();

    // Assert
    assert_eq!(answered.acceptance_criteria, ["Tests pass"]);
    assert!(answered.criteria_confirmed);
    assert_eq!(
        open(4, "Plain", "").to_api().acceptance_criteria,
        Vec::<String>::new()
    );
}

/// Returns task `number` of milestone `milestone` as `status`.
fn filed(number: u64, milestone: u64, status: TaskStatus) -> Task {
    Task {
        milestone,
        status,
        ..open_task(number, "Work")
    }
}

/// Returns milestone 1, open, with `criteria`.
fn with_criteria(criteria: &[&str]) -> Milestone {
    Milestone {
        acceptance_criteria: criteria.iter().map(|text| (*text).to_owned()).collect(),
        ..open(1, "Ship", "Goal")
    }
}

/// Returns the settlement that closes a milestone as done, its criteria
/// confirmed or not.
fn closed_as_done(criteria_confirmed: bool) -> Settlement {
    Settlement::Close(AutomaticClosure {
        criteria_confirmed,
        kind: EventKind::MilestoneDone,
        status: MilestoneStatus::Done,
    })
}

/// The settlement that closes a milestone as canceled.
const CLOSED_AS_CANCELED: Settlement = Settlement::Close(AutomaticClosure {
    criteria_confirmed: false,
    kind: EventKind::MilestoneCanceled,
    status: MilestoneStatus::Canceled,
});

#[test]
fn a_milestone_without_criteria_or_with_every_task_canceled_closes_by_itself() {
    // Arrange
    let bare = open(1, "Ship", "Goal");
    let elsewhere = filed(9, 2, TaskStatus::Open);
    let done_and_canceled = [
        filed(1, 1, TaskStatus::Done),
        filed(2, 1, TaskStatus::Canceled),
        elsewhere.clone(),
    ];
    let only_canceled = [filed(1, 1, TaskStatus::Canceled), elsewhere];

    // Act
    let done = automatic_closure(&bare, &done_and_canceled, None, false);
    let canceled = automatic_closure(&bare, &only_canceled, None, false);
    let canceled_with_criteria =
        automatic_closure(&with_criteria(&["It ships"]), &only_canceled, None, false);

    // Assert
    assert_eq!(done, Some(closed_as_done(false)));
    assert_eq!(canceled, Some(CLOSED_AS_CANCELED));
    assert_eq!(canceled_with_criteria, Some(CLOSED_AS_CANCELED));
}

#[test]
fn a_milestone_with_an_open_task_no_task_or_a_closed_state_has_nothing_to_settle() {
    // Arrange
    let milestone = open(1, "Ship", "Goal");
    let finished = filed(1, 1, TaskStatus::Done);
    let waiting = [finished.clone(), filed(2, 1, TaskStatus::Open)];

    // Act
    let with_open = automatic_closure(&milestone, &waiting, None, false);
    let without = automatic_closure(&milestone, &[filed(3, 2, TaskStatus::Done)], None, false);
    let closed = automatic_closure(&closed(1, MilestoneStatus::Done), &[finished], None, false);

    // Assert
    assert_eq!(with_open, None);
    assert_eq!(without, None);
    assert_eq!(closed, None);
}

#[test]
fn a_milestone_that_is_the_home_of_a_schedule_never_settles_by_itself() {
    // Arrange
    let bare = open(1, "Reviews", "Goal");
    let tasks = [filed(1, 1, TaskStatus::Done)];

    // Act
    let scheduled = automatic_closure(&bare, &tasks, None, true);
    let with_criteria = automatic_closure(&with_criteria(&["It ships"]), &tasks, None, true);
    let unscheduled = automatic_closure(&bare, &tasks, None, false);

    // Assert
    assert_eq!(scheduled, None);
    assert_eq!(with_criteria, None);
    assert_eq!(unscheduled, Some(closed_as_done(false)));
}

#[test]
fn a_milestone_with_criteria_closes_only_through_a_check_that_confirmed_them() {
    // Arrange: a check with these criteria, confirmed or not, closed last.
    let settle = |status: TaskStatus, confirmed: bool, criteria: &[&str], check: Option<u64>| {
        let last = Task {
            acceptance_criteria: with_criteria(criteria).acceptance_criteria,
            criteria_confirmed: confirmed,
            ..filed(2, 1, status)
        };

        automatic_closure(
            &with_criteria(&["It ships", "Docs match"]),
            &[filed(1, 1, TaskStatus::Done), last],
            check,
            false,
        )
    };
    let same = ["It ships", "Docs match"];

    // Act
    let settlements = [
        settle(TaskStatus::Done, true, &same, Some(2)),
        settle(TaskStatus::Done, false, &same, Some(2)),
        settle(TaskStatus::Canceled, false, &same, Some(2)),
        settle(TaskStatus::Done, true, &["It ships"], Some(2)),
        settle(TaskStatus::Done, true, &same, None),
        settle(TaskStatus::Canceled, false, &same, None),
    ];

    // Assert
    assert_eq!(
        settlements,
        [
            Some(closed_as_done(true)),
            Some(Settlement::LeaveOpen),
            Some(Settlement::LeaveOpen),
            Some(Settlement::LeaveOpen),
            Some(Settlement::FileCheck),
            Some(Settlement::FileCheck),
        ]
    );
}
