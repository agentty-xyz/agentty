use ag_sync_types::model::{EventKind, ResearchOutcome, TaskKind};
use ag_sync_types::review::{Commit, Lens};

use super::{CLOSED_READ, EVENTS_READ, Input, brief};
use crate::domain::account::Account;
use crate::domain::event::Event;
use crate::domain::review::{Requester, Reviewed};
use crate::domain::task::test_support::{open_task, unheld};
use crate::domain::task::{TaskEntry, TaskStatus};

/// Returns a done task `number` titled `title`, closed at `closed_at_ms`
/// with `result_url`.
fn done(number: u64, title: &str, closed_at_ms: u64, result_url: Option<&str>) -> TaskEntry {
    let mut task = open_task(number, title);
    task.status = TaskStatus::Done;
    task.closed_at_ms = Some(closed_at_ms);
    task.result_url = result_url.map(str::to_owned);

    unheld(task)
}

/// Returns an open bug `number` created at `created_at_ms`.
fn bug(number: u64, title: &str, created_at_ms: u64) -> TaskEntry {
    let mut task = open_task(number, title);
    task.kind = TaskKind::Bug;
    task.created_at_ms = created_at_ms;

    unheld(task)
}

/// Returns the event `kind` at `seq`, naming milestone `milestone`.
fn event(seq: u64, kind: EventKind, milestone: Option<u64>) -> Event {
    Event {
        actor: "octocat".to_owned(),
        at_ms: seq,
        body: None,
        kind,
        milestone,
        seq,
        session: None,
        task: None,
    }
}

/// Returns the input of the security lens with the milestones of the suite.
fn input<'a>(
    closed: &'a [TaskEntry],
    open: &'a [TaskEntry],
    events: &'a [Event],
    milestones: &'a [(u64, String)],
) -> Input<'a> {
    Input {
        asked: None,
        closed,
        commits: &[],
        earlier: &[],
        events,
        last: Some(Reviewed {
            at_ms: 100,
            seq: 40,
            task: 12,
        }),
        lens: Lens::Security,
        milestones,
        on_dependency_change: false,
        open,
        scope: "Advisories and secrets.",
    }
}

#[test]
fn the_brief_names_the_scope_the_point_and_the_facts_since_the_last_review() {
    // Arrange
    let mut research = done(6, "Try the pool", 300, None);
    research.task.kind = TaskKind::Research;
    research.task.research_outcome = Some(ResearchOutcome::Refuted);
    let mut canceled = done(7, "Dropped", 400, None);
    canceled.task.status = TaskStatus::Canceled;
    let closed = [
        done(
            5,
            "Rotate the key",
            500,
            Some("https://example.test/pull/5"),
        ),
        research,
        canceled,
        done(4, "Before the review", 100, None),
        done(3, "Long before", 50, None),
    ];
    let open = [
        bug(8, "Crash on login", 200),
        bug(9, "Old crash", 90),
        unheld(open_task(10, "Plain")),
    ];
    let events = [
        event(41, EventKind::DecisionSet, None),
        event(42, EventKind::DecisionRevoked, None),
        event(43, EventKind::MilestoneCreated, Some(2)),
        event(44, EventKind::MilestoneMoved, Some(3)),
        event(45, EventKind::MilestoneCanceled, Some(9)),
        event(46, EventKind::TaskCreated, None),
    ];
    let milestones = [(2, "Reviews".to_owned()), (3, "Research".to_owned())];

    // Act
    let text = brief(&input(&closed, &open, &events, &milestones));

    // Assert
    assert_eq!(
        text,
        "Review the project through the security lens. Advisories and secrets.\n\n\
         Since the last review of this lens, #12: `since_seq=40`. Read the rest with \
         `list_changes` after=40.\n\
         Sync's records of what changed follow; read git, CI, and dependency changes from the \
         repositories yourself.\n\
         \n\
         Earlier findings of this lens still open: none.\n\
         \n\
         Tasks done since: 2.\n\
         - #5 Rotate the key (https://example.test/pull/5)\n\
         - #6 Try the pool\n\
         \n\
         Research finished since:\n\
         - #6 Try the pool: refuted\n\
         \n\
         Bugs opened since and still open: 1 of 2 open.\n\
         - #8 Crash on login\n\
         \n\
         Standing decisions set or revoked since: 2.\n\
         \n\
         Milestones created, moved, or canceled since: 3.\n\
         - M2 milestone_created: Reviews\n\
         - M3 milestone_moved: Research\n\
         - M9 milestone_canceled:"
    );
}

#[test]
fn the_commits_the_last_review_read_follow_the_point_it_reached() {
    // Arrange
    let commits = [
        Commit {
            commit: "0a1b2c3".to_owned(),
            repository: "octocat/app".to_owned(),
        },
        Commit {
            commit: "4d5e6f7".to_owned(),
            repository: "octocat/site".to_owned(),
        },
    ];
    let named = Input {
        commits: &commits,
        ..input(&[], &[], &[], &[])
    };

    // Act
    let text = brief(&named);

    // Assert
    assert!(
        text.contains(
            "`list_changes` after=40.\nIt read these commits; start each repository's changes \
             from its own:\n- octocat/app at 0a1b2c3\n- octocat/site at 4d5e6f7\nSync's records"
        ),
        "{text}"
    );
}

#[test]
fn a_lens_never_reviewed_counts_the_whole_history_and_a_research_task_without_an_outcome_says_so() {
    // Arrange
    let mut research = done(1, "Try it", 5, None);
    research.task.kind = TaskKind::Research;
    let closed = [research];
    let first = Input {
        last: None,
        scope: "  ",
        ..input(&closed, &[], &[], &[])
    };

    // Act
    let text = brief(&first);

    // Assert
    assert_eq!(
        text,
        "Review the project through the security lens.\n\nNo review of this lens finished before: \
         `since_seq=0`, the whole history is in scope. Read it with `list_changes` \
         after=0.\nSync's records of what changed follow; read git, CI, and dependency changes \
         from the repositories yourself.\n\nEarlier findings of this lens still open: \
         none.\n\nTasks done since: 1.\n- #1 Try it\n\nResearch finished since:\n- #1 Try it: no \
         outcome\n\nBugs opened since and still open: 0 of 0 open.\n\nStanding decisions set or \
         revoked since: 0.\n\nMilestones created, moved, or canceled since: 0."
    );
}

#[test]
fn long_lists_name_the_first_eight_and_a_full_read_says_at_least() {
    // Arrange
    let closed: Vec<TaskEntry> = (1..=CLOSED_READ as u64)
        .map(|number| done(number, &"t".repeat(100), 500, None))
        .collect();
    let open: Vec<TaskEntry> = (100..110).map(|number| bug(number, "Bug", 200)).collect();
    let events: Vec<Event> = (41..41 + EVENTS_READ as u64)
        .map(|seq| event(seq, EventKind::TaskCreated, None))
        .collect();

    // Act
    let text = brief(&input(&closed, &open, &events, &[]));

    // Assert
    assert!(text.contains("Tasks done since: at least 50."), "{text}");
    assert_eq!(text.matches("\n- #").count(), 8 + 8, "{text}");
    assert!(
        text.contains(&format!("- #1 {}…\n", "t".repeat(79))),
        "{text}"
    );
    assert!(
        text.contains("Bugs opened since and still open: 10 of 10 open."),
        "{text}"
    );
    assert!(
        text.contains("More than 500 events happened since: read them with `list_changes`"),
        "{text}"
    );
    assert!(!text.contains("Standing decisions"), "{text}");
}

#[test]
fn a_brief_never_exceeds_the_limit_of_a_task() {
    // Arrange
    let scope = "s".repeat(5_000);
    let long = Input {
        scope: &scope,
        ..input(&[], &[], &[], &[])
    };

    // Act
    let text = brief(&long);

    // Assert
    assert_eq!(text.chars().count(), 4_000);
    assert!(text.ends_with('…'));
}

#[test]
fn a_review_asked_for_early_names_who_asked_and_why() {
    // Arrange
    let asked = Requester {
        account: Account {
            github_id: 7,
            github_login: "hubot".to_owned(),
        },
        reason: "Added a TLS crate".to_owned(),
    };
    let mut review = input(&[], &[], &[], &[]);
    review.asked = Some(&asked);

    // Act
    let plain = brief(&review);
    review.on_dependency_change = true;
    let triggered = brief(&review);

    // Assert
    let asking = "Review the project through the security lens. Advisories and secrets.\n\nAsked \
                  for early by hubot: Added a TLS crate\n";
    assert!(plain.starts_with(asking), "{plain}");
    assert!(!plain.contains("triggered"), "{plain}");
    assert!(
        triggered.starts_with(&format!("{asking}triggered: dependency change\n\n")),
        "{triggered}"
    );
}

#[test]
fn the_earlier_findings_still_open_are_named_by_the_titles_of_the_open_tasks() {
    // Arrange
    let open = [bug(7, "Crash on login", 10)];
    let named = Input {
        earlier: &[7, 9],
        ..input(&[], &open, &[], &[])
    };

    // Act
    let text = brief(&named);

    // Assert
    assert!(
        text.contains(
            "Earlier findings of this lens still open: 2.\n- #7 Crash on login\n- #9\nA finding \
             of yours that one of these already holds is not filed again: report it in \
             `review.findings` as `still_open` with its number, and file only what is new.\n"
        ),
        "{text}"
    );
}
