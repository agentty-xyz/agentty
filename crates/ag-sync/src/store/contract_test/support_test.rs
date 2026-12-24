//! Fixtures of the store contract scenarios.

use ag_sync_types::model::{Actor, MilestoneStatus};

use crate::body::StartWork;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::claim::ClaimRequest;
use crate::domain::milestone::{Milestone, MilestoneDraft};
use crate::domain::notice::{ClosureKey, Notice, NoticeKey, StaleKey, WaitKey};
use crate::domain::project::{Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::refusal::SyncError;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Cancellation, Draft, KindChange, Staleness};
use crate::domain::work::Work;
pub(crate) use crate::service::test_support::{OWNER, STRANGER};
use crate::service::test_support::{PROJECT_KEY, STALE_AFTER_MS, octocat};
use crate::store::{NewMilestone, NewTask, Seed, Store};

/// Result type of the suites.
pub(crate) type TestResult<Value = ()> = Result<Value, SyncError>;

/// A store whose suite can make an account a member of a project directly,
/// without an invitation, and remove one, which no port method does yet.
#[async_trait::async_trait]
pub(crate) trait Joinable: Store {
    /// Makes the account `member` a `member` of the project `project` names,
    /// refused when the account is a member of a project with its key.
    async fn join(&self, project: &ProjectId, member: u64) -> TestResult;

    /// Removes the account `member`'s row of the project `project` names,
    /// whatever its role.
    async fn leave(&self, project: &ProjectId, member: u64) -> TestResult;
}

/// A store whose suite can read a notice in any status, which no
/// port method answers: the notifier only reads the pending ones that are
/// due.
#[async_trait::async_trait]
pub(crate) trait Noticed: Store {
    /// Returns the notice `key` of the project `project` names, whatever its
    /// status, if the project has it.
    async fn notice(&self, project: &ProjectId, key: NoticeKey) -> TestResult<Option<Notice>>;

    /// Returns the milestone-closed notice `key` of the project `project`
    /// names, whatever its status, if the project has it.
    async fn closure(
        &self,
        project: &ProjectId,
        key: ClosureKey,
    ) -> TestResult<Option<Notice<ClosureKey>>>;

    /// Returns the stale-claim notice `key` of the project `project` names,
    /// whatever its status, if the project has it.
    async fn stale_notice(
        &self,
        project: &ProjectId,
        key: StaleKey,
    ) -> TestResult<Option<Notice<StaleKey>>>;

    /// Returns the wait notice `key` of the project `project` names, whatever
    /// its status, if the project has it.
    async fn wait_notice(
        &self,
        project: &ProjectId,
        key: WaitKey,
    ) -> TestResult<Option<Notice<WaitKey>>>;
}

/// Returns the project [`seed`] creates as its owner asks for it.
pub(crate) fn key() -> TestResult<ProjectAccess> {
    owned(PROJECT_KEY, OWNER)
}

/// Returns the project `key` of the account `owner` as that account asks
/// for it.
pub(crate) fn owned(key: &str, owner: u64) -> TestResult<ProjectAccess> {
    Ok(ProjectAccess {
        member: owner,
        project: ProjectId {
            key: ProjectKey::parse(key)?,
            owner,
        },
    })
}

/// Creates the project [`key`] in `store` with no milestone yet.
pub(crate) async fn seed_project(store: &dyn Store) -> TestResult {
    store
        .create_project(project(PROJECT_KEY)?, Seed::default())
        .await?;

    Ok(())
}

/// Creates the project [`key`] in `store` with its open milestone M1,
/// titled `Ship`, which [`new_task`] files under.
pub(crate) async fn seed(store: &dyn Store) -> TestResult {
    seed_project(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Ship")?)
        .await?;

    Ok(())
}

/// Creates the project [`key`] in `store` with tasks 1 and 2, task 1 held
/// by `octocat` with the claim `clm_1`.
pub(crate) async fn hold_first_task(store: &dyn Store) -> TestResult {
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    Ok(())
}

/// Returns the administrator who acts on a front end's behalf.
pub(crate) fn admin() -> Account {
    Account {
        github_id: 1,
        github_login: "admin".to_owned(),
    }
}

/// Returns the cancellation the tests that only need a closed task use.
pub(crate) fn cancellation() -> Cancellation {
    Cancellation {
        reason: "Abandoned on purpose".to_owned(),
        session: None,
    }
}

/// Returns the project `key` of [`OWNER`], created at [`TEST_NOW_MS`].
pub(crate) fn project(key: &str) -> TestResult<Project> {
    Ok(Project {
        agents_decide: true,
        created_by: OWNER,
        created_at_ms: TEST_NOW_MS,
        id: owned(key, OWNER)?.project,
        name: format!("Project {key}"),
        repositories: Vec::new(),
    })
}

/// Returns the staleness `offset_ms` after [`TEST_NOW_MS`].
pub(crate) fn at(offset_ms: u64) -> Staleness {
    Staleness {
        now_ms: TEST_NOW_MS + offset_ms,
        stale_after_ms: STALE_AFTER_MS,
    }
}

/// Returns `account`'s request, at `staleness`, for a claim whose
/// `claim_id` is `claim_id`.
pub(crate) fn claim(
    account: Account,
    claim_id: &str,
    staleness: Staleness,
    takeover: bool,
) -> TestResult<ClaimRequest> {
    Ok(ClaimRequest::new(
        account,
        SecretHash::of(claim_id),
        Some("api"),
        staleness,
        takeover,
    )?)
}

/// Returns `octocat`'s new task titled `title` at [`TEST_NOW_MS`], without
/// a claim or the guard, filed under M1.
pub(crate) fn new_task(title: &str) -> TestResult<NewTask> {
    Ok(NewTask {
        body: None,
        kind: KindChange::default(),
        links: Vec::new(),
        claim: None,
        creator: octocat(),
        depends_on: Vec::new(),
        draft: Draft::new(title, &format!("Brief of {title}"), 1)?,
        follows_up: None,
        guard: None,
        repository: None,
        session: None,
        staleness: at(0),
    })
}

/// Returns `octocat`'s new milestone titled `title` at [`TEST_NOW_MS`].
pub(crate) fn new_milestone(title: &str) -> TestResult<NewMilestone> {
    Ok(NewMilestone {
        at_ms: TEST_NOW_MS,
        creator: octocat(),
        depends_on: Vec::new(),
        draft: MilestoneDraft::new(title, &format!("Goal of {title}"))?,
        placement: None,
    })
}

/// Returns `octocat`'s new task titled `title`, without a claim or the
/// guard, filed under milestone `milestone`.
pub(crate) fn new_task_in(title: &str, milestone: u64) -> TestResult<NewTask> {
    Ok(NewTask {
        draft: Draft::new(title, &format!("Brief of {title}"), milestone)?,
        ..new_task(title)?
    })
}

/// Creates tasks titled `titles` in order, numbered from 1.
pub(crate) async fn create_tasks(store: &dyn Store, titles: &[&str]) -> TestResult {
    for title in titles {
        store.create_task(&key()?, new_task(title)?).await?;
    }

    Ok(())
}

/// The remote of the repository the start scenarios work in.
pub(crate) const REPOSITORY: &str = "github.com/acme/app";

/// The repository [`REPOSITORY`] names, as a project lists it.
pub(crate) const LISTED: &str = "acme/app";

/// The goal of the milestone [`seed_repository`] creates, close to the
/// titles the start scenarios use.
pub(crate) const RELAY_GOAL: &str = "Fix the oven reconnect and speed up the recipe view.";

/// Creates the project [`key`], which lists no repository, with its open
/// milestone M1, titled `Ship`, whose goal is `goal`.
pub(crate) async fn seed_repository(store: &dyn Store, goal: &str) -> TestResult {
    store
        .create_project(project(PROJECT_KEY)?, Seed::default())
        .await?;
    store
        .create_milestone(
            &key()?,
            NewMilestone {
                at_ms: TEST_NOW_MS,
                creator: octocat(),
                depends_on: Vec::new(),
                draft: MilestoneDraft::new("Ship", goal)?,
                placement: None,
            },
        )
        .await?;

    Ok(())
}

/// Returns `account`'s start of work titled `title`, at `staleness`, with
/// the claim `claim_id`.
pub(crate) fn start(
    account: &Account,
    claim_id: &str,
    title: &str,
    staleness: Staleness,
) -> TestResult<Work> {
    starting(account, claim_id, title, staleness, |_| {})
}

/// Returns the start [`start`] returns, with `adjust` applied to its request
/// first.
pub(crate) fn starting(
    account: &Account,
    claim_id: &str,
    title: &str,
    staleness: Staleness,
    adjust: impl FnOnce(&mut StartWork),
) -> TestResult<Work> {
    let mut request = StartWork {
        actor: Actor {
            github_id: account.github_id,
            github_login: account.github_login.clone(),
        },
        brief: format!("Brief of {title}"),
        not_duplicates: Vec::new(),
        repository: REPOSITORY.to_owned(),
        session: Some("studio".to_owned()),
        takeover: None,
        task_number: None,
        title: title.to_owned(),
    };
    adjust(&mut request);

    Ok(Work::new(&request, SecretHash::of(claim_id), staleness)?)
}

/// Closes milestone `number` of [`key`] as `status` as the administrator at
/// `at_ms`, confirming no criteria.
pub(crate) async fn close_as(
    store: &dyn Store,
    number: u64,
    status: MilestoneStatus,
    at_ms: u64,
) -> Result<Milestone, SyncError> {
    store
        .close_milestone(&key()?, number, (status, None), &admin(), at_ms)
        .await
}
