//! A service over the in-memory store with a manual clock and counting
//! randomness, shared by the sync unit suites.

use std::sync::Arc;

use ag_sync_types::model::Actor;
use tokio::sync::Notify;

use super::SyncService;
use crate::body::CreateProject;
use crate::clock::Clock;
use crate::clock::test_support::ManualClock;
use crate::domain::account::Account;
use crate::domain::idea::IdeaId;
use crate::domain::project::{Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::embedding::query::Queries;
use crate::entropy::Entropy;
use crate::entropy::test_support::{CountingEntropy, FailingEntropy};
use crate::store::memory::MemoryStore;
use crate::store::test_support::FailingStore;
use crate::store::{Seed, Store};

/// Four hours, the default stale threshold.
pub(crate) const STALE_AFTER_MS: u64 = 4 * 60 * 60 * 1_000;

/// The key of the project every harness starts with.
pub(crate) const PROJECT_KEY: &str = "acme";

/// The title of milestone 1, the open milestone every harness starts with.
pub(crate) const MILESTONE_TITLE: &str = "Oven and diffs";

/// The goal of milestone 1: the words the work the suites start shares with
/// it.
pub(crate) const MILESTONE_GOAL: &str = "Fix the oven reconnect and speed up the recipe view.";

/// The account that owns the project every harness starts with: `octocat`.
pub(crate) const OWNER: u64 = 583_231;

/// An account that owns no project.
pub(crate) const STRANGER: u64 = 480_938;

/// A service with a project, its open milestone 1, and its clock.
pub(crate) struct Harness {
    pub(crate) clock: ManualClock,
    /// The project as its owner, `octocat`, asks for it.
    pub(crate) project: ProjectAccess,
    pub(crate) service: Arc<SyncService>,
    /// The store under the service, which the suites make members in.
    pub(crate) store: Arc<MemoryStore>,
    /// What the service wakes the embedder with.
    pub(crate) wake: Arc<Notify>,
}

impl Harness {
    /// Returns a service over a fresh in-memory store that holds the
    /// project [`PROJECT_KEY`] of `octocat` and its open milestone 1.
    pub(crate) async fn new() -> Result<Self, SyncError> {
        Self::with_entropy(Arc::new(CountingEntropy::default()), None).await
    }

    /// Returns a harness whose searches embed their query through
    /// `queries`.
    pub(crate) async fn embedding(queries: Arc<Queries>) -> Result<Self, SyncError> {
        Self::with_entropy(Arc::new(CountingEntropy::default()), Some(queries)).await
    }

    /// Returns a harness whose randomness always fails.
    pub(crate) async fn without_entropy() -> Result<Self, SyncError> {
        Self::with_entropy(Arc::new(FailingEntropy), None).await
    }

    async fn with_entropy(
        entropy: Arc<dyn Entropy>,
        queries: Option<Arc<Queries>>,
    ) -> Result<Self, SyncError> {
        let clock = ManualClock::new();
        let store = Arc::new(MemoryStore::default());
        let wake = Arc::new(Notify::new());
        let mut service = SyncService::new(
            Arc::clone(&store) as Arc<dyn Store>,
            Arc::new(clock.clone()),
            entropy,
            STALE_AFTER_MS,
            Arc::clone(&wake),
        );
        if let Some(queries) = queries {
            service = service.with_queries(queries);
        }
        let service = Arc::new(service);
        let seeded = Project::new(
            OWNER,
            &CreateProject {
                actor: actor(),
                key: PROJECT_KEY.to_owned(),
                name: "Acme".to_owned(),
                repositories: Vec::new(),
            },
            clock.now_ms(),
        )?;
        store.create_project(seeded, Seed::default()).await?;
        let project = ProjectAccess {
            member: OWNER,
            project: ProjectId {
                key: ProjectKey::parse(PROJECT_KEY)?,
                owner: OWNER,
            },
        };
        store
            .find_project(OWNER, &project.project.key)
            .await?
            .ok_or_else(|| SyncError::Internal("the project was not created".into()))?;
        service
            .create_milestone(
                &project,
                &octocat(),
                (MILESTONE_TITLE, MILESTONE_GOAL, &[]),
                &[],
                (None, None),
            )
            .await?;

        Ok(Self {
            clock,
            project,
            service,
            store,
            wake,
        })
    }

    /// Has the project's owner say that agents decide nothing in it, so that
    /// every forecast waits on a person.
    pub(crate) async fn every_question_waits(&self) -> Result<(), SyncError> {
        self.store
            .set_agents_decide(&self.project, false, &octocat(), self.clock.now_ms())
            .await?;

        Ok(())
    }

    /// Stores the idea `number` with the words `text` as the project's owner,
    /// and returns its identifier.
    pub(crate) async fn store_idea(&self, number: u64, text: &str) -> Result<IdeaId, SyncError> {
        let id = IdeaId::parse(&format!("idea_{number:024x}"))
            .ok_or_else(|| SyncError::Internal("not an idea identifier".into()))?;
        self.store
            .submit_idea(&self.project, &id, text, &octocat(), self.clock.now_ms())
            .await?;

        Ok(id)
    }

    /// Returns another service over the same store and clock.
    pub(crate) fn other_service(&self) -> SyncService {
        SyncService::new(
            Arc::clone(&self.store) as Arc<dyn Store>,
            Arc::new(self.clock.clone()),
            Arc::new(CountingEntropy::default()),
            STALE_AFTER_MS,
            Arc::new(Notify::new()),
        )
    }
}

/// Returns a service whose store fails every operation, or authenticates
/// every token as `authenticates` and fails the rest.
pub(crate) fn failing_service(authenticates: Option<Account>) -> Arc<SyncService> {
    let store = authenticates.map_or_else(FailingStore::default, FailingStore::authenticating);

    Arc::new(SyncService::new(
        Arc::new(store),
        Arc::new(ManualClock::new()),
        Arc::new(CountingEntropy::default()),
        STALE_AFTER_MS,
        Arc::new(Notify::new()),
    ))
}

/// Returns the project that the account `owner` owns under `key` as the
/// account `member` asks for it.
pub(crate) fn access(member: u64, owner: u64, key: &str) -> Result<ProjectAccess, Refusal> {
    Ok(ProjectAccess {
        member,
        project: ProjectId {
            key: ProjectKey::parse(key)?,
            owner,
        },
    })
}

/// Returns the project [`OWNER`] owns under `key` as its owner asks for it.
pub(crate) fn own(key: &str) -> Result<ProjectAccess, Refusal> {
    access(OWNER, OWNER, key)
}

/// The administrator whose requests the suites make.
pub(crate) fn actor() -> Actor {
    Actor {
        github_id: 1,
        github_login: "admin".to_owned(),
    }
}

/// An account whose sessions work on tasks: [`OWNER`].
pub(crate) fn octocat() -> Account {
    Account {
        github_id: OWNER,
        github_login: "octocat".to_owned(),
    }
}

/// Another account whose sessions work on tasks: [`STRANGER`].
pub(crate) fn hubot() -> Account {
    Account {
        github_id: STRANGER,
        github_login: "hubot".to_owned(),
    }
}
