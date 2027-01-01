use super::*;

#[test]
fn a_start_of_work_takes_only_tasks_and_bugs() {
    // Arrange
    let cases = [
        (TaskKind::Task, None),
        (TaskKind::Bug, None),
        (
            TaskKind::Checkpoint,
            Some("a checkpoint, which is planned through"),
        ),
        (
            TaskKind::Research,
            Some("a research task, which is finished with its outcome through"),
        ),
        (
            TaskKind::Review,
            Some("a review, which is finished with its report through"),
        ),
    ];

    for (kind, refused) in cases {
        // Act
        let checked = check("takeover", 4, kind);

        // Assert
        assert_eq!(takes(kind), refused.is_none(), "{kind:?}");
        assert_eq!(
            checked.err(),
            refused.map(|refused| format!(
                "takeover names #4, {refused} the MCP tools: claim it with claim_task from an \
                 agent"
            ))
        );
    }
}
