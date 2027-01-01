use ag_sync_types::model::{Actor, MilestoneStatus, TaskKind, TaskState};

use crate::body::StartWork;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::ClaimDecision;
use crate::domain::milestone::Milestone;
use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::test_support::{held, now, open_task, unheld};
use crate::domain::task::{TaskEntry, TaskStatus};
use crate::domain::work::{Start, Work, check_repository, decide, others_in_progress};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};

fn start(title: &str, takeover: Option<u64>, not_duplicates: &[u64]) -> StartWork {
    StartWork {
        actor: Actor {
            github_id: octocat().github_id,
            github_login: octocat().github_login,
        },
        brief: format!("{title}\n\nThe brief."),
        not_duplicates: not_duplicates.to_vec(),
        repository: "github.com/acme/app".to_owned(),
        session: Some(" studio 3f9c2a ".to_owned()),
        takeover,
        task_number: None,
        title: title.to_owned(),
    }
}

fn work(title: &str, takeover: Option<u64>, not_duplicates: &[u64]) -> Result<Work, Refusal> {
    Work::new(
        &start(title, takeover, not_duplicates),
        SecretHash::of("clm_new"),
        now(),
    )
}

fn key() -> Result<ProjectKey, Refusal> {
    ProjectKey::parse("acme")
}

fn closed(number: u64, title: &str) -> TaskEntry {
    let mut task = open_task(number, title);
    task.status = TaskStatus::Done;
    task.closed_at_ms = Some(TEST_NOW_MS);

    unheld(task)
}

/// Returns the open milestones the start suites file tasks under.
fn relay_milestones() -> [Milestone; 2] {
    [
        milestone(1, "Oven reliability", "Reconnect the oven after a suspend."),
        milestone(2, "Garden planner", "Plant beds on the board."),
    ]
}

#[test]
fn repositories_are_a_host_and_a_path_of_allowed_characters() {
    // Arrange
    let valid = [
        "github.com/acme/app",
        "a/b",
        "git.example.com:8443/team/sub_group/repo.name~1",
        &format!("h/{}", "r".repeat(198)),
    ];

    for repository in valid {
        // Act
        let checked = check_repository(repository);

        // Assert
        assert_eq!(checked, Ok(()), "{repository:?}");
    }
}

#[test]
fn repositories_refuse_schemes_credentials_empty_segments_and_other_lengths() {
    // Arrange
    let invalid = [
        "",
        "ab",
        "github.com",
        "https://github.com/owner/name",
        "user@github.com/owner/name",
        "github.com/owner name",
        "github.com//name",
        "/owner/name",
        "github.com/owner/",
        "github.com/ownér/name",
        &format!("h/{}", "r".repeat(199)),
    ];

    for repository in invalid {
        // Act
        let checked = check_repository(repository);

        // Assert
        assert_eq!(
            checked,
            Err(Refusal::Invalid(
                "repository must be a host, a '/', and a path: 3 to 200 characters of ASCII \
                 letters, digits, '.', '_', '-', '~', ':', and '/', with no empty segment"
                    .to_owned()
            )),
            "{repository:?}"
        );
    }
}

#[test]
fn a_start_validates_every_field_and_asks_for_a_takeover_only_when_naming_one()
-> Result<(), Refusal> {
    // Arrange
    let mut no_login = start("Fix it", None, &[]);
    no_login.actor.github_login = String::new();
    let mut bad_repository = start("Fix it", None, &[]);
    bad_repository.repository = "github.com".to_owned();
    let mut long_session = start("Fix it", None, &[]);
    long_session.session = Some("s".repeat(101));
    let cases = [
        (no_login, "actor.github_login must be 1 to 100 characters"),
        (bad_repository, "repository must be a host"),
        (start(" ", None, &[]), "title must be 1 to 200 characters"),
        (long_session, "session must be at most 100 characters"),
    ];

    // Act
    let plain = work("Fix it", None, &[2])?;
    let takeover = work("Fix it", Some(4), &[])?;
    let refusals: Vec<Result<Work, Refusal>> = cases
        .iter()
        .map(|(request, _)| Work::new(request, SecretHash::of("clm"), now()))
        .collect();

    // Assert
    assert!(
        matches!(&plain.target, crate::domain::work::WorkTarget::Match { not_duplicates, wording }
            if wording.title == "Fix it"
                && wording.brief == "Fix it\n\nThe brief."
                && not_duplicates == &[2])
    );
    assert_eq!(plain.claim.account, octocat());
    assert_eq!(plain.claim.session.as_deref(), Some("studio 3f9c2a"));
    assert!(!plain.claim.takeover);
    assert_eq!(
        takeover.target,
        crate::domain::work::WorkTarget::Takeover(4)
    );
    assert!(takeover.claim.takeover);
    for (refused, (_, expected)) in refusals.iter().zip(cases.iter()) {
        assert!(
            matches!(refused, Err(Refusal::Invalid(message)) if message.starts_with(expected)),
            "{refused:?}"
        );
    }

    Ok(())
}

#[test]
fn a_takeover_claims_the_named_task_under_the_claim_rules() -> Result<(), Refusal> {
    // Arrange
    let stale_at = TEST_NOW_MS - STALE_AFTER_MS - 1;
    let tasks = [
        held(open_task(1, "Unrelated title"), octocat(), TEST_NOW_MS),
        held(open_task(2, "Another title"), hubot(), stale_at),
        unheld(open_task(3, "Third")),
    ];

    // Act
    let own = decide(&work("Fix it", Some(1), &[])?, &key()?, &tasks, &[])?;
    let mut decided = work("Fix it", Some(2), &[])?;
    decided.claim.takeover_decision = true;
    let stale = decide(&decided, &key()?, &tasks, &[])?;
    let unclaimed = decide(&work("Fix it", Some(3), &[])?, &key()?, &tasks, &[])?;

    // Assert
    assert_eq!(
        own,
        Start::Claim {
            decision: ClaimDecision::TakeOver,
            number: 1
        }
    );
    assert_eq!(
        stale,
        Start::Claim {
            decision: ClaimDecision::TakeOver,
            number: 2
        }
    );
    assert_eq!(
        unclaimed,
        Start::Claim {
            decision: ClaimDecision::Fresh,
            number: 3
        }
    );

    Ok(())
}

#[test]
fn a_takeover_of_another_accounts_stale_claim_needs_the_decision() -> Result<(), Refusal> {
    // Arrange
    let stale_at = TEST_NOW_MS - STALE_AFTER_MS - 1;
    let tasks = [held(open_task(1, "Stale elsewhere"), hubot(), stale_at)];
    let milestones = relay_milestones();
    let mut named = work("Fix it", Some(1), &[])?;
    named.claim.takeover = false;

    // Act
    let takeover = decide(&work("Fix it", Some(1), &[])?, &key()?, &tasks, &milestones);
    let explicit = decide(&named, &key()?, &tasks, &milestones);

    // Assert
    assert!(
        matches!(
            takeover,
            Err(Refusal::TaskHeld {
                number: 1,
                state: TaskState::Stale,
                takeover_refused: true,
                needs_decision: true,
                ..
            })
        ),
        "{takeover:?}"
    );
    assert!(
        matches!(explicit, Err(Refusal::TaskInProgress { .. })),
        "{explicit:?}"
    );

    Ok(())
}

#[test]
fn a_takeover_the_claim_rules_refuse_is_work_in_progress() -> Result<(), Refusal> {
    // Arrange
    let tasks = [
        held(open_task(1, "Held elsewhere"), hubot(), TEST_NOW_MS),
        closed(2, "Finished"),
    ];

    // Act
    let milestones = relay_milestones();
    let held_elsewhere = decide(&work("Fix it", Some(1), &[])?, &key()?, &tasks, &milestones);
    let finished = decide(&work("Fix it", Some(2), &[])?, &key()?, &tasks, &[]);
    let missing = decide(&work("Fix it", Some(3), &[])?, &key()?, &tasks, &[]);

    // Assert
    assert!(
        matches!(
            &held_elsewhere,
            Err(Refusal::TaskInProgress { project, task, .. })
                if project == "acme"
                    && task.number == 1
                    && task.state == TaskState::InProgress
                    && task.holder.as_ref().is_some_and(|holder| holder.github_login == "hubot")
        ),
        "{held_elsewhere:?}"
    );
    assert_eq!(
        finished,
        Err(Refusal::TaskClosed {
            by_merge: false,
            number: 2,
            status: TaskStatus::Done
        })
    );
    assert!(
        matches!(
            &missing,
            Err(Refusal::Invalid(message))
                if message == "takeover names #3, which is no task of the project"
        ),
        "{missing:?}"
    );

    Ok(())
}

#[test]
fn a_start_is_refused_with_the_most_similar_held_task() -> Result<(), Refusal> {
    // Arrange
    let stale_at = TEST_NOW_MS - STALE_AFTER_MS - 1;
    let tasks = [
        held(
            open_task(1, "Fix the oven reconnect after a long suspend"),
            hubot(),
            TEST_NOW_MS,
        ),
        held(open_task(2, "Fix the oven reconnect"), octocat(), stale_at),
        unheld(open_task(3, "Fix oven reconnect")),
    ];

    // Act
    let refused = decide(
        &work("Fix the oven reconnect", None, &[])?,
        &key()?,
        &tasks,
        &relay_milestones(),
    );

    // Assert
    assert!(
        matches!(
            &refused,
            Err(Refusal::TaskInProgress { project, task, .. })
                if project == "acme" && task.number == 2 && task.state == TaskState::Stale
        ),
        "{refused:?}"
    );

    Ok(())
}

#[test]
fn a_start_claims_the_most_similar_open_task_or_creates_one() -> Result<(), Refusal> {
    // Arrange
    let tasks = [
        unheld(open_task(1, "Fix the oven reconnect after a long suspend")),
        held(open_task(2, "Fix the oven reconnect"), hubot(), TEST_NOW_MS),
        unheld(open_task(3, "Fix oven reconnect")),
        closed(4, "Fix the oven reconnect"),
        unheld(open_task(5, "Speed up the recipe view")),
    ];
    let title = "Fix the oven reconnect";

    // Act
    let milestones = relay_milestones();
    let claimed = decide(&work(title, None, &[2])?, &key()?, &tasks, &milestones)?;
    let created = decide(
        &work(title, None, &[1, 2, 3])?,
        &key()?,
        &tasks,
        &milestones,
    )?;
    let unrelated = decide(
        &work("Rename the settings page", None, &[])?,
        &key()?,
        &tasks,
        &milestones,
    );

    // Assert
    assert_eq!(
        claimed,
        Start::Claim {
            decision: ClaimDecision::Fresh,
            number: 3
        }
    );
    assert!(matches!(created, Start::Create { milestone: 1, .. }));
    assert_eq!(
        unrelated,
        Err(Refusal::MilestoneRequired {
            project: "acme".to_owned()
        })
    );

    Ok(())
}

#[test]
fn others_in_progress_are_the_latest_active_held_tasks() {
    // Arrange
    let mut open = vec![
        held(open_task(1, "Mine"), octocat(), TEST_NOW_MS),
        unheld(open_task(2, "Unclaimed")),
        held(open_task(3, "Older"), hubot(), TEST_NOW_MS - 10),
        held(open_task(4, "Tied low"), hubot(), TEST_NOW_MS - 5),
        held(open_task(5, "Tied high"), hubot(), TEST_NOW_MS - 5),
    ];
    for number in 6..=30 {
        open.push(held(
            open_task(number, "Old"),
            hubot(),
            TEST_NOW_MS - 1_000 - number,
        ));
    }

    // Act
    let others = others_in_progress(&open, 1, now());

    // Assert
    let numbers: Vec<u64> = others.iter().map(|task| task.number).collect();
    let mut expected = vec![5, 4, 3];
    expected.extend(6..=22);
    assert_eq!(numbers, expected);
    assert!(others.iter().all(|task| task.holder.is_some()));
}

/// Returns an open milestone `number` titled `title` with `goal`.
fn milestone(number: u64, title: &str, goal: &str) -> Milestone {
    Milestone {
        first_claimed_at_ms: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        closed_at_ms: None,
        created_at_ms: TEST_NOW_MS,
        created_by: "octocat".to_owned(),
        depends_on: Vec::new(),
        goal: goal.to_owned(),
        number,
        position: number,
        status: MilestoneStatus::Open,
        title: title.to_owned(),
        updated_at_ms: TEST_NOW_MS,
    }
}

#[test]
fn a_created_task_goes_under_the_closest_open_milestone() -> Result<(), Refusal> {
    // Arrange
    let milestones = relay_milestones();
    let tasks = [unheld(open_task(1, "Speed up the recipe view"))];

    // Act
    let filed = decide(
        &work("Fix the oven reconnect", None, &[])?,
        &key()?,
        &tasks,
        &milestones,
    )?;
    let sync = decide(
        &work("Show the plant beds on the board", None, &[])?,
        &key()?,
        &tasks,
        &milestones,
    )?;

    // Assert
    assert!(matches!(filed, Start::Create { milestone: 1, .. }));
    assert!(matches!(sync, Start::Create { milestone: 2, .. }));

    Ok(())
}

#[test]
fn a_start_that_would_create_a_task_needs_an_open_milestone_that_fits() -> Result<(), Refusal> {
    // Arrange
    let required = Err(Refusal::MilestoneRequired {
        project: "acme".to_owned(),
    });
    let tasks = [unheld(open_task(1, "Speed up the recipe view"))];
    let work = work("Fix the oven reconnect", None, &[])?;
    let unrelated = [milestone(4, "Garden planner", "Plant beds on the board.")];

    // Act
    let without_any = decide(&work, &key()?, &tasks, &[]);
    let without_a_fit = decide(&work, &key()?, &tasks, &unrelated);

    // Assert
    assert_eq!(without_any, required);
    assert_eq!(without_a_fit, required);

    Ok(())
}

#[test]
fn a_refused_start_names_the_held_tasks_milestone_or_that_it_is_missing() -> Result<(), Refusal> {
    // Arrange
    let milestones = [milestone(3, "Oven reliability", "")];
    let mut filed = open_task(1, "Fix the oven reconnect");
    filed.milestone = 3;
    let mut lost = open_task(2, "Held elsewhere");
    lost.milestone = 9;
    let tasks = [
        held(filed, hubot(), TEST_NOW_MS),
        held(lost, hubot(), TEST_NOW_MS),
    ];

    // Act
    let similar = decide(
        &work("Fix the oven reconnect", None, &[])?,
        &key()?,
        &tasks,
        &milestones,
    );
    let takeover = decide(&work("Fix it", Some(2), &[])?, &key()?, &tasks, &milestones);

    // Assert
    assert!(
        matches!(
            &similar,
            Err(Refusal::TaskInProgress { milestone: found, task, .. })
                if found.number == 3 && found.title == "Oven reliability" && task.number == 1
        ),
        "{similar:?}"
    );
    assert_eq!(takeover, Err(Refusal::MilestoneNotFound(9)));

    Ok(())
}

#[test]
fn a_start_ignores_the_words_its_projects_titles_share_but_its_milestone_does_not()
-> Result<(), Refusal> {
    // Arrange
    let milestones = [
        milestone(1, "Oven node hosting", "Every oven node of the plan."),
        milestone(2, "Garden planner", "Plant beds on the board."),
    ];
    let tasks: Vec<TaskEntry> = [
        "retry backoff",
        "drain queue",
        "rotate keys",
        "count peers",
        "trim logs",
        "pin versions",
        "probe health",
        "split shards",
        "cache routes",
        "rename settings later",
    ]
    .iter()
    .zip(1..)
    .map(|(words, number)| unheld(open_task(number, &format!("Oven node: {words}"))))
    .collect();
    let named: Vec<u64> = (1..=9).collect();

    // Act
    let distinct = decide(
        &work("Oven node: rename the settings", None, &named)?,
        &key()?,
        &tasks,
        &milestones,
    )?;
    let created = decide(
        &work("Oven node: answer pings", None, &named)?,
        &key()?,
        &tasks,
        &milestones,
    )?;

    // Assert
    assert_eq!(
        distinct,
        Start::Claim {
            decision: ClaimDecision::Fresh,
            number: 10
        }
    );
    assert!(matches!(created, Start::Create { milestone: 1, .. }));

    Ok(())
}

#[test]
fn a_start_takes_no_research_or_review_by_number_takeover_or_title() -> Result<(), Refusal> {
    // Arrange: each is ready to take and titled as the start asks.
    let title = "Fix the oven reconnect";
    let named = StartWork {
        task_number: Some(1),
        ..start(title, None, &[])
    };
    let milestones = relay_milestones();

    for (kind, name) in [
        (TaskKind::Research, "a research task"),
        (TaskKind::Review, "a review"),
    ] {
        let mut task = open_task(1, title);
        task.kind = kind;
        let tasks = [unheld(task)];

        // Act
        let by_number = decide(
            &Work::new(&named, SecretHash::of("clm_new"), now())?,
            &key()?,
            &tasks,
            &milestones,
        );
        let by_takeover = decide(&work(title, Some(1), &[])?, &key()?, &tasks, &milestones);
        let by_title = decide(&work(title, None, &[])?, &key()?, &tasks, &milestones);

        // Assert
        for (refused, field) in [(by_number, "task_number"), (by_takeover, "takeover")] {
            assert!(
                matches!(
                    &refused,
                    Err(Refusal::Invalid(message))
                        if message.starts_with(&format!("{field} names #1, {name}"))
                ),
                "{refused:?}"
            );
        }
        assert!(
            matches!(by_title, Ok(Start::Create { milestone: 1, .. })),
            "{by_title:?}"
        );
    }

    Ok(())
}

#[test]
fn explicit_task_number_validates_exclusivity_checkpoints_missing_closed_and_held_tasks()
-> Result<(), Refusal> {
    // Arrange
    let explicit = |task_number| StartWork {
        brief: String::new(),
        task_number: Some(task_number),
        title: String::new(),
        ..start("", None, &[])
    };
    let mut with_takeover = explicit(1);
    with_takeover.takeover = Some(2);
    let mut with_not_dup = explicit(1);
    with_not_dup.not_duplicates = vec![2];
    let milestones = relay_milestones();
    let mut checkpoint_task = open_task(1, "Plan work");
    checkpoint_task.kind = TaskKind::Checkpoint;
    let tasks = [
        unheld(checkpoint_task),
        held(open_task(2, "Held work"), hubot(), TEST_NOW_MS),
        closed(3, "Closed work"),
        unheld(open_task(4, "Ready work")),
    ];

    // Act
    let conflict_takeover = Work::new(&with_takeover, SecretHash::of("c"), now());
    let conflict_not_dup = Work::new(&with_not_dup, SecretHash::of("c"), now());
    let work_valid = Work::new(&explicit(4), SecretHash::of("c"), now())?;
    let claimed = decide(&work_valid, &key()?, &tasks, &milestones)?;
    let on_checkpoint = decide(
        &Work::new(&explicit(1), SecretHash::of("c"), now())?,
        &key()?,
        &tasks,
        &milestones,
    );
    let on_held = decide(
        &Work::new(&explicit(2), SecretHash::of("c"), now())?,
        &key()?,
        &tasks,
        &milestones,
    );
    let on_closed = decide(
        &Work::new(&explicit(3), SecretHash::of("c"), now())?,
        &key()?,
        &tasks,
        &milestones,
    );
    let on_missing = decide(
        &Work::new(&explicit(99), SecretHash::of("c"), now())?,
        &key()?,
        &tasks,
        &milestones,
    );

    // Assert
    assert!(matches!(conflict_takeover, Err(Refusal::Invalid(_))));
    assert!(matches!(conflict_not_dup, Err(Refusal::Invalid(_))));
    assert_eq!(work_valid.named_number(), Some(4));
    assert_eq!(
        claimed,
        Start::Claim {
            decision: ClaimDecision::Fresh,
            number: 4
        }
    );
    assert!(matches!(
        on_checkpoint,
        Err(Refusal::Invalid(message)) if message.starts_with("task_number names #1, a checkpoint")
    ));
    assert!(matches!(
        on_held,
        Err(Refusal::TaskInProgress { task, .. }) if task.number == 2
    ));
    assert_eq!(
        on_closed,
        Err(Refusal::TaskClosed {
            by_merge: false,
            number: 3,
            status: TaskStatus::Done
        })
    );
    assert!(matches!(
        on_missing,
        Err(Refusal::Invalid(message)) if message.starts_with("task_number names #99")
    ));

    Ok(())
}

#[test]
fn a_start_that_matches_by_title_names_no_task() -> Result<(), Refusal> {
    // Arrange
    let matching = work("Fix the oven reconnect", None, &[])?;
    let takeover = work("Fix the oven reconnect", Some(3), &[])?;

    // Act
    let matched = matching.named_number();
    let taken = takeover.named_number();

    // Assert
    assert_eq!(matched, None);
    assert_eq!(taken, Some(3));

    Ok(())
}
