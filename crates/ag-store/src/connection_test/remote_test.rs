//! Confirmed project remotes and the confirmation of a session's recorded
//! remote.

use super::support::insert_session_fixture;
use crate::SessionRemote;
use crate::connection::Database;
use crate::test_support::review_request_fixture;

/// The address the tests confirm for the project.
fn confirmed() -> SessionRemote {
    SessionRemote {
        fetch_url: "https://example.com/team/repo.git".to_string(),
        push_urls: vec!["https://example.com/team/repo.git".to_string()],
    }
}

/// An address an agent may have written into the configuration.
fn hostile() -> SessionRemote {
    SessionRemote {
        fetch_url: "/tmp/hostile.git".to_string(),
        push_urls: vec!["/tmp/hostile.git".to_string()],
    }
}

/// Opens a database with one project holding the sessions named in `ids`, each
/// recorded unconfirmed with `remote`.
async fn database_with_sessions(ids: &[&str], remote: &SessionRemote) -> (Database, i64) {
    let database = Database::in_memory()
        .await
        .expect("failed to open in-memory db");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", None)
        .await
        .expect("failed to upsert project");
    for id in ids {
        insert_session_fixture(&database, id, "main", "Review", project_id).await;
        database
            .sessions()
            .record_session_remote(id, remote, None)
            .await
            .expect("failed to record");
    }

    (database, project_id)
}

/// Stores `remote` as the project's confirmed remote at 40 without touching
/// any session, as a confirmation from another process leaves it.
async fn store_project_remote(database: &Database, project_id: i64, remote: &SessionRemote) {
    sqlx::query(
        "INSERT INTO project_remote (project_id, fetch_url, push_urls, confirmed_at) VALUES (?, \
         ?, ?, 40)",
    )
    .bind(project_id)
    .bind(&remote.fetch_url)
    .bind(remote.push_urls.join("\n"))
    .execute(database.pool())
    .await
    .expect("failed to store project remote");
}

/// Verifies a record is unconfirmed unless it is recorded with a time.
#[tokio::test]
async fn test_record_session_remote_keeps_whether_it_is_confirmed() {
    // Arrange
    let (database, _) = database_with_sessions(&["unconfirmed"], &confirmed()).await;
    insert_session_fixture(&database, "confirmed", "main", "Review", 1).await;
    let sessions = database.sessions();

    // Act
    sessions
        .record_session_remote("confirmed", &confirmed(), Some(42))
        .await
        .expect("failed to record");
    sessions
        .record_session_remote("confirmed", &hostile(), None)
        .await
        .expect("failed to record");

    // Assert
    assert_eq!(
        sessions
            .load_session_remote_confirmed_at("unconfirmed")
            .await
            .expect("failed to load"),
        None
    );
    assert_eq!(
        sessions
            .load_session_remote_confirmed_at("confirmed")
            .await
            .expect("failed to load"),
        Some(42)
    );
    assert_eq!(
        sessions
            .load_session_remote_confirmed_at("missing")
            .await
            .expect("failed to load"),
        None
    );
}

/// Verifies the confirmation of a session's addresses holds only while they
/// are the ones the user was shown.
#[tokio::test]
async fn test_confirm_session_remote_is_a_compare_and_set_on_the_addresses() {
    // Arrange
    let (database, _) = database_with_sessions(&["session-a"], &hostile()).await;
    let sessions = database.sessions();

    // Act
    let stale = sessions
        .confirm_session_remote("session-a", &confirmed(), 7)
        .await
        .expect("failed to confirm");
    let current = sessions
        .confirm_session_remote("session-a", &hostile(), 8)
        .await
        .expect("failed to confirm");
    let missing = sessions
        .confirm_session_remote("session-b", &hostile(), 9)
        .await
        .expect("failed to confirm");

    // Assert
    assert!(!stale);
    assert!(current);
    assert!(!missing);
    assert_eq!(
        sessions
            .load_session_remote_confirmed_at("session-a")
            .await
            .expect("failed to load"),
        Some(8)
    );
}

/// Verifies confirming a project's remote writes the row, confirms the
/// session, confirms the project's other sessions holding the same addresses,
/// and re-points the ones that published nothing.
#[tokio::test]
async fn test_confirm_project_remote_adopts_unpublished_sessions_only() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["shown"], &confirmed()).await;
    let sessions = database.sessions();
    for id in [
        "same",
        "same-published",
        "other",
        "pushed",
        "reviewed",
        "node",
    ] {
        insert_session_fixture(&database, id, "main", "Review", project_id).await;
    }
    for id in ["same", "same-published"] {
        sessions
            .record_session_remote(id, &confirmed(), None)
            .await
            .expect("failed to record");
    }
    for id in ["other", "pushed", "reviewed", "node"] {
        sessions
            .record_session_remote(id, &hostile(), None)
            .await
            .expect("failed to record");
    }
    sessions
        .record_session_published_push("same-published", "origin/wt/same", "abc")
        .await
        .expect("failed to record push");
    sessions
        .record_session_published_push("pushed", "origin/wt/pushed", "abc")
        .await
        .expect("failed to record push");
    database
        .reviews()
        .update_session_review_request("reviewed", Some(review_request_fixture()))
        .await
        .expect("failed to link review request");
    insert_node_pull_request(&database, "node").await;

    // Act
    let confirmed_now = sessions
        .confirm_project_remote("shown", (&confirmed(), None), 50)
        .await
        .expect("failed to confirm");

    // Assert
    assert!(confirmed_now);
    let project = database
        .projects()
        .load_project_remote(project_id)
        .await
        .expect("failed to load")
        .expect("missing project remote");
    assert_eq!(project.remote, confirmed());
    assert_eq!(project.confirmed_at, 50);
    for id in ["shown", "same", "same-published", "other"] {
        assert_eq!(
            sessions
                .load_session_remote(id)
                .await
                .expect("failed to load"),
            Some(confirmed()),
            "{id}"
        );
        assert_eq!(
            sessions
                .load_session_remote_confirmed_at(id)
                .await
                .expect("failed to load"),
            Some(50),
            "{id}"
        );
    }
    for id in ["pushed", "reviewed", "node"] {
        assert_eq!(
            sessions
                .load_session_remote(id)
                .await
                .expect("failed to load"),
            Some(hostile()),
            "{id}"
        );
        assert_eq!(
            sessions
                .load_session_remote_confirmed_at(id)
                .await
                .expect("failed to load"),
            None,
            "{id}"
        );
    }
}

/// Verifies a confirmation of addresses the session no longer holds changes
/// nothing, so a session never confirms what it was not shown.
#[tokio::test]
async fn test_confirm_project_remote_refuses_addresses_the_session_does_not_hold() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["session-a"], &hostile()).await;
    let sessions = database.sessions();

    // Act
    let stale = sessions
        .confirm_project_remote("session-a", (&confirmed(), None), 50)
        .await
        .expect("failed to confirm");
    let missing = sessions
        .confirm_project_remote("session-b", (&hostile(), None), 50)
        .await
        .expect("failed to confirm");

    // Assert
    assert!(!stale);
    assert!(!missing);
    assert_eq!(
        database
            .projects()
            .load_project_remote(project_id)
            .await
            .expect("failed to load"),
        None
    );
    assert_eq!(
        sessions
            .load_session_remote_confirmed_at("session-a")
            .await
            .expect("failed to load"),
        None
    );
}

/// Verifies a later confirmation replaces the project's row.
#[tokio::test]
async fn test_confirm_project_remote_replaces_the_row() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["session-a"], &confirmed()).await;
    let sessions = database.sessions();
    sessions
        .confirm_project_remote("session-a", (&confirmed(), None), 50)
        .await
        .expect("failed to confirm");
    insert_session_fixture(&database, "session-b", "main", "Review", project_id).await;
    sessions
        .record_session_remote("session-b", &hostile(), None)
        .await
        .expect("failed to record");

    // Act
    let confirmed_now = sessions
        .confirm_project_remote("session-b", (&hostile(), Some(&confirmed())), 60)
        .await
        .expect("failed to confirm");

    // Assert
    assert!(confirmed_now);
    let project = database
        .projects()
        .load_project_remote(project_id)
        .await
        .expect("failed to load")
        .expect("missing project remote");
    assert_eq!(project.remote, hostile());
    assert_eq!(project.confirmed_at, 60);
    assert_eq!(
        sessions
            .load_session_remote("session-a")
            .await
            .expect("failed to load"),
        Some(hostile())
    );
}

/// Verifies a confirmation made from a prompt that showed another project
/// remote than the stored one changes nothing: not the project's row, not the
/// session, and not the project's other sessions.
#[tokio::test]
async fn test_confirm_project_remote_refuses_a_stale_project_remote() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["session-a", "other"], &hostile()).await;
    let sessions = database.sessions();
    let newer = SessionRemote {
        fetch_url: "https://example.com/newer/repo.git".to_string(),
        push_urls: vec!["https://example.com/newer/repo.git".to_string()],
    };
    store_project_remote(&database, project_id, &confirmed()).await;

    // Act
    let prompt_showed_no_remote = sessions
        .confirm_project_remote("session-a", (&hostile(), None), 50)
        .await
        .expect("failed to confirm");
    let prompt_showed_another_remote = sessions
        .confirm_project_remote("session-a", (&hostile(), Some(&newer)), 50)
        .await
        .expect("failed to confirm");

    // Assert
    assert!(!prompt_showed_no_remote);
    assert!(!prompt_showed_another_remote);
    let project = database
        .projects()
        .load_project_remote(project_id)
        .await
        .expect("failed to load")
        .expect("missing project remote");
    assert_eq!(project.remote, confirmed());
    assert_eq!(project.confirmed_at, 40);
    for id in ["session-a", "other"] {
        assert_eq!(
            sessions
                .load_session_remote_confirmed_at(id)
                .await
                .expect("failed to load"),
            None,
            "{id}"
        );
    }
}

/// Verifies a confirmation made from a prompt that showed the stored project
/// remote goes through, so only a changed row is refused.
#[tokio::test]
async fn test_confirm_project_remote_accepts_the_project_remote_the_prompt_showed() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["session-a"], &hostile()).await;
    let sessions = database.sessions();
    store_project_remote(&database, project_id, &confirmed()).await;

    // Act
    let confirmed_now = sessions
        .confirm_project_remote("session-a", (&hostile(), Some(&confirmed())), 50)
        .await
        .expect("failed to confirm");

    let confirmed_again = sessions
        .confirm_project_remote("session-a", (&hostile(), Some(&hostile())), 60)
        .await
        .expect("failed to confirm");

    // Assert
    assert!(confirmed_now);
    assert!(confirmed_again);
    assert_eq!(
        database
            .projects()
            .load_project_remote(project_id)
            .await
            .expect("failed to load")
            .map(|project| (project.remote, project.confirmed_at)),
        Some((hostile(), 60))
    );
    assert_eq!(
        sessions
            .load_session_remote_confirmed_at("session-a")
            .await
            .expect("failed to load"),
        Some(60)
    );
}

/// Verifies a session takes the project's confirmed remote only while it holds
/// the addresses the user saw, the row is the one the user saw, and it has
/// published nothing.
#[tokio::test]
async fn test_adopt_project_remote_is_a_compare_and_set_on_both_sides() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["confirms"], &confirmed()).await;
    let sessions = database.sessions();
    sessions
        .confirm_project_remote("confirms", (&confirmed(), None), 50)
        .await
        .expect("failed to confirm");
    for id in ["drifted", "unrecorded", "published"] {
        insert_session_fixture(&database, id, "main", "Review", project_id).await;
    }
    for id in ["drifted", "published"] {
        sessions
            .record_session_remote(id, &hostile(), None)
            .await
            .expect("failed to record");
    }
    sessions
        .record_session_published_push("published", "origin/wt/published", "abc")
        .await
        .expect("failed to record push");

    // Act
    let stale_session = sessions
        .adopt_project_remote("drifted", (Some(&confirmed()), &confirmed()), 70)
        .await
        .expect("failed to adopt");
    let stale_project = sessions
        .adopt_project_remote("drifted", (Some(&hostile()), &hostile()), 70)
        .await
        .expect("failed to adopt");
    let published = sessions
        .adopt_project_remote("published", (Some(&hostile()), &confirmed()), 70)
        .await
        .expect("failed to adopt");
    let drifted = sessions
        .adopt_project_remote("drifted", (Some(&hostile()), &confirmed()), 70)
        .await
        .expect("failed to adopt");
    let unrecorded = sessions
        .adopt_project_remote("unrecorded", (None, &confirmed()), 71)
        .await
        .expect("failed to adopt");
    let missing = sessions
        .adopt_project_remote("missing", (None, &confirmed()), 71)
        .await
        .expect("failed to adopt");

    // Assert
    assert!(!stale_session);
    assert!(!stale_project);
    assert!(!published);
    assert!(drifted);
    assert!(unrecorded);
    assert!(!missing);
    for (id, confirmed_at) in [("drifted", 70), ("unrecorded", 71)] {
        assert_eq!(
            sessions
                .load_session_remote(id)
                .await
                .expect("failed to load"),
            Some(confirmed()),
            "{id}"
        );
        assert_eq!(
            sessions
                .load_session_remote_confirmed_at(id)
                .await
                .expect("failed to load"),
            Some(confirmed_at),
            "{id}"
        );
    }
    assert_eq!(
        sessions
            .load_session_remote("published")
            .await
            .expect("failed to load"),
        Some(hostile())
    );
}

/// Gives `session_id` a node pull request, as a published graph node does.
async fn insert_node_pull_request(database: &Database, session_id: &str) {
    sqlx::query(
        "INSERT INTO node_pull_request (session_id, worktree_id, generation, graph_id, node_id, \
         state, remote_name, head_branch, base_branch, created_at, updated_at) VALUES (?, \
         'wt-node', 1, 'graph', 'node', 'pushed', 'origin', 'node-branch', 'main', 1, 1)",
    )
    .bind(session_id)
    .execute(database.pool())
    .await
    .expect("failed to insert node pull request");
}

/// Verifies a session counts as having published once it holds a pushed
/// branch, a review request, or a node pull request.
#[tokio::test]
async fn test_session_has_published_work_reads_every_publication() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["idle", "pushed"], &confirmed()).await;
    let sessions = database.sessions();
    insert_session_fixture(&database, "reviewed", "main", "Review", project_id).await;
    insert_session_fixture(&database, "node", "main", "Review", project_id).await;
    insert_node_pull_request(&database, "node").await;
    sessions
        .record_session_published_push("pushed", "origin/wt/pushed", "abc")
        .await
        .expect("failed to record push");
    database
        .reviews()
        .update_session_review_request("reviewed", Some(review_request_fixture()))
        .await
        .expect("failed to link review request");

    // Act
    let results = [
        sessions.session_has_published_work("idle").await,
        sessions.session_has_published_work("pushed").await,
        sessions.session_has_published_work("reviewed").await,
        sessions.session_has_published_work("node").await,
        sessions.session_has_published_work("missing").await,
    ];

    // Assert
    let results = results.map(|result| result.expect("failed to read"));
    assert_eq!(results, [false, true, true, true, false]);
}

/// Verifies a project's confirmed remote goes with the project.
#[tokio::test]
async fn test_project_remote_disappears_with_its_project() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["session-a"], &confirmed()).await;
    database
        .sessions()
        .confirm_project_remote("session-a", (&confirmed(), None), 50)
        .await
        .expect("failed to confirm");

    // Act
    let (before, after) = {
        let before = database
            .projects()
            .load_project_remote(project_id)
            .await
            .expect("failed to load");
        sqlx::query("DELETE FROM session")
            .execute(database.pool())
            .await
            .expect("failed to delete sessions");
        sqlx::query("DELETE FROM project")
            .execute(database.pool())
            .await
            .expect("failed to delete project");
        let after = database
            .projects()
            .load_project_remote(project_id)
            .await
            .expect("failed to load");

        (before, after)
    };

    // Assert
    assert!(before.is_some());
    assert_eq!(after, None);
}

/// Verifies a project's first confirmation is taken only while it has none, and
/// spreads to the project's sessions as a session's confirmation does.
#[tokio::test]
async fn test_replace_project_remote_confirms_a_first_remote_for_the_project() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["same", "other"], &confirmed()).await;
    let sessions = database.sessions();
    sqlx::query("UPDATE session SET remote_fetch_url = ?, remote_push_urls = ? WHERE id = 'other'")
        .bind(&hostile().fetch_url)
        .bind(hostile().push_urls.join("\n"))
        .execute(database.pool())
        .await
        .expect("failed to record");
    let projects = database.projects();

    // Act
    let first = projects
        .replace_project_remote(project_id, None, &confirmed(), 60)
        .await
        .expect("failed to replace");
    let second = projects
        .replace_project_remote(project_id, None, &hostile(), 61)
        .await
        .expect("failed to replace");

    // Assert
    assert!(first);
    assert!(!second);
    let project = projects
        .load_project_remote(project_id)
        .await
        .expect("failed to load")
        .expect("missing project remote");
    assert_eq!(project.remote, confirmed());
    assert_eq!(project.confirmed_at, 60);
    for id in ["same", "other"] {
        assert_eq!(
            sessions
                .load_session_remote(id)
                .await
                .expect("failed to load"),
            Some(confirmed()),
            "{id}"
        );
        assert_eq!(
            sessions
                .load_session_remote_confirmed_at(id)
                .await
                .expect("failed to load"),
            Some(60),
            "{id}"
        );
    }
}

/// Verifies a project's remote is replaced only while it is still the one
/// the replacement was based on.
#[tokio::test]
async fn test_replace_project_remote_is_a_compare_and_set_on_the_confirmed_remote() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["session-a"], &confirmed()).await;
    let projects = database.projects();
    projects
        .replace_project_remote(project_id, None, &confirmed(), 60)
        .await
        .expect("failed to replace");

    // Act
    let stale = projects
        .replace_project_remote(project_id, Some(hostile()), &hostile(), 70)
        .await
        .expect("failed to replace");
    let current = projects
        .replace_project_remote(project_id, Some(confirmed()), &hostile(), 71)
        .await
        .expect("failed to replace");

    // Assert
    assert!(!stale);
    assert!(current);
    let project = projects
        .load_project_remote(project_id)
        .await
        .expect("failed to load")
        .expect("missing project remote");
    assert_eq!(project.remote, hostile());
    assert_eq!(project.confirmed_at, 71);
}

/// Verifies a replacement based on a remote the project never had changes
/// nothing, and a project that does not exist has no remote to take.
#[tokio::test]
async fn test_replace_project_remote_changes_nothing_without_a_matching_row() {
    // Arrange
    let (database, project_id) = database_with_sessions(&["session-a"], &confirmed()).await;
    let projects = database.projects();

    // Act
    let without_row = projects
        .replace_project_remote(project_id, Some(confirmed()), &hostile(), 70)
        .await
        .expect("failed to replace");
    let unknown_project = projects
        .replace_project_remote(project_id + 1, None, &hostile(), 70)
        .await;

    // Assert
    assert!(!without_row);
    assert!(unknown_project.is_err());
    assert_eq!(
        projects
            .load_project_remote(project_id)
            .await
            .expect("failed to load"),
        None
    );
}
