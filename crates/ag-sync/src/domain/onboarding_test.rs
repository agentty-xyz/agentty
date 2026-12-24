use ag_sync_types::human_input::{Forecast, Level};
use ag_sync_types::model::TaskKind;
use ag_sync_types::onboarding::MILESTONE_TITLE;

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::onboarding::seed;
use crate::domain::project::{Project, ProjectId, ProjectKey};
use crate::domain::refusal::Refusal;
use crate::domain::task::Staleness;
use crate::service::test_support::{OWNER, STALE_AFTER_MS, octocat};

fn project(repositories: Vec<String>) -> Result<Project, Refusal> {
    Ok(Project {
        agents_decide: true,
        created_by: OWNER,
        created_at_ms: TEST_NOW_MS,
        id: ProjectId {
            key: ProjectKey::parse("acme")?,
            owner: OWNER,
        },
        name: "Acme".to_owned(),
        repositories,
    })
}

fn staleness() -> Staleness {
    Staleness {
        now_ms: TEST_NOW_MS,
        stale_after_ms: STALE_AFTER_MS,
    }
}

#[test]
fn project_without_repositories_seeds_milestone_and_one_task_naming_none() -> Result<(), Refusal> {
    // Arrange
    let creator: Account = octocat();
    let project = project(Vec::new())?;

    // Act
    let seeded = seed(&project, &creator, staleness())?;

    // Assert
    let milestone = seeded.milestone.expect("milestone");
    assert_eq!(milestone.at_ms, TEST_NOW_MS);
    assert_eq!(milestone.creator, creator);
    assert_eq!(milestone.depends_on, [] as [u64; 0]);
    assert_eq!(milestone.draft.title, MILESTONE_TITLE);
    assert_eq!(milestone.draft.acceptance_criteria.len(), 1);
    assert_eq!(seeded.tasks.len(), 1);
    let task = &seeded.tasks[0];
    assert_eq!(task.repository, None);
    assert_eq!(task.draft.milestone, 1);
    assert_eq!(task.kind.kind, TaskKind::Task);
    assert_eq!(
        task.draft.human_input.as_ref().map(|input| input.level),
        Some(Level::None)
    );
    assert_eq!(task.draft.human_input, Some(Forecast::none()));
    assert!(task.claim.is_none());
    assert!(task.session.is_none());

    Ok(())
}

#[test]
fn project_with_repositories_seeds_one_task_per_repository_in_order() -> Result<(), Refusal> {
    // Arrange
    let creator = octocat();
    let repositories = vec!["acme/app".to_owned(), "acme/web".to_owned()];
    let project = project(repositories)?;

    // Act
    let seeded = seed(&project, &creator, staleness())?;

    // Assert
    assert!(seeded.milestone.is_some());
    assert_eq!(seeded.tasks.len(), 2);
    assert_eq!(seeded.tasks[0].repository.as_deref(), Some("acme/app"));
    assert_eq!(seeded.tasks[1].repository.as_deref(), Some("acme/web"));
    for task in &seeded.tasks {
        assert_eq!(task.draft.milestone, 1);
        assert_eq!(task.draft.acceptance_criteria.len(), 3);
        assert_eq!(task.draft.human_input, Some(Forecast::none()));
        assert_eq!(task.kind.kind, TaskKind::Task);
    }

    Ok(())
}
