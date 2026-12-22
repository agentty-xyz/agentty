//! A project's status: its counts, its held and done tasks, and its
//! milestones, each store answering the same value.

use ag_sync_types::block::{Request, WaitInput};
use ag_sync_types::human_input::{Forecast, Level, When};
use ag_sync_types::model::{ForecastLevel, MilestoneStatus, Spread};

use super::human_input_test::{forecast, record, task_with};
use super::support_test::{
    OWNER, STRANGER, TestResult, admin, at, cancellation, claim, create_tasks, key, new_milestone,
    new_task_in, owned, project, seed, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, Staleness, TaskEntry};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};
use crate::store::{Counts, Releaser, Seed, StatusLimits, Store};

/// Finishes task `number` of `project` with the claim [`hold`] gave
/// `account`, `offset_ms` after [`TEST_NOW_MS`].
async fn finish(
    store: &dyn Store,
    project: &ProjectAccess,
    account: &Account,
    number: u64,
    offset_ms: u64,
) -> TestResult {
    store
        .finish_task(
            project,
            number,
            SecretHash::of(&format!("clm_{}_{number}", account.github_login)),
            account,
            Finish::new("Done", Some("https://github.com/acme/app/pull/4"))?,
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}

/// Lets `account` claim task `number` of `project` `offset_ms` after
/// [`TEST_NOW_MS`].
async fn hold(
    store: &dyn Store,
    project: &ProjectAccess,
    account: Account,
    number: u64,
    offset_ms: u64,
) -> TestResult {
    let claim_id = format!("clm_{}_{number}", account.github_login);
    store
        .claim_task(
            project,
            number,
            claim(account, &claim_id, at(offset_ms), false)?,
        )
        .await?;

    Ok(())
}

/// Fills the project with the status scenarios' tasks and returns the time
/// they read it at: under M1, task 1 goes stale, task 7 is free, task 9 is
/// done, and task 10 is canceled; under M2, closed, task 8 is free; under
/// M3, tasks 2 and 3 stay in progress, 4 and 5 are done at one time, and 6
/// is canceled.
async fn status_tasks(store: &dyn Store) -> TestResult<Staleness> {
    let project = key()?;
    for title in ["Ship", "Dropped", "Later"] {
        store
            .create_milestone(&project, new_milestone(title)?)
            .await?;
    }
    store.create_task(&project, new_task_in("One", 1)?).await?;
    for title in ["Two", "Three", "Four", "Five", "Six"] {
        store.create_task(&project, new_task_in(title, 3)?).await?;
    }
    for (title, milestone) in [("Seven", 1), ("Eight", 2), ("Nine", 1), ("Ten", 1)] {
        store
            .create_task(&project, new_task_in(title, milestone)?)
            .await?;
    }
    store
        .close_milestone(
            &project,
            2,
            (MilestoneStatus::Canceled, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    for (number, offset) in [(1, 0), (2, 10), (3, 20), (4, 0), (5, 0), (9, 0)] {
        hold(store, &project, octocat(), number, offset).await?;
    }
    for (number, offset) in [(4, 30), (5, 30), (9, 20)] {
        finish(store, &project, &octocat(), number, offset).await?;
    }
    for number in [6, 10] {
        store
            .cancel_task(
                &project,
                number,
                &cancellation(),
                &admin(),
                TEST_NOW_MS + 50,
            )
            .await?;
    }

    Ok(at(STALE_AFTER_MS + 5))
}

pub(crate) async fn a_status_counts_the_project_and_each_milestone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let empty = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;
    let later = status_tasks(store).await?;

    // Act
    let status = store.status(&key()?, StatusLimits::ANSWER, later).await?;

    // Assert
    assert_eq!(empty.counts, Counts::default());
    assert!(empty.stale.is_empty() && empty.active.is_empty() && empty.finished.is_empty());
    assert_eq!(empty.milestones, Vec::new());
    assert_eq!(
        (empty.more_milestones, empty.project),
        (0, project("acme")?)
    );
    assert_eq!(
        status.counts,
        Counts {
            open_bugs: 0,
            owner_queue: 0,
            canceled: 2,
            closed: 5,
            done: 3,
            in_progress: 2,
            stale: 1,
            unclaimed: 2,
        }
    );
    let milestones: Vec<(u64, Counts)> = status
        .milestones
        .iter()
        .map(|entry| (entry.milestone.number, entry.counts))
        .collect();
    let free = Counts {
        unclaimed: 1,
        ..Counts::default()
    };
    let first = Counts {
        canceled: 1,
        closed: 2,
        done: 1,
        stale: 1,
        ..free
    };
    let later_counts = Counts {
        canceled: 1,
        closed: 3,
        done: 2,
        in_progress: 2,
        ..Counts::default()
    };
    assert_eq!(milestones, [(1, first), (3, later_counts), (2, free)]);
    assert_eq!(status.more_milestones, 0);
    let history = &status.activity;
    let mut total = history.before;
    for day in &history.days {
        total.created += day.counts.created;
        total.done += day.counts.done;
        total.canceled += day.counts.canceled;
    }
    assert_eq!(
        (total.created, total.done, total.canceled),
        (
            status.counts.total(),
            status.counts.done,
            status.counts.canceled
        ),
        "the history adds up to the counts"
    );
    assert_eq!(
        history.days.last().map(|day| day.counts.created),
        Some(10),
        "every task was created on the day it was read"
    );
    assert_eq!(empty.activity.days, Vec::new());

    Ok(())
}

pub(crate) async fn a_status_answers_stale_active_and_done_tasks_within_its_limits(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let later = status_tasks(store).await?;
    let cut = StatusLimits {
        active: 1,
        blocked: 1,
        finished: 1,
        milestones: 1,
        stale: 0,
    };

    // Act
    let status = store.status(&key()?, StatusLimits::ANSWER, later).await?;
    let bounded = store.status(&key()?, cut, later).await?;

    // Assert
    let numbers = |entries: &[TaskEntry]| -> Vec<u64> {
        entries.iter().map(|entry| entry.task.number).collect()
    };
    assert_eq!(numbers(&status.stale), [1]);
    assert_eq!(numbers(&status.active), [3, 2]);
    assert_eq!(
        numbers(&status.finished),
        [5, 4, 9],
        "ties: the higher number first"
    );
    let active = &status.active[0];
    assert_eq!(
        active
            .hold
            .as_ref()
            .map(|hold| hold.account.github_login.as_str()),
        Some("octocat")
    );
    assert_eq!(
        (
            active.task.brief.as_str(),
            &active.task.summary,
            &active.task.result_url
        ),
        ("", &None, &None),
        "a status keeps no text it does not show"
    );
    let done = &status.finished[0];
    assert_eq!(done.task.closed_at_ms, Some(TEST_NOW_MS + 30));
    assert_eq!(
        done.task.result_url.as_deref(),
        Some("https://github.com/acme/app/pull/4")
    );
    assert_eq!(
        (done.task.brief.as_str(), &done.task.summary, &done.hold),
        ("", &None, &None)
    );
    assert_eq!(status.finished[2].task.milestone, 1);
    assert_eq!(numbers(&bounded.stale), Vec::<u64>::new());
    assert_eq!(numbers(&bounded.active), [3]);
    assert_eq!(numbers(&bounded.finished), [5]);
    assert_eq!(bounded.milestones.len(), 1);
    assert_eq!(bounded.milestones[0].milestone.number, 1);
    assert_eq!(bounded.more_milestones, 2);
    assert_eq!(bounded.counts, status.counts);

    Ok(())
}

pub(crate) async fn a_status_reads_only_its_own_project(store: &dyn Store) -> TestResult {
    // Arrange: three projects whose tasks and milestones share numbers: the
    // owner's `acme` and `web`, and another account's `api`.
    let mine = key()?;
    let web = owned("web", OWNER)?;
    let theirs = owned("api", STRANGER)?;
    seed_project(store).await?;
    store
        .create_project(project("web")?, Seed::default())
        .await?;
    store
        .create_project(
            Project {
                id: theirs.project.clone(),
                ..project("api")?
            },
            Seed::default(),
        )
        .await?;
    for (project, tasks, account) in [
        (&mine, 1, octocat()),
        (&web, 2, octocat()),
        (&theirs, 3, hubot()),
    ] {
        store
            .create_milestone(project, new_milestone("Ship")?)
            .await?;
        for number in 1..=tasks {
            store
                .create_task(project, new_task_in(&format!("Task {number}"), 1)?)
                .await?;
        }
        hold(store, project, account.clone(), 1, 0).await?;
        if tasks > 1 {
            hold(store, project, account.clone(), 2, 0).await?;
            finish(store, project, &account, 2, 10).await?;
        }
    }
    store
        .create_task(&theirs, new_task_in("Another", 1)?)
        .await?;

    // Act
    let statuses = [
        store.status(&mine, StatusLimits::ANSWER, at(0)).await?,
        store.status(&web, StatusLimits::ANSWER, at(0)).await?,
        store.status(&theirs, StatusLimits::ANSWER, at(0)).await?,
    ];

    // Assert
    let seen: Vec<(u64, u64, usize, usize, u64)> = statuses
        .iter()
        .map(|status| {
            (
                status.counts.total(),
                status.counts.in_progress,
                status.active.len(),
                status.finished.len(),
                status.milestones[0].counts.total(),
            )
        })
        .collect();
    assert_eq!(seen, [(1, 1, 1, 0, 1), (2, 1, 1, 1, 2), (4, 1, 1, 1, 4)]);
    let logins: Vec<&str> = statuses
        .iter()
        .map(|status| {
            status.active[0]
                .hold
                .as_ref()
                .map_or("", |hold| hold.account.github_login.as_str())
        })
        .collect();
    assert_eq!(logins, ["octocat", "octocat", "hubot"]);
    assert_eq!(statuses[2].project.id, theirs.project);

    Ok(())
}

pub(crate) async fn a_status_derives_the_times_of_done_tasks_from_the_log(
    store: &dyn Store,
) -> TestResult {
    // Arrange: task 1 is blocked, released, and taken again before it is
    // done; task 2 is done without a block; task 3 is still open.
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three"]).await?;
    let block = |reason: Option<&str>, offset_ms: u64| {
        let request = Request::new(reason, None, &WaitInput::default(), TEST_NOW_MS)
            .map_err(Refusal::Invalid)?;
        Ok::<_, SyncError>((request, TEST_NOW_MS + offset_ms))
    };
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(1_000), false)?)
        .await?;
    for (reason, offset_ms) in [(Some("the owner's decision"), 2_000), (None, 5_000)] {
        let (request, at_ms) = block(reason, offset_ms)?;
        store
            .set_task_blocked(&key()?, 1, request, &admin(), None, at_ms)
            .await?;
    }
    store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_1"),
            },
            &octocat(),
            TEST_NOW_MS + 6_000,
        )
        .await?;
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_2", at(7_000), false)?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_3", at(500), false)?)
        .await?;
    finish_with(store, 1, "clm_2", &hubot(), 10_000).await?;
    finish_with(store, 2, "clm_3", &octocat(), 4_000).await?;

    // Act
    let status = store
        .status(&key()?, StatusLimits::ANSWER, at(20_000))
        .await?;
    let none = store
        .status(&owned("empty", OWNER)?, StatusLimits::ANSWER, at(20_000))
        .await;

    // Assert
    let project = status.timing.project.expect("two done tasks");
    assert_eq!(project.tasks, 2);
    assert_eq!(
        project.lead_ms,
        Spread {
            median: 4_000,
            p90: 10_000
        }
    );
    assert_eq!(
        project.cycle_ms,
        Some(Spread {
            median: 3_500,
            p90: 9_000
        })
    );
    assert_eq!(
        project.waiting_ms,
        Some(Spread {
            median: 500,
            p90: 1_000
        })
    );
    assert_eq!(
        project.blocked_ms,
        Spread {
            median: 0,
            p90: 3_000
        }
    );
    assert_eq!(project.blocked_tasks, 1);
    assert_eq!(project.churn, Spread { median: 0, p90: 1 });
    let milestones: Vec<(u64, u64)> = status
        .timing
        .milestones
        .iter()
        .map(|row| (row.milestone, row.timing.tasks))
        .collect();
    assert_eq!(milestones, [(1, 2)]);
    assert_eq!(status.timing.weeks.len(), 1);
    assert_eq!(status.timing.weeks[0].timing, project);
    assert!(none.is_err(), "another project is not found");

    Ok(())
}

pub(crate) async fn a_status_compares_the_forecasts_of_closed_tasks_with_their_blocks(
    store: &dyn Store,
) -> TestResult {
    // Arrange: task 1, forecast required and answered by a person before the
    // claim it needs, is blocked for 3 seconds and done; task 2 has no
    // forecast, is blocked, and is canceled while it is; task 3, forecast none,
    // is done unblocked; task 4, forecast none, is blocked for 1 second and
    // done; task 5 is still open and blocked; task 6, forecast likely with a
    // question and no answer, is done unblocked.
    seed(store).await?;
    let required = forecast(Level::Required, When::BeforeStart, "pick the model");
    let likely = forecast(Level::Likely, When::MidWork, "approve the plan");
    let none = Forecast::none();
    store
        .create_task(&key()?, task_with("Required", &required)?)
        .await?;
    store.create_task(&key()?, new_task_in("Unset", 1)?).await?;
    store
        .create_task(&key()?, task_with("None", &none)?)
        .await?;
    store
        .create_task(&key()?, task_with("Surprise", &none)?)
        .await?;
    store.create_task(&key()?, new_task_in("Open", 1)?).await?;
    store
        .create_task(&key()?, task_with("Likely", &likely)?)
        .await?;
    record(store, 1, "Use the small one.", 100).await?;
    for number in [1, 2, 3, 4, 6] {
        hold(store, &key()?, octocat(), number, 500).await?;
    }
    let block_at = |offset_ms: u64| {
        let request = Request::new(
            Some("the owner's decision"),
            None,
            &WaitInput::default(),
            TEST_NOW_MS,
        )
        .map_err(Refusal::Invalid)?;
        Ok::<_, SyncError>((request, TEST_NOW_MS + offset_ms))
    };
    for (number, offset_ms) in [(1, 2_000), (2, 3_000), (4, 9_000), (5, 9_500)] {
        let (request, at_ms) = block_at(offset_ms)?;
        store
            .set_task_blocked(&key()?, number, request, &admin(), None, at_ms)
            .await?;
    }
    finish_with(store, 1, "clm_octocat_1", &octocat(), 5_000).await?;
    finish_with(store, 3, "clm_octocat_3", &octocat(), 6_000).await?;
    finish_with(store, 4, "clm_octocat_4", &octocat(), 10_000).await?;
    finish_with(store, 6, "clm_octocat_6", &octocat(), 6_500).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS + 7_000)
        .await?;

    // Act
    let status = store
        .status(&key()?, StatusLimits::ANSWER, at(20_000))
        .await?;
    let later = store
        .status(
            &key()?,
            StatusLimits::ANSWER,
            at(100 * 24 * 60 * 60 * 1_000),
        )
        .await?;

    // Assert
    let row = |level: ForecastLevel| {
        status
            .forecast
            .levels
            .iter()
            .find(|row| row.level == level)
            .map(|row| (row.tasks, row.blocked, row.median_blocked_ms, row.answered))
    };
    assert_eq!(row(ForecastLevel::Required), Some((1, 1, Some(3_000), 1)));
    assert_eq!(row(ForecastLevel::Unset), Some((1, 1, Some(4_000), 0)));
    assert_eq!(row(ForecastLevel::None), Some((2, 1, Some(1_000), 0)));
    assert_eq!(
        row(ForecastLevel::Likely),
        Some((1, 0, None, 0)),
        "a question is no answer"
    );
    let surprises: Vec<(u64, ForecastLevel, u64, Option<u64>)> = status
        .forecast
        .surprises
        .iter()
        .map(|surprise| {
            (
                surprise.number,
                surprise.level,
                surprise.blocked_ms,
                surprise.milestone,
            )
        })
        .collect();
    assert_eq!(
        surprises,
        [
            (4, ForecastLevel::None, 1_000, Some(1)),
            (2, ForecastLevel::Unset, 4_000, Some(1)),
        ]
    );
    assert_eq!(status.forecast.surprises[0].title, "Surprise");
    assert!(
        later.forecast.levels.iter().all(|row| row.tasks == 0),
        "tasks closed before the window are left out"
    );
    assert_eq!(later.forecast.surprises, Vec::new());

    Ok(())
}

/// Finishes task `number` with the claim `claim_id` of `account`,
/// `offset_ms` after [`TEST_NOW_MS`].
async fn finish_with(
    store: &dyn Store,
    number: u64,
    claim_id: &str,
    account: &Account,
    offset_ms: u64,
) -> TestResult {
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(claim_id),
            account,
            Finish::new("Done", None)?,
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}
