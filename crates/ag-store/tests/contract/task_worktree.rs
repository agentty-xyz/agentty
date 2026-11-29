//! Task worktree Env contracts through the public, migrated SQLite adapter.

use std::sync::Arc;

use ag_session::{TASK_WORKTREE_LIMIT, TaskWorktreeId};
use ag_store::{Database, DbError, TaskWorktreeOwner, TaskWorktreeReservation, TaskWorktreeState};

#[tokio::test]
async fn a_session_reuses_its_worktree_slot_only_after_removal_finishes() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    let worktrees = database.task_worktrees();
    let ids = (0..=TASK_WORKTREE_LIMIT)
        .map(|index| id(&format!("{index}-writer")))
        .collect::<Vec<_>>();
    for id in &ids[..TASK_WORKTREE_LIMIT] {
        worktrees
            .reserve_task_worktree(id, &owner(&id.worktree_id), "main")
            .await?;
        worktrees.fix_task_worktree_base(id, "base-commit").await?;
        worktrees.mark_task_worktree_ready(id).await?;
    }
    let extra = &ids[TASK_WORKTREE_LIMIT];

    // Act
    let at_limit = worktrees
        .reserve_task_worktree(extra, &owner("extra"), "main")
        .await?;
    worktrees.begin_task_worktree_removal(&ids[0]).await?;
    let while_removing = worktrees
        .reserve_task_worktree(extra, &owner("extra"), "main")
        .await?;
    worktrees.delete_task_worktree(&ids[0]).await?;
    let after_removal = worktrees
        .reserve_task_worktree(extra, &owner("extra"), "wt/session-01")
        .await?;
    let listed = worktrees.list_task_worktrees("session").await?;

    // Assert
    assert_eq!(at_limit, TaskWorktreeReservation::LimitReached);
    assert_eq!(while_removing, TaskWorktreeReservation::LimitReached);
    assert_eq!(after_removal, TaskWorktreeReservation::Reserved);
    assert_eq!(listed.len(), TASK_WORKTREE_LIMIT);
    let last = listed
        .iter()
        .find(|row| row.id == *extra)
        .expect("reserved worktree");
    assert_eq!(
        (
            last.id.worktree_id.as_str(),
            last.base_ref.as_deref(),
            last.base_commit.as_deref(),
            last.state
        ),
        (
            extra.worktree_id.as_str(),
            Some("wt/session-01"),
            None,
            TaskWorktreeState::Creating
        )
    );
    assert_eq!(last.owner, Some(owner("extra")));

    Ok(())
}

#[tokio::test]
async fn the_first_base_commit_recorded_for_a_creation_wins() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    let worktrees = database.task_worktrees();
    let (writer, blank) = (id("writer"), id("blank"));
    for id in [&writer, &blank] {
        worktrees
            .reserve_task_worktree(id, &owner(&id.worktree_id), "main")
            .await?;
    }

    // Act
    let unready = worktrees.mark_task_worktree_ready(&writer).await?;
    let first = worktrees
        .fix_task_worktree_base(&writer, "first-commit")
        .await?;
    let retried = worktrees
        .fix_task_worktree_base(&writer, "moved-commit")
        .await?;
    let ready = worktrees.mark_task_worktree_ready(&writer).await?;
    let after_ready = worktrees
        .fix_task_worktree_base(&writer, "later-commit")
        .await?;
    let missing = worktrees
        .fix_task_worktree_base(&id("missing"), "commit")
        .await?;
    let blank_commit = worktrees.fix_task_worktree_base(&blank, " ").await;
    let loaded = worktrees.load_task_worktree(&writer).await?;

    // Assert
    assert!(!unready, "a worktree without a base commit is never ready");
    assert_eq!(first.as_deref(), Some("first-commit"));
    assert_eq!(retried.as_deref(), Some("first-commit"));
    assert!(ready);
    assert_eq!(after_ready, None);
    assert_eq!(missing, None);
    assert!(blank_commit.is_err());
    let loaded = loaded.expect("record");
    assert_eq!(loaded.base_commit.as_deref(), Some("first-commit"));
    assert_eq!(loaded.state, TaskWorktreeState::Ready);
    assert_eq!(worktrees.load_task_worktree(&id("missing")).await?, None);

    Ok(())
}

async fn session_database() -> Result<Database, DbError> {
    let database = Database::in_memory_with_timestamp_source(Arc::new(|| 123)).await?;
    let project = database.projects().upsert_project("project", None).await?;
    database
        .sessions()
        .insert_session("session", "gpt-5.6-sol", "main", "Review", project)
        .await?;

    Ok(database)
}

fn id(worktree_id: &str) -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: "session".into(),
        worktree_id: worktree_id.into(),
    }
}

fn owner(node_id: &str) -> TaskWorktreeOwner {
    TaskWorktreeOwner {
        graph_id: "graph".into(),
        node_id: node_id.into(),
    }
}
