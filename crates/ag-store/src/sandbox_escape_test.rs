//! Sandbox-escape approval tests: next-turn consumption, session-wide
//! approvals, and session cascade.

use std::collections::BTreeSet;

use ag_contracts::SandboxEscapeScope;

use crate::Database;

#[tokio::test]
async fn next_turn_approvals_serve_one_turn_and_session_approvals_stay() {
    // Arrange
    let database = database_with_sessions().await;
    let escapes = database.sandbox_escapes();
    escapes
        .approve_sandbox_escape("session", "podman ps", SandboxEscapeScope::NextTurn)
        .await
        .expect("next-turn approval");
    escapes
        .approve_sandbox_escape("session", "prek run", SandboxEscapeScope::Session)
        .await
        .expect("session approval");

    // Act
    let first = escapes
        .take_sandbox_escapes("session")
        .await
        .expect("first turn");
    let second = escapes
        .take_sandbox_escapes("session")
        .await
        .expect("second turn");

    // Assert
    assert_eq!(first, commands(&["podman ps", "prek run"]));
    assert_eq!(second, commands(&["prek run"]));
    assert_eq!(
        escapes
            .take_sandbox_escapes("other")
            .await
            .expect("other session"),
        BTreeSet::new()
    );
}

#[tokio::test]
async fn a_session_approval_is_never_narrowed_to_one_turn() {
    // Arrange
    let database = database_with_sessions().await;
    let escapes = database.sandbox_escapes();
    escapes
        .approve_sandbox_escape("session", "podman ps", SandboxEscapeScope::NextTurn)
        .await
        .expect("next-turn approval");
    escapes
        .approve_sandbox_escape("session", "podman ps", SandboxEscapeScope::Session)
        .await
        .expect("widened approval");

    // Act
    escapes
        .approve_sandbox_escape("session", "podman ps", SandboxEscapeScope::NextTurn)
        .await
        .expect("narrower approval");
    escapes
        .take_sandbox_escapes("session")
        .await
        .expect("first turn");

    // Assert
    assert_eq!(
        escapes
            .take_sandbox_escapes("session")
            .await
            .expect("second turn"),
        commands(&["podman ps"])
    );
}

#[tokio::test]
async fn revoking_removes_only_that_commands_approval_whatever_its_scope() {
    // Arrange
    let database = database_with_sessions().await;
    let escapes = database.sandbox_escapes();
    for (session, command, scope) in [
        ("session", "podman ps", SandboxEscapeScope::NextTurn),
        ("session", "prek run", SandboxEscapeScope::Session),
        ("session", "cargo test", SandboxEscapeScope::Session),
        ("other", "podman ps", SandboxEscapeScope::Session),
    ] {
        escapes
            .approve_sandbox_escape(session, command, scope)
            .await
            .expect("approval");
    }

    // Act
    for command in ["podman ps", "prek run", "never approved"] {
        escapes
            .revoke_sandbox_escape("session", command)
            .await
            .expect("revocation");
    }

    // Assert
    assert_eq!(
        escapes
            .take_sandbox_escapes("session")
            .await
            .expect("session"),
        commands(&["cargo test"])
    );
    assert_eq!(
        escapes
            .take_sandbox_escapes("other")
            .await
            .expect("other session"),
        commands(&["podman ps"])
    );
}

#[tokio::test]
async fn approvals_need_a_session_and_a_command_and_go_with_the_session() {
    // Arrange
    let database = database_with_sessions().await;
    let escapes = database.sandbox_escapes();
    escapes
        .approve_sandbox_escape("session", "podman ps", SandboxEscapeScope::Session)
        .await
        .expect("session approval");

    // Act
    let missing_session = escapes
        .approve_sandbox_escape("missing", "podman ps", SandboxEscapeScope::Session)
        .await;
    let blank_command = escapes
        .approve_sandbox_escape("session", "  ", SandboxEscapeScope::Session)
        .await;
    database
        .sessions()
        .delete_session("session")
        .await
        .expect("session deletion");

    // Assert
    assert!(missing_session.is_err());
    assert!(blank_command.is_err());
    assert_eq!(
        escapes
            .take_sandbox_escapes("session")
            .await
            .expect("deleted session"),
        BTreeSet::new()
    );
}

async fn database_with_sessions() -> Database {
    let database = Database::in_memory().await.expect("database");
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

    database
}

fn commands(commands: &[&str]) -> BTreeSet<String> {
    commands.iter().map(ToString::to_string).collect()
}
