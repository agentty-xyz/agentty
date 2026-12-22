//! Onboarding milestone and tasks seeded when a project is created,
//! validated through Sync's own domain drafts from `ag_sync_types::onboarding`.

use ag_sync_types::human_input::Forecast;
use ag_sync_types::onboarding::{MILESTONE_TITLE, milestone_criteria, milestone_goal, tasks};

use crate::domain::account::Account;
use crate::domain::milestone::MilestoneDraft;
use crate::domain::project::Project;
use crate::domain::refusal::Refusal;
use crate::domain::task::{Draft, KindChange, Staleness};
use crate::store::{NewMilestone, NewTask, Seed};

/// Returns the onboarding milestone and tasks to seed when `project` is
/// created by `creator` at `staleness`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] if any seeded value fails Sync's draft rules.
pub fn seed(project: &Project, creator: &Account, staleness: Staleness) -> Result<Seed, Refusal> {
    let milestone_draft = MilestoneDraft::new(MILESTONE_TITLE, milestone_goal())?
        .with_criteria(&milestone_criteria())?;
    let milestone = NewMilestone {
        at_ms: staleness.now_ms,
        creator: creator.clone(),
        depends_on: Vec::new(),
        draft: milestone_draft,
        placement: None,
    };
    let mut seeded_tasks = Vec::new();
    for planned in tasks(project.id.key.as_str(), &project.repositories) {
        let draft = Draft::new(&planned.title, &planned.brief, 1)?
            .with_criteria(&planned.acceptance_criteria)?
            .with_human_input(Some(&Forecast::none()))?;
        seeded_tasks.push(NewTask {
            body: None,
            claim: None,
            creator: creator.clone(),
            depends_on: Vec::new(),
            draft,
            follows_up: None,
            guard: None,
            kind: KindChange::default(),
            links: Vec::new(),
            repository: planned.repository,
            session: None,
            staleness,
        });
    }

    Ok(Seed {
        milestone: Some(milestone),
        tasks: seeded_tasks,
    })
}

#[cfg(test)]
#[path = "onboarding_test.rs"]
mod tests;
