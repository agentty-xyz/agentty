//! A project's repositories, the repository each task names, and what a
//! start of work records from its remote.

use ag_sync_types::model::{DoneWork, EventKind, RoadmapScope};
use ag_sync_types::roadmap::{self, RoadmapLimits};

use super::support_test::{
    Joinable, LISTED, RELAY_GOAL, STRANGER, TestResult, at, cancellation, claim, key, new_task,
    project, seed, seed_repository, start, starting,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::milestone::MilestoneDraft;
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::roadmap::read_time;
use crate::domain::search::{Scope, SearchQuery};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{PROJECT_KEY, hubot, octocat};
use crate::store::{NewMilestone, NewTask, PlannedTask, Seed, Store};

/// The second repository the scenarios list.
const INTERNAL: &str = "acme/web";

/// The session the scenarios' changes carry.
const SESSION: &str = "studio";

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// Returns the message of an invalid refusal, and nothing for any other
/// outcome.
fn invalid<Value>(outcome: &Result<Value, SyncError>) -> String {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => message.clone(),
        _ => String::new(),
    }
}

/// Creates the project [`key`], listing `listed`, with its open milestone
/// M1, whose goal is [`RELAY_GOAL`].
async fn seed_listing(store: &dyn Store, listed: &[&str]) -> TestResult {
    store
        .create_project(
            Project {
                repositories: names(listed),
                ..project(PROJECT_KEY)?
            },
            Seed::default(),
        )
        .await?;
    store
        .create_milestone(
            &key()?,
            NewMilestone {
                at_ms: TEST_NOW_MS,
                creator: octocat(),
                depends_on: Vec::new(),
                draft: MilestoneDraft::new("Ship", RELAY_GOAL)?,
                placement: None,
            },
        )
        .await?;

    Ok(())
}

/// Returns the task [`new_task`] returns, naming `repository`.
fn filed(title: &str, repository: Option<&str>) -> TestResult<NewTask> {
    Ok(NewTask {
        repository: repository.map(str::to_owned),
        ..new_task(title)?
    })
}

/// Returns the task [`filed`] returns as a task of a call.
fn planned(title: &str, repository: Option<&str>) -> TestResult<PlannedTask> {
    Ok(PlannedTask {
        depends_on_new: Vec::new(),
        task: filed(title, repository)?,
    })
}

pub(crate) async fn a_task_names_a_listed_repository_as_the_list_spells_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_listing(store, &[LISTED, INTERNAL]).await?;

    // Act
    let named = store
        .create_task(&key()?, filed("One", Some("Acme/WEB"))?)
        .await?
        .value;
    let missing = store.create_task(&key()?, filed("Two", None)?).await;
    let unlisted = store
        .create_task(&key()?, filed("Three", Some("acme/other"))?)
        .await;
    let call = store
        .create_tasks(
            &key()?,
            vec![planned("Four", Some(LISTED))?, planned("Five", None)?],
        )
        .await;
    let filed_call = store
        .create_tasks(&key()?, vec![planned("Six", Some(LISTED))?])
        .await?
        .value;

    // Assert
    assert_eq!(named.task.repository.as_deref(), Some(INTERNAL));
    assert!(
        invalid(&missing).starts_with("repository is required"),
        "{missing:?}"
    );
    assert!(
        invalid(&unlisted).starts_with("repository acme/other is not one of"),
        "{unlisted:?}"
    );
    assert!(
        invalid(&call).starts_with("@2: repository is required"),
        "{call:?}"
    );
    let created: Vec<_> = filed_call
        .iter()
        .map(|entry| (entry.task.number, entry.task.repository.as_deref()))
        .collect();
    assert_eq!(
        created,
        [(2, Some(LISTED))],
        "a refused call creates nothing"
    );

    Ok(())
}

pub(crate) async fn a_project_without_repositories_files_tasks_naming_none(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;

    // Act
    let created = store.create_task(&key()?, new_task("One")?).await?.value;
    let named = store
        .create_task(&key()?, filed("Two", Some(LISTED))?)
        .await;

    // Assert
    assert_eq!(created.task.repository, None);
    assert!(
        invalid(&named).ends_with("it lists none, so leave repository out"),
        "{named:?}"
    );

    Ok(())
}

pub(crate) async fn a_task_moves_to_another_listed_repository_in_any_state(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_listing(store, &[LISTED, INTERNAL]).await?;
    store
        .create_task(&key()?, filed("One", Some(LISTED))?)
        .await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &octocat(), TEST_NOW_MS)
        .await?;
    let session = || Some(SESSION.to_owned());

    // Act
    let moved = store
        .set_task_repository(&key()?, 1, "acme/Web", &hubot(), session(), 7)
        .await?;
    let again = store
        .set_task_repository(&key()?, 1, INTERNAL, &hubot(), session(), 8)
        .await?;
    let unlisted = store
        .set_task_repository(&key()?, 1, "acme/other", &hubot(), session(), 9)
        .await;
    let missing = store
        .set_task_repository(&key()?, 9, INTERNAL, &hubot(), session(), 9)
        .await;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(moved.task.repository.as_deref(), Some(INTERNAL));
    assert_eq!(again.task.repository.as_deref(), Some(INTERNAL));
    assert!(
        invalid(&unlisted).starts_with("repository acme/other"),
        "{unlisted:?}"
    );
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(9)))),
        "{missing:?}"
    );
    let set: Vec<_> = view
        .events
        .iter()
        .filter(|event| event.kind == EventKind::TaskRepositorySet)
        .map(|event| {
            (
                event.body.as_deref(),
                event.actor.as_str(),
                event.session.as_deref(),
                event.at_ms,
            )
        })
        .collect();
    assert_eq!(
        set,
        [(Some("acme/web, was acme/app"), "hubot", Some(SESSION), 7)],
        "naming the same repository again appends nothing"
    );

    Ok(())
}

pub(crate) async fn the_owner_changes_the_repositories_and_each_change_is_an_event(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_listing(store, &[LISTED]).await?;
    store
        .create_task(&key()?, filed("One", Some(LISTED))?)
        .await?;
    let before = store.changes(&key()?, 0, 10).await?.latest_seq;
    let change = |add: &[&str], remove: &[&str]| (names(add), names(remove));
    let session = || Some(SESSION.to_owned());

    // Act
    let (add, remove) = change(&["acme/docs", INTERNAL], &[]);
    let added = store
        .change_repositories(&key()?, (&add, &remove), &octocat(), session(), 5)
        .await?;
    let (add, remove) = change(&[], &[LISTED]);
    let in_use = store
        .change_repositories(&key()?, (&add, &remove), &octocat(), session(), 6)
        .await;
    store
        .cancel_task(&key()?, 1, &cancellation(), &octocat(), 7)
        .await?;
    // The cancellation also closes the milestone, which logs a second event.
    let after_cancel = store.changes(&key()?, 0, 10).await?.latest_seq;
    let (add, remove) = change(&[], &["ACME/APP", "acme/docs"]);
    let removed = store
        .change_repositories(&key()?, (&add, &remove), &octocat(), session(), 8)
        .await?;
    let (add, remove) = change(&[INTERNAL], &["acme/never-listed"]);
    let unchanged = store
        .change_repositories(&key()?, (&add, &remove), &octocat(), session(), 9)
        .await?;
    let found = store
        .find_project(key()?.member, &key()?.project.key)
        .await?;
    let changes = store.changes(&key()?, before, 10).await?;

    // Assert
    assert_eq!(added.repositories, [LISTED, "acme/docs", INTERNAL]);
    assert_eq!(
        invalid(&in_use),
        "remove names acme/app, which open tasks name: #1; give them another repository first"
    );
    assert_eq!(removed.repositories, [INTERNAL]);
    assert_eq!(unchanged.repositories, [INTERNAL]);
    assert_eq!(
        found.map(|project| project.repositories),
        Some(names(&[INTERNAL]))
    );
    let logged: Vec<_> = changes
        .events
        .iter()
        .filter(|event| !(after_cancel - 1..=after_cancel).contains(&event.seq))
        .map(|event| {
            (
                event.kind,
                event.body.as_deref(),
                event.task,
                event.milestone,
                event.session.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        logged,
        [
            (
                EventKind::ProjectRepositoryAdded,
                Some("acme/docs"),
                None,
                None,
                Some(SESSION)
            ),
            (
                EventKind::ProjectRepositoryAdded,
                Some(INTERNAL),
                None,
                None,
                Some(SESSION)
            ),
            (
                EventKind::ProjectRepositoryRemoved,
                Some(LISTED),
                None,
                None,
                Some(SESSION)
            ),
            (
                EventKind::ProjectRepositoryRemoved,
                Some("acme/docs"),
                None,
                None,
                Some(SESSION)
            ),
        ],
        "a refused change and one that leaves the list as it was append nothing"
    );
    assert_eq!(changes.latest_seq, after_cancel + 2);

    Ok(())
}

pub(crate) async fn a_roadmap_answers_the_repository_of_each_open_and_done_task(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_listing(store, &[LISTED, INTERNAL]).await?;
    store
        .create_task(&key()?, filed("One", Some(LISTED))?)
        .await?;
    store
        .create_task(&key()?, filed("Two", Some(INTERNAL))?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_done_2", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            2,
            SecretHash::of("clm_done_2"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    let read = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            Some(DoneWork::Show),
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;

    // Act
    let roadmap = roadmap::build(
        read,
        RoadmapScope::All,
        Some(DoneWork::Show),
        RoadmapLimits::ANSWER,
        read_time(at(0)),
    );

    // Assert
    let named: Vec<_> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.repository.as_deref()))
        .collect();
    assert_eq!(named, [(1, Some(LISTED)), (2, Some(INTERNAL))]);

    Ok(())
}

pub(crate) async fn a_search_keeps_to_the_tasks_of_a_repository(store: &dyn Store) -> TestResult {
    // Arrange
    seed_listing(store, &[LISTED, INTERNAL]).await?;
    store
        .create_task(&key()?, filed("Fix the oven reconnect", Some(LISTED))?)
        .await?;
    store
        .create_task(&key()?, filed("Document the oven", Some(INTERNAL))?)
        .await?;
    let query = |repository: Option<&str>| -> TestResult<SearchQuery> {
        Ok(SearchQuery {
            repository: repository.map(str::to_owned),
            ..SearchQuery::new("oven", Scope::All, None)?
        })
    };

    // Act
    let internal = store.search(&key()?, &query(Some("Acme/web"))?).await?;
    let every = store.search(&key()?, &query(None)?).await?;

    // Assert
    let numbers = |found: &[crate::store::Found]| -> Vec<u64> {
        let mut numbers: Vec<u64> = found.iter().map(|hit| hit.entry.task.number).collect();
        numbers.sort_unstable();
        numbers
    };
    assert_eq!(numbers(&internal.found), [2]);
    assert_eq!(numbers(&every.found), [1, 2]);

    Ok(())
}

pub(crate) async fn a_start_records_the_listed_repository_of_its_remote(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 was filed before the project listed repositories, so it
    // names none; #2 names the other repository
    seed_repository(store, RELAY_GOAL).await?;
    store
        .create_task(&key()?, new_task("Speed up the recipe view")?)
        .await?;
    let (add, remove) = (names(&[LISTED, INTERNAL]), Vec::new());
    store
        .change_repositories(&key()?, (&add, &remove), &octocat(), None, TEST_NOW_MS)
        .await?;
    store
        .create_task(&key()?, filed("Fix the oven reconnect", Some(INTERNAL))?)
        .await?;

    // Act
    let claimed = store
        .start_work(
            &key()?,
            start(&octocat(), "clm_1", "Speed up the recipe view", at(0))?,
        )
        .await?;
    let kept = store
        .start_work(
            &key()?,
            start(&hubot(), "clm_2", "Fix the oven reconnect", at(0))?,
        )
        .await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert!(!claimed.created);
    assert_eq!(
        (
            claimed.entry.task.number,
            claimed.entry.task.repository.as_deref()
        ),
        (1, Some(LISTED))
    );
    assert_eq!(
        (
            kept.entry.task.number,
            kept.entry.task.repository.as_deref()
        ),
        (2, Some(INTERNAL)),
        "a task that names another repository keeps it"
    );
    let kinds: Vec<_> = view.events.iter().map(|event| event.kind).collect();
    assert_eq!(
        kinds,
        [
            EventKind::TaskCreated,
            EventKind::TaskClaimed,
            EventKind::TaskRepositorySet
        ]
    );
    assert_eq!(
        view.events.last().map(|event| event.session.as_deref()),
        Some(Some("studio")),
        "the start's session labels the repository it records"
    );

    Ok(())
}

pub(crate) async fn a_start_files_its_task_in_the_listed_repository_of_its_remote(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_listing(store, &[LISTED]).await?;
    let elsewhere = starting(
        &hubot(),
        "clm_2",
        "Speed up the recipe view",
        at(0),
        |request| "gitlab.com/acme/app".clone_into(&mut request.repository),
    )?;

    // Act
    let listed = store
        .start_work(
            &key()?,
            start(&octocat(), "clm_1", "Fix the oven reconnect", at(0))?,
        )
        .await?;
    let unlisted = store.start_work(&key()?, elsewhere).await?;

    // Assert
    assert!(listed.created && unlisted.created);
    assert_eq!(listed.entry.task.repository.as_deref(), Some(LISTED));
    assert_eq!(
        unlisted.entry.task.repository, None,
        "a remote the project does not list names no repository"
    );

    Ok(())
}

/// Only the owner changes the list; any member moves a task to another
/// listed repository.
pub(crate) async fn only_the_owner_changes_the_repositories(store: &dyn Joinable) -> TestResult {
    // Arrange
    seed_listing(store, &[LISTED]).await?;
    store
        .create_task(&key()?, filed("One", Some(LISTED))?)
        .await?;
    store.join(&key()?.project, STRANGER).await?;
    let member = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let (add, remove) = (names(&[INTERNAL]), Vec::new());
    let before = store.changes(&key()?, 0, 10).await?.latest_seq;

    // Act
    let refused = store
        .change_repositories(&member, (&add, &remove), &hubot(), None, 5)
        .await;
    let unchanged = store.changes(&key()?, 0, 10).await?.latest_seq;
    store
        .change_repositories(&key()?, (&add, &remove), &octocat(), None, 6)
        .await?;
    let moved = store
        .set_task_repository(&member, 1, INTERNAL, &hubot(), None, 7)
        .await?;

    // Assert
    assert!(
        matches!(refused, Err(SyncError::Refused(Refusal::NotOwner))),
        "{refused:?}"
    );
    assert_eq!(unchanged, before, "a refused change appends nothing");
    assert_eq!(moved.task.repository.as_deref(), Some(INTERNAL));

    Ok(())
}
