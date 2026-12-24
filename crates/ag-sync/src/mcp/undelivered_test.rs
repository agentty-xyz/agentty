//! What `project_context` says of the notices that never arrived.

use ag_sync_types::health::{BoardHealth, HealthLevel};

use super::health_line_of;

#[test]
fn the_health_line_counts_the_undelivered_notices_and_says_who_files_a_bug() {
    // Arrange
    let of = |undelivered_notices| BoardHealth {
        level: HealthLevel::Act,
        milestones_without_open_tasks: 1,
        undelivered_notices,
        ..BoardHealth::default()
    };

    // Act
    let lines = [1, 3].map(|count| health_line_of(of(count)));

    // Assert
    assert_eq!(
        lines,
        ["1 undelivered notice", "3 undelivered notices"].map(|figure| format!(
            "Health: act. {figure} (act): tell your user that this server's notices do not \
             arrive, and file a bug only if this project is the one that runs the server; 1 open \
             milestone with no open task."
        ))
    );
}
