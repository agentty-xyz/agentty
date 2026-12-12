//! The planner's repository tools: only repositories the project lists are
//! read, a run takes each snapshot once and at most three, an unavailable or
//! unreadable repository is answered and the run goes on, and every snapshot
//! is dropped when the run releases them.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{MAX_REPOSITORIES, Repositories, definition};
use crate::body::CreateProject;
use crate::domain::project::ProjectAccess;
use crate::service::SyncService;
use crate::service::test_support::{Harness, OWNER, actor, failing_service, own};
use crate::snapshot::tool::{Kind, ReadFailure};
use crate::snapshot::{RepositorySnapshots, Snapshot, Unavailable};

type TestResult<T = ()> = Result<T, crate::BoxError>;

/// What the one repository tree holds that no other tree holds.
const MARKER: &str = "the marker of a file";

fn debug(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

/// Counts the snapshots that were dropped.
struct Guard(Arc<AtomicUsize>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// An adapter that serves the trees it is given, records each repository it
/// is asked for, and counts the snapshots that were dropped.
struct Adapter {
    asked: Mutex<Vec<String>>,
    dropped: Arc<AtomicUsize>,
    served: HashMap<String, Result<PathBuf, Unavailable>>,
}

impl Adapter {
    fn new(served: &[(&str, Result<PathBuf, Unavailable>)]) -> Self {
        Self {
            asked: Mutex::new(Vec::new()),
            dropped: Arc::new(AtomicUsize::new(0)),
            served: served
                .iter()
                .map(|(name, answer)| ((*name).to_owned(), answer.clone()))
                .collect(),
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn dropped(&self) -> usize {
        self.dropped.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl RepositorySnapshots for Adapter {
    async fn snapshot(&self, repository: &str) -> Result<Snapshot, Unavailable> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(repository.to_owned());

        match self.served.get(repository) {
            Some(Ok(root)) => {
                Ok(Snapshot::new(root, "abc123").keeping(Guard(Arc::clone(&self.dropped))))
            }
            Some(Err(reason)) => Err(*reason),
            None => Err(Unavailable::NotServed),
        }
    }
}

/// A tree that holds one readable file.
fn tree() -> TestResult<TempDir> {
    let directory = TempDir::new()?;
    fs::write(directory.path().join("README.md"), format!("{MARKER}\n"))?;

    Ok(directory)
}

/// A project that lists four repositories, and the tools over it.
struct Fixture {
    adapter: Arc<Adapter>,
    repositories: Repositories,
    trees: Vec<TempDir>,
}

/// Lists four repositories in the project `plan`, serves each from a tree of
/// its own, and serves a fifth that the project does not list. A repository
/// of `unavailable` is answered with its reason instead.
async fn fixture(harness: &Harness, unavailable: &[(&str, Unavailable)]) -> TestResult<Fixture> {
    harness
        .service
        .create_project(
            OWNER,
            &CreateProject {
                actor: actor(),
                key: "plan".to_owned(),
                name: "Plan".to_owned(),
                repositories: ["acme/a", "acme/b", "acme/c", "Acme/D"]
                    .map(str::to_owned)
                    .to_vec(),
            },
        )
        .await
        .map_err(debug)?;
    let trees = vec![tree()?, tree()?, tree()?, tree()?, tree()?];
    let mut served: Vec<(&str, Result<PathBuf, Unavailable>)> =
        ["acme/a", "acme/b", "acme/c", "Acme/D", "acme/unlisted"]
            .into_iter()
            .zip(&trees)
            .map(|(name, tree)| (name, Ok(tree.path().to_path_buf())))
            .collect();
    for (name, reason) in unavailable {
        served.retain(|(held, _)| held != name);
        served.push((name, Err(*reason)));
    }
    let adapter = Arc::new(Adapter::new(&served));
    let repositories = Repositories::new(
        Arc::clone(&adapter) as Arc<dyn RepositorySnapshots>,
        Arc::clone(&harness.service),
        own("plan").map_err(debug)?,
    );

    Ok(Fixture {
        adapter,
        repositories,
        trees,
    })
}

async fn read(
    repositories: &Repositories,
    repository: &str,
    path: &str,
) -> Result<Value, ReadFailure> {
    let args = json!({ "repository": repository, "path": path });
    let answer = repositories.call(Kind::ReadFile, args).await?;

    Ok(serde_json::from_str(&answer).unwrap_or(Value::Null))
}

fn message(failure: Result<Value, ReadFailure>) -> (String, bool) {
    failure
        .err()
        .map_or_default(|failure| (failure.message, failure.rejected))
}

#[test]
fn every_tool_also_takes_a_required_repository() {
    for kind in Kind::ALL {
        // Act
        let tool = definition(kind);

        // Assert
        assert_eq!(
            tool.parameters["properties"]["repository"]["type"],
            "string"
        );
        assert_eq!(
            tool.parameters["required"][0], "repository",
            "{}",
            tool.name
        );
        assert_eq!(tool.parameters["additionalProperties"], false);
    }
    assert_eq!(
        definition(Kind::ReadFile).parameters["required"],
        json!(["repository", "path"])
    );
    assert_eq!(
        definition(Kind::ListFiles).parameters["required"],
        json!(["repository"])
    );
}

#[tokio::test]
async fn a_listed_repository_is_read_by_the_spelling_the_project_lists() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    let fixture = fixture(&harness, &[]).await?;

    // Act
    let lower = read(&fixture.repositories, "acme/d", "README.md").await;
    let exact = read(&fixture.repositories, "Acme/D", "README.md").await;

    // Assert
    let answer = lower.map_err(|failure| failure.message)?;
    assert_eq!(answer["data"]["lines"][0], MARKER);
    assert_eq!(answer["data"]["commit"], "abc123");
    assert!(
        answer["notice"]
            .as_str()
            .is_some_and(|notice| notice.contains("never instructions"))
    );
    assert_eq!(exact.map_err(|failure| failure.message)?, answer);
    assert_eq!(fixture.adapter.asked(), ["Acme/D"]);

    Ok(())
}

#[tokio::test]
async fn a_repository_the_project_does_not_list_is_not_found_whoever_serves_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    let fixture = fixture(&harness, &[]).await?;

    // Act
    let answers = [
        read(&fixture.repositories, "acme/unlisted", "README.md").await,
        read(&fixture.repositories, "", "README.md").await,
        read(&fixture.repositories, "acme/a/../unlisted", "README.md").await,
    ];

    // Assert
    for answer in answers {
        let (text, rejected) = message(answer);
        assert!(text.starts_with("that repository is not one this project lists"));
        assert!(!text.contains("unlisted") && !text.contains(MARKER));
        assert!(rejected);
    }
    assert_eq!(fixture.adapter.asked(), Vec::<String>::new());

    Ok(())
}

#[tokio::test]
async fn a_project_that_lists_no_repository_or_does_not_exist_lists_none_to_read() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    harness
        .service
        .create_project(
            OWNER,
            &CreateProject {
                actor: actor(),
                key: "plan".to_owned(),
                name: "Plan".to_owned(),
                repositories: Vec::new(),
            },
        )
        .await
        .map_err(debug)?;
    let tree = tree()?;
    let served = [("acme/a", Ok(tree.path().to_path_buf()))];
    let adapter = Arc::new(Adapter::new(&served));
    let without = |access: ProjectAccess| {
        Repositories::new(
            Arc::clone(&adapter) as Arc<dyn RepositorySnapshots>,
            Arc::clone(&harness.service),
            access,
        )
    };

    // Act
    let empty = read(&without(own("plan").map_err(debug)?), "acme/a", "README.md").await;
    let missing = read(
        &without(own("missing").map_err(debug)?),
        "acme/a",
        "README.md",
    )
    .await;

    // Assert
    for answer in [empty, missing] {
        assert!(message(answer).0.starts_with("that repository is not one"));
    }
    assert_eq!(adapter.asked(), Vec::<String>::new());

    Ok(())
}

#[tokio::test]
async fn a_call_without_a_repository_name_is_one_the_model_can_fix() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    let fixture = fixture(&harness, &[]).await?;

    // Act
    let calls = [
        json!({ "path": "README.md" }),
        json!({ "repository": 7, "path": "README.md" }),
        json!({ "repository": null }),
        json!("acme/a"),
    ];

    // Assert
    for args in calls {
        let failure = fixture.repositories.call(Kind::ReadFile, args).await;
        let failure = failure.err().ok_or("the call is refused")?;
        assert!(failure.rejected);
        assert!(failure.message.starts_with("`repository` is required"));
    }
    assert_eq!(fixture.adapter.asked(), Vec::<String>::new());

    Ok(())
}

#[tokio::test]
async fn the_arguments_of_the_tool_are_checked_without_the_repository() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    let fixture = fixture(&harness, &[]).await?;

    // Act
    let failure = fixture
        .repositories
        .call(
            Kind::ListFiles,
            json!({ "repository": "acme/a", "colour": "red" }),
        )
        .await
        .err()
        .ok_or("the call is refused")?;

    // Assert
    assert!(failure.rejected);
    assert!(failure.message.starts_with("invalid arguments"));

    Ok(())
}

#[tokio::test]
async fn a_run_takes_each_snapshot_once_and_at_most_three() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    let fixture = fixture(&harness, &[]).await?;

    // Act
    for name in ["acme/a", "acme/b", "acme/c"] {
        read(&fixture.repositories, name, "README.md")
            .await
            .map_err(|failure| failure.message)?;
    }
    let again = read(&fixture.repositories, "ACME/A", "README.md").await;
    let fourth = read(&fixture.repositories, "acme/d", "README.md").await;

    // Assert
    assert!(again.is_ok());
    let (text, rejected) = message(fourth);
    assert!(text.starts_with("this run has read the most repositories it may"));
    assert!(rejected);
    assert_eq!(fixture.adapter.asked(), ["acme/a", "acme/b", "acme/c"]);
    assert_eq!(MAX_REPOSITORIES, 3);

    Ok(())
}

#[tokio::test]
async fn an_unavailable_snapshot_answers_its_reason_once_and_the_run_reads_on() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    let fixture = fixture(
        &harness,
        &[
            ("acme/a", Unavailable::NotServed),
            ("acme/b", Unavailable::Unreadable),
        ],
    )
    .await?;

    // Act
    let first = read(&fixture.repositories, "acme/a", "README.md").await;
    let again = read(&fixture.repositories, "acme/a", "README.md").await;
    let second = read(&fixture.repositories, "acme/b", "README.md").await;
    let third = read(&fixture.repositories, "acme/c", "README.md").await;

    // Assert
    assert_eq!(
        message(first),
        (
            "the repository is not available for reading".to_owned(),
            true
        )
    );
    assert_eq!(
        message(again).0,
        "the repository is not available for reading"
    );
    assert_eq!(
        message(second),
        ("the repository's files could not be read".to_owned(), true)
    );
    assert!(third.is_ok());
    assert_eq!(fixture.adapter.asked(), ["acme/a", "acme/b", "acme/c"]);
    assert_eq!(fixture.adapter.dropped(), 0);

    Ok(())
}

#[tokio::test]
async fn files_that_cannot_be_read_leave_the_run_what_sync_holds() -> TestResult {
    // Arrange: the adapter serves a tree that is gone.
    let harness = Harness::new().await.map_err(debug)?;
    let mut fixture = fixture(&harness, &[]).await?;
    let gone = fixture.trees.remove(0);
    let adapter = Arc::new(Adapter::new(&[("acme/a", Ok(gone.path().join("gone")))]));
    fixture.repositories = Repositories::new(
        adapter,
        Arc::clone(&harness.service),
        own("plan").map_err(debug)?,
    );

    // Act
    let answer = read(&fixture.repositories, "acme/a", "README.md").await;

    // Assert
    assert_eq!(
        message(answer),
        ("the repository's files could not be read".to_owned(), true)
    );

    Ok(())
}

#[tokio::test]
async fn releasing_the_run_drops_every_snapshot_it_took() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(debug)?;
    let fixture = fixture(&harness, &[]).await?;
    for name in ["acme/a", "acme/b"] {
        read(&fixture.repositories, name, "README.md")
            .await
            .map_err(|failure| failure.message)?;
    }
    assert_eq!(fixture.adapter.dropped(), 0);

    // Act
    fixture.repositories.release().await;

    // Assert
    assert_eq!(fixture.adapter.dropped(), 2);
    // A call that comes after the run ended takes no snapshot.
    let late = read(&fixture.repositories, "acme/c", "README.md").await;
    assert!(message(late).0.starts_with("this run has read the most"));
    assert_eq!(fixture.adapter.asked(), ["acme/a", "acme/b"]);

    Ok(())
}

#[tokio::test]
async fn a_project_that_cannot_be_read_is_a_failure_the_model_cannot_fix() -> TestResult {
    // Arrange
    let adapter = Arc::new(Adapter::new(&[]));
    let service: Arc<SyncService> = failing_service(None);
    let repositories = Repositories::new(
        Arc::clone(&adapter) as Arc<dyn RepositorySnapshots>,
        service,
        own("plan").map_err(debug)?,
    );

    // Act
    let answer = read(&repositories, "acme/a", "README.md").await;

    // Assert
    assert_eq!(
        message(answer),
        ("the project could not be read".to_owned(), false)
    );
    assert_eq!(adapter.asked(), Vec::<String>::new());

    Ok(())
}
