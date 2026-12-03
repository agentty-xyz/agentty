//! Task worktree record tests: the per-session limit, state transitions,
//! and session cascade.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use ag_session::{TASK_WORKTREE_LIMIT, TaskWorktreeId};

use super::SqliteTaskWorktreeRepository;
use crate::{
    Database, TaskWorktreeOwner, TaskWorktreeReservation, TaskWorktreeRow, TaskWorktreeSize,
    TaskWorktreeState,
};

#[tokio::test]
async fn reservations_stop_at_the_session_limit_without_affecting_other_sessions() {
    // Arrange
    let (database, _clock) = database_with_sessions().await;
    let worktrees = database.task_worktrees();
    for index in 0..TASK_WORKTREE_LIMIT {
        let reservation = worktrees
            .reserve_task_worktree(
                &worktree("session", &format!("{index}-writer")),
                &owner("writer"),
                "main",
            )
            .await
            .expect("reservation within the limit");
        assert_eq!(reservation, TaskWorktreeReservation::Reserved);
    }

    // Act
    let over_limit = worktrees
        .reserve_task_worktree(&worktree("session", "extra"), &owner("extra"), "main")
        .await
        .expect("limit outcome");
    let other_session = worktrees
        .reserve_task_worktree(&worktree("other", "extra"), &owner("extra"), "main")
        .await
        .expect("independent session");

    // Assert
    assert_eq!(over_limit, TaskWorktreeReservation::LimitReached);
    assert_eq!(other_session, TaskWorktreeReservation::Reserved);
    assert_eq!(
        worktrees
            .list_task_worktrees("session")
            .await
            .expect("listing")
            .len(),
        TASK_WORKTREE_LIMIT
    );
}

#[tokio::test]
async fn reservations_record_owner_and_base_in_reservation_order() {
    // Arrange
    let (database, clock) = database_with_sessions().await;
    let worktrees = database.task_worktrees();

    // Act
    clock.store(200, Ordering::SeqCst);
    worktrees
        .reserve_task_worktree(&worktree("session", "later"), &owner("later"), "main")
        .await
        .expect("later reservation");
    clock.store(100, Ordering::SeqCst);
    for id in ["b", "a"] {
        worktrees
            .reserve_task_worktree(&worktree("other", id), &owner(id), &format!("wt/{id}"))
            .await
            .expect("same-second reservation");
    }
    let listed = worktrees
        .list_task_worktrees("other")
        .await
        .expect("listing");

    // Assert: same-second reservations list by identifier.
    assert_eq!(
        listed,
        [
            reserved_row("other", "a", "wt/a", 100),
            reserved_row("other", "b", "wt/b", 100),
        ]
    );
    assert_eq!(
        worktrees
            .list_task_worktrees("session")
            .await
            .expect("session listing"),
        [reserved_row("session", "later", "main", 200)]
    );
}

#[tokio::test]
async fn reservations_reject_missing_sessions_duplicates_and_blank_values() {
    // Arrange
    let (database, _clock) = database_with_sessions().await;
    let worktrees = database.task_worktrees();
    worktrees
        .reserve_task_worktree(&worktree("session", "writer"), &owner("writer"), "main")
        .await
        .expect("first reservation");
    let blank_owner = TaskWorktreeOwner {
        graph_id: "graph".into(),
        node_id: " ".into(),
    };

    // Act
    let results = [
        worktrees
            .reserve_task_worktree(&worktree("missing", "writer"), &owner("writer"), "main")
            .await,
        worktrees
            .reserve_task_worktree(&worktree("session", "writer"), &owner("writer"), "main")
            .await,
        worktrees
            .reserve_task_worktree(&worktree("session", " "), &owner("writer"), "main")
            .await,
        worktrees
            .reserve_task_worktree(&worktree("other", "writer"), &owner("writer"), " ")
            .await,
        worktrees
            .reserve_task_worktree(&worktree("other", "writer"), &blank_owner, "main")
            .await,
    ];

    // Assert
    for result in results {
        assert!(result.is_err(), "{result:?}");
    }
    assert_eq!(
        worktrees
            .list_task_worktrees("other")
            .await
            .expect("listing"),
        Vec::<TaskWorktreeRow>::new()
    );
}

#[tokio::test]
async fn reservations_reject_identifiers_that_derive_taken_names() {
    // Arrange
    let (database, _clock) = database_with_sessions().await;
    let worktrees = database.task_worktrees();
    worktrees
        .reserve_task_worktree(
            &worktree("session", "writer-alpha"),
            &owner("alpha"),
            "main",
        )
        .await
        .expect("first reservation");

    // Act
    let shared_prefix = worktrees
        .reserve_task_worktree(&worktree("session", "writer-also"), &owner("also"), "main")
        .await
        .expect("name outcome");
    let other_session = worktrees
        .reserve_task_worktree(&worktree("other", "writer-also"), &owner("also"), "main")
        .await
        .expect("independent session");

    // Assert: both identifiers shorten to `writer-a`.
    let taken = reserved_row("session", "writer-alpha", "main", 100);
    assert_eq!(
        shared_prefix,
        TaskWorktreeReservation::NameTaken(Box::new(TaskWorktreeRow {
            owner: Some(owner("alpha")),
            ..taken.clone()
        }))
    );
    assert_eq!(other_session, TaskWorktreeReservation::Reserved);
    assert_eq!(
        worktrees
            .list_task_worktrees("session")
            .await
            .expect("listing"),
        [TaskWorktreeRow {
            owner: Some(owner("alpha")),
            ..taken
        }]
    );
}

#[tokio::test]
async fn removal_wins_over_a_later_ready_transition() {
    // Arrange
    let (database, clock) = database_with_sessions().await;
    let worktrees = database.task_worktrees();
    let ready = worktree("session", "ready");
    let removed = worktree("session", "removed");
    for id in [&ready, &removed] {
        worktrees
            .reserve_task_worktree(id, &owner(&id.worktree_id), "main")
            .await
            .expect("reservation");
        worktrees
            .fix_task_worktree_base(id, "base")
            .await
            .expect("base commit");
    }

    // Act
    clock.store(300, Ordering::SeqCst);
    let marked_ready = worktrees
        .mark_task_worktree_ready(&ready)
        .await
        .expect("ready transition");
    let began_removal = worktrees
        .begin_task_worktree_removal(&removed)
        .await
        .expect("removal transition");
    let ready_after_removal = worktrees
        .mark_task_worktree_ready(&removed)
        .await
        .expect("rejected ready transition");
    let retried_removal = worktrees
        .begin_task_worktree_removal(&removed)
        .await
        .expect("retried removal");
    let missing_ready = worktrees
        .mark_task_worktree_ready(&worktree("session", "missing"))
        .await
        .expect("missing ready transition");
    let missing_removal = worktrees
        .begin_task_worktree_removal(&worktree("session", "missing"))
        .await
        .expect("missing removal");
    let listed = worktrees
        .list_task_worktrees("session")
        .await
        .expect("listing");

    // Assert
    assert!(marked_ready);
    assert!(began_removal);
    assert!(!ready_after_removal);
    assert!(retried_removal);
    assert!(!missing_ready);
    assert!(!missing_removal);
    assert_eq!(
        listed
            .iter()
            .map(|row| (row.id.worktree_id.as_str(), row.state))
            .collect::<Vec<_>>(),
        [
            ("ready", TaskWorktreeState::Ready),
            ("removed", TaskWorktreeState::Removing),
        ]
    );
    assert_eq!((listed[1].created_at, listed[1].updated_at), (100, 300));
}

#[tokio::test]
async fn deleting_records_and_sessions_frees_the_limit() {
    // Arrange
    let (database, _clock) = database_with_sessions().await;
    let worktrees = database.task_worktrees();
    for id in ["first", "second"] {
        worktrees
            .reserve_task_worktree(&worktree("session", id), &owner(id), "main")
            .await
            .expect("session reservation");
    }
    worktrees
        .reserve_task_worktree(&worktree("other", "first"), &owner("first"), "main")
        .await
        .expect("other reservation");

    // Act
    worktrees
        .delete_task_worktree(&worktree("session", "first"))
        .await
        .expect("record deletion");
    worktrees
        .delete_task_worktree(&worktree("session", "missing"))
        .await
        .expect("missing record deletion");
    let freed = worktrees
        .reserve_task_worktree(&worktree("session", "third"), &owner("third"), "main")
        .await
        .expect("freed reservation");
    database
        .sessions()
        .delete_session("other")
        .await
        .expect("session deletion");

    // Assert
    assert_eq!(freed, TaskWorktreeReservation::Reserved);
    assert_eq!(
        worktrees
            .list_task_worktrees("session")
            .await
            .expect("session listing")
            .iter()
            .map(|row| row.id.worktree_id.as_str())
            .collect::<Vec<_>>(),
        ["second", "third"]
    );
    assert_eq!(
        worktrees
            .list_task_worktrees("other")
            .await
            .expect("cascaded listing"),
        Vec::<TaskWorktreeRow>::new()
    );
}

/// Opens a database with the `session` and `other` sessions already
/// persisted, and returns the clock it reads, which starts at `100` and
/// moves only when a test stores a new time.
#[tokio::test]
async fn sizes_go_only_on_ready_records_and_the_largest_counts_across_the_project() {
    // Arrange: `session` and `other` share a project; `lone` has its own.
    let (database, _) = database_with_sessions().await;
    let project = database
        .projects()
        .upsert_project("lone-project", None)
        .await
        .expect("project");
    database
        .sessions()
        .insert_session("lone", "gpt-6.1-sol", "main", "Review", project)
        .await
        .expect("session");
    let worktrees = database.task_worktrees();
    for (session, name) in [("session", "small"), ("other", "large"), ("lone", "huge")] {
        let id = worktree(session, name);
        worktrees
            .reserve_task_worktree(&id, &owner(name), "main")
            .await
            .expect("reserved");
        worktrees
            .fix_task_worktree_base(&id, "commit")
            .await
            .expect("base");
    }
    let creating = worktree("session", "small");
    let sized = |bytes, is_lower_bound| TaskWorktreeSize {
        bytes,
        is_lower_bound,
    };

    // Act
    let mut connection = database.pool().acquire().await.expect("connection");
    let while_created = SqliteTaskWorktreeRepository::project_space(&mut connection, "session")
        .await
        .expect("space");
    drop(connection);
    let before_ready = worktrees
        .record_task_worktree_size(&creating, sized(5, false))
        .await
        .expect("written");
    for (session, name, bytes) in [
        ("session", "small", 5),
        ("other", "large", 9),
        ("lone", "huge", 70),
    ] {
        let id = worktree(session, name);
        worktrees
            .mark_task_worktree_ready(&id)
            .await
            .expect("ready");
        assert!(
            worktrees
                .record_task_worktree_size(&id, sized(bytes, name == "large"))
                .await
                .expect("written")
        );
    }
    let out_of_range = worktrees
        .record_task_worktree_size(&creating, sized(u64::MAX, false))
        .await;
    let mut connection = database.pool().acquire().await.expect("connection");
    let measured = SqliteTaskWorktreeRepository::project_space(&mut connection, "session")
        .await
        .expect("space");
    let none_measured = SqliteTaskWorktreeRepository::project_space(&mut connection, "missing")
        .await
        .expect("space");
    drop(connection);
    let rows = worktrees.list_task_worktrees("other").await.expect("rows");

    // Assert
    assert!(!before_ready, "a worktree being created is not measured");
    assert!(out_of_range.is_err());
    let space = |largest_sibling_bytes, unmeasured_siblings| ag_worker::GraphEnvDemand {
        largest_sibling_bytes,
        unmeasured_siblings,
    };
    assert_eq!(
        while_created,
        space(0, 2),
        "both shared-project records are still created"
    );
    assert_eq!(measured, space(9, 0));
    assert_eq!(none_measured, space(0, 0));
    assert_eq!(rows[0].size, Some(sized(9, true)));
}

#[tokio::test]
async fn unmeasured_sessions_are_those_with_ready_records_without_a_size() {
    // Arrange: `session` keeps one being created, `lone` one ready.
    let (database, _) = database_with_sessions().await;
    let project = database
        .projects()
        .upsert_project("lone-project", None)
        .await
        .expect("project");
    database
        .sessions()
        .insert_session("lone", "gpt-6.1-sol", "main", "Review", project)
        .await
        .expect("session");
    let worktrees = database.task_worktrees();
    for (session, name) in [("session", "small"), ("lone", "huge")] {
        let id = worktree(session, name);
        worktrees
            .reserve_task_worktree(&id, &owner(name), "main")
            .await
            .expect("reserved");
        worktrees
            .fix_task_worktree_base(&id, "commit")
            .await
            .expect("base");
    }
    let huge = worktree("lone", "huge");
    worktrees
        .mark_task_worktree_ready(&huge)
        .await
        .expect("ready");

    // Act
    let everywhere = worktrees
        .list_unmeasured_task_worktree_sessions(None)
        .await
        .expect("sessions");
    let in_project = worktrees
        .list_unmeasured_task_worktree_sessions(Some("session".into()))
        .await
        .expect("sessions");
    worktrees
        .record_task_worktree_size(
            &huge,
            TaskWorktreeSize {
                bytes: 1,
                is_lower_bound: false,
            },
        )
        .await
        .expect("measured");
    let measured = worktrees
        .list_unmeasured_task_worktree_sessions(None)
        .await
        .expect("sessions");

    // Assert
    assert_eq!(everywhere, ["lone"], "only ready records count");
    assert_eq!(in_project, Vec::<String>::new());
    assert_eq!(measured, Vec::<String>::new());
}

async fn database_with_sessions() -> (Database, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(100));
    let source = Arc::clone(&clock);
    let database =
        Database::in_memory_with_timestamp_source(Arc::new(move || source.load(Ordering::SeqCst)))
            .await
            .expect("database");
    let project = database
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    for session in ["session", "other"] {
        database
            .sessions()
            .insert_session(session, "gpt-6.1-sol", "main", "Review", project)
            .await
            .expect("session");
    }

    (database, clock)
}

fn worktree(session_id: &str, worktree_id: &str) -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: session_id.into(),
        worktree_id: worktree_id.to_string(),
    }
}

fn owner(node_id: &str) -> TaskWorktreeOwner {
    TaskWorktreeOwner {
        graph_id: "graph".into(),
        node_id: node_id.into(),
    }
}

/// Builds the record of a freshly reserved worktree owned by the node named
/// after it.
fn reserved_row(
    session_id: &str,
    worktree_id: &str,
    base_ref: &str,
    created_at: i64,
) -> TaskWorktreeRow {
    TaskWorktreeRow {
        base_commit: None,
        base_ref: Some(base_ref.to_string()),
        created_at,
        id: worktree(session_id, worktree_id),
        owner: Some(owner(worktree_id)),
        restack: None,
        size: None,
        state: TaskWorktreeState::Creating,
        updated_at: created_at,
    }
}
