//! Members: a project exists only for the accounts that are its members.

use std::fmt::Debug;

use ag_sync_types::block::Request as BlockRequest;
use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::model::{MilestoneStatus, RoadmapScope, TaskKind, TaskLink, Wait};
use ag_sync_types::roadmap::RoadmapLimits;

use super::support_test::{
    Joinable, OWNER, RELAY_GOAL, STRANGER, TestResult, at, cancellation, claim, hold_first_task,
    key, new_milestone, new_task, owned, project, seed, seed_repository, start,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::dependency::DependencyChange;
use crate::domain::link::LinkChange;
use crate::domain::milestone::MilestoneEdit;
use crate::domain::project::{Project, ProjectAccess, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::search::{Scope, SearchQuery};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange};
use crate::service::test_support::{PROJECT_KEY, hubot, octocat};
use crate::store::{MilestoneLimits, PlannedTask, Releaser, Seed, StatusLimits, Store};

/// Returns whether `outcome` is the refusal of a project that does not
/// exist for the caller.
fn not_found<Value: Debug>(outcome: &Result<Value, SyncError>) -> bool {
    matches!(outcome, Err(SyncError::Refused(Refusal::ProjectNotFound)))
}

/// Returns `number` as the dependency to add.
fn depend_on(number: u64) -> DependencyChange {
    DependencyChange {
        add: vec![number],
        remove: Vec::new(),
    }
}

/// Returns whether each read of `project` finds no project.
async fn reads(store: &dyn Store, project: &ProjectAccess) -> TestResult<[bool; 8]> {
    let staleness = at(0);
    let query = SearchQuery::new("one", Scope::All, None)?;

    Ok([
        not_found(&store.overview(project, 10, 10, staleness).await),
        not_found(&store.status(project, StatusLimits::ANSWER, staleness).await),
        not_found(
            &store
                .roadmap(
                    project,
                    RoadmapScope::All,
                    None,
                    RoadmapLimits::ANSWER,
                    staleness,
                )
                .await,
        ),
        not_found(&store.task(project, 1, None).await),
        not_found(&store.search(project, &query).await),
        not_found(&store.changes(project, 0, 10).await),
        not_found(&store.milestones(project).await),
        not_found(
            &store
                .milestone(project, 1, MilestoneLimits::ANSWER, staleness)
                .await,
        ),
    ])
}

/// Returns whether each change of a task of `project`, valid for its
/// members, finds no project.
async fn task_changes(store: &dyn Store, project: &ProjectAccess) -> TestResult<[bool; 8]> {
    let planned = vec![PlannedTask {
        depends_on_new: Vec::new(),
        task: new_task("Four")?,
    }];
    let links = LinkChange {
        add: vec![TaskLink {
            label: None,
            target: "main".to_owned(),
        }],
        remove: Vec::new(),
    };
    let edit = EditRequest {
        research: None,
        human_input: None,
        keeps_person_only: false,
        acceptance_criteria: None,
        brief: None,
        title: Some("Renamed".to_owned()),
    };
    let kind = KindChange {
        review: None,
        research: None,
        found_in: None,
        kind: TaskKind::Bug,
    };
    let block = BlockRequest::Block {
        check_at_ms: None,
        reason: "Waiting".to_owned(),
        wait: Wait::Outside,
    };
    let (actor, at_ms) = (&hubot(), TEST_NOW_MS);

    Ok([
        not_found(&store.create_task(project, new_task("Three")?).await),
        not_found(&store.create_tasks(project, planned).await),
        not_found(&store.set_task_milestone(project, 2, 1, actor, at_ms).await),
        not_found(
            &store
                .change_task_dependencies(project, 2, depend_on(1), actor, None, at_ms)
                .await,
        ),
        not_found(
            &store
                .change_task_links(project, 1, links, actor, None, at_ms)
                .await,
        ),
        not_found(&store.edit_task(project, 1, edit, actor, None, at_ms).await),
        not_found(
            &store
                .change_task_kind(project, 1, kind, actor, None, at_ms)
                .await,
        ),
        not_found(
            &store
                .set_task_blocked(project, 1, block, actor, None, at_ms)
                .await,
        ),
    ])
}

/// Returns whether each change of a milestone of `project`, valid for its
/// members, finds no project.
async fn milestone_changes(store: &dyn Store, project: &ProjectAccess) -> TestResult<[bool; 5]> {
    let edit = MilestoneEdit::new((Some("Renamed"), None, None))?;
    let (actor, at_ms) = (&hubot(), TEST_NOW_MS);

    Ok([
        not_found(
            &store
                .create_milestone(project, new_milestone("Next")?)
                .await,
        ),
        not_found(&store.edit_milestone(project, 1, edit, actor, at_ms).await),
        not_found(
            &store
                .change_milestone_dependencies(project, 1, depend_on(2), actor, None, at_ms)
                .await,
        ),
        not_found(
            &store
                .close_milestone(project, 1, (MilestoneStatus::Done, None), actor, at_ms)
                .await,
        ),
        not_found(&store.reopen_milestone(project, 2, actor, at_ms).await),
    ])
}

/// Returns whether each claim of a task of `project`, and each step with
/// the live claim `clm_1` of task 1, finds no project.
async fn claim_changes(store: &dyn Store, project: &ProjectAccess) -> TestResult<[bool; 8]> {
    let proof = SecretHash::of("clm_1");
    let fresh = claim(hubot(), "clm_2", at(0), false)?;
    let takeover = claim(hubot(), "clm_3", at(0), true)?;
    let finish = Finish::new("Done", None)?;
    let holder = Releaser::Holder { note: None, proof };
    let (actor, at_ms) = (&hubot(), TEST_NOW_MS);

    Ok([
        not_found(&store.claim_task(project, 2, fresh).await),
        not_found(&store.claim_task(project, 1, takeover).await),
        not_found(
            &store
                .add_note(project, 1, proof, actor, Note::new("Note"), at_ms)
                .await,
        ),
        not_found(&store.report_activity(project, 1, proof, at_ms).await),
        not_found(
            &store
                .finish_task(project, 1, proof, actor, finish, at_ms)
                .await,
        ),
        not_found(&store.release_task(project, 1, holder, actor, at_ms).await),
        not_found(
            &store
                .release_task(project, 1, Releaser::Administrator, actor, at_ms)
                .await,
        ),
        not_found(
            &store
                .cancel_task(project, 2, &cancellation(), actor, at_ms)
                .await,
        ),
    ])
}

pub(crate) async fn a_project_does_not_exist_for_an_account_that_is_not_its_member(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the owner's project with tasks 1 and 2, task 1 held as
    // `clm_1`, its open M1 and its done M2, and the same project as another
    // account asks for it.
    hold_first_task(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Shipped")?)
        .await?;
    store
        .close_milestone(
            &key()?,
            2,
            (MilestoneStatus::Done, None),
            &hubot(),
            TEST_NOW_MS,
        )
        .await?;
    let stranger = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let before = store.changes(&key()?, 0, 1_000).await?;

    // Act
    let found = store.find_project(STRANGER, &key()?.project.key).await?;
    let reads = reads(store, &stranger).await?;
    let tasks = task_changes(store, &stranger).await?;
    let milestones = milestone_changes(store, &stranger).await?;
    let claims = claim_changes(store, &stranger).await?;
    let after = store.changes(&key()?, 0, 1_000).await?;
    let owners = store.find_project(OWNER, &key()?.project.key).await?;

    // Assert
    assert_eq!(found, None);
    assert_eq!(reads, [true; 8], "every read");
    assert_eq!(tasks, [true; 8], "every change of a task");
    assert_eq!(milestones, [true; 5], "every change of a milestone");
    assert_eq!(claims, [true; 8], "every claim, note, finish, and release");
    assert_eq!(after, before, "nothing changed");
    assert_eq!(owners, Some(project(PROJECT_KEY)?), "its owner is a member");

    Ok(())
}

/// A member finds a project it joined by its key beside its own projects,
/// and a key reaches no project the member does not belong to.
pub(crate) async fn a_member_finds_a_joined_project_by_its_key_and_no_other(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange: the owner's projects `acme` and `beta`, the stranger's own
    // `gamma`, and the stranger a member of `acme`.
    seed(store).await?;
    store
        .create_project(project("beta")?, Seed::default())
        .await?;
    let gamma = Project {
        id: owned("gamma", STRANGER)?.project,
        ..project("gamma")?
    };
    store.create_project(gamma.clone(), Seed::default()).await?;
    store.join(&key()?.project, STRANGER).await?;
    let shared = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };

    // Act
    let joined = store
        .find_project(STRANGER, &ProjectKey::parse(PROJECT_KEY)?)
        .await?;
    let own = store
        .find_project(STRANGER, &ProjectKey::parse("gamma")?)
        .await?;
    let not_joined = store
        .find_project(STRANGER, &ProjectKey::parse("beta")?)
        .await?;
    let not_theirs = store
        .find_project(OWNER, &ProjectKey::parse("gamma")?)
        .await?;
    let created = store
        .create_task(&shared, new_task("Shared work")?)
        .await?
        .value;
    let listed = store.list_projects(STRANGER, at(0)).await?;
    let as_owner = store.task(&key()?, created.task.number, None).await?;

    // Assert
    assert_eq!(
        joined,
        Some(project(PROJECT_KEY)?),
        "the owner's, by its key"
    );
    assert_eq!(own, Some(gamma));
    assert_eq!(not_joined, None, "membership of one project opens no other");
    assert_eq!(not_theirs, None);
    let rows: Vec<(String, u64, u64)> = listed
        .iter()
        .map(|listed| {
            (
                listed.project.id.key.as_str().to_owned(),
                listed.project.id.owner,
                listed.counts.unclaimed,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (PROJECT_KEY.to_owned(), OWNER, 1),
            ("gamma".to_owned(), STRANGER, 0),
        ],
        "by key, each with its own counts"
    );
    assert_eq!(as_owner.entry.task.title, "Shared work");

    Ok(())
}

/// No account creates a project under a key a project has, whether it is
/// a member of that project or not, and a refused creation changes nothing
/// and opens the project to no one.
pub(crate) async fn no_account_creates_a_project_under_a_taken_key(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange: the owner's `acme`, which the stranger joined and the
    // account 7 did not.
    seed(store).await?;
    store.join(&key()?.project, STRANGER).await?;
    let outsider = 7;
    let under = |owner: u64| -> TestResult<Project> {
        Ok(Project {
            id: owned(PROJECT_KEY, owner)?.project,
            name: "Taken".to_owned(),
            ..project(PROJECT_KEY)?
        })
    };

    // Act
    let by_member = store
        .create_project(under(STRANGER)?, Seed::default())
        .await;
    let by_outsider = store
        .create_project(under(outsider)?, Seed::default())
        .await;
    let found = store
        .find_project(outsider, &ProjectKey::parse(PROJECT_KEY)?)
        .await?;
    let listed = store.list_projects(outsider, at(0)).await?;
    let as_outsider = ProjectAccess {
        member: outsider,
        project: key()?.project,
    };
    let read = store.milestones(&as_outsider).await;
    let written = store
        .create_milestone(&as_outsider, new_milestone("Theirs now")?)
        .await;

    // Assert
    for created in [&by_member, &by_outsider] {
        assert!(
            matches!(created, Err(SyncError::Refused(Refusal::ProjectExists))),
            "{created:?}"
        );
    }
    assert_eq!(found, None, "a taken key opens no project");
    let keys: Vec<&str> = listed
        .iter()
        .map(|listed| listed.project.id.key.as_str())
        .collect();
    assert_eq!(keys, Vec::<&str>::new(), "the outsider lists nothing");
    assert!(not_found(&read), "{read:?}");
    assert!(not_found(&written), "{written:?}");
    assert_eq!(store.milestones(&key()?).await?.len(), 1, "nothing written");
    assert_eq!(
        store
            .find_project(STRANGER, &ProjectKey::parse(PROJECT_KEY)?)
            .await?,
        Some(project(PROJECT_KEY)?),
        "the project stays its owner's, as it was"
    );

    Ok(())
}

/// An owner whose own row is gone neither creates its project again nor
/// starts work in it, so the project and what it holds stay.
pub(crate) async fn an_owner_without_its_row_creates_its_project_again_nowhere(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    store.leave(&key()?.project, OWNER).await?;
    let again = project(PROJECT_KEY)?;
    let work = start(&octocat(), "clm_1", "Fix the oven reconnect", at(0))?;

    // Act
    let created = store.create_project(again, Seed::default()).await;
    let started = store.start_work(&key()?, work).await;
    store.join(&key()?.project, OWNER).await?;
    let milestones = store.milestones(&key()?).await?;

    // Assert
    assert!(matches!(
        created,
        Err(SyncError::Refused(Refusal::ProjectExists))
    ));
    assert!(not_found(&started), "{started:?}");
    assert_eq!(milestones.len(), 1, "the project kept its milestone");
    assert_eq!(
        store.changes(&key()?, 0, 10).await?.latest_seq,
        1,
        "the start created no task"
    );

    Ok(())
}

/// A member starts work in a project it joined and does not own: the task
/// lands there, held by the member, and the start answers the owner's
/// project.
pub(crate) async fn a_member_starts_work_in_a_joined_project(store: &dyn Joinable) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    store.join(&key()?.project, STRANGER).await?;
    let shared = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let work = start(&hubot(), "clm_h", "Fix the oven reconnect", at(0))?;

    // Act
    let started = store.start_work(&shared, work).await?;
    let as_owner = store.task(&key()?, started.entry.task.number, None).await?;
    let listed = store.list_projects(STRANGER, at(0)).await?;

    // Assert
    assert!(started.created);
    assert_eq!(started.project.id, key()?.project);
    assert_eq!(
        started.project.name,
        format!("Project {PROJECT_KEY}"),
        "the start answers the project it locked"
    );
    assert_eq!(
        as_owner.entry.hold.map(|hold| hold.account),
        Some(hubot()),
        "the owner sees the member's claim"
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].counts.in_progress, 1);

    Ok(())
}
