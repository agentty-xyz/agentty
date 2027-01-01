use ag_sync_types::human_input::{Forecast, Kind, Level, Topic, When};
use ag_sync_types::model::{
    Blocked, EventKind, HumanInput, HumanInputRecorded, TaskKind, TaskLink, Wait,
};

use super::{Applied, AppliedCounts, ClosedPullRequest, Outcome, actor, noted_merged};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::event::Event;
use crate::domain::task::test_support::{held, open_task};
use crate::domain::task::{Finish, Task, TaskStatus};
use crate::service::test_support::{OWNER, hubot, octocat};

/// The address of the pull request every event here is about.
const PULL: &str = "https://github.com/acme/app/pull/12";

/// How a note of the merge starts.
const MERGED: &str = "Automatically noted: https://github.com/acme/app/pull/12 merged at \
                      2026-11-24T10:00:00Z. The task stays open: ";

fn merge() -> ClosedPullRequest {
    ClosedPullRequest {
        closed_at_ms: TEST_NOW_MS,
        into_default_branch: true,
        merged: true,
        number: 12,
        repository: "acme/app".to_owned(),
    }
}

fn close() -> ClosedPullRequest {
    ClosedPullRequest {
        merged: false,
        ..merge()
    }
}

fn links() -> Vec<TaskLink> {
    vec![link("closed-pull-request"), link(PULL)]
}

fn link(target: &str) -> TaskLink {
    TaskLink {
        label: None,
        target: target.to_owned(),
    }
}

/// Returns an open task that a merge finishes, with ordinary criteria.
fn task() -> Task {
    Task {
        acceptance_criteria: vec![
            "The parser reads every address".to_owned(),
            "Tests confirm the owner field is set".to_owned(),
        ],
        repository: Some("acme/app".to_owned()),
        ..open_task(7, "Read the address")
    }
}

/// Returns [`task`] with `criterion` first among its criteria.
fn with_criterion(criterion: &str) -> Task {
    let mut task = task();
    task.acceptance_criteria.insert(0, criterion.to_owned());

    task
}

/// Returns [`task`] with a forecast of `kind`, answered when `answered`.
fn with_forecast(kind: Kind, answered: bool) -> Task {
    let forecast = Forecast {
        kind: Some(kind),
        level: Level::Likely,
        what: Some("Pick the name".to_owned()),
        topic: None,
        when: Some(When::MidWork),
    };

    Task {
        human_input: Some(forecast.at(TEST_NOW_MS)),
        human_input_recorded: answered.then(|| HumanInputRecorded {
            at_ms: TEST_NOW_MS,
            by: "octocat".to_owned(),
            text: "Yes".to_owned(),
            topic: None,
        }),
        ..task()
    }
}

/// Returns [`task`] with a forecast of `kind` that an agent's decision settled.
fn settled_by_an_agent(kind: Kind) -> Task {
    Task {
        decided_seq: Some(9),
        ..with_forecast(kind, false)
    }
}

/// Returns [`task`] with a decision on `asked`, last set at `TEST_NOW_MS`,
/// and an answer recorded at `at_ms`, by the standing decision on `decided`
/// when there is one.
fn with_answer(asked: Option<Topic>, at_ms: u64, decided: Option<Topic>) -> Task {
    let task = with_forecast(Kind::Decision, true);

    Task {
        human_input: task.human_input.map(|forecast| HumanInput {
            topic: asked,
            ..forecast
        }),
        human_input_recorded: task
            .human_input_recorded
            .map(|recorded| HumanInputRecorded {
                at_ms,
                topic: decided,
                ..recorded
            }),
        ..task
    }
}

fn event(kind: EventKind, body: Option<&str>) -> Event {
    Event {
        actor: "octocat".to_owned(),
        at_ms: TEST_NOW_MS,
        body: body.map(str::to_owned),
        kind,
        milestone: None,
        seq: 1,
        session: None,
        task: Some(7),
    }
}

fn finished(result_url: &str, summary: &str) -> Outcome {
    Outcome::Finish(Finish {
        nothing_needed: false,
        criteria_met: None,
        outcome: None,
        review: None,
        result_url: Some(result_url.to_owned()),
        summary: summary.to_owned(),
        work_follows_change: false,
    })
}

/// Returns the text of the note `outcome` leaves, if it leaves one.
fn note(outcome: Outcome) -> Option<String> {
    match outcome {
        Outcome::Note(body) => Some(body),
        Outcome::Finish(_) | Outcome::Nothing => None,
    }
}

#[test]
fn a_merge_finishes_a_task_with_ordinary_criteria_left_unconfirmed() {
    // Arrange
    let expected = finished(
        PULL,
        "Automatically finished: https://github.com/acme/app/pull/12 merged at \
         2026-11-24T10:00:00Z. No one confirmed the acceptance criteria.",
    );
    let allowed = [
        task(),
        Task {
            kind: TaskKind::Bug,
            ..task()
        },
        Task {
            repository: Some("Acme/App".to_owned()),
            ..task()
        },
        Task {
            human_input: Some(Forecast::none().at(TEST_NOW_MS)),
            ..task()
        },
        with_forecast(Kind::Decision, true),
        settled_by_an_agent(Kind::Decision),
        settled_by_an_agent(Kind::Approval),
        with_forecast(Kind::Approval, true),
        with_answer(Some(Topic::Merge), TEST_NOW_MS + 1, None),
        with_answer(Some(Topic::Merge), TEST_NOW_MS - 1, Some(Topic::Merge)),
    ];

    for task in allowed {
        // Act
        let outcome = merge().decide(&task, &links(), &[], &[]);

        // Assert
        assert_eq!(outcome, expected, "{task:?}");
    }
}

#[test]
fn only_a_done_task_with_the_automatic_summary_was_finished_by_a_merge() {
    // Arrange
    let closed_with = |status, summary: Option<String>, result: Option<&str>| Task {
        result_url: result.map(str::to_owned),
        status,
        summary,
        ..task()
    };
    let linked = Some("https://github.com/Acme/App/pull/12/files");
    let closed = |status, summary| closed_with(status, summary, linked);
    let automatic = || Some(merge().summary(&task()));
    let imitated = Some("Automatically finished: the nightly migration".to_owned());
    let other = Some("https://github.com/acme/app/pull/13");

    // Act
    let found = [
        closed(TaskStatus::Done, automatic()),
        closed(TaskStatus::Done, Some("Merged the parser.".to_owned())),
        closed(TaskStatus::Done, None),
        closed(TaskStatus::Done, imitated),
        closed_with(TaskStatus::Done, automatic(), None),
        closed_with(TaskStatus::Done, automatic(), other),
        closed(TaskStatus::Canceled, automatic()),
        task(),
    ]
    .map(|task| super::finished(&task));

    // Assert
    assert_eq!(
        found,
        [true, false, false, false, false, false, false, false]
    );
}

#[test]
fn a_finish_keeps_the_linked_address_and_names_no_criteria_when_there_are_none() {
    // Arrange
    let task = Task {
        acceptance_criteria: Vec::new(),
        ..task()
    };
    let target = "https://github.com/Acme/App/pull/12/files";

    // Act
    let outcome = merge().decide(&task, &[link(target)], &[], &[]);

    // Assert
    assert_eq!(
        outcome,
        finished(
            target,
            "Automatically finished: https://github.com/acme/app/pull/12 merged at \
             2026-11-24T10:00:00Z."
        )
    );
}

#[test]
fn a_merge_that_fails_one_condition_leaves_a_note_with_its_reason() {
    // Arrange
    let other_branch = ClosedPullRequest {
        into_default_branch: false,
        ..merge()
    };
    let of_kind = |kind| Task { kind, ..task() };
    let not_its_repository = "it does not name the pull request's repository as its own";
    let unanswered = "the input it needs from a person is not recorded";
    let access = "it needs access from a person, which an answer does not prove was given";
    let action = "it needs a person's action, which an answer does not prove was done";
    let cases = [
        (
            other_branch,
            task(),
            "the pull request merged into a branch other than the default one",
        ),
        (
            merge(),
            Task {
                repository: Some("acme/web".to_owned()),
                ..task()
            },
            not_its_repository,
        ),
        (
            merge(),
            Task {
                repository: None,
                ..task()
            },
            not_its_repository,
        ),
        (
            merge(),
            Task {
                blocked: Some(Blocked {
                    check_at_ms: None,
                    reason: "The vendor replies".to_owned(),
                    since_ms: TEST_NOW_MS,
                    waits_on: Wait::Outside,
                }),
                ..task()
            },
            "it is blocked",
        ),
        (
            merge(),
            of_kind(TaskKind::Checkpoint),
            "a merge alone does not finish a checkpoint",
        ),
        (
            merge(),
            of_kind(TaskKind::Research),
            "a merge alone does not finish a research task",
        ),
        (
            merge(),
            of_kind(TaskKind::Review),
            "a merge alone does not finish a review",
        ),
        (
            merge(),
            with_criterion("The maintainer's agreement is recorded on the pull request."),
            "acceptance criterion 1 needs a person",
        ),
        (
            merge(),
            with_criterion("The owner's confirmation is recorded on the pull request."),
            "acceptance criterion 1 needs a person",
        ),
        (merge(), with_forecast(Kind::Decision, false), unanswered),
        (merge(), with_forecast(Kind::Approval, false), unanswered),
        (
            merge(),
            with_answer(None, TEST_NOW_MS - 1, None),
            unanswered,
        ),
        (
            merge(),
            with_answer(
                Some(Topic::DataDeletion),
                TEST_NOW_MS + 1,
                Some(Topic::Merge),
            ),
            unanswered,
        ),
        (
            merge(),
            with_answer(None, TEST_NOW_MS + 1, Some(Topic::Merge)),
            unanswered,
        ),
        (merge(), with_forecast(Kind::Access, false), access),
        (merge(), with_forecast(Kind::Access, true), access),
        (merge(), with_forecast(Kind::ManualAction, false), action),
        (merge(), with_forecast(Kind::ManualAction, true), action),
    ];

    for (event, task, reason) in cases {
        // Act
        let outcome = event.decide(&task, &links(), &[], &[]);

        // Assert
        assert_eq!(outcome, Outcome::Note(format!("{MERGED}{reason}.")));
    }
}

#[test]
fn a_note_names_only_the_first_reason() {
    // Arrange
    let event = ClosedPullRequest {
        into_default_branch: false,
        ..merge()
    };
    let task = Task {
        kind: TaskKind::Checkpoint,
        repository: None,
        ..with_forecast(Kind::Access, false)
    };

    // Act
    let outcome = event.decide(&task, &links(), &[], &[]);

    // Assert
    assert_eq!(
        outcome,
        Outcome::Note(format!(
            "{MERGED}the pull request merged into a branch other than the default one."
        ))
    );
}

#[test]
fn a_close_without_merging_only_leaves_a_note() {
    // Act
    let outcome = close().decide(&task(), &links(), &[], &[]);

    // Assert
    assert_eq!(
        outcome,
        Outcome::Note(
            "Automatically noted: https://github.com/acme/app/pull/12 closed at \
             2026-11-24T10:00:00Z without merging. The task stays open."
                .to_owned()
        )
    );
}

#[test]
fn a_repeated_event_does_nothing() {
    // Arrange
    let blocked = with_forecast(Kind::Access, false);

    let respelled = ClosedPullRequest {
        repository: "Acme/App".to_owned(),
        ..close()
    };

    for (first, event_again) in [(merge(), merge()), (close(), close()), (close(), respelled)] {
        let body = note(first.decide(&blocked, &links(), &[], &[])).expect("a first note");
        let events = [
            event(EventKind::TaskClaimed, None),
            event(EventKind::NoteAdded, Some(&body)),
        ];

        // Act
        let outcome = event_again.decide(&blocked, &links(), &events, &[]);

        // Assert
        assert_eq!(outcome, Outcome::Nothing);
    }
}

#[test]
fn any_event_after_a_note_of_the_merge_does_nothing() {
    // Arrange
    let merged = event(
        EventKind::NoteAdded,
        Some(&format!("{MERGED}it is blocked.")),
    );
    let respelled = ClosedPullRequest {
        repository: "Acme/App".to_owned(),
        ..merge()
    };
    let later = ClosedPullRequest {
        closed_at_ms: TEST_NOW_MS + 1_000,
        ..merge()
    };

    for next in [merge(), close(), respelled, later] {
        // Act
        let outcome = next.decide(&task(), &links(), std::slice::from_ref(&merged), &[]);

        // Assert
        assert_eq!(outcome, Outcome::Nothing, "{next:?}");
    }
}

#[test]
fn an_earlier_note_of_something_else_stops_no_event() {
    // Arrange
    let closed = note(close().decide(&task(), &links(), &[], &[])).expect("a note of the close");
    let merge_text = format!("{MERGED}it is blocked.");
    let events = [
        event(EventKind::NoteAdded, Some(&closed)),
        event(EventKind::NoteAdded, Some("Opened the pull request")),
        event(
            EventKind::NoteAdded,
            Some(&merge_text.replace("pull/12", "pull/123")),
        ),
        event(EventKind::TaskBlocked, Some(&merge_text)),
    ];
    let closed_again = ClosedPullRequest {
        closed_at_ms: TEST_NOW_MS + 1_000,
        ..close()
    };

    // Act
    let merged = merge().decide(&task(), &links(), &events, &[]);
    let again = closed_again.decide(&task(), &links(), &events, &[]);

    // Assert
    assert!(matches!(merged, Outcome::Finish(_)), "{merged:?}");
    assert!(
        matches!(&again, Outcome::Note(body) if body.contains("10:00:01Z")),
        "{again:?}"
    );
}

#[test]
fn a_note_of_the_merge_gives_the_linked_address_whatever_its_reason_and_spelling() {
    // Arrange
    let target = "https://github.com/Acme/App/pull/12/files";
    let other_branch = ClosedPullRequest {
        into_default_branch: false,
        ..merge()
    };
    let blocked = with_forecast(Kind::Access, false);

    for merged in [merge(), other_branch] {
        let body = note(merged.decide(&blocked, &links(), &[], &[])).expect("a note of the merge");
        let events = [
            event(EventKind::TaskClaimed, None),
            event(EventKind::NoteAdded, Some("Opened the pull request")),
            event(EventKind::NoteAdded, Some(&body)),
            event(EventKind::NoteAdded, Some("Looking at it")),
        ];

        // Act
        let named =
            noted_merged(&[link("closed-pull-request"), link(target)], &events).map(str::to_owned);

        // Assert
        assert_eq!(named.as_deref(), Some(target));
    }
}

#[test]
fn no_merged_pull_request_is_named_without_a_note_of_the_linked_ones_merge() {
    // Arrange
    let closed = note(close().decide(&task(), &links(), &[], &[])).expect("a note of the close");
    let merged = format!("{MERGED}it is blocked.");
    let noted = |body: &str| vec![event(EventKind::NoteAdded, Some(body))];
    let cases = [
        ("no events", links(), Vec::new()),
        ("a close without merging", links(), noted(&closed)),
        (
            "a person's note",
            links(),
            noted(&format!("{PULL} merged at noon")),
        ),
        (
            "an agent's note with the same text",
            links(),
            vec![Event {
                session: Some("bakery".to_owned()),
                ..event(EventKind::NoteAdded, Some(&merged))
            }],
        ),
        (
            "a note with more after the address",
            links(),
            noted(&format!(
                "Automatically noted: {PULL}/ is not merged at all"
            )),
        ),
        (
            "a note without an address",
            links(),
            noted("Automatically noted: it merged at noon"),
        ),
        (
            "another event",
            links(),
            vec![event(EventKind::TaskBlocked, Some(&merged))],
        ),
        ("no link", Vec::new(), noted(&merged)),
        (
            "a link to another host",
            vec![link("https://gitlab.com/acme/app/-/merge_requests/12")],
            noted(&merged),
        ),
        (
            "another pull request linked since",
            vec![link("https://github.com/acme/app/pull/13")],
            noted(&merged),
        ),
    ];

    for (case, links, events) in cases {
        // Act
        let named = noted_merged(&links, &events);

        // Assert
        assert_eq!(named, None, "{case}");
    }
}

#[test]
fn an_event_on_a_closed_task_does_nothing() {
    for status in [TaskStatus::Done, TaskStatus::Canceled] {
        // Arrange
        let task = Task { status, ..task() };

        // Act
        let outcomes = [merge(), close()].map(|event| event.decide(&task, &links(), &[], &[]));

        // Assert
        assert_eq!(outcomes, [Outcome::Nothing, Outcome::Nothing]);
    }
}

#[test]
fn an_event_of_a_pull_request_the_task_does_not_link_does_nothing() {
    // Arrange
    let others = [
        vec![],
        vec![link("closed-pull-request")],
        vec![link("https://github.com/acme/app/pull/13")],
        vec![link("https://github.com/acme/web/pull/12")],
        vec![link("https://gitlab.com/acme/app/-/merge_requests/12")],
    ];

    for links in others {
        // Act
        let outcome = merge().decide(&task(), &links, &[], &[]);

        // Assert
        assert_eq!(outcome, Outcome::Nothing, "{links:?}");
    }
}

#[test]
fn a_pull_request_is_of_the_projects_that_list_its_repository_in_any_case() {
    // Arrange
    let listed = ["acme/web", "Acme/App"].map(str::to_owned);

    // Act
    let answers = [&listed[..], &listed[..1], &[]].map(|repositories| merge().is_of(repositories));

    // Assert
    assert_eq!(answers, [true, false, false]);
}

#[test]
fn a_change_is_recorded_as_the_holder_or_the_owner_by_login_or_identifier() {
    // Arrange
    let hold = held(task(), hubot(), TEST_NOW_MS).hold;
    let login = || Some("octocat".to_owned());

    // Act
    let actors = [
        actor(hold, OWNER, login()),
        actor(None, OWNER, login()),
        actor(None, OWNER, None),
    ];

    // Assert
    let nameless = Account {
        github_id: OWNER,
        github_login: format!("account {OWNER}"),
    };
    assert_eq!(actors, [hubot(), octocat(), nameless]);
}

#[test]
fn the_counts_hold_each_task_under_what_was_done_to_it() {
    // Arrange
    let mut counts = AppliedCounts::default();

    // Act
    for applied in [
        Applied::Finished,
        Applied::Noted,
        Applied::Noted,
        Applied::Unchanged,
        Applied::Unchanged,
        Applied::Unchanged,
    ] {
        counts.count(applied);
    }

    // Assert
    assert_eq!(
        counts,
        AppliedCounts {
            finished: 1,
            noted: 2,
            unchanged: 3
        }
    );
}
