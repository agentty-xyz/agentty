//! Task vectors: which tasks wait for one, in what order, that a vector is
//! stored only over the text it was made from, and that every change of a
//! task's text drops it in the same step.

use ag_sync_types::edit::Request as EditRequest;

use super::support_test::{
    OWNER, TestResult, admin, at, cancellation, create_tasks, hold_first_task, key, new_milestone,
    new_task, owned, project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::related::Embedded;
use crate::domain::search::{Scope, SearchQuery, Semantic};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Draft, Finish, KindChange};
use crate::embedding::{Pending, Position, Source};
use crate::service::test_support::octocat;
use crate::store::{NewTask, Searched, Seed, Store};

/// The model the scenarios store vectors of.
const MODEL: &str = "test-model@1";

/// The numbers of the tasks of every project still waiting for a vector of
/// [`MODEL`], each with its project's key.
async fn waiting(store: &dyn Store) -> TestResult<Vec<(String, u64)>> {
    Ok(store
        .pending_embeddings(MODEL, None, 100)
        .await?
        .into_iter()
        .map(|pending| (pending.position.project, pending.position.number))
        .collect())
}

/// Stores a vector of [`MODEL`] for every task waiting for one.
async fn embed_all(store: &dyn Store) -> TestResult {
    for pending in store.pending_embeddings(MODEL, None, 100).await? {
        store.store_embedding(&pending, MODEL, &[0.6, 0.8]).await?;
    }

    Ok(())
}

/// Returns task `number` of the project `acme` as waiting with `source`.
fn pending(number: u64, source: Source) -> Pending {
    Pending {
        position: Position {
            created_at_ms: TEST_NOW_MS,
            number,
            project: "acme".to_owned(),
        },
        source,
    }
}

/// The text of a task created by `new_task(title)`.
fn created(title: &str) -> Source {
    Source {
        acceptance_criteria: Vec::new(),
        brief: format!("Brief of {title}"),
        summary: None,
        title: title.to_owned(),
    }
}

pub(crate) async fn tasks_wait_for_a_vector_oldest_first_across_projects_and_page_after_a_position(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_project(project("zeta")?, Seed::default())
        .await?;
    let zeta = owned("zeta", OWNER)?;
    store.create_milestone(&zeta, new_milestone("Z")?).await?;
    let mut later = new_task("Later")?;
    later.staleness = at(5);
    store.create_task(&zeta, new_task("Zeta first")?).await?;
    store.create_task(&key()?, later).await?;
    create_tasks(store, &["Second", "Third"]).await?;

    // Act
    let all = store.pending_embeddings(MODEL, None, 10).await?;
    let first_two = store.pending_embeddings(MODEL, None, 2).await?;
    let rest = store
        .pending_embeddings(MODEL, Some(&first_two[1].position), 10)
        .await?;

    // Assert
    let order: Vec<(u64, &str, u64)> = all
        .iter()
        .map(|pending| {
            (
                pending.position.created_at_ms,
                pending.position.project.as_str(),
                pending.position.number,
            )
        })
        .collect();
    assert_eq!(
        order,
        [
            (TEST_NOW_MS, "acme", 2),
            (TEST_NOW_MS, "acme", 3),
            (TEST_NOW_MS, "zeta", 1),
            (TEST_NOW_MS + 5, "acme", 1),
        ]
    );
    assert_eq!(all[0].source, created("Second"));
    assert_eq!(first_two, all[..2]);
    assert_eq!(rest, all[2..]);

    Ok(())
}

pub(crate) async fn a_vector_is_stored_over_the_text_it_was_made_from_and_per_model(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    let current = pending(1, created("One"));
    let stale_title = pending(1, created("Uno"));
    let stale_brief = pending(
        1,
        Source {
            brief: "Another brief".to_owned(),
            ..created("One")
        },
    );
    let stale_summary = pending(
        1,
        Source {
            summary: Some("Done".to_owned()),
            ..created("One")
        },
    );
    let stale_criteria = pending(
        1,
        Source {
            acceptance_criteria: vec!["It works".to_owned()],
            ..created("One")
        },
    );
    let missing_task = pending(9, created("One"));
    let missing_project = Pending {
        position: Position {
            project: "nowhere".to_owned(),
            ..current.position.clone()
        },
        ..current.clone()
    };

    // Act
    let refused = [
        store.store_embedding(&stale_title, MODEL, &[1.0]).await?,
        store.store_embedding(&stale_brief, MODEL, &[1.0]).await?,
        store.store_embedding(&stale_summary, MODEL, &[1.0]).await?,
        store
            .store_embedding(&stale_criteria, MODEL, &[1.0])
            .await?,
        store.store_embedding(&missing_task, MODEL, &[1.0]).await?,
        store
            .store_embedding(&missing_project, MODEL, &[1.0])
            .await?,
    ];
    let still_waiting = waiting(store).await?;
    let stored = store.store_embedding(&current, MODEL, &[0.6, 0.8]).await?;
    let after_storing = waiting(store).await?;
    let other_model = store.pending_embeddings("test-model@2", None, 10).await?;
    let replaced = store.store_embedding(&current, MODEL, &[0.8, 0.6]).await?;

    // Assert
    assert_eq!(refused, [false; 6]);
    assert_eq!(
        still_waiting,
        [("acme".to_owned(), 1), ("acme".to_owned(), 2)]
    );
    assert!(stored);
    assert_eq!(after_storing, [("acme".to_owned(), 2)]);
    let other: Vec<u64> = other_model
        .iter()
        .map(|pending| pending.position.number)
        .collect();
    assert_eq!(other, [1, 2]);
    assert!(replaced);

    Ok(())
}

/// Applies an `edit_task` change as the workspace owner.
async fn apply_edit(
    store: &dyn Store,
    project: &ProjectAccess,
    number: u64,
    title: Option<&str>,
    brief: Option<&str>,
    acceptance_criteria: Option<&[String]>,
) -> TestResult {
    store
        .edit_task(
            project,
            number,
            EditRequest::new(title, brief, acceptance_criteria, None, None)
                .map_err(Refusal::Invalid)?,
            &admin(),
            None,
            TEST_NOW_MS,
        )
        .await?;

    Ok(())
}

pub(crate) async fn every_change_of_a_tasks_text_drops_its_vector_and_nothing_else_does(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    create_tasks(store, &["Three", "Four", "Five"]).await?;
    embed_all(store).await?;
    let project = key()?;

    // Act
    store
        .add_note(
            &project,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Note::new("Halfway"),
            TEST_NOW_MS,
        )
        .await?;
    store
        .change_task_kind(
            &project,
            2,
            KindChange::default(),
            &admin(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    apply_edit(store, &project, 2, Some("Two"), None, None).await?;
    apply_edit(store, &project, 2, None, None, Some(&[])).await?;
    let unchanged = waiting(store).await?;
    apply_edit(store, &project, 2, Some("Two, renamed"), None, None).await?;
    apply_edit(store, &project, 3, None, Some("A new brief"), None).await?;
    let criteria = ["Tests pass".to_owned()];
    apply_edit(store, &project, 5, None, None, Some(&criteria)).await?;
    store
        .finish_task(
            &project,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Added it", None)?,
            TEST_NOW_MS,
        )
        .await?;
    store
        .cancel_task(&project, 4, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let created = store.create_task(&project, new_task("Six")?).await?.value;
    let changed = store.pending_embeddings(MODEL, None, 10).await?;

    // Assert
    assert!(unchanged.is_empty(), "{unchanged:?}");
    let numbers: Vec<u64> = changed
        .iter()
        .map(|pending| pending.position.number)
        .collect();
    assert_eq!(numbers, [1, 2, 3, 4, 5, created.task.number]);
    assert_eq!(changed[0].source.summary.as_deref(), Some("Added it"));
    assert_eq!(changed[1].source.title, "Two, renamed");
    assert_eq!(changed[2].source.brief, "A new brief");
    assert_eq!(
        changed[3].source.summary.as_deref(),
        Some(cancellation().reason.as_str())
    );
    assert_eq!(changed[4].source.acceptance_criteria, ["Tests pass"]);

    Ok(())
}

pub(crate) async fn the_open_tasks_with_a_vector_of_a_model_are_listed_in_their_own_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &[
            "Login rate limit",
            "Release notes",
            "Account throttling",
            "Password reset",
        ],
    )
    .await?;
    store
        .create_project(project("zeta")?, Seed::default())
        .await?;
    let zeta = owned("zeta", OWNER)?;
    store.create_milestone(&zeta, new_milestone("Z")?).await?;
    store.create_task(&zeta, new_task("Zeta login")?).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    store_vector(store, 1, MODEL, &[1.0, 0.0]).await?;
    store_vector(store, 2, MODEL, &[0.0, 1.0]).await?;
    store_vector(store, 3, "test-model@2", &[0.6, 0.8]).await?;
    store_vector(store, 4, MODEL, &[0.0, 1.0]).await?;
    let zeta_task = store
        .pending_embeddings(MODEL, None, 100)
        .await?
        .into_iter()
        .find(|pending| pending.position.project == "zeta")
        .ok_or_else(|| SyncError::Internal("the zeta task is not waiting for a vector".into()))?;
    assert!(
        store
            .store_embedding(&zeta_task, MODEL, &[1.0, 0.0])
            .await?
    );

    // Act
    let current = store.open_embeddings(&key()?, MODEL).await?;
    let other = store.open_embeddings(&key()?, "test-model@2").await?;
    let unknown = store.open_embeddings(&key()?, "test-model@3").await?;
    let nowhere = store
        .open_embeddings(&owned("nowhere", OWNER)?, MODEL)
        .await;

    // Assert
    assert_eq!(
        current,
        [
            Embedded {
                number: 1,
                title: "Login rate limit".to_owned(),
                vector: vec![1.0, 0.0],
            },
            Embedded {
                number: 4,
                title: "Password reset".to_owned(),
                vector: vec![0.0, 1.0],
            },
        ]
    );
    assert_eq!(
        other,
        [Embedded {
            number: 3,
            title: "Account throttling".to_owned(),
            vector: vec![0.6, 0.8],
        }]
    );
    assert_eq!(unknown, Vec::new());
    assert!(
        matches!(nowhere, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{nowhere:?}"
    );

    Ok(())
}

/// Stores `vector`, made by `model`, as the vector of task `number` of the
/// project `acme`, whatever text it has now.
async fn store_vector(store: &dyn Store, number: u64, model: &str, vector: &[f32]) -> TestResult {
    let pending = store
        .pending_embeddings(MODEL, None, 100)
        .await?
        .into_iter()
        .chain(store.pending_embeddings(model, None, 100).await?)
        .find(|pending| pending.position.project == "acme" && pending.position.number == number)
        .ok_or_else(|| SyncError::Internal("the task is not waiting for a vector".into()))?;
    assert!(store.store_embedding(&pending, model, vector).await?);

    Ok(())
}

/// Returns the query for `words` in every state, with the vector `vector` of
/// [`MODEL`], when it has one.
fn meaning(words: &str, vector: Option<&[f32]>) -> TestResult<SearchQuery> {
    Ok(SearchQuery {
        semantic: vector.map(|vector| Semantic {
            model: MODEL.to_owned(),
            vector: vector.to_vec(),
        }),
        ..SearchQuery::new(words, Scope::All, Some(50))?
    })
}

/// Returns, for each task `search` found, its number, whether its meaning is
/// close, and how many words it matched, by number: how the fusion orders
/// them is the domain's, and its suite tests it.
fn found(searched: &Searched) -> Vec<(u64, bool, usize)> {
    let mut found: Vec<(u64, bool, usize)> = searched
        .found
        .iter()
        .map(|found| (found.entry.task.number, found.close, found.matched))
        .collect();
    found.sort_unstable();

    found
}

pub(crate) async fn search_finds_tasks_close_in_meaning_by_the_queries_model_in_its_own_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &[
            "Login rate limit",
            "Release notes",
            "Account throttling",
            "Password reset",
        ],
    )
    .await?;
    store
        .create_project(project("zeta")?, Seed::default())
        .await?;
    let zeta = owned("zeta", OWNER)?;
    store.create_milestone(&zeta, new_milestone("Z")?).await?;
    store.create_task(&zeta, new_task("Zeta login")?).await?;
    store_vector(store, 1, MODEL, &[1.0, 0.0]).await?;
    store_vector(store, 2, MODEL, &[-0.6, 0.8]).await?;
    store_vector(store, 3, "test-model@2", &[1.0, 0.0]).await?;
    let zeta_task = store
        .pending_embeddings(MODEL, None, 100)
        .await?
        .into_iter()
        .find(|pending| pending.position.project == "zeta")
        .ok_or_else(|| SyncError::Internal("the zeta task is not waiting for a vector".into()))?;
    assert!(
        store
            .store_embedding(&zeta_task, MODEL, &[1.0, 0.0])
            .await?
    );

    // Act
    let by_meaning = store
        .search(&key()?, &meaning("sign-in lookup", Some(&[1.0, 0.0]))?)
        .await?;
    let by_words = store
        .search(&key()?, &meaning("account throttling", None)?)
        .await?;
    let by_both = store
        .search(&key()?, &meaning("login", Some(&[1.0, 0.0]))?)
        .await?;
    let other_dimension = store
        .search(&key()?, &meaning("sign-in", Some(&[1.0, 0.0, 0.0]))?)
        .await?;

    // Assert
    assert_eq!(found(&by_meaning), [(1, true, 0)]);
    assert_eq!(found(&by_words), [(3, false, 2)]);
    assert_eq!(found(&by_both), [(1, true, 1)]);
    assert!(
        found(&other_dimension).is_empty(),
        "a vector of another length is no neighbor"
    );

    Ok(())
}

pub(crate) async fn a_task_whose_title_is_the_query_ranks_first_though_a_brief_quotes_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Login rate limit"]).await?;
    store
        .create_task(
            &key()?,
            NewTask {
                draft: Draft::new("Throttle accounts", "Follows up Login rate limit", 1)?,
                ..new_task("Throttle accounts")?
            },
        )
        .await?;
    create_tasks(store, &["Account throttling"]).await?;
    store_vector(store, 1, MODEL, &[0.6, 0.8]).await?;
    store_vector(store, 2, MODEL, &[1.0, 0.0]).await?;
    store_vector(store, 3, MODEL, &[0.8, 0.6]).await?;

    // Act
    let searched = store
        .search(&key()?, &meaning("Login rate limit", Some(&[1.0, 0.0]))?)
        .await?;

    // Assert
    let numbers: Vec<u64> = searched
        .found
        .iter()
        .map(|found| found.entry.task.number)
        .collect();
    assert_eq!(numbers, [1, 2, 3]);

    Ok(())
}

pub(crate) async fn tasks_without_a_vector_still_appear_by_their_words_and_a_changed_text_loses_its_meaning(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Login rate limit", "Login page", "Sign-in help"]).await?;
    store_vector(store, 1, MODEL, &[1.0, 0.0]).await?;
    store_vector(store, 3, MODEL, &[1.0, 0.0]).await?;
    let query = meaning("login", Some(&[1.0, 0.0]))?;

    // Act
    let before = store.search(&key()?, &query).await?;
    store
        .edit_task(
            &key()?,
            3,
            EditRequest::new(Some("Account help"), None, None, None, None)
                .map_err(Refusal::Invalid)?,
            &admin(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let after = store.search(&key()?, &query).await?;

    // Assert
    assert_eq!(found(&before), [(1, true, 1), (2, false, 1), (3, true, 0)]);
    assert_eq!(found(&after), [(1, true, 1), (2, false, 1)]);

    Ok(())
}
