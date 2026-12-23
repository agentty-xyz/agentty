//! A closed pull request: it finishes or leaves a note on each open task that
//! links it, in the projects of the named accounts that list its repository,
//! and changes nothing when it comes again.

use ag_sync_types::block::Request;
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind, TaskLink, Wait};

use super::support_test::{
    Joinable, LISTED, OWNER, STRANGER, TestResult, admin, at, cancellation, claim, key,
    new_milestone, new_task, owned, project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::event::Event;
use crate::domain::milestone::AUTOMATIC_CLOSE_BODY;
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::pull_request::{Applied, ClosedPullRequest, LinkedTask};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::task::{KindChange, TaskStatus};
use crate::service::test_support::{PROJECT_KEY, hubot, octocat};
use crate::store::{NewTask, Seed, Store};

/// The address of the pull request the scenarios close.
pub(super) const PULL: &str = "https://github.com/acme/app/pull/12";

/// The same pull request as another session spells its address.
const PULL_FILES: &str = "https://github.com/Acme/App/pull/12/files";

/// The summary of a task without criteria that the merge finishes.
const FINISHED: &str =
    "Automatically finished: https://github.com/acme/app/pull/12 merged at 2026-11-24T10:00:00Z.";

/// When the stores are told of the closed pull request.
pub(super) const TOLD_MS: u64 = TEST_NOW_MS + 60_000;

/// Returns the pull request merged into the default branch.
pub(super) fn merge() -> ClosedPullRequest {
    ClosedPullRequest {
        closed_at_ms: TEST_NOW_MS,
        into_default_branch: true,
        merged: true,
        number: 12,
        repository: LISTED.to_owned(),
    }
}

/// Creates the project `access` names, listing `repositories`, with its open
/// milestone M1.
pub(super) async fn seed_listing(
    store: &dyn Store,
    access: &ProjectAccess,
    repositories: &[&str],
) -> TestResult {
    let owner = access.project.owner;
    let listing = Project {
        created_by: owner,
        id: access.project.clone(),
        repositories: repositories.iter().map(|name| (*name).to_owned()).collect(),
        ..project(access.project.key.as_str())?
    };
    store.create_project(listing, Seed::default()).await?;
    store
        .create_milestone(access, new_milestone("Ship")?)
        .await?;

    Ok(())
}

/// Returns `octocat`'s new task titled `title`, in [`LISTED`], that links
/// `target`.
pub(super) fn linking(title: &str, target: &str) -> TestResult<NewTask> {
    Ok(NewTask {
        links: vec![TaskLink {
            label: None,
            target: target.to_owned(),
        }],
        repository: Some(LISTED.to_owned()),
        ..new_task(title)?
    })
}

/// Has `account` claim task `number` of the project [`key`].
async fn hold(store: &dyn Store, number: u64, account: Account) -> TestResult {
    store
        .claim_task(
            &key()?,
            number,
            claim(account, &format!("clm_{number}"), at(0), false)?,
        )
        .await?;

    Ok(())
}

/// Applies `pull_request` to task `number` of the project [`key`].
pub(super) async fn apply(
    store: &dyn Store,
    number: u64,
    pull_request: &ClosedPullRequest,
) -> TestResult<Applied> {
    store
        .apply_pull_request(&key()?, number, pull_request, TOLD_MS)
        .await
}

/// Returns the events of the project [`key`] after `seq`.
async fn events_after(store: &dyn Store, seq: u64) -> TestResult<Vec<Event>> {
    Ok(store.changes(&key()?, seq, 100).await?.events)
}

/// Returns the `seq` of the latest event of the project [`key`].
async fn latest_seq(store: &dyn Store) -> TestResult<u64> {
    Ok(store.changes(&key()?, 0, 1).await?.latest_seq)
}

/// Returns the project key and number of each of `linked`.
fn named(linked: &[LinkedTask]) -> Vec<(&str, u64)> {
    linked
        .iter()
        .map(|task| (task.project.key.as_str(), task.number))
        .collect()
}

pub(crate) async fn a_merge_finishes_each_task_that_links_it_once_as_its_holder_or_the_owner(
    store: &dyn Store,
) -> TestResult {
    // Arrange: hubot holds task 1 and created task 2, which nobody holds;
    // task 3 links nothing, and is the latest that the owner created.
    seed_listing(store, &key()?, &[LISTED]).await?;
    let with_criterion = NewTask {
        draft: new_task("Held")?
            .draft
            .with_criteria(&["It works".to_owned()])?,
        ..linking("Held", PULL_FILES)?
    };
    let of_hubot = NewTask {
        creator: hubot(),
        ..linking("Free", PULL)?
    };
    let of_renamed_owner = NewTask {
        creator: Account {
            github_login: "octocat-renamed".to_owned(),
            ..octocat()
        },
        repository: Some(LISTED.to_owned()),
        ..new_task("Open")?
    };
    for task in [with_criterion, of_hubot, of_renamed_owner] {
        store.create_task(&key()?, task).await?;
    }
    hold(store, 1, hubot()).await?;
    let before = latest_seq(store).await?;

    // Act
    let linked = store.linked_tasks(&merge(), &[STRANGER, OWNER]).await?;
    let first = [
        apply(store, 1, &merge()).await?,
        apply(store, 2, &merge()).await?,
        apply(store, 3, &merge()).await?,
    ];
    let events = events_after(store, before).await?;
    let relinked = store.linked_tasks(&merge(), &[OWNER]).await?;
    let again = [
        apply(store, 1, &merge()).await?,
        apply(store, 2, &merge()).await?,
    ];

    // Assert
    assert_eq!(named(&linked), [(PROJECT_KEY, 1), (PROJECT_KEY, 2)]);
    assert_eq!(linked[0].project, key()?.project);
    assert_eq!(
        first,
        [Applied::Finished, Applied::Finished, Applied::Unchanged]
    );
    let unconfirmed = format!("{FINISHED} No one confirmed the acceptance criteria.");
    for (number, result_url, summary) in
        [(1, PULL_FILES, unconfirmed.as_str()), (2, PULL, FINISHED)]
    {
        let entry = store.task(&key()?, number, None).await?.entry;
        assert_eq!(entry.task.status, TaskStatus::Done);
        assert_eq!(entry.task.closed_at_ms, Some(TOLD_MS));
        assert_eq!(entry.task.result_url.as_deref(), Some(result_url));
        assert_eq!(entry.task.summary.as_deref(), Some(summary));
        assert!(!entry.task.criteria_confirmed);
        assert_eq!(entry.hold, None, "the finish ends the claim");
    }
    let recorded: Vec<_> = events
        .iter()
        .map(|event| {
            (
                event.kind,
                event.task,
                event.actor.as_str(),
                event.session.as_deref(),
                event.body.as_deref(),
                event.at_ms,
            )
        })
        .collect();
    assert_eq!(
        recorded,
        [
            (
                EventKind::TaskFinished,
                Some(1),
                "hubot",
                None,
                Some(unconfirmed.as_str()),
                TOLD_MS
            ),
            (
                EventKind::TaskFinished,
                Some(2),
                "octocat-renamed",
                None,
                Some(FINISHED),
                TOLD_MS
            ),
        ]
    );
    assert_eq!(relinked, []);
    assert_eq!(again, [Applied::Unchanged; 2]);
    assert_eq!(
        events_after(store, before).await?,
        events,
        "a merge told of twice is recorded once"
    );

    Ok(())
}

/// Creates the project [`key`] with six tasks that `hubot` holds and that
/// link the pull request: an ordinary one, and one each that another
/// repository, a block, its kind, a criterion, and an open question keep a
/// merge from finishing.
async fn seed_stopped(store: &dyn Store) -> TestResult {
    seed_listing(store, &key()?, &[LISTED, "acme/web"]).await?;
    let ordinary = linking("Other branch", PULL)?;
    let elsewhere = NewTask {
        repository: Some("acme/web".to_owned()),
        ..linking("Elsewhere", PULL)?
    };
    let blocked = linking("Blocked", PULL)?;
    let checkpoint = NewTask {
        kind: KindChange {
            kind: TaskKind::Checkpoint,
            ..KindChange::default()
        },
        ..linking("Checkpoint", PULL)?
    };
    let approved = NewTask {
        draft: new_task("Approved")?
            .draft
            .with_criteria(&["The owner approves the release".to_owned()])?,
        ..linking("Approved", PULL)?
    };
    let asking = NewTask {
        draft: new_task("Asking")?.draft.with_human_input(Some(&Forecast {
            kind: Some(Kind::Decision),
            level: Level::Likely,
            topic: None,
            what: Some("Pick the name".to_owned()),
            when: Some(When::MidWork),
        }))?,
        ..linking("Asking", PULL)?
    };
    for task in [ordinary, elsewhere, blocked, checkpoint, approved, asking] {
        store.create_task(&key()?, task).await?;
    }
    for number in 1..=6 {
        hold(store, number, hubot()).await?;
    }
    let block = Request::Block {
        check_at_ms: None,
        reason: "A vendor answers".to_owned(),
        wait: Wait::Outside,
    };
    store
        .set_task_blocked(&key()?, 3, block, &admin(), None, TEST_NOW_MS)
        .await?;

    Ok(())
}

pub(crate) async fn a_merge_that_may_not_finish_leaves_one_note_and_the_claim_as_it_was(
    store: &dyn Store,
) -> TestResult {
    // Arrange: each task has one reason of its own, and hubot holds them all.
    seed_stopped(store).await?;
    let other_branch = ClosedPullRequest {
        into_default_branch: false,
        ..merge()
    };
    let cases = [
        (
            1,
            other_branch,
            "the pull request merged into a branch other than the default one",
        ),
        (
            2,
            merge(),
            "it does not name the pull request's repository as its own",
        ),
        (3, merge(), "it is blocked"),
        (4, merge(), "a merge alone does not finish a checkpoint"),
        (5, merge(), "acceptance criterion 1 needs a person"),
        (
            6,
            merge(),
            "the input it needs from a person is not recorded",
        ),
    ];

    for (number, pull_request, reason) in cases {
        let before = store.task(&key()?, number, None).await?;
        let seq = latest_seq(store).await?;

        // Act
        let applied = apply(store, number, &pull_request).await?;
        let again = apply(store, number, &pull_request).await?;

        // Assert
        assert_eq!(
            (applied, again),
            (Applied::Noted, Applied::Unchanged),
            "#{number}"
        );
        let events = events_after(store, seq).await?;
        let recorded: Vec<_> = events
            .iter()
            .map(|event| {
                (
                    event.kind,
                    event.task,
                    event.actor.as_str(),
                    event.session.as_deref(),
                    event.body.clone(),
                )
            })
            .collect();
        assert_eq!(
            recorded,
            [(
                EventKind::NoteAdded,
                Some(number),
                "hubot",
                None,
                Some(format!(
                    "Automatically noted: {PULL} merged at 2026-11-24T10:00:00Z. The task stays \
                     open: {reason}."
                )),
            )]
        );
        let after = store.task(&key()?, number, None).await?.entry;
        assert_eq!(after.task.status, TaskStatus::Open);
        assert_eq!(
            after.hold, before.entry.hold,
            "the note is no activity of the claim"
        );
    }

    Ok(())
}

pub(crate) async fn a_close_without_merging_leaves_a_note_and_a_later_merge_still_finishes(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_listing(store, &key()?, &[LISTED]).await?;
    store
        .create_task(&key()?, linking("Reopened", PULL)?)
        .await?;
    let closed = ClosedPullRequest {
        merged: false,
        ..merge()
    };

    // Act
    let noted = apply(store, 1, &closed).await?;
    let again = apply(store, 1, &closed).await?;
    let open = store.task(&key()?, 1, None).await?;
    let merged = apply(store, 1, &merge()).await?;

    // Assert
    assert_eq!(
        [noted, again, merged],
        [Applied::Noted, Applied::Unchanged, Applied::Finished]
    );
    assert_eq!(open.entry.task.status, TaskStatus::Open);
    assert_eq!(
        open.events
            .last()
            .map(|event| (event.actor.as_str(), event.body.as_deref())),
        Some((
            "octocat",
            Some(
                "Automatically noted: https://github.com/acme/app/pull/12 closed at \
                 2026-11-24T10:00:00Z without merging. The task stays open."
            )
        ))
    );

    Ok(())
}

pub(crate) async fn only_open_tasks_of_the_accounts_projects_that_list_the_repository_are_matched(
    store: &dyn Store,
) -> TestResult {
    // Arrange: two projects of the owner list the repository in some case,
    // one lists another, and one that lists it is the stranger's.
    let abacus = owned("abacus", OWNER)?;
    let unlisted = owned("bakery", OWNER)?;
    let foreign = owned("citrus", STRANGER)?;
    seed_listing(store, &key()?, &[LISTED]).await?;
    seed_listing(store, &abacus, &["acme/web", "Acme/App"]).await?;
    seed_listing(store, &unlisted, &["acme/web"]).await?;
    seed_listing(store, &foreign, &[LISTED]).await?;
    for target in [
        PULL,
        "https://github.com/acme/app/pull/123",
        "https://github.com/acme/web/pull/12",
        "https://gitlab.com/acme/app/-/merge_requests/12",
        PULL,
        PULL_FILES,
    ] {
        store.create_task(&key()?, linking("Task", target)?).await?;
    }
    store
        .cancel_task(&key()?, 5, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    store.create_task(&abacus, linking("Task", PULL)?).await?;
    store
        .create_task(
            &unlisted,
            NewTask {
                repository: Some("acme/web".to_owned()),
                ..linking("Task", PULL)?
            },
        )
        .await?;
    store.create_task(&foreign, linking("Task", PULL)?).await?;

    // Act
    let own = store.linked_tasks(&merge(), &[OWNER]).await?;
    let strangers = store.linked_tasks(&merge(), &[STRANGER]).await?;
    let nobodys = store.linked_tasks(&merge(), &[]).await?;

    // Assert
    assert_eq!(
        named(&own),
        [("abacus", 1), (PROJECT_KEY, 1), (PROJECT_KEY, 6)],
        "by project key, then by number"
    );
    assert_eq!(named(&strangers), [("citrus", 1)]);
    assert_eq!(nobodys, []);

    Ok(())
}

pub(crate) async fn a_project_that_does_not_list_the_repository_is_never_changed(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the project stopped listing the repository after the read,
    // which no task names.
    seed_listing(store, &key()?, &[LISTED, "acme/web"]).await?;
    store
        .create_task(
            &key()?,
            NewTask {
                repository: Some("acme/web".to_owned()),
                ..linking("Task", PULL)?
            },
        )
        .await?;
    let linked = store.linked_tasks(&merge(), &[OWNER]).await?;
    store
        .change_repositories(
            &key()?,
            (&[], &[LISTED.to_owned()]),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let before = latest_seq(store).await?;

    // Act
    let applied = apply(store, 1, &merge()).await?;
    let missing = apply(store, 9, &merge()).await;
    let foreign = store
        .apply_pull_request(&owned(PROJECT_KEY, STRANGER)?, 1, &merge(), TOLD_MS)
        .await;

    // Assert
    assert_eq!(named(&linked), [(PROJECT_KEY, 1)]);
    assert_eq!(applied, Applied::Unchanged);
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(9)))),
        "{missing:?}"
    );
    assert!(
        matches!(foreign, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{foreign:?}"
    );
    assert_eq!(latest_seq(store).await?, before);

    Ok(())
}

pub(crate) async fn a_finish_that_empties_a_milestone_closes_it_and_queues_its_notice(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_listing(store, &key()?, &[LISTED]).await?;
    for title in ["One", "Two"] {
        store.create_task(&key()?, linking(title, PULL)?).await?;
    }

    // Act
    apply(store, 1, &merge()).await?;
    let one_open = store.milestones(&key()?).await?;
    let early = store.due_closures(TOLD_MS, 10).await?;
    apply(store, 2, &merge()).await?;
    let emptied = store.milestones(&key()?).await?;
    let due = store.due_closures(TOLD_MS, 10).await?;

    // Assert
    assert_eq!(one_open[0].status, MilestoneStatus::Open);
    assert_eq!(early, []);
    assert_eq!(emptied[0].status, MilestoneStatus::Done);
    assert_eq!(emptied[0].closed_at_ms, Some(TOLD_MS));
    let notices: Vec<_> = due
        .iter()
        .map(|due| {
            (
                due.project.key.as_str(),
                due.notice.key.milestone,
                due.notice.key.closed_at_ms,
            )
        })
        .collect();
    assert_eq!(notices, [(PROJECT_KEY, 1, TOLD_MS)]);
    let events = store.changes(&key()?, 0, 100).await?.events;
    assert_eq!(
        events.last().map(|event| (
            event.kind,
            event.milestone,
            event.actor.as_str(),
            event.session.as_deref(),
            event.body.as_deref()
        )),
        Some((
            EventKind::MilestoneDone,
            Some(1),
            "octocat",
            None,
            Some(AUTOMATIC_CLOSE_BODY)
        ))
    );

    Ok(())
}

pub(crate) async fn an_owner_who_created_no_task_is_named_by_its_identifier(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange: the project was handed to the stranger after the read.
    seed_listing(store, &key()?, &[LISTED]).await?;
    store.create_task(&key()?, linking("Task", PULL)?).await?;
    store.join(&key()?.project, STRANGER).await?;
    store.transfer_ownership(&key()?, STRANGER).await?;
    let handed = owned(PROJECT_KEY, STRANGER)?;

    // Act
    let of_the_former_owner = apply(store, 1, &merge()).await;
    let applied = store
        .apply_pull_request(&handed, 1, &merge(), TOLD_MS)
        .await?;
    let view = store.task(&handed, 1, None).await?;

    // Assert
    assert!(
        matches!(
            of_the_former_owner,
            Err(SyncError::Refused(Refusal::ProjectNotFound))
        ),
        "{of_the_former_owner:?}"
    );
    assert_eq!(applied, Applied::Finished);
    assert_eq!(
        view.events
            .last()
            .map(|event| (event.kind, event.actor.clone())),
        Some((EventKind::TaskFinished, format!("account {STRANGER}")))
    );

    Ok(())
}
