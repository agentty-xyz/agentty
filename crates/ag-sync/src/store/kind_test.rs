use ag_sync_types::model::TaskKind;

use super::{name, parse};

#[test]
fn every_kind_is_stored_under_one_name_and_research_under_the_one_the_database_has() {
    // Arrange
    let kinds = [
        (TaskKind::Task, "task"),
        (TaskKind::Bug, "bug"),
        (TaskKind::Checkpoint, "checkpoint"),
        (TaskKind::Research, "spike"),
        (TaskKind::Review, "review"),
    ];

    for (kind, stored) in kinds {
        // Act
        let read = parse(name(kind));

        // Assert
        assert_eq!(name(kind), stored);
        assert_eq!(read, Some(kind));
    }
    assert_eq!(parse("research"), None);
    assert_eq!(parse("epic"), None);
}
