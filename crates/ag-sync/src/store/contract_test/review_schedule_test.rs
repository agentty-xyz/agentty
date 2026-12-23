//! A project's review schedules: the owner's cadence for each lens, who may
//! change them, the event each change appends, the preset that adds the
//! lenses a project lacks, and the milestone that is a schedule's home, which
//! Sync never closes by itself.

use ag_sync_types::limit::REVIEW_SCOPE_MAX_CHARS;
use ag_sync_types::model::{EventKind, MilestoneStatus};
use ag_sync_types::review::{Lens, ReviewSchedule, Schedule};

use super::support_test::{
    Joinable, STRANGER, TestResult, admin, at, cancellation, claim, key, new_milestone,
    new_task_in, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

/// What a scenario reads of an event: its kind, body, task, milestone, and
/// actor.
type Logged = (EventKind, Option<String>, Option<u64>, Option<u64>, String);

/// Returns the schedule of `lens` that an owner sets in milestone
/// `milestone`: enabled, every 14 days, with a four-hour time box.
pub(super) fn schedule(lens: Lens, milestone: u64) -> Schedule {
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

/// Returns the schedule a project keeps after `octocat` set `schedule` at
/// `updated_at_ms`.
fn kept(schedule: Schedule, updated_at_ms: u64) -> ReviewSchedule {
    ReviewSchedule {
        schedule,
        updated_at_ms,
        updated_by: "octocat".to_owned(),
    }
}

/// Returns the events of the project's log after `after`, each as
/// [`Logged`].
async fn logged(store: &dyn Store, access: &ProjectAccess, after: u64) -> TestResult<Vec<Logged>> {
    Ok(store
        .changes(access, after, 50)
        .await?
        .events
        .into_iter()
        .map(|event| {
            (
                event.kind,
                event.body,
                event.task,
                event.milestone,
                event.actor,
            )
        })
        .collect())
}

/// Returns the latest `seq` of the project's log.
async fn latest(store: &dyn Store, access: &ProjectAccess) -> TestResult<u64> {
    Ok(store.changes(access, 0, 1).await?.latest_seq)
}

/// Returns the event `octocat` causes, for `lens`, naming milestone
/// `milestone`.
fn octocat_log(kind: EventKind, lens: Lens, milestone: u64) -> Logged {
    (
        kind,
        Some(lens.as_str().to_owned()),
        None,
        Some(milestone),
        "octocat".to_owned(),
    )
}

/// Has `octocat` hold task `number` with the claim `clm_<number>`.
async fn hold(store: &dyn Store, number: u64) -> TestResult {
    store
        .claim_task(
            &key()?,
            number,
            claim(octocat(), &format!("clm_{number}"), at(0), false)?,
        )
        .await?;

    Ok(())
}

/// Finishes task `number`, held through [`hold`], and returns the status of
/// the milestone it closed, if any.
async fn finish(store: &dyn Store, number: u64) -> TestResult<Option<MilestoneStatus>> {
    let closed = store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 5,
        )
        .await?;

    Ok(closed.settled.map(|settled| settled.milestone.status))
}

/// Returns the status of milestone `number`.
async fn status(store: &dyn Store, number: u64) -> TestResult<MilestoneStatus> {
    store
        .milestones(&key()?)
        .await?
        .into_iter()
        .find(|found| found.number == number)
        .map(|found| found.status)
        .ok_or_else(|| Refusal::MilestoneNotFound(number).into())
}

pub(crate) async fn the_owner_sets_edits_lists_and_removes_schedules_and_each_change_is_an_event(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let before = latest(store, &key()?).await?;
    let empty = store.review_schedules(&key()?).await?;
    let security = schedule(Lens::Security, 1);
    let board = Schedule {
        every_days: 1,
        time_box_hours: 1,
        ..schedule(Lens::Board, 1)
    };

    // Act
    let first = store
        .set_review_schedule(&key()?, &security, &octocat(), 5)
        .await?;
    let second = store
        .set_review_schedule(&key()?, &board, &octocat(), 6)
        .await?;
    let after_two = latest(store, &key()?).await?;
    let same = store
        .set_review_schedule(&key()?, &security, &octocat(), 7)
        .await?;
    let unchanged = latest(store, &key()?).await?;
    let edited = store
        .set_review_schedule(
            &key()?,
            &Schedule {
                every_days: 30,
                on_dependency_change: true,
                scope: "  Secrets\n and unsafe code ".to_owned(),
                ..security.clone()
            },
            &octocat(),
            8,
        )
        .await?;
    let listed = store.review_schedules(&key()?).await?;
    store
        .remove_review_schedule(&key()?, Lens::Board, &octocat(), 9)
        .await?;
    let after_remove = latest(store, &key()?).await?;
    store
        .remove_review_schedule(&key()?, Lens::Board, &octocat(), 10)
        .await?;
    let removed_again = latest(store, &key()?).await?;
    let remaining = store.review_schedules(&key()?).await?;
    let log = logged(store, &key()?, before).await?;

    // Assert
    assert_eq!(empty, []);
    assert_eq!(first, kept(security.clone(), 5));
    assert_eq!(second, kept(board.clone(), 6));
    assert_eq!(
        same, first,
        "setting the schedule a lens has keeps who set it and when"
    );
    assert_eq!(unchanged, after_two, "and appends nothing");
    assert_eq!(
        edited,
        kept(
            Schedule {
                every_days: 30,
                on_dependency_change: true,
                scope: "Secrets\n and unsafe code".to_owned(),
                ..security
            },
            8
        )
    );
    assert_eq!(
        listed,
        [second, edited.clone()],
        "the schedules are ordered by lens, not by when they were set"
    );
    assert_eq!(after_remove, after_two + 2, "the edit and the removal");
    assert_eq!(removed_again, after_remove, "a lens without a schedule");
    assert_eq!(remaining, [edited]);
    assert_eq!(
        log,
        [
            octocat_log(EventKind::ReviewScheduleSet, Lens::Security, 1),
            octocat_log(EventKind::ReviewScheduleSet, Lens::Board, 1),
            octocat_log(EventKind::ReviewScheduleSet, Lens::Security, 1),
            octocat_log(EventKind::ReviewScheduleRemoved, Lens::Board, 1),
        ]
    );

    Ok(())
}

pub(crate) async fn a_changed_schedule_keeps_the_time_its_next_review_is_due_and_a_new_one_is_due_at_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let asked = Schedule {
        next_due_at_ms: Some(99),
        ..schedule(Lens::Docs, 1)
    };

    // Act
    let first = store
        .set_review_schedule(&key()?, &asked, &octocat(), 5)
        .await?;
    let second = store
        .set_review_schedule(
            &key()?,
            &Schedule {
                every_days: 30,
                ..asked
            },
            &octocat(),
            6,
        )
        .await?;

    // Assert
    assert_eq!(
        first.schedule.next_due_at_ms, None,
        "the owner never sets when a review is due"
    );
    assert_eq!(second.schedule.every_days, 30);
    assert_eq!(second.schedule.next_due_at_ms, None);

    Ok(())
}

pub(crate) async fn the_preset_adds_each_lens_the_project_lacks_with_one_event_each_and_keeps_the_others(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let docs = Schedule {
        every_days: 7,
        ..schedule(Lens::Docs, 1)
    };
    store
        .set_review_schedule(&key()?, &docs, &octocat(), 4)
        .await?;
    let before = latest(store, &key()?).await?;

    // Act
    let applied = store.apply_review_preset(&key()?, 1, &octocat(), 5).await?;
    let after_apply = latest(store, &key()?).await?;
    let again = store.apply_review_preset(&key()?, 1, &octocat(), 6).await?;
    let after_again = latest(store, &key()?).await?;
    let listed = store.review_schedules(&key()?).await?;
    let log = logged(store, &key()?, before).await?;

    // Assert
    let lenses: Vec<Lens> = applied.iter().map(|kept| kept.schedule.lens).collect();
    assert_eq!(lenses, Lens::ALL);
    assert_eq!(applied, listed);
    assert_eq!(again, applied);
    assert_eq!(after_again, after_apply, "every lens has a schedule now");
    assert_eq!(
        applied.iter().find(|kept| kept.schedule.lens == Lens::Docs),
        Some(&kept(docs, 4)),
        "a lens the project scheduled keeps its schedule"
    );
    let security = applied
        .iter()
        .find(|kept| kept.schedule.lens == Lens::Security)
        .map(|kept| (kept.schedule.every_days, kept.schedule.on_dependency_change));
    assert_eq!(security, Some((14, true)));
    assert!(
        applied
            .iter()
            .filter(|kept| kept.schedule.lens != Lens::Docs)
            .all(|kept| kept.updated_at_ms == 5
                && kept.updated_by == "octocat"
                && kept.schedule.enabled
                && kept.schedule.milestone == 1
                && kept.schedule.next_due_at_ms.is_none())
    );
    assert_eq!(
        log,
        [
            Lens::Board,
            Lens::Security,
            Lens::Structure,
            Lens::Design,
            Lens::Delivery
        ]
        .map(|lens| octocat_log(EventKind::ReviewScheduleSet, lens, 1))
    );

    Ok(())
}

pub(crate) async fn a_schedule_outside_its_limits_is_refused_and_one_at_its_limits_is_kept(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let before = latest(store, &key()?).await?;
    let base = schedule(Lens::Design, 1);
    let outside = [
        (
            "every_days",
            Schedule {
                every_days: 0,
                ..base.clone()
            },
        ),
        (
            "every_days",
            Schedule {
                every_days: 181,
                ..base.clone()
            },
        ),
        (
            "time_box_hours",
            Schedule {
                time_box_hours: 0,
                ..base.clone()
            },
        ),
        (
            "time_box_hours",
            Schedule {
                time_box_hours: 41,
                ..base.clone()
            },
        ),
        (
            "scope",
            Schedule {
                scope: "x".repeat(REVIEW_SCOPE_MAX_CHARS + 1),
                ..base.clone()
            },
        ),
        (
            "milestone",
            Schedule {
                milestone: 0,
                ..base.clone()
            },
        ),
    ];

    // Act
    let mut invalid = Vec::new();
    for (field, schedule) in outside {
        invalid.push((
            field,
            store
                .set_review_schedule(&key()?, &schedule, &octocat(), 5)
                .await,
        ));
    }
    let unchanged = latest(store, &key()?).await?;
    let at_the_limits = store
        .set_review_schedule(
            &key()?,
            &Schedule {
                every_days: 180,
                scope: "x".repeat(REVIEW_SCOPE_MAX_CHARS),
                time_box_hours: 40,
                ..base
            },
            &octocat(),
            5,
        )
        .await?;

    // Assert
    for (field, refused) in &invalid {
        assert!(
            matches!(refused, Err(SyncError::Refused(Refusal::Invalid(message)))
                if message.starts_with(field)),
            "{field}: {refused:?}"
        );
    }
    assert_eq!(unchanged, before, "a refused change appends nothing");
    assert_eq!(at_the_limits.schedule.every_days, 180);
    assert_eq!(
        store.review_schedules(&key()?).await?,
        [at_the_limits],
        "only the schedule inside its limits is kept"
    );

    Ok(())
}

pub(crate) async fn a_schedule_or_preset_on_a_milestone_that_cannot_be_its_home_is_refused(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M2 is done.
    seed(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Closing")?)
        .await?;
    store.create_task(&key()?, new_task_in("Only", 2)?).await?;
    hold(store, 1).await?;
    assert_eq!(finish(store, 1).await?, Some(MilestoneStatus::Done));
    let before = latest(store, &key()?).await?;
    let set = |milestone| {
        let access = key();

        async move {
            store
                .set_review_schedule(&access?, &schedule(Lens::Design, milestone), &octocat(), 5)
                .await
        }
    };

    // Act
    let missing = set(9).await;
    let closed = set(2).await;
    let preset_missing = store.apply_review_preset(&key()?, 9, &octocat(), 5).await;
    let preset_closed = store.apply_review_preset(&key()?, 2, &octocat(), 5).await;
    let unchanged = latest(store, &key()?).await?;

    // Assert
    for refused in [&missing.map(|_| ()), &preset_missing.map(|_| ())] {
        assert!(
            matches!(
                refused,
                Err(SyncError::Refused(Refusal::MilestoneNotFound(9)))
            ),
            "{refused:?}"
        );
    }
    for refused in [&closed.map(|_| ()), &preset_closed.map(|_| ())] {
        assert!(
            matches!(
                refused,
                Err(SyncError::Refused(Refusal::MilestoneClosed {
                    number: 2,
                    status: MilestoneStatus::Done
                }))
            ),
            "{refused:?}"
        );
    }
    assert_eq!(unchanged, before, "a refused change appends nothing");
    assert_eq!(store.review_schedules(&key()?).await?, []);

    Ok(())
}

/// Only the owner sets, edits, removes, or presets a schedule; every member
/// lists them, and an account that is no member finds no project.
pub(crate) async fn only_the_owner_changes_the_review_schedules_and_every_member_lists_them(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store.join(&key()?.project, STRANGER).await?;
    let member = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let security = schedule(Lens::Security, 1);
    store
        .set_review_schedule(&key()?, &security, &octocat(), 5)
        .await?;
    let before = latest(store, &key()?).await?;

    // Act
    let set = store
        .set_review_schedule(&member, &schedule(Lens::Docs, 1), &hubot(), 6)
        .await;
    let edit = store
        .set_review_schedule(
            &member,
            &Schedule {
                every_days: 3,
                ..security.clone()
            },
            &hubot(),
            6,
        )
        .await;
    let remove = store
        .remove_review_schedule(&member, Lens::Security, &hubot(), 7)
        .await;
    let preset = store.apply_review_preset(&member, 1, &hubot(), 8).await;
    let unchanged = latest(store, &key()?).await?;
    let listed = store.review_schedules(&member).await?;
    store.leave(&key()?.project, STRANGER).await?;
    let gone = store.review_schedules(&member).await;

    // Assert
    for refused in [
        &set.map(|_| ()),
        &edit.map(|_| ()),
        &remove,
        &preset.map(|_| ()),
    ] {
        assert!(
            matches!(refused, Err(SyncError::Refused(Refusal::NotOwner))),
            "{refused:?}"
        );
    }
    assert_eq!(unchanged, before, "a refused change appends nothing");
    assert_eq!(listed, [kept(security, 5)]);
    assert!(
        matches!(gone, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{gone:?}"
    );

    Ok(())
}

pub(crate) async fn a_milestone_that_is_the_home_of_an_enabled_schedule_stays_open_when_its_last_task_closes(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 is the home of an enabled schedule, M2 of a schedule that is
    // disabled, M3 of one that was removed, and M4 of an enabled one whose
    // last task is canceled.
    seed(store).await?;
    for title in ["Disabled", "Removed", "Canceled"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    for (title, milestone) in [
        ("Home", 1),
        ("Off", 2),
        ("Gone", 3),
        ("Spare", 1),
        ("Out", 4),
    ] {
        store
            .create_task(&key()?, new_task_in(title, milestone)?)
            .await?;
    }
    for (lens, milestone, enabled) in [
        (Lens::Security, 1, true),
        (Lens::Docs, 2, false),
        (Lens::Design, 3, true),
        (Lens::Delivery, 4, true),
    ] {
        store
            .set_review_schedule(
                &key()?,
                &Schedule {
                    enabled,
                    ..schedule(lens, milestone)
                },
                &octocat(),
                5,
            )
            .await?;
    }
    store
        .remove_review_schedule(&key()?, Lens::Design, &octocat(), 6)
        .await?;
    for number in 1..=3 {
        hold(store, number).await?;
    }
    let cancel = |number| {
        let access = key();

        async move {
            store
                .cancel_task(&access?, number, &cancellation(), &admin(), TEST_NOW_MS + 6)
                .await
        }
    };

    // Act
    let spare = cancel(4).await?;
    let home = finish(store, 1).await?;
    let disabled = finish(store, 2).await?;
    let removed = finish(store, 3).await?;
    let out = cancel(5).await?;
    let later = store.create_task(&key()?, new_task_in("Later", 1)?).await;

    // Assert
    assert_eq!(spare.settled, None, "M1 still had a task open");
    assert_eq!(home, None, "the home of an enabled schedule stays open");
    assert_eq!(out.settled, None, "also when its last task is canceled");
    assert_eq!(status(store, 1).await?, MilestoneStatus::Open);
    assert_eq!(status(store, 4).await?, MilestoneStatus::Open);
    assert_eq!(disabled, Some(MilestoneStatus::Done));
    assert_eq!(removed, Some(MilestoneStatus::Done));
    assert!(later.is_ok(), "the home still takes tasks: {later:?}");

    Ok(())
}
