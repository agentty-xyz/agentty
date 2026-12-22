//! Projects, overviews, change listings, and search.

use ag_sync_types::model::{EventKind, MilestoneStatus, TaskState};
use ag_sync_types::onboarding::{MILESTONE_TITLE, milestone_criteria};

use super::support_test::{
    OWNER, STRANGER, TestResult, admin, at, cancellation, claim, close_as, create_tasks, key,
    new_milestone, new_task, owned, project, seed, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::milestone::MilestoneEdit;
use crate::domain::onboarding;
use crate::domain::project::{Project, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::search::{Scope, SearchQuery};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};
use crate::store::{
    Counts, Listed, MilestoneLimits, NewTask, Releaser, Searched, Seed, StatusLimits, Store,
};

pub(crate) async fn projects_are_created_once_per_key_and_listed_by_key(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let strangers = |key: &str| -> TestResult<Project> {
        Ok(Project {
            id: owned(key, STRANGER)?.project,
            ..project(key)?
        })
    };

    // Act
    let created = store
        .create_project(project("web")?, Seed::default())
        .await?;
    store
        .create_project(project("api")?, Seed::default())
        .await?;
    let again = store.create_project(project("web")?, Seed::default()).await;
    let same_key_elsewhere = store
        .create_project(strangers("web")?, Seed::default())
        .await;
    let own_elsewhere = store
        .create_project(strangers("cli")?, Seed::default())
        .await?;
    let listed = store.list_projects(OWNER, at(0)).await?;
    let listed_elsewhere = store.list_projects(STRANGER, at(0)).await?;
    let members = store.member_projects(OWNER).await?;
    let members_elsewhere = store.member_projects(STRANGER).await?;
    let found = store
        .find_project(OWNER, &ProjectKey::parse("web")?)
        .await?;
    let found_elsewhere = store
        .find_project(STRANGER, &ProjectKey::parse("web")?)
        .await?;
    let missing = store
        .find_project(OWNER, &ProjectKey::parse("docs")?)
        .await?;
    let not_theirs = store
        .find_project(STRANGER, &ProjectKey::parse("api")?)
        .await?;

    // Assert
    assert_eq!(created, project("web")?);
    assert!(matches!(
        again,
        Err(SyncError::Refused(Refusal::ProjectExists))
    ));
    assert!(matches!(
        same_key_elsewhere,
        Err(SyncError::Refused(Refusal::ProjectExists))
    ));
    let keys = |listed: &[Listed]| -> Vec<String> {
        listed
            .iter()
            .map(|listed| listed.project.id.key.as_str().to_owned())
            .collect()
    };
    assert_eq!(keys(&listed), ["api", "web"]);
    assert_eq!(keys(&listed_elsewhere), ["cli"]);
    assert_eq!(listed[0].counts, Counts::default());
    assert_eq!(listed[0].open_milestones, Vec::new());
    assert_eq!(
        members,
        [project("api")?, project("web")?],
        "the projects of the account, by key, as it lists them"
    );
    assert_eq!(members_elsewhere.len(), 1);
    assert_eq!(members_elsewhere.first(), Some(&own_elsewhere));
    assert_eq!(found, Some(created));
    assert_eq!(found_elsewhere, None, "the key is the owner's project");
    assert_eq!(
        store
            .find_project(STRANGER, &ProjectKey::parse("cli")?)
            .await?,
        Some(own_elsewhere)
    );
    assert_eq!(missing, None);
    assert_eq!(not_theirs, None);

    Ok(())
}

/// The list answers each project's open milestones, and only those of the
/// projects the account is a member of.
pub(crate) async fn the_list_answers_the_open_milestones_of_each_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 and M3 of the account's project stay open, M2 closes, and
    // another account's project has an open milestone of its own.
    seed(store).await?;
    for title in ["Closed", "Later"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    close_as(store, 2, MilestoneStatus::Done, TEST_NOW_MS).await?;
    let theirs = owned("theirs", STRANGER)?;
    store
        .create_project(
            Project {
                id: theirs.project.clone(),
                ..project("theirs")?
            },
            Seed::default(),
        )
        .await?;
    store
        .create_milestone(&theirs, new_milestone("Theirs")?)
        .await?;

    // Act
    let listed = store.list_projects(OWNER, at(0)).await?;
    let listed_elsewhere = store.list_projects(STRANGER, at(0)).await?;

    // Assert
    let open = |listed: &Listed| -> Vec<(u64, String)> {
        let mut open: Vec<(u64, String)> = listed
            .open_milestones
            .iter()
            .map(|milestone| (milestone.number, milestone.title.clone()))
            .collect();
        open.sort();
        open
    };
    assert_eq!(listed.len(), 1);
    assert_eq!(
        open(&listed[0]),
        [(1, "Ship".to_owned()), (3, "Later".to_owned())]
    );
    assert_eq!(listed_elsewhere.len(), 1);
    assert_eq!(open(&listed_elsewhere[0]), [(1, "Theirs".to_owned())]);

    Ok(())
}

pub(crate) async fn counts_follow_the_derived_state(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four", "Five"]).await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    store
        .claim_task(
            &key()?,
            3,
            claim(octocat(), "clm_3", at(STALE_AFTER_MS), false)?,
        )
        .await?;
    store
        .cancel_task(&key()?, 4, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    store
        .claim_task(&key()?, 5, claim(octocat(), "clm_5", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            5,
            SecretHash::of("clm_5"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;

    // Act
    let listed = store.list_projects(OWNER, at(STALE_AFTER_MS + 1)).await?;

    // Assert
    assert_eq!(
        listed[0].counts,
        Counts {
            open_bugs: 0,
            owner_queue: 0,
            canceled: 1,
            closed: 2,
            done: 1,
            in_progress: 1,
            stale: 1,
            unclaimed: 1,
        }
    );

    Ok(())
}

pub(crate) async fn overviews_answer_open_tasks_the_latest_closed_and_the_latest_events(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let empty = store.overview(&key()?, 2, 2, at(0)).await?;
    store
        .create_milestone(&key()?, new_milestone("Ship")?)
        .await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    for (number, offset) in [(1, 30), (3, 10), (2, 20)] {
        store
            .cancel_task(
                &key()?,
                number,
                &cancellation(),
                &admin(),
                TEST_NOW_MS + offset,
            )
            .await?;
    }

    // Act
    let overview = store.overview(&key()?, 2, 2, at(0)).await?;

    // Assert
    assert_eq!(empty.latest_seq, 0);
    assert!(empty.open.is_empty() && empty.closed.is_empty() && empty.events.is_empty());
    assert_eq!(empty.milestones, Vec::new());
    let open: Vec<u64> = overview
        .open
        .iter()
        .map(|entry| entry.task.number)
        .collect();
    let closed: Vec<u64> = overview
        .closed
        .iter()
        .map(|entry| entry.task.number)
        .collect();
    let events: Vec<u64> = overview.events.iter().map(|event| event.seq).collect();
    assert_eq!(open, [4]);
    assert_eq!(closed, [1, 2]);
    assert_eq!(events, [7, 8]);
    assert_eq!(overview.latest_seq, 8);
    assert_eq!(overview.project, project("acme")?);

    Ok(())
}

pub(crate) async fn every_method_refuses_an_unknown_or_another_accounts_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm", at(0), false)?)
        .await?;
    let query = SearchQuery::new("login", Scope::All, None)?;
    let done = (MilestoneStatus::Done, None);

    for unknown in [owned("unknown", OWNER)?, owned("acme", STRANGER)?] {
        // Act
        let refusals = [
            store.overview(&unknown, 1, 1, at(0)).await.err(),
            store
                .status(&unknown, StatusLimits::ANSWER, at(0))
                .await
                .err(),
            store.task(&unknown, 1, None).await.err(),
            store.search(&unknown, &query).await.err(),
            store.changes(&unknown, 0, 1).await.err(),
            store.create_task(&unknown, new_task("Title")?).await.err(),
            store
                .claim_task(&unknown, 1, claim(octocat(), "clm", at(0), false)?)
                .await
                .err(),
            store
                .add_note(
                    &unknown,
                    1,
                    SecretHash::of("clm"),
                    &octocat(),
                    Note::new("Note"),
                    TEST_NOW_MS,
                )
                .await
                .err(),
            store
                .finish_task(
                    &unknown,
                    1,
                    SecretHash::of("clm"),
                    &octocat(),
                    Finish::new("Done", None)?,
                    TEST_NOW_MS,
                )
                .await
                .err(),
            store
                .release_task(&unknown, 1, Releaser::Administrator, &admin(), TEST_NOW_MS)
                .await
                .err(),
            store
                .cancel_task(&unknown, 1, &cancellation(), &admin(), TEST_NOW_MS)
                .await
                .err(),
            store
                .report_activity(&unknown, 1, SecretHash::of("clm"), TEST_NOW_MS)
                .await
                .err(),
            store
                .set_task_milestone(&unknown, 1, 1, &admin(), TEST_NOW_MS)
                .await
                .err(),
            store.milestones(&unknown).await.err(),
            store
                .milestone(&unknown, 1, MilestoneLimits::ANSWER, at(0))
                .await
                .err(),
            store
                .create_milestone(&unknown, new_milestone("Ship")?)
                .await
                .err(),
            store
                .edit_milestone(
                    &unknown,
                    1,
                    MilestoneEdit::new((Some("Ship"), None, None))?,
                    &admin(),
                    TEST_NOW_MS,
                )
                .await
                .err(),
            store
                .close_milestone(&unknown, 1, done, &admin(), TEST_NOW_MS)
                .await
                .err(),
            store
                .reopen_milestone(&unknown, 1, &admin(), TEST_NOW_MS)
                .await
                .err(),
        ];

        // Assert
        for refusal in refusals {
            assert!(
                matches!(refusal, Some(SyncError::Refused(Refusal::ProjectNotFound))),
                "{refusal:?}"
            );
        }
    }
    let view = store.task(&key()?, 1, None).await?;
    assert_eq!(view.events.len(), 2);

    Ok(())
}

pub(crate) async fn changes_answer_the_events_after_a_seq_up_to_a_limit(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three"]).await?;
    store
        .claim_task(&key()?, 2, claim(hubot(), "clm_2", at(5), false)?)
        .await?;

    // Act
    let first = store.changes(&key()?, 0, 2).await?;
    let rest = store.changes(&key()?, 3, 50).await?;
    let none = store.changes(&key()?, 5, 50).await?;

    // Assert
    let seqs: Vec<u64> = first.events.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, [1, 2]);
    assert_eq!(first.latest_seq, 5);
    let kinds: Vec<EventKind> = rest.events.iter().map(|event| event.kind).collect();
    assert_eq!(kinds, [EventKind::TaskCreated, EventKind::TaskClaimed]);
    assert_eq!(rest.events[1].actor, "hubot");
    assert_eq!(rest.events[1].session.as_deref(), Some("api"));
    assert_eq!(rest.events[1].at_ms, TEST_NOW_MS + 5);
    assert_eq!(none.events, Vec::new());

    Ok(())
}

pub(crate) async fn search_ranks_matched_words_then_title_words_then_newer_within_its_scope(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &[
            "Rate limit login",
            "Login page copy",
            "Release notes",
            "Login rate limit for the API",
            "Login help",
        ],
    )
    .await?;
    store
        .claim_task(&key()?, 5, claim(octocat(), "clm_5", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            5,
            SecretHash::of("clm_5"),
            &octocat(),
            Finish::new("Explained the rate limit", None)?,
            TEST_NOW_MS,
        )
        .await?;
    let all = SearchQuery::new("login rate limit", Scope::All, None)?;
    let open = SearchQuery::new("login rate limit", Scope::Open, Some(2))?;
    let closed = SearchQuery::new("login rate limit", Scope::Closed, None)?;

    // Act
    let all_found = store.search(&key()?, &all).await?;
    let open_found = store.search(&key()?, &open).await?;
    let closed_found = store.search(&key()?, &closed).await?;

    // Assert
    let numbers = |searched: &Searched| -> Vec<u64> {
        searched
            .found
            .iter()
            .map(|found| found.entry.task.number)
            .collect()
    };
    assert_eq!(numbers(&all_found), [4, 1, 5, 2]);
    assert_eq!(numbers(&open_found), [4, 1]);
    assert_eq!(numbers(&closed_found), [5]);
    assert_eq!(closed_found.found[0].entry.task.status, TaskStatus::Done);
    let reasons: Vec<(usize, usize)> = all_found
        .found
        .iter()
        .map(|found| (found.matched, found.in_title))
        .collect();
    assert_eq!(reasons, [(3, 3), (3, 3), (3, 1), (1, 1)]);
    assert_eq!(all_found.words, 3);

    Ok(())
}

pub(crate) async fn search_does_not_count_the_words_the_projects_open_titles_share(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &[
            "Plan alpha",
            "Plan bravo",
            "Plan charlie",
            "Plan delta",
            "Plan echo",
            "Plan foxtrot",
            "Plan golf",
            "Plan hotel",
            "Plan india",
            "Plan juliet",
            "Login page",
        ],
    )
    .await?;
    let mixed = SearchQuery::new("plan login", Scope::All, None)?;
    let shared = SearchQuery::new("plan", Scope::All, Some(2))?;
    let inflected = SearchQuery::new("plans login", Scope::All, None)?;

    // Act
    let mixed_found = store.search(&key()?, &mixed).await?;
    let shared_found = store.search(&key()?, &shared).await?;
    let inflected_found = store.search(&key()?, &inflected).await?;

    // Assert
    let numbers = |searched: &Searched| -> Vec<u64> {
        searched
            .found
            .iter()
            .map(|found| found.entry.task.number)
            .collect()
    };
    assert_eq!(numbers(&mixed_found), [11]);
    assert_eq!(mixed_found.words, 1);
    assert_eq!(numbers(&inflected_found), [11]);
    assert_eq!(inflected_found.words, 2);
    assert_eq!(numbers(&shared_found), [10, 9]);
    assert_eq!(shared_found.words, 1);

    Ok(())
}

pub(crate) async fn a_seeded_task_is_claimed_at_once_when_it_asks_for_a_claim(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let held = NewTask {
        claim: Some(claim(octocat(), "clm_seed", at(0), false)?),
        ..new_task("Held")?
    };
    let seeded = Seed {
        milestone: Some(new_milestone("Ship")?),
        tasks: vec![held, new_task("Free")?],
    };

    // Act
    store.create_project(project("seeded")?, seeded).await?;
    let access = owned("seeded", OWNER)?;
    let held = store.task(&access, 1, None).await?;
    let free = store.task(&access, 2, None).await?;

    // Assert
    assert_eq!(held.entry.state(at(0)), TaskState::InProgress);
    assert_eq!(
        held.events
            .iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        [EventKind::TaskCreated, EventKind::TaskClaimed]
    );
    assert_eq!(free.entry.state(at(0)), TaskState::Unclaimed);

    Ok(())
}

pub(crate) async fn projects_are_seeded_with_their_onboarding(store: &dyn Store) -> TestResult {
    type EventShape<'event> = (
        EventKind,
        Option<u64>,
        Option<u64>,
        &'event str,
        Option<&'event str>,
    );

    // Arrange
    let creator = octocat();
    let with_repos = Project {
        repositories: vec!["acme/app".to_owned(), "acme/web".to_owned()],
        ..project("with-repos")?
    };
    let with_repos_seed = onboarding::seed(&with_repos, &creator, at(0))?;
    let no_repos = Project {
        id: owned("no-repos", STRANGER)?.project,
        ..project("no-repos")?
    };
    let no_repos_seed = onboarding::seed(&no_repos, &hubot(), at(5))?;
    let duplicate = Project {
        id: owned("with-repos", STRANGER)?.project,
        ..project("with-repos")?
    };
    let duplicate_seed = onboarding::seed(&duplicate, &hubot(), at(10))?;

    // Act
    store
        .create_project(with_repos.clone(), with_repos_seed)
        .await?;
    store
        .create_project(no_repos.clone(), no_repos_seed)
        .await?;
    let refused = store.create_project(duplicate, duplicate_seed).await;
    let with_repos_access = owned("with-repos", OWNER)?;
    let no_repos_access = owned("no-repos", STRANGER)?;
    let with_repos_overview = store.overview(&with_repos_access, 10, 20, at(10)).await?;
    let no_repos_overview = store.overview(&no_repos_access, 10, 20, at(10)).await?;
    let pending = store.pending_embeddings("fake-words@1", None, 20).await?;

    // Assert
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::ProjectExists))
    ));
    assert_eq!(with_repos_overview.milestones.len(), 1);
    let m1 = &with_repos_overview.milestones[0].milestone;
    assert_eq!(m1.number, 1);
    assert_eq!(m1.title, MILESTONE_TITLE);
    assert_eq!(m1.acceptance_criteria, milestone_criteria());
    assert_eq!(with_repos_overview.open.len(), 2);
    assert_eq!(with_repos_overview.open[0].task.number, 1);
    assert_eq!(
        with_repos_overview.open[0].task.repository.as_deref(),
        Some("acme/app")
    );
    assert_eq!(with_repos_overview.open[1].task.number, 2);
    assert_eq!(
        with_repos_overview.open[1].task.repository.as_deref(),
        Some("acme/web")
    );
    for entry in &with_repos_overview.open {
        assert_eq!(entry.state(at(10)), TaskState::Unclaimed);
        assert_eq!(entry.task.milestone, 1);
        assert_eq!(entry.task.acceptance_criteria.len(), 3);
    }
    let event_shapes: Vec<EventShape<'_>> = with_repos_overview
        .events
        .iter()
        .map(|event| {
            (
                event.kind,
                event.milestone,
                event.task,
                event.actor.as_str(),
                event.session.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        event_shapes,
        [
            (EventKind::MilestoneCreated, Some(1), None, "octocat", None),
            (EventKind::TaskCreated, Some(1), Some(1), "octocat", None),
            (EventKind::TaskCreated, Some(1), Some(2), "octocat", None),
        ]
    );
    assert_eq!(no_repos_overview.milestones.len(), 1);
    assert_eq!(no_repos_overview.open.len(), 1);
    assert_eq!(no_repos_overview.open[0].task.number, 1);
    assert_eq!(no_repos_overview.open[0].task.repository, None);
    let pending_keys: Vec<(&str, u64)> = pending
        .iter()
        .map(|task| (task.position.project.as_str(), task.position.number))
        .collect();
    assert_eq!(
        pending_keys,
        [("with-repos", 1), ("with-repos", 2), ("no-repos", 1)]
    );

    Ok(())
}
