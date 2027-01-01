//! Acceptance criteria: a task and a milestone keep 0 to 10 of them, in
//! order, from their creation through every read, and an open one replaces
//! the whole list, logged once like a change of its brief or goal.

use std::future::Future;
use std::pin::Pin;

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind};

use super::support_test::{
    TestResult, admin, at, claim, key, new_milestone, new_task, seed, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::milestone::MilestoneEdit;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange};
use crate::service::test_support::octocat;
use crate::store::{
    MilestoneLimits, NewMilestone, NewTask, PlannedTask, Status, StatusLimits, Store,
};

/// Returns `criteria` as owned text.
fn list(criteria: &[&str]) -> Vec<String> {
    criteria
        .iter()
        .map(|criterion| (*criterion).to_owned())
        .collect()
}

/// Returns `octocat`'s new task titled `title` with `criteria`, filed under
/// M1.
fn task_with(title: &str, criteria: &[&str]) -> TestResult<NewTask> {
    let task = new_task(title)?;

    Ok(NewTask {
        draft: task.draft.clone().with_criteria(&list(criteria))?,
        ..task
    })
}

/// Returns `octocat`'s new milestone titled `title` with `criteria`.
fn milestone_with(title: &str, criteria: &[&str]) -> TestResult<NewMilestone> {
    let milestone = new_milestone(title)?;

    Ok(NewMilestone {
        draft: milestone.draft.clone().with_criteria(&list(criteria))?,
        ..milestone
    })
}

/// Corrects task `number` to `criteria`, with the title and brief given, and
/// returns the criteria the task keeps.
fn correct<'a>(
    store: &'a dyn Store,
    number: u64,
    (title, brief): (Option<&'a str>, Option<&'a str>),
    criteria: Option<&'a [&'a str]>,
) -> Pin<Box<dyn Future<Output = Result<Vec<String>, SyncError>> + 'a>> {
    Box::pin(async move {
        let criteria = criteria.map(list);
        let request = EditRequest::new(title, brief, criteria.as_deref(), None, None)
            .map_err(Refusal::Invalid)?;
        let entry = store
            .edit_task(&key()?, number, request, &admin(), None, TEST_NOW_MS)
            .await?;

        Ok(entry.entry.task.acceptance_criteria)
    })
}

/// Returns the kind and body of the events that name task `number`, after
/// its creation.
async fn task_events(
    store: &dyn Store,
    number: u64,
) -> TestResult<Vec<(EventKind, Option<String>)>> {
    let view = store.task(&key()?, number, None).await?;

    Ok(view
        .events
        .into_iter()
        .skip(1)
        .map(|event| (event.kind, event.body))
        .collect())
}

/// Returns the kind and body of the events that name milestone `number`,
/// after its creation.
async fn milestone_events(
    store: &dyn Store,
    number: u64,
) -> TestResult<Vec<(EventKind, Option<String>)>> {
    let view = store
        .milestone(&key()?, number, MilestoneLimits::ANSWER, at(0))
        .await?;

    Ok(view
        .events
        .into_iter()
        .skip(1)
        .map(|event| (event.kind, event.body))
        .collect())
}

pub(crate) async fn a_task_and_a_milestone_keep_their_criteria_in_order_from_creation(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let ten = [
        "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
    ];
    let order = ["Docs match", "Tests pass", "A page shows it"];

    // Act
    for new in [
        milestone_with("Oven", &order)?,
        new_milestone("Plain")?,
        milestone_with("Full", &ten)?,
    ] {
        store.create_milestone(&key()?, new).await?;
    }
    let created = store
        .create_task(&key()?, task_with("Ordered", &order)?)
        .await?
        .value;
    store.create_task(&key()?, task_with("Full", &ten)?).await?;
    store.create_task(&key()?, new_task("Plain")?).await?;
    let planned = store
        .create_tasks(
            &key()?,
            vec![
                PlannedTask {
                    depends_on_new: Vec::new(),
                    task: task_with("Planned", &["It works"])?,
                },
                PlannedTask {
                    depends_on_new: Vec::new(),
                    task: new_task("Planned plain")?,
                },
            ],
        )
        .await?
        .value;
    let mut tasks = Vec::new();
    for number in 1..=5 {
        let view = store.task(&key()?, number, None).await?;
        tasks.push((
            view.entry.task.acceptance_criteria,
            view.milestone.acceptance_criteria,
            view.entry.task.criteria_confirmed,
        ));
    }
    let milestones = store.milestones(&key()?).await?;
    let viewed = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(0))
        .await?;

    // Assert
    assert_eq!(created.task.acceptance_criteria, order);
    let held: Vec<Vec<String>> = tasks
        .iter()
        .map(|(criteria, ..)| criteria.clone())
        .collect();
    assert_eq!(
        held,
        [
            list(&order),
            list(&ten),
            Vec::new(),
            list(&["It works"]),
            Vec::new()
        ]
    );
    assert_eq!(tasks[0].1, order);
    let planned: Vec<Vec<String>> = planned
        .iter()
        .map(|entry| entry.task.acceptance_criteria.clone())
        .collect();
    assert_eq!(planned, [list(&["It works"]), Vec::new()]);
    let listed: Vec<Vec<String>> = milestones
        .iter()
        .map(|milestone| milestone.acceptance_criteria.clone())
        .collect();
    assert_eq!(listed, [list(&order), Vec::new(), list(&ten)]);
    assert_eq!(viewed.entry.milestone.acceptance_criteria, order);
    for confirmed in tasks.iter().map(|(.., confirmed)| *confirmed).chain(
        milestones
            .iter()
            .map(|milestone| milestone.criteria_confirmed),
    ) {
        assert!(!confirmed, "nothing confirms a criterion at creation");
    }
    assert!(
        task_events(store, 1).await?.is_empty(),
        "creating with criteria appends `task_created` alone"
    );
    assert!(
        milestone_events(store, 1)
            .await?
            .iter()
            .all(|(kind, _)| *kind == EventKind::TaskCreated),
        "creating a milestone with criteria appends `milestone_created` alone"
    );

    Ok(())
}

pub(crate) async fn a_tasks_criteria_are_replaced_whole_while_open_and_logged_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(&key()?, task_with("Criteria", &["One", "Two"])?)
        .await?;
    store
        .create_task(&key()?, task_with("Closing", &["Gone"])?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;

    // Act
    let replaced = correct(store, 1, (None, None), Some(&["Three"])).await?;
    let same = correct(store, 1, (None, None), Some(&["Three"])).await?;
    let reordered = correct(store, 1, (None, None), Some(&["B", "A"])).await?;
    let with_brief = correct(store, 1, (None, Some("Goal.")), Some(&["C"])).await?;
    let all = correct(
        store,
        1,
        (Some("Renamed"), Some("Other goal.")),
        Some(&["D", "E"]),
    )
    .await?;
    let kept = correct(store, 1, (Some("Renamed again"), None), None).await?;
    let cleared = correct(store, 1, (None, None), Some(&[])).await?;
    store
        .finish_task(
            &key()?,
            2,
            SecretHash::of("clm_2"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    let closed = correct(store, 2, (None, None), Some(&["Late"])).await;
    let closed_with_brief = correct(store, 2, (None, Some("Late")), Some(&["Late"])).await;
    let renamed = correct(store, 2, (Some("Renamed closed"), None), Some(&["Gone"])).await?;
    let missing = correct(store, 3, (None, None), Some(&["Ghost"])).await;

    // Assert
    assert_eq!(replaced, ["Three"]);
    assert_eq!(same, ["Three"]);
    assert_eq!(reordered, ["B", "A"]);
    assert_eq!(with_brief, ["C"]);
    assert_eq!(all, ["D", "E"]);
    assert_eq!(kept, ["D", "E"], "naming no list keeps the list");
    assert_eq!(cleared, Vec::<String>::new());
    assert_eq!(
        task_events(store, 1).await?,
        [
            (
                EventKind::TaskEdited,
                Some("acceptance criteria".to_owned())
            ),
            (
                EventKind::TaskEdited,
                Some("acceptance criteria".to_owned())
            ),
            (
                EventKind::TaskEdited,
                Some("brief and acceptance criteria".to_owned())
            ),
            (
                EventKind::TaskEdited,
                Some("title, brief, and acceptance criteria, title was \"Criteria\"".to_owned())
            ),
            (
                EventKind::TaskEdited,
                Some("title, was \"Renamed\"".to_owned())
            ),
            (
                EventKind::TaskEdited,
                Some("acceptance criteria".to_owned())
            ),
        ],
        "naming the list the task has appends nothing"
    );
    for refusal in [closed, closed_with_brief] {
        assert!(
            matches!(
                &refusal,
                Err(SyncError::Refused(Refusal::Invalid(message)))
                    if message.contains("acceptance_criteria can change only while a task is open")
            ),
            "{refusal:?}"
        );
    }
    assert_eq!(renamed, ["Gone"], "a closed task's list is final");
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(3)))),
        "{missing:?}"
    );

    Ok(())
}

/// Returns the edit of a milestone to `criteria`.
fn edit(criteria: Option<&[&str]>) -> Result<MilestoneEdit, Refusal> {
    let criteria = criteria.map(list);

    MilestoneEdit::new((None, None, criteria.as_deref()))
}

pub(crate) async fn a_milestones_criteria_are_replaced_whole_while_open_and_logged_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_milestone(&key()?, milestone_with("Oven", &["One", "Two"])?)
        .await?;
    let at_ms = |offset| TEST_NOW_MS + offset;

    // Act
    let replaced = store
        .edit_milestone(&key()?, 1, edit(Some(&["Three"]))?, &admin(), at_ms(1))
        .await?;
    let same = store
        .edit_milestone(&key()?, 1, edit(Some(&["Three"]))?, &admin(), at_ms(2))
        .await?;
    let second = store
        .edit_milestone(&key()?, 1, edit(Some(&["B", "A"]))?, &admin(), at_ms(3))
        .await?;
    let cleared = store
        .edit_milestone(&key()?, 1, edit(Some(&[]))?, &admin(), at_ms(4))
        .await?;

    // Assert
    assert_eq!(replaced.acceptance_criteria, ["Three"]);
    assert_eq!(replaced.updated_at_ms, at_ms(1));
    assert_eq!(
        same.updated_at_ms,
        at_ms(1),
        "the same list changes nothing"
    );
    assert_eq!(second.acceptance_criteria, ["B", "A"]);
    assert_eq!(cleared.acceptance_criteria, Vec::<String>::new());
    assert_eq!(
        milestone_events(store, 1).await?,
        [
            (EventKind::MilestoneEdited, None),
            (EventKind::MilestoneEdited, None),
            (EventKind::MilestoneEdited, None),
        ],
        "one `milestone_edited` per change of the list"
    );

    Ok(())
}

pub(crate) async fn a_closed_milestone_takes_no_criteria_until_it_is_reopened(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_milestone(&key()?, milestone_with("Oven", &["One"])?)
        .await?;
    let at_ms = |offset| TEST_NOW_MS + offset;
    store
        .close_milestone(
            &key()?,
            1,
            (MilestoneStatus::Done, None),
            &admin(),
            at_ms(1),
        )
        .await?;

    // Act
    let closed = store
        .edit_milestone(&key()?, 1, edit(Some(&["Late"]))?, &admin(), at_ms(2))
        .await;
    let reopened = store
        .reopen_milestone(&key()?, 1, &admin(), at_ms(3))
        .await?;
    let again = store
        .edit_milestone(&key()?, 1, edit(Some(&["Late"]))?, &admin(), at_ms(4))
        .await?;
    let elsewhere = store
        .edit_milestone(&key()?, 9, edit(Some(&["Ghost"]))?, &admin(), at_ms(5))
        .await;

    // Assert
    assert!(
        matches!(
            closed,
            Err(SyncError::Refused(Refusal::MilestoneClosed {
                number: 1,
                status: MilestoneStatus::Done,
            }))
        ),
        "{closed:?}"
    );
    assert_eq!(reopened.acceptance_criteria, ["One"]);
    assert!(!reopened.criteria_confirmed);
    assert_eq!(again.acceptance_criteria, ["Late"]);
    assert!(
        matches!(
            elsewhere,
            Err(SyncError::Refused(Refusal::MilestoneNotFound(9)))
        ),
        "{elsewhere:?}"
    );
    assert_eq!(
        milestone_events(store, 1).await?,
        [
            (EventKind::MilestoneDone, None),
            (EventKind::MilestoneReopened, None),
            (EventKind::MilestoneEdited, None),
        ]
    );

    Ok(())
}

/// Finishes task `number` with `criteria_met`, as the holder of the claim
/// `clm_<number>`.
async fn finish_met(
    store: &dyn Store,
    number: u64,
    criteria_met: Option<&[u64]>,
) -> Result<crate::domain::task::TaskEntry, SyncError> {
    let finish = Finish {
        criteria_met: criteria_met.map(<[u64]>::to_vec),
        nothing_needed: number == 4,
        ..Finish::new("Done", None)?
    };

    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            &octocat(),
            finish,
            TEST_NOW_MS,
        )
        .await
        .map(|closed| closed.entry)
}

/// Closes milestone `number` as `status` with `criteria_met`.
async fn close(
    store: &dyn Store,
    number: u64,
    status: MilestoneStatus,
    criteria_met: Option<&[u64]>,
) -> Result<crate::domain::milestone::Milestone, SyncError> {
    store
        .close_milestone(
            &key()?,
            number,
            (status, criteria_met),
            &admin(),
            TEST_NOW_MS,
        )
        .await
}

/// Returns the message of the refusal in `outcome`, which must be one.
fn refusal<T: std::fmt::Debug>(outcome: Result<T, SyncError>) -> String {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => message,
        other => format!("not an invalid-value refusal: {other:?}"),
    }
}

/// Returns whether task `number` reads as confirmed, and whether it is
/// still open.
async fn confirmed_and_open(store: &dyn Store, number: u64) -> TestResult<(bool, bool)> {
    let task = store.task(&key()?, number, None).await?.entry.task;

    Ok((
        task.criteria_confirmed,
        task.status == crate::domain::task::TaskStatus::Open,
    ))
}

pub(crate) async fn a_task_finished_with_every_criterion_named_reads_confirmed(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1, #2, #5 have two criteria, #3 none, and #4 is a
    // checkpoint with one; all are held.
    seed(store).await?;
    let checkpoint = NewTask {
        kind: KindChange {
            review: None,
            research: None,
            found_in: None,
            kind: TaskKind::Checkpoint,
        },
        ..task_with("Plan", &["Planned"])?
    };
    for task in [
        task_with("Both", &["One", "Two"])?,
        task_with("Unnamed", &["One", "Two"])?,
        task_with("Bare", &[])?,
        checkpoint,
        task_with("Short", &["One", "Two"])?,
    ] {
        store.create_task(&key()?, task).await?;
    }
    for number in 1..=5 {
        store
            .claim_task(
                &key()?,
                number,
                claim(octocat(), &format!("clm_{number}"), at(0), false)?,
            )
            .await?;
    }

    // Act
    let missing = refusal(finish_met(store, 5, Some(&[1])).await);
    let outside = refusal(finish_met(store, 5, Some(&[1, 3])).await);
    let repeated = refusal(finish_met(store, 5, Some(&[2, 2, 1])).await);
    let none_to_name = refusal(finish_met(store, 3, Some(&[1])).await);
    let after_refusals = confirmed_and_open(store, 5).await?;
    let both = finish_met(store, 1, Some(&[2, 1])).await?;
    let unnamed = finish_met(store, 2, None).await?;
    let bare = finish_met(store, 3, Some(&[])).await?;
    let planned = finish_met(store, 4, Some(&[1])).await?;
    let short = finish_met(store, 5, Some(&[1, 2])).await?;
    let status: Status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;

    // Assert
    assert_eq!(
        missing,
        "#5 is finished only once every acceptance criterion is met: criteria_met lacks 2 \
         (\"Two\"). Finish the work, correct the criteria with edit_task if what done means \
         changed, or release the task."
    );
    assert_eq!(
        outside,
        "criteria_met: 3 is not one of the 2 acceptance criteria of #5"
    );
    assert_eq!(repeated, "criteria_met: 2 is named twice");
    assert_eq!(
        none_to_name,
        "criteria_met must be empty: #3 has no acceptance criteria"
    );
    assert_eq!(after_refusals, (false, true), "a refusal changes nothing");
    assert!(both.task.criteria_confirmed);
    assert!(!unnamed.task.criteria_confirmed);
    assert!(!bare.task.criteria_confirmed);
    assert!(planned.task.criteria_confirmed);
    assert!(short.task.criteria_confirmed);
    assert_eq!(confirmed_and_open(store, 1).await?, (true, false));
    assert_eq!(confirmed_and_open(store, 2).await?, (false, false));
    let finished: Vec<(u64, bool)> = status
        .finished
        .iter()
        .map(|entry| (entry.task.number, entry.task.criteria_confirmed))
        .collect();
    assert_eq!(
        finished,
        [(5, true), (4, true), (3, false), (2, false), (1, true)]
            .into_iter()
            .collect::<Vec<_>>(),
        "a status reads the flag of the tasks it lists"
    );

    Ok(())
}

pub(crate) async fn a_milestone_closed_as_done_with_every_criterion_named_reads_confirmed_until_reopened(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 has two criteria, M2 none, M3 one.
    seed_project(store).await?;
    for milestone in [
        milestone_with("Oven", &["One", "Two"])?,
        milestone_with("Bare", &[])?,
        milestone_with("Search", &["Only"])?,
    ] {
        store.create_milestone(&key()?, milestone).await?;
    }

    // Act
    let missing = refusal(close(store, 1, MilestoneStatus::Done, Some(&[1])).await);
    let still_open = store.milestones(&key()?).await?[0].status;
    let repeated = refusal(close(store, 1, MilestoneStatus::Done, Some(&[1, 1, 2])).await);
    let outside = refusal(close(store, 1, MilestoneStatus::Done, Some(&[3])).await);
    let confirmed = close(store, 1, MilestoneStatus::Done, Some(&[2, 1])).await?;
    let listed = store.milestones(&key()?).await?[0].criteria_confirmed;
    let reopened = store
        .reopen_milestone(&key()?, 1, &admin(), TEST_NOW_MS)
        .await?;
    let unconfirmed = close(store, 1, MilestoneStatus::Done, None).await?;
    let none_to_name = refusal(close(store, 2, MilestoneStatus::Done, Some(&[1])).await);
    let bare = close(store, 2, MilestoneStatus::Done, Some(&[])).await?;
    let canceled_naming = refusal(close(store, 3, MilestoneStatus::Canceled, Some(&[1])).await);
    let canceled_empty = refusal(close(store, 3, MilestoneStatus::Canceled, Some(&[])).await);
    let open_status = refusal(close(store, 3, MilestoneStatus::Open, Some(&[1])).await);
    let canceled = close(store, 3, MilestoneStatus::Canceled, None).await?;

    // Assert
    assert_eq!(
        missing,
        "M1 is done only once every acceptance criterion is met: criteria_met lacks 2 (\"Two\"). \
         Finish the work, correct the criteria with edit_milestone if what done means changed, or \
         leave the milestone open."
    );
    assert_eq!(
        still_open,
        MilestoneStatus::Open,
        "a refusal changes nothing"
    );
    assert_eq!(repeated, "criteria_met: 1 is named twice");
    assert_eq!(
        outside,
        "criteria_met: 3 is not one of the 2 acceptance criteria of M1"
    );
    assert!(confirmed.criteria_confirmed);
    assert_eq!(confirmed.status, MilestoneStatus::Done);
    assert!(listed);
    assert!(!reopened.criteria_confirmed);
    assert_eq!(reopened.status, MilestoneStatus::Open);
    assert!(!unconfirmed.criteria_confirmed);
    assert_eq!(
        none_to_name,
        "criteria_met must be empty: M2 has no acceptance criteria"
    );
    assert!(!bare.criteria_confirmed);
    assert_eq!(bare.status, MilestoneStatus::Done);
    let applies_only_to_done = "criteria_met applies only to a milestone closed as done";
    assert_eq!(canceled_naming, applies_only_to_done);
    assert_eq!(canceled_empty, applies_only_to_done);
    assert_eq!(open_status, "status must be done or canceled");
    assert!(!canceled.criteria_confirmed);
    assert_eq!(canceled.status, MilestoneStatus::Canceled);

    Ok(())
}

pub(crate) async fn a_checkpoints_own_refusal_comes_before_one_about_its_criteria(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a held checkpoint that produced no task, with one criterion.
    seed(store).await?;
    let checkpoint = NewTask {
        kind: KindChange {
            review: None,
            research: None,
            found_in: None,
            kind: TaskKind::Checkpoint,
        },
        ..task_with("Plan", &["Planned"])?
    };
    store.create_task(&key()?, checkpoint).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    let refused = refusal(finish_met(store, 1, Some(&[2])).await);
    let still_open = confirmed_and_open(store, 1).await?;

    // Assert
    assert!(
        refused.starts_with("nothing_needed must be true to finish checkpoint #1"),
        "{refused}"
    );
    assert_eq!(still_open, (false, true));

    Ok(())
}
