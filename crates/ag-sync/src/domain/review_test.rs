use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::limit::REVIEW_STILL_OPEN_MAX;
use ag_sync_types::model::{MemberRole, MilestoneStatus, TaskKind};
use ag_sync_types::review::{
    Finding, Lens, Outcome as FindingOutcome, Proposal, ProposalKind, Report, ReviewSchedule,
    ReviewTask, Schedule, Severity,
};

use crate::domain::account::Account;
use crate::domain::milestone::Milestone;
use crate::domain::refusal::Refusal;
use crate::domain::review::{
    Facts, Outcome, Removal, Request, Requested, Requester, SESSION, advance, apply_preset,
    check_lens, check_request, is_home, lens, needs, new_requested_task, new_task, plan, remove,
    set, skip, still_open,
};
use crate::domain::task::test_support::open_task;
use crate::domain::task::{Finish, Task, TaskStatus};

fn octocat() -> Account {
    Account {
        github_id: 1,
        github_login: "octocat".to_owned(),
    }
}

fn milestone(status: MilestoneStatus) -> Milestone {
    Milestone {
        first_claimed_at_ms: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        closed_at_ms: (status != MilestoneStatus::Open).then_some(3),
        created_at_ms: 1,
        created_by: "octocat".to_owned(),
        depends_on: Vec::new(),
        goal: String::new(),
        number: 3,
        position: 3,
        status,
        title: "Health".to_owned(),
        updated_at_ms: 2,
    }
}

fn schedule(lens: Lens) -> Schedule {
    Schedule {
        enabled: true,
        every_days: 14,
        lens,
        milestone: 3,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories".to_owned(),
        time_box_hours: 4,
    }
}

fn kept(lens: Lens) -> ReviewSchedule {
    ReviewSchedule {
        schedule: Schedule {
            next_due_at_ms: Some(900),
            ..schedule(lens)
        },
        updated_at_ms: 5,
        updated_by: "hubot".to_owned(),
    }
}

#[test]
fn a_lens_is_read_by_its_name() {
    // Act
    let security = lens("security");
    let other = lens("speed");

    // Assert
    assert_eq!(security, Ok(Lens::Security));
    assert_eq!(
        other,
        Err(Refusal::invalid(
            "lens must be one of board, security, structure, docs, design, delivery"
        ))
    );
}

#[test]
fn the_owner_sets_a_new_schedule_that_is_due_at_once() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);

    // Act
    let set = set(
        MemberRole::Owner,
        (&schedule(Lens::Security), Some(&home)),
        None,
        (&octocat(), 9),
    )
    .expect("the owner sets it");

    // Assert
    assert_eq!(set.body.as_deref(), Some("security"));
    assert_eq!(set.schedule.schedule, schedule(Lens::Security));
    assert_eq!(set.schedule.updated_by, "octocat");
    assert_eq!(set.schedule.updated_at_ms, 9);
}

#[test]
fn a_changed_schedule_keeps_its_due_time_and_the_same_one_changes_nothing() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);
    let current = kept(Lens::Security);
    let changed = Schedule {
        every_days: 30,
        next_due_at_ms: Some(1),
        ..schedule(Lens::Security)
    };
    let same = schedule(Lens::Security);

    // Act
    let edit = set(
        MemberRole::Owner,
        (&changed, Some(&home)),
        Some(&current),
        (&octocat(), 9),
    )
    .expect("the owner changes it");
    let unchanged = set(
        MemberRole::Owner,
        (&same, Some(&home)),
        Some(&current),
        (&octocat(), 9),
    )
    .expect("the owner sets it again");

    // Assert
    assert_eq!(edit.body.as_deref(), Some("security"));
    assert_eq!(edit.schedule.schedule.every_days, 30);
    assert_eq!(edit.schedule.schedule.next_due_at_ms, Some(900));
    assert_eq!(unchanged.body, None);
    assert_eq!(unchanged.schedule, current);
}

#[test]
fn setting_refuses_a_member_a_schedule_out_of_limits_and_a_bad_home() {
    // Arrange
    let open = milestone(MilestoneStatus::Open);
    let done = milestone(MilestoneStatus::Done);
    let outside = Schedule {
        every_days: 0,
        ..schedule(Lens::Docs)
    };
    let docs = schedule(Lens::Docs);
    let run = |role, schedule, home| set(role, (schedule, home), None, (&octocat(), 9));

    // Act
    let member = run(MemberRole::Member, &docs, Some(&open));
    let invalid = run(MemberRole::Owner, &outside, Some(&open));
    let missing = run(MemberRole::Owner, &docs, None);
    let closed = run(MemberRole::Owner, &docs, Some(&done));

    // Assert
    assert_eq!(member, Err(Refusal::NotOwner));
    assert!(matches!(invalid, Err(Refusal::Invalid(text)) if text.starts_with("every_days")));
    assert_eq!(missing, Err(Refusal::MilestoneNotFound(3)));
    assert_eq!(
        closed,
        Err(Refusal::MilestoneClosed {
            number: 3,
            status: MilestoneStatus::Done
        })
    );
}

#[test]
fn removing_names_the_lens_and_the_home_and_refuses_a_member() {
    // Arrange
    let current = kept(Lens::Design);

    // Act
    let removed = remove(MemberRole::Owner, Some(&current));
    let none = remove(MemberRole::Owner, None);
    let member = remove(MemberRole::Member, Some(&current));

    // Assert
    assert_eq!(
        removed,
        Ok(Some(Removal {
            body: "design".to_owned(),
            milestone: 3
        }))
    );
    assert_eq!(none, Ok(None));
    assert_eq!(member, Err(Refusal::NotOwner));
}

#[test]
fn the_preset_adds_the_lenses_the_project_lacks_in_order() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);
    let current = [kept(Lens::Security), kept(Lens::Docs)];

    // Act
    let added = apply_preset(
        MemberRole::Owner,
        (3, Some(&home)),
        &current,
        (&octocat(), 9),
    )
    .expect("the owner presets");
    let nothing = apply_preset(
        MemberRole::Owner,
        (3, Some(&home)),
        &Lens::ALL.map(kept),
        (&octocat(), 9),
    )
    .expect("the owner presets");

    // Assert
    let lenses: Vec<Lens> = added.iter().map(|added| added.schedule.lens).collect();
    assert_eq!(
        lenses,
        [Lens::Board, Lens::Structure, Lens::Design, Lens::Delivery]
    );
    assert!(added.iter().all(|added| added.schedule.milestone == 3
        && added.schedule.enabled
        && added.schedule.next_due_at_ms.is_none()
        && added.updated_by == "octocat"
        && added.updated_at_ms == 9));
    assert_eq!(nothing, []);
}

#[test]
fn the_preset_refuses_a_member_and_a_milestone_that_cannot_be_a_home() {
    // Arrange
    let open = milestone(MilestoneStatus::Open);
    let canceled = milestone(MilestoneStatus::Canceled);
    let run = |role, home| apply_preset(role, (3, home), &[], (&octocat(), 9));

    // Act
    let member = run(MemberRole::Member, Some(&open));
    let missing = run(MemberRole::Owner, None);
    let closed = run(MemberRole::Owner, Some(&canceled));

    // Assert
    assert_eq!(member, Err(Refusal::NotOwner));
    assert_eq!(missing, Err(Refusal::MilestoneNotFound(3)));
    assert_eq!(
        closed,
        Err(Refusal::MilestoneClosed {
            number: 3,
            status: MilestoneStatus::Canceled
        })
    );
}

#[test]
fn only_an_enabled_schedule_makes_its_milestone_a_home() {
    // Arrange
    let mut disabled = kept(Lens::Docs);
    disabled.schedule.enabled = false;
    let schedules = [disabled, kept(Lens::Security)];

    // Act
    let home = is_home(&schedules, 3);
    let other = is_home(&schedules, 4);
    let only_disabled = is_home(&schedules[..1], 3);

    // Assert
    assert!(home);
    assert!(!other);
    assert!(!only_disabled);
}

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

#[test]
fn a_due_schedule_of_a_review_lens_with_an_open_home_files_a_review() {
    // Arrange
    let never = ReviewSchedule {
        schedule: schedule(Lens::Security),
        ..kept(Lens::Security)
    };
    let home = milestone(MilestoneStatus::Open);

    // Act
    let never_scheduled = skip(Some(&never), false, Some(&home), 10);
    let came = skip(Some(&kept(Lens::Docs)), false, Some(&home), 900);

    // Assert
    assert_eq!(never_scheduled, None);
    assert_eq!(came, None);
}

#[test]
fn a_review_is_skipped_for_what_stands_in_its_way_and_the_board_is_computed() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);
    let closed = milestone(MilestoneStatus::Done);
    let mut disabled = kept(Lens::Docs);
    disabled.schedule.enabled = false;

    // Act
    let none = skip(None, false, Some(&home), 1_000);
    let early = skip(Some(&kept(Lens::Docs)), false, Some(&home), 899);
    let off = skip(Some(&disabled), false, Some(&home), 1_000);
    let board = skip(Some(&kept(Lens::Board)), false, Some(&home), 1_000);
    let open = skip(Some(&kept(Lens::Docs)), true, Some(&home), 1_000);
    let done = skip(Some(&kept(Lens::Docs)), false, Some(&closed), 1_000);
    let missing = skip(Some(&kept(Lens::Docs)), false, None, 1_000);
    let board_open = skip(Some(&kept(Lens::Board)), true, None, 1_000);

    // Assert
    assert_eq!(none, Some(Outcome::NotDue));
    assert_eq!(early, Some(Outcome::NotDue));
    assert_eq!(off, Some(Outcome::NotDue));
    assert_eq!(board, Some(Outcome::Computed));
    assert_eq!(open, Some(Outcome::OpenReview));
    assert_eq!(done, Some(Outcome::HomeClosed));
    assert_eq!(missing, Some(Outcome::HomeClosed));
    assert_eq!(board_open, Some(Outcome::Computed));
}

#[test]
fn the_next_review_counts_from_now_and_keeps_the_rest_of_the_schedule() {
    // Arrange
    let before = kept(Lens::Security);

    // Act
    let moved = advance(&before, 5 * DAY_MS);

    // Assert
    assert_eq!(moved.schedule.next_due_at_ms, Some(19 * DAY_MS));
    assert_eq!(
        ReviewSchedule {
            schedule: Schedule {
                next_due_at_ms: before.schedule.next_due_at_ms,
                ..moved.schedule
            },
            ..moved
        },
        before
    );
}

#[test]
fn a_review_is_filed_by_the_owner_in_the_home_milestone_with_its_point_and_box() {
    // Arrange
    let request = Request {
        board: None,
        brief: "Scope  and delta".to_owned(),
        since_ms: 5,
        since_seq: 9,
    };

    // Act
    let task = new_task((&kept(Lens::Structure), 7), &request, 1_000);
    let too_long = new_task(
        (&kept(Lens::Structure), 7),
        &Request {
            board: None,
            brief: "x".repeat(4_001),
            ..request
        },
        1_000,
    );

    // Assert
    let task = task.expect("a task");
    assert_eq!(task.draft.title, "Structure review");
    assert_eq!(task.draft.milestone, 3);
    assert_eq!(task.creator.github_id, 7);
    assert_eq!(task.creator.github_login, "hubot");
    assert_eq!(
        task.kind.review,
        Some(ReviewTask {
            lens: Lens::Structure,
            since_ms: 5,
            since_seq: 9,
            time_box_hours: 4,
        })
    );
    assert_eq!(task.kind.kind, TaskKind::Review);
    assert_eq!(task.session.as_deref(), Some(SESSION));
    assert_eq!(task.claim, None);
    assert_eq!(task.staleness.now_ms, 1_000);
    assert_eq!(
        task.draft.human_input.map(|input| input.level),
        Some(ag_sync_types::human_input::Level::None)
    );
    assert!(matches!(too_long, Err(Refusal::Invalid(_))), "{too_long:?}");
}

#[test]
fn each_lens_titles_its_review_with_its_name_in_capitals() {
    // Act
    let titles: Vec<String> = Lens::ALL
        .into_iter()
        .map(|lens| {
            new_task(
                (&kept(lens), 1),
                &Request {
                    board: None,
                    brief: String::new(),
                    since_ms: 0,
                    since_seq: 0,
                },
                0,
            )
            .map_or_else(|_| String::new(), |task| task.draft.title)
        })
        .collect();

    // Assert
    assert_eq!(
        titles,
        [
            "Board review",
            "Security review",
            "Structure review",
            "Docs review",
            "Design review",
            "Delivery review"
        ]
    );
}

/// Returns the open review `number` of the security lens that `octocat`
/// created in milestone 3.
fn review_task(number: u64) -> Task {
    Task {
        kind: TaskKind::Review,
        milestone: 3,
        review: Some(ReviewTask {
            lens: Lens::Security,
            since_ms: 0,
            since_seq: 0,
            time_box_hours: 4,
        }),
        ..open_task(number, "Security review")
    }
}

fn finding(outcome: FindingOutcome) -> Finding {
    Finding {
        outcome,
        severity: Severity::Medium,
        title: "A finding".to_owned(),
    }
}

fn proposal(kind: ProposalKind, milestone: Option<u64>) -> Proposal {
    Proposal {
        kind,
        milestone,
        severity: Severity::High,
        text: "Do it\nand say why".to_owned(),
        title: "Do it".to_owned(),
    }
}

/// Returns facts in which tasks 8 to 10 follow the review up, 9 done and 10
/// canceled, task 5 is open, task 6 done, and milestone 4 is open and 2 is
/// canceled.
fn facts() -> Facts {
    Facts {
        milestones: BTreeMap::from([
            (
                4,
                Milestone {
                    number: 4,
                    ..milestone(MilestoneStatus::Open)
                },
            ),
            (
                2,
                Milestone {
                    number: 2,
                    ..milestone(MilestoneStatus::Canceled)
                },
            ),
        ]),
        produced: vec![
            (8, TaskStatus::Open),
            (9, TaskStatus::Done),
            (10, TaskStatus::Canceled),
        ],
        statuses: BTreeMap::from([(5, TaskStatus::Open), (6, TaskStatus::Done)]),
    }
}

#[test]
fn a_report_needs_the_tasks_and_milestones_it_names() {
    // Arrange
    let report = Report {
        findings: vec![
            finding(FindingOutcome::Filed(8)),
            finding(FindingOutcome::StillOpen(5)),
            finding(FindingOutcome::StillOpen(6)),
            finding(FindingOutcome::StillOpen(5)),
        ],
        proposals: vec![
            proposal(ProposalKind::NewMilestone, None),
            proposal(ProposalKind::Cancel, Some(4)),
            proposal(ProposalKind::Reorder, Some(4)),
        ],
        ..Report::default()
    };

    // Act
    let needs = needs(&report);

    // Assert
    assert_eq!(needs.tasks, BTreeSet::from([5, 6]));
    assert_eq!(needs.milestones, BTreeSet::from([4]));
}

#[test]
fn finishing_a_review_plans_one_decision_for_each_proposal_made_by_its_creator() {
    // Arrange
    let report = Report {
        findings: vec![
            finding(FindingOutcome::Filed(8)),
            finding(FindingOutcome::StillOpen(5)),
            finding(FindingOutcome::Proposed(1)),
        ],
        proposals: vec![
            proposal(ProposalKind::NewMilestone, None),
            proposal(ProposalKind::Cancel, Some(4)),
        ],
        ..Report::default()
    };

    // Act
    let plan = plan(&review_task(7), &report, &facts(), 1_234).expect("a plan");

    // Assert
    assert_eq!(plan.lens, Lens::Security);
    assert_eq!(plan.proposals.len(), 2, "{:?}", plan.proposals);
    let (home, concerned) = (&plan.proposals[0], &plan.proposals[1]);
    assert_eq!(
        home.draft.milestone, 3,
        "a new milestone goes in the review's own"
    );
    assert_eq!(concerned.draft.milestone, 4);
    assert_eq!(home.draft.title, "Do it");
    assert_eq!(
        home.draft.brief,
        "Proposed by review #7 of the security lens: new milestone.\n\nDo it\nand say why"
    );
    assert_eq!(
        concerned.draft.brief,
        "Proposed by review #7 of the security lens: cancel.\n\nDo it\nand say why"
    );
    for decision in &plan.proposals {
        assert_eq!(decision.kind.kind, TaskKind::Checkpoint);
        assert_eq!(decision.follows_up, Some(7));
        assert_eq!(decision.creator, octocat());
        assert_eq!(decision.session.as_deref(), Some(SESSION));
        assert_eq!(decision.claim, None);
        assert_eq!(decision.depends_on, Vec::<u64>::new());
        assert_eq!(decision.staleness.now_ms, 1_234);
        assert_eq!(
            decision.draft.human_input,
            Some(Forecast {
                kind: Some(Kind::Decision),
                level: Level::Required,
                what: Some(
                    if decision.draft.milestone == 3 {
                        "Decide whether to create the proposed milestone"
                    } else {
                        "Decide whether to cancel as proposed"
                    }
                    .to_owned()
                ),
                topic: None,
                when: Some(When::BeforeStart),
            })
        );
    }
}

#[test]
fn a_report_is_checked_against_the_tasks_and_milestones_of_the_project() {
    // Arrange
    let finding_of = |outcome| Report {
        findings: vec![finding(outcome)],
        ..Report::default()
    };
    let proposing = |milestone| Report {
        proposals: vec![proposal(ProposalKind::Priority, Some(milestone))],
        ..Report::default()
    };
    let text = |report: &Report| match plan(&review_task(7), report, &facts(), 1) {
        Err(Refusal::Invalid(text)) => text,
        other => format!("{other:?}"),
    };

    // Act
    let unrelated = text(&finding_of(FindingOutcome::Filed(5)));
    let done = plan(
        &review_task(7),
        &finding_of(FindingOutcome::Filed(9)),
        &facts(),
        1,
    );
    let canceled = text(&finding_of(FindingOutcome::Filed(10)));
    let closed = text(&finding_of(FindingOutcome::StillOpen(6)));
    let missing = text(&finding_of(FindingOutcome::StillOpen(99)));
    let canceled_milestone = plan(&review_task(7), &proposing(2), &facts(), 1);
    let missing_milestone = plan(&review_task(7), &proposing(77), &facts(), 1);

    // Assert
    assert_eq!(
        unrelated,
        "review.findings: finding 1 is filed as #5, which must follow up review #7 and be open or \
         done: file it with follows_up=7 while you hold the review"
    );
    assert!(
        done.is_ok(),
        "a finding fixed during the review stays in its record: {done:?}"
    );
    assert!(canceled.contains("filed as #10"), "{canceled}");
    assert_eq!(
        closed,
        "review.findings: finding 1 is still open as #6, which must be an open task of this \
         project"
    );
    assert!(missing.contains("still open as #99"), "{missing}");
    assert!(
        matches!(canceled_milestone, Err(Refusal::Invalid(_))),
        "{canceled_milestone:?}"
    );
    assert!(
        matches!(missing_milestone, Err(Refusal::Invalid(_))),
        "{missing_milestone:?}"
    );
}

#[test]
fn a_review_without_a_lens_or_a_creator_plans_nothing() {
    // Arrange
    let no_lens = Task {
        review: None,
        ..review_task(7)
    };
    let no_creator = Task {
        created_by_github_id: None,
        decided_seq: None,
        ..review_task(7)
    };
    let proposing = Report {
        proposals: vec![proposal(ProposalKind::NewMilestone, None)],
        ..Report::default()
    };

    // Act
    let lensless = plan(&no_lens, &Report::default(), &facts(), 1);
    let anonymous = plan(&no_creator, &proposing, &facts(), 1);
    let text_too_long = plan(
        &review_task(7),
        &Report {
            proposals: vec![Proposal {
                text: "x".repeat(4_001),
                ..proposal(ProposalKind::NewMilestone, None)
            }],
            ..Report::default()
        },
        &facts(),
        1,
    );

    // Assert
    assert!(
        matches!(&lensless, Err(Refusal::Invalid(text)) if text == "review must name a lens"),
        "{lensless:?}"
    );
    assert!(
        matches!(&anonymous, Err(Refusal::Invalid(text)) if text.contains("no creator")),
        "{anonymous:?}"
    );
    assert!(
        matches!(text_too_long, Err(Refusal::Invalid(_))),
        "{text_too_long:?}"
    );
}

#[test]
fn what_stays_open_is_what_earlier_findings_left_and_this_review_did_not_report() {
    // Arrange
    let earlier = BTreeSet::from([3, 5, 8]);
    let report = Report {
        findings: vec![
            finding(FindingOutcome::StillOpen(5)),
            finding(FindingOutcome::Filed(8)),
            finding(FindingOutcome::Proposed(3)),
        ],
        ..Report::default()
    };
    let many: BTreeSet<u64> = (1..=150).collect();

    // Act
    let left = still_open(&earlier, &report);
    let all = still_open(&earlier, &Report::default());
    let capped = still_open(&many, &Report::default());

    // Assert
    assert_eq!(left, [3]);
    assert_eq!(all, [3, 5, 8]);
    assert_eq!(capped.len(), REVIEW_STILL_OPEN_MAX);
    assert_eq!(capped.first(), Some(&1));
}

#[test]
fn only_a_review_takes_a_report_when_it_finishes() {
    // Arrange
    let finish = Finish::new("Reviewed", None).expect("a finish");
    let with = finish.clone().with_review(Some(Report::default()));

    // Act
    let review_without = finish.check_review(&review_task(7));
    let review_with = with.check_review(&review_task(7));
    let plain_with = with.check_review(&open_task(1, "Plain"));
    let plain_without = finish.check_review(&open_task(1, "Plain"));

    // Assert
    assert!(matches!(review_without, Err(Refusal::Invalid(_))));
    assert_eq!(review_with, Ok(Some(Report::default())));
    assert!(matches!(plain_with, Err(Refusal::Invalid(_))));
    assert_eq!(plain_without, Ok(None));
}

#[test]
fn only_a_lens_with_an_enabled_schedule_is_asked_for() {
    // Arrange
    let mut disabled = kept(Lens::Docs);
    disabled.schedule.enabled = false;
    let docs = kept(Lens::Docs);
    let board_schedule = kept(Lens::Board);

    // Act
    let board = check_lens(Lens::Board, Some(&board_schedule.schedule));
    let none = check_lens(Lens::Docs, None);
    let off = check_lens(Lens::Docs, Some(&disabled.schedule));
    let on = check_lens(Lens::Docs, Some(&docs.schedule));

    // Assert
    assert_eq!(
        board,
        Err(Refusal::invalid(
            "lens board is computed by Sync and takes no review to ask for"
        ))
    );
    let unscheduled = Err(Refusal::invalid(
        "lens docs has no enabled review schedule, so no review is asked for; the project's owner \
         sets one",
    ));
    assert_eq!(none, unscheduled);
    assert_eq!(off, unscheduled);
    assert_eq!(on, Ok(&docs.schedule));
}

#[test]
fn a_request_names_the_open_review_or_needs_an_open_home() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);
    let closed = milestone(MilestoneStatus::Canceled);
    let current = kept(Lens::Security).schedule;

    // Act
    let files = check_request(Lens::Security, Some(&current), None, Some(&home));
    let open = check_request(Lens::Security, Some(&current), Some(14), Some(&closed));
    let done = check_request(Lens::Security, Some(&current), None, Some(&closed));
    let missing = check_request(Lens::Security, Some(&current), None, None);
    let board = check_request(Lens::Board, None, None, Some(&home));

    // Assert
    assert_eq!(files, Ok(None));
    assert_eq!(open, Ok(Some(Requested::Open(14))));
    assert_eq!(
        done,
        Err(Refusal::MilestoneClosed {
            number: 3,
            status: MilestoneStatus::Canceled,
        })
    );
    assert_eq!(missing, Err(Refusal::MilestoneNotFound(3)));
    assert!(matches!(board, Err(Refusal::Invalid(_))), "{board:?}");
}

#[test]
fn a_review_asked_for_is_filed_by_the_owner_and_its_event_names_who_asked_and_why() {
    // Arrange
    let requester = Requester {
        account: Account {
            github_id: 9,
            github_login: "mona".to_owned(),
        },
        reason: "A new crate".to_owned(),
    };
    let request = Request {
        board: None,
        brief: "Scope".to_owned(),
        since_ms: 5,
        since_seq: 9,
    };

    // Act
    let asked = new_requested_task((&kept(Lens::Security), 7), &requester, &request, 1_000);
    let due = new_task((&kept(Lens::Security), 7), &request, 1_000);

    // Assert
    let asked = asked.expect("a task");
    assert_eq!(asked.creator.github_id, 7);
    assert_eq!(asked.session.as_deref(), Some(SESSION));
    assert_eq!(asked.kind.kind, TaskKind::Review);
    assert_eq!(
        asked.event_body().as_deref(),
        Some("requested early by mona: A new crate")
    );
    assert_eq!(due.expect("a task").event_body(), None);
}
