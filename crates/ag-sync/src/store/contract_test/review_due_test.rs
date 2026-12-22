//! Filing the review of a due lens: the one task a due schedule files in its
//! home milestone, the schedule's next review moving on whether it filed or
//! not, no second review of a lens that has one open, and one review, never
//! a backlog, after a long stop.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind};
use ag_sync_types::review::{Lens, Report, ReviewSchedule, ReviewTask, Schedule};

use super::support_test::{
    Joinable, STRANGER, TestResult, admin, at, claim, create_tasks, key, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::review::{Due, Outcome, Request, Requested, Requester, Reviewed};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange};
use crate::domain::time_box::Passed;
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// One hour, in milliseconds.
const HOUR_MS: u64 = 60 * 60 * 1_000;

/// Returns the enabled schedule of `lens` that files in milestone `milestone`
/// every 14 days, with a four-hour time box, and none scheduled yet.
fn schedule(lens: Lens, milestone: u64) -> Schedule {
    Schedule {
        enabled: true,
        every_days: 14,
        lens,
        milestone,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories".to_owned(),
        time_box_hours: 4,
    }
}

/// Returns the request that files a review whose brief is `brief` and whose
/// delta counts from `since_seq` and `since_ms`.
fn request(brief: &str, since_seq: u64, since_ms: u64) -> Request {
    Request {
        board: None,
        brief: brief.to_owned(),
        since_ms,
        since_seq,
    }
}

/// Has the owner keep `schedule`.
async fn keep(store: &dyn Store, schedule: &Schedule) -> TestResult {
    store
        .set_review_schedule(&key()?, schedule, &octocat(), TEST_NOW_MS)
        .await?;

    Ok(())
}

/// Returns the schedule of `lens` the project keeps.
async fn kept(store: &dyn Store, lens: Lens) -> TestResult<ReviewSchedule> {
    store
        .review_schedules(&key()?)
        .await?
        .into_iter()
        .find(|found| found.schedule.lens == lens)
        .ok_or_else(|| Refusal::ProjectNotFound.into())
}

/// Files the review of `lens` at `now_ms` with `request`.
async fn file(
    store: &dyn Store,
    lens: Lens,
    request: &Request,
    now_ms: u64,
) -> TestResult<Outcome> {
    store.file_due_review(&key()?, lens, request, now_ms).await
}

/// Returns the number of events the project's log holds.
async fn events(store: &dyn Store) -> TestResult<u64> {
    Ok(store.changes(&key()?, 0, 1).await?.latest_seq)
}

/// Has `account`, `hubot`, hold task `number` with the claim `clm_<number>`
/// and finish it at `at_ms`, and returns the `seq` its finish event got.
async fn finish(store: &dyn Store, number: u64, at_ms: u64) -> TestResult<u64> {
    store
        .claim_task(
            &key()?,
            number,
            claim(hubot(), &format!("clm_{number}"), at(0), false)?,
        )
        .await?;
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            &hubot(),
            Finish::new("Reviewed", None)?.with_review(Some(Report::default())),
            at_ms,
        )
        .await?;

    events(store).await
}

pub(crate) async fn a_due_schedule_files_one_review_in_its_home_milestone_and_moves_on(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    let before = events(store).await?;

    // Act
    let listed = store.due_reviews(TEST_NOW_MS, 10).await?;
    let filed = file(
        store,
        Lens::Security,
        &request("Scope and delta", 7, 5),
        TEST_NOW_MS,
    )
    .await?;
    let again = file(
        store,
        Lens::Security,
        &request("Scope and delta", 7, 5),
        TEST_NOW_MS,
    )
    .await?;
    let moved = kept(store, Lens::Security).await?;
    let later = store.due_reviews(TEST_NOW_MS, 10).await?;
    let in_two_weeks = store.due_reviews(TEST_NOW_MS + 14 * DAY_MS, 10).await?;
    let view = store.task(&key()?, 1, None).await?;
    let log = store.changes(&key()?, before, 10).await?.events;

    // Assert
    assert_eq!(
        listed,
        [Due {
            last: None,
            project: key()?.project,
            schedule: schedule(Lens::Security, 1),
        }]
    );
    let Outcome::Filed(entry) = filed else {
        return Err(SyncError::Internal(
            format!("expected a filed review, got {filed:?}").into(),
        ));
    };
    assert_eq!(*entry, view.entry);
    let task = &entry.task;
    assert_eq!(task.kind, TaskKind::Review);
    assert_eq!(
        task.review,
        Some(ReviewTask {
            lens: Lens::Security,
            since_ms: 5,
            since_seq: 7,
            time_box_hours: 4,
        })
    );
    assert_eq!(
        (task.title.as_str(), task.brief.as_str(), task.milestone),
        ("Security review", "Scope and delta", 1)
    );
    assert_eq!(
        (task.created_by.as_str(), task.created_by_github_id),
        ("octocat", Some(octocat().github_id))
    );
    assert_eq!(entry.hold, None);
    assert_eq!(
        again,
        Outcome::NotDue,
        "a review is filed once while it is due"
    );
    assert_eq!(
        moved.schedule.next_due_at_ms,
        Some(TEST_NOW_MS + 14 * DAY_MS),
        "the next review counts from now"
    );
    assert_eq!((later, in_two_weeks.len()), (Vec::new(), 1));
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(
        (log[0].kind, log[0].task, log[0].session.as_deref()),
        (EventKind::TaskCreated, Some(1), Some("review schedule"))
    );

    Ok(())
}

pub(crate) async fn a_lens_with_an_open_review_files_no_second_and_the_next_review_moves_on(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a review filed and not finished.
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    file(store, Lens::Security, &request("First", 0, 0), TEST_NOW_MS).await?;
    let after_first = events(store).await?;
    let due_again = TEST_NOW_MS + 14 * DAY_MS;

    // Act
    let open = file(store, Lens::Security, &request("Second", 0, 0), due_again).await?;
    let moved = kept(store, Lens::Security).await?;
    let unchanged = events(store).await?;
    let finished_seq = finish(store, 1, due_again + HOUR_MS).await?;
    let docs = file(store, Lens::Docs, &request("Docs", 0, 0), due_again).await?;
    let due = store.due_reviews(due_again + 14 * DAY_MS, 10).await?;
    let next = file(
        store,
        Lens::Security,
        &request("Next", finished_seq, due_again + HOUR_MS),
        due_again + 14 * DAY_MS,
    )
    .await?;

    // Assert
    assert_eq!(open, Outcome::OpenReview);
    assert_eq!(
        moved.schedule.next_due_at_ms,
        Some(due_again + 14 * DAY_MS),
        "a lens under review is due again a period later"
    );
    assert_eq!(
        unchanged, after_first,
        "no task and no event for the second"
    );
    assert_eq!(
        docs,
        Outcome::NotDue,
        "a lens without a schedule files nothing"
    );
    assert_eq!(
        due.iter().map(|due| due.last).collect::<Vec<_>>(),
        [Some(Reviewed {
            at_ms: due_again + HOUR_MS,
            seq: finished_seq,
            task: 1,
        })],
        "the finished review is the lens's last"
    );
    let Outcome::Filed(entry) = next else {
        return Err(SyncError::Internal(
            format!("expected a filed review, got {next:?}").into(),
        ));
    };
    assert_eq!(entry.task.number, 2);
    assert_eq!(
        entry
            .task
            .review
            .map(|review| (review.since_seq, review.since_ms)),
        Some((finished_seq, due_again + HOUR_MS))
    );

    Ok(())
}

pub(crate) async fn a_stop_of_many_periods_files_one_review_and_never_a_backlog(
    store: &dyn Store,
) -> TestResult {
    // Arrange: two lenses scheduled long ago, never reviewed.
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    keep(
        store,
        &Schedule {
            every_days: 1,
            ..schedule(Lens::Structure, 1)
        },
    )
    .await?;
    let restart = TEST_NOW_MS + 400 * DAY_MS;

    // Act
    let listed = store.due_reviews(restart, 10).await?;
    let limited = store.due_reviews(restart, 1).await?;
    let first = file(store, Lens::Security, &request("A", 0, 0), restart).await?;
    let second = file(store, Lens::Structure, &request("B", 0, 0), restart).await?;
    let repeated = file(store, Lens::Security, &request("A", 0, 0), restart).await?;
    let relisted = store.due_reviews(restart, 10).await?;
    let security = kept(store, Lens::Security).await?;
    let structure = kept(store, Lens::Structure).await?;
    let tasks = store.overview(&key()?, 0, 0, at(0)).await?.open;

    // Assert
    assert_eq!(
        listed
            .iter()
            .map(|due| due.schedule.lens)
            .collect::<Vec<_>>(),
        [Lens::Security, Lens::Structure],
        "the schedules never reviewed come by lens"
    );
    assert_eq!(limited.len(), 1);
    assert!(matches!(first, Outcome::Filed(_)), "{first:?}");
    assert!(matches!(second, Outcome::Filed(_)), "{second:?}");
    assert_eq!(repeated, Outcome::NotDue);
    assert_eq!(relisted, Vec::new());
    assert_eq!(
        (
            security.schedule.next_due_at_ms,
            structure.schedule.next_due_at_ms
        ),
        (Some(restart + 14 * DAY_MS), Some(restart + DAY_MS))
    );
    assert_eq!(
        tasks
            .iter()
            .map(|entry| entry.task.number)
            .collect::<Vec<_>>(),
        [1, 2],
        "one review for each lens, and no backlog of the periods missed"
    );

    Ok(())
}

pub(crate) async fn the_due_reviews_come_in_the_order_they_are_due(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a schedule that was never reviewed, and two that were, the
    // later one first by lens.
    seed(store).await?;
    for lens in [Lens::Docs, Lens::Security, Lens::Structure] {
        keep(store, &schedule(lens, 1)).await?;
    }
    file(store, Lens::Structure, &request("S", 0, 0), TEST_NOW_MS).await?;
    file(store, Lens::Docs, &request("D", 0, 0), TEST_NOW_MS + DAY_MS).await?;
    let end = u64::MAX;

    // Act
    let all = store.due_reviews(end, 10).await?;
    let only_new = store.due_reviews(TEST_NOW_MS, 10).await?;
    let soon = store.due_reviews(TEST_NOW_MS + 14 * DAY_MS, 10).await?;

    // Assert
    assert_eq!(
        all.iter().map(|due| due.schedule.lens).collect::<Vec<_>>(),
        [Lens::Security, Lens::Structure, Lens::Docs]
    );
    assert_eq!(
        only_new
            .iter()
            .map(|due| due.schedule.lens)
            .collect::<Vec<_>>(),
        [Lens::Security]
    );
    assert_eq!(
        soon.iter().map(|due| due.schedule.lens).collect::<Vec<_>>(),
        [Lens::Security, Lens::Structure]
    );

    Ok(())
}

pub(crate) async fn the_board_lens_files_no_task_and_a_disabled_schedule_is_never_due(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    keep(
        store,
        &Schedule {
            every_days: 1,
            time_box_hours: 1,
            ..schedule(Lens::Board, 1)
        },
    )
    .await?;
    keep(
        store,
        &Schedule {
            enabled: false,
            ..schedule(Lens::Design, 1)
        },
    )
    .await?;
    let before = events(store).await?;

    // Act
    let listed = store.due_reviews(TEST_NOW_MS, 10).await?;
    let computed = file(store, Lens::Board, &request("", 0, 0), TEST_NOW_MS).await?;
    let disabled = file(store, Lens::Design, &request("Design", 0, 0), TEST_NOW_MS).await?;
    let moved = kept(store, Lens::Board).await?;
    let design = kept(store, Lens::Design).await?;
    let after = events(store).await?;
    let tasks = store.overview(&key()?, 0, 0, at(0)).await?.open;

    // Assert
    assert_eq!(
        listed
            .iter()
            .map(|due| due.schedule.lens)
            .collect::<Vec<_>>(),
        [Lens::Board]
    );
    assert_eq!(computed, Outcome::Computed);
    assert_eq!(disabled, Outcome::NotDue);
    assert_eq!(moved.schedule.next_due_at_ms, Some(TEST_NOW_MS + DAY_MS));
    assert_eq!(design.schedule.next_due_at_ms, None);
    assert_eq!((after, tasks), (before, Vec::new()));

    Ok(())
}

pub(crate) async fn a_review_whose_home_milestone_closed_files_no_task_and_moves_on(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a schedule whose home is milestone 1, which then closes by hand
    // with nothing open in it.
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    store
        .close_milestone(
            &key()?,
            1,
            (MilestoneStatus::Canceled, None),
            &octocat(),
            TEST_NOW_MS,
        )
        .await?;
    let before = events(store).await?;

    // Act
    let closed = file(store, Lens::Security, &request("Brief", 0, 0), TEST_NOW_MS).await?;
    let moved = kept(store, Lens::Security).await?;
    let after = events(store).await?;

    // Assert
    assert_eq!(closed, Outcome::HomeClosed);
    assert_eq!(
        moved.schedule.next_due_at_ms,
        Some(TEST_NOW_MS + 14 * DAY_MS)
    );
    assert_eq!(after, before);

    Ok(())
}

pub(crate) async fn a_brief_outside_its_limits_is_refused_and_nothing_is_filed(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    let before = events(store).await?;
    let long = "x".repeat(4_001);

    // Act
    let refused = file(store, Lens::Security, &request(&long, 0, 0), TEST_NOW_MS).await;
    let moved = kept(store, Lens::Security).await?;
    let after = events(store).await?;

    // Assert
    assert!(
        matches!(&refused, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("brief")),
        "{refused:?}"
    );
    assert_eq!(
        moved.schedule.next_due_at_ms, None,
        "the schedule stays due"
    );
    assert_eq!(after, before);

    Ok(())
}

pub(crate) async fn a_review_keeps_its_kind_and_its_holder_hears_when_its_box_passed(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a review of a four-hour box, held from the start.
    seed(store).await?;
    create_tasks(store, &["Plain task"]).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    file(store, Lens::Security, &request("Brief", 0, 0), TEST_NOW_MS).await?;
    store
        .claim_task(&key()?, 2, claim(hubot(), "clm_2", at(0), false)?)
        .await?;

    // Act
    let corrected = store
        .change_task_kind(
            &key()?,
            2,
            KindChange {
                kind: TaskKind::Task,
                ..KindChange::default()
            },
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let read = store.task(&key()?, 2, None).await?;
    let inside = note(store, TEST_NOW_MS + 3 * HOUR_MS).await?;
    let first = note(store, TEST_NOW_MS + 5 * HOUR_MS).await?;
    let second = note(store, TEST_NOW_MS + 6 * HOUR_MS).await?;
    let others = store
        .edit_task(
            &key()?,
            2,
            EditRequest::new(Some("Security review of the pool"), None, None, None, None)
                .map_err(Refusal::Invalid)?,
            &admin(),
            None,
            TEST_NOW_MS + 7 * HOUR_MS,
        )
        .await?;

    // Assert
    assert!(
        matches!(&corrected, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("kind of review #2 cannot be changed")),
        "{corrected:?}"
    );
    assert_eq!(read.entry.task.kind, TaskKind::Review);
    assert_eq!(
        read.entry.time_box_ends_at_ms(),
        Some(TEST_NOW_MS + 4 * HOUR_MS)
    );
    assert_eq!(inside, None);
    assert_eq!(
        first.map(|passed| passed.ends_at_ms),
        Some(TEST_NOW_MS + 4 * HOUR_MS)
    );
    assert_eq!(second, None, "a box that stays passed is noticed once");
    assert_eq!(
        others.passed, None,
        "another account's write notices nothing"
    );

    Ok(())
}

/// Notes the review, task 2, as its holder, `hubot`, at `at_ms`, and returns
/// what the note found passed.
async fn note(store: &dyn Store, at_ms: u64) -> TestResult<Option<Passed>> {
    let noted = store
        .add_note(
            &key()?,
            2,
            SecretHash::of("clm_2"),
            &hubot(),
            Note::new("Step"),
            at_ms,
        )
        .await?;

    Ok(noted.passed)
}

/// Returns the member `hubot` asking for a review because of `reason`.
fn asking(reason: &str) -> Requester {
    Requester {
        account: hubot(),
        reason: reason.to_owned(),
    }
}

/// Returns the member account `STRANGER` of the seeded project, once it
/// joined.
async fn joined(store: &dyn Joinable) -> TestResult<ProjectAccess> {
    store.join(&key()?.project, STRANGER).await?;

    Ok(ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    })
}

/// Any member asks for the review of a scheduled lens: it is filed at once as
/// for a due schedule, created by the owner, its event naming who asked and
/// why, and the schedule's next review moves on.
pub(crate) async fn a_member_asks_for_a_review_and_it_is_filed_at_once_with_the_reason_in_its_event(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    let member = joined(store).await?;
    let before = events(store).await?;

    // Act
    let unscheduled = store.lens_review(&member, Lens::Docs).await?;
    let scheduled = store.lens_review(&member, Lens::Security).await?;
    let filed = store
        .file_requested_review(
            &member,
            Lens::Security,
            &asking("A new crate"),
            &request("Scope and delta", 3, 4),
            TEST_NOW_MS,
        )
        .await?;
    let moved = kept(store, Lens::Security).await?;
    let log = store.changes(&key()?, before, 10).await?.events;

    // Assert
    assert_eq!(unscheduled, None);
    assert_eq!(
        scheduled,
        Some(Due {
            last: None,
            project: key()?.project,
            schedule: schedule(Lens::Security, 1),
        })
    );
    let Requested::Filed(entry) = filed else {
        return Err(SyncError::Internal(
            format!("expected a filed review, got {filed:?}").into(),
        ));
    };
    let task = &entry.task;
    assert_eq!(task.kind, TaskKind::Review);
    assert_eq!(
        task.review,
        Some(ReviewTask {
            lens: Lens::Security,
            since_ms: 4,
            since_seq: 3,
            time_box_hours: 4,
        })
    );
    assert_eq!(
        (task.title.as_str(), task.brief.as_str(), task.milestone),
        ("Security review", "Scope and delta", 1)
    );
    assert_eq!(
        (task.created_by.as_str(), task.created_by_github_id),
        ("octocat", Some(octocat().github_id)),
        "the owner creates it, so what it proposes reaches the owner"
    );
    assert_eq!(entry.hold, None);
    assert_eq!(
        moved.schedule.next_due_at_ms,
        Some(TEST_NOW_MS + 14 * DAY_MS),
        "the lens's next review counts from the early one"
    );
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(
        (
            log[0].kind,
            log[0].task,
            log[0].actor.as_str(),
            log[0].session.as_deref(),
            log[0].body.as_deref()
        ),
        (
            EventKind::TaskCreated,
            Some(1),
            "octocat",
            Some("review schedule"),
            Some("requested early by hubot: A new crate")
        )
    );

    Ok(())
}

/// A second ask names the review that is open and files nothing; a finished
/// review is the lens's last; and an account that left finds no project.
pub(crate) async fn a_second_ask_names_the_open_review_and_a_stranger_finds_no_project(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    let member = joined(store).await?;
    store
        .file_requested_review(
            &member,
            Lens::Security,
            &asking("A new crate"),
            &request("First", 0, 0),
            TEST_NOW_MS,
        )
        .await?;
    let after_first = events(store).await?;

    // Act
    let second = store
        .file_requested_review(
            &member,
            Lens::Security,
            &asking("Another"),
            &request("Second", 0, 0),
            TEST_NOW_MS + HOUR_MS,
        )
        .await?;
    let after_second = events(store).await?;
    let finished_seq = finish(store, 1, TEST_NOW_MS + 2 * HOUR_MS).await?;
    let reviewed = store.lens_review(&member, Lens::Security).await?;
    store.leave(&key()?.project, STRANGER).await?;
    let read = store.lens_review(&member, Lens::Security).await;
    let filed = store
        .file_requested_review(
            &member,
            Lens::Security,
            &asking("Late"),
            &request("Late", 0, 0),
            TEST_NOW_MS,
        )
        .await;

    // Assert
    assert_eq!(second, Requested::Open(1));
    assert_eq!(after_second, after_first, "the second filed nothing");
    assert_eq!(
        reviewed.and_then(|reviewed| reviewed.last),
        Some(Reviewed {
            at_ms: TEST_NOW_MS + 2 * HOUR_MS,
            seq: finished_seq,
            task: 1,
        })
    );
    for refused in [read.map(|_| ()), filed.map(|_| ())] {
        assert!(
            matches!(refused, Err(SyncError::Refused(Refusal::ProjectNotFound))),
            "{refused:?}"
        );
    }

    Ok(())
}

/// The board lens, a lens without an enabled schedule, a brief outside its
/// limits, and a home milestone that closed are refused, and a refusal files
/// nothing and leaves the schedule as it was.
pub(crate) async fn a_request_for_the_board_an_unscheduled_lens_or_a_closed_home_is_refused(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    keep(store, &schedule(Lens::Security, 1)).await?;
    keep(store, &schedule(Lens::Board, 1)).await?;
    keep(
        store,
        &Schedule {
            enabled: false,
            ..schedule(Lens::Docs, 1)
        },
    )
    .await?;
    let before = events(store).await?;
    let ask = |lens, brief: String| {
        let request = request(&brief, 0, 0);

        async move {
            store
                .file_requested_review(&key()?, lens, &asking("Why"), &request, TEST_NOW_MS)
                .await
        }
    };

    // Act
    let board = ask(Lens::Board, String::new()).await;
    let disabled = ask(Lens::Docs, "Brief".to_owned()).await;
    let unscheduled = ask(Lens::Design, "Brief".to_owned()).await;
    let long = ask(Lens::Security, "x".repeat(4_001)).await;
    store
        .close_milestone(
            &key()?,
            1,
            (MilestoneStatus::Canceled, None),
            &octocat(),
            TEST_NOW_MS,
        )
        .await?;
    let closed_at = events(store).await?;
    let closed = ask(Lens::Security, "Brief".to_owned()).await;

    // Assert
    for refused in [&board, &disabled, &unscheduled] {
        assert!(
            matches!(refused, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("lens")),
            "{refused:?}"
        );
    }
    assert!(
        matches!(&long, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("brief")),
        "{long:?}"
    );
    assert!(
        matches!(
            &closed,
            Err(SyncError::Refused(Refusal::MilestoneClosed {
                number: 1,
                ..
            }))
        ),
        "{closed:?}"
    );
    assert_eq!(closed_at, before + 1, "only the close was appended");
    assert_eq!(events(store).await?, closed_at);
    assert_eq!(
        kept(store, Lens::Security).await?.schedule.next_due_at_ms,
        None
    );

    Ok(())
}
