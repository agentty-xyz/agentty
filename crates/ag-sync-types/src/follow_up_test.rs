use crate::follow_up::{check, check_by};
use crate::model::{TaskKind, TaskState};

#[test]
fn only_a_done_or_canceled_task_of_the_project_can_be_followed_up() {
    // Arrange
    let open = "follows_up must name a done or canceled task; #9 is still open: claim it, or \
                finish it, instead of following it up";
    let cases = [
        (Some(TaskState::Done), Ok(())),
        (Some(TaskState::Canceled), Ok(())),
        (Some(TaskState::Unclaimed), Err(open.to_owned())),
        (Some(TaskState::InProgress), Err(open.to_owned())),
        (Some(TaskState::Stale), Err(open.to_owned())),
        (
            None,
            Err("follows_up must name a task of this project; there is no #9".to_owned()),
        ),
    ];

    for (state, expected) in cases {
        // Act
        let checked = check(9, state);

        // Assert
        assert_eq!(checked, expected, "{state:?}");
    }
}

#[test]
fn an_open_checkpoint_is_followed_up_only_by_its_holder() {
    // Arrange
    let not_held = "follows_up names #9, a checkpoint you do not hold: claim it, then file the \
                    tasks it produces while you hold it";
    let open = "follows_up must name a done or canceled task; #9 is still open: claim it, or \
                finish it, instead of following it up";
    let cases = [
        (TaskState::InProgress, TaskKind::Checkpoint, true, Ok(())),
        (TaskState::Stale, TaskKind::Checkpoint, true, Ok(())),
        (TaskState::Done, TaskKind::Checkpoint, false, Ok(())),
        (
            TaskState::InProgress,
            TaskKind::Checkpoint,
            false,
            Err(not_held.to_owned()),
        ),
        (
            TaskState::Unclaimed,
            TaskKind::Checkpoint,
            true,
            Err(not_held.to_owned()),
        ),
        (
            TaskState::InProgress,
            TaskKind::Task,
            true,
            Err(open.to_owned()),
        ),
    ];

    for (state, kind, held, expected) in cases {
        // Act
        let checked = check_by(9, Some(state), kind, held);

        // Assert
        assert_eq!(checked, expected, "{state:?} {kind:?} {held}");
    }
}

#[test]
fn an_open_research_task_is_followed_up_only_by_its_holder() {
    // Arrange
    let not_held = "follows_up names #9, a research task you do not hold: claim it, then file the \
                    tasks its finding calls for while you hold it";
    let cases = [
        (TaskState::InProgress, true, Ok(())),
        (TaskState::Stale, true, Ok(())),
        (TaskState::Done, false, Ok(())),
        (TaskState::Canceled, false, Ok(())),
        (TaskState::InProgress, false, Err(not_held.to_owned())),
        (TaskState::Stale, false, Err(not_held.to_owned())),
        (TaskState::Unclaimed, true, Err(not_held.to_owned())),
    ];

    for (state, held, expected) in cases {
        // Act
        let checked = check_by(9, Some(state), TaskKind::Research, held);

        // Assert
        assert_eq!(checked, expected, "{state:?} {held}");
    }
}

#[test]
fn an_open_review_is_followed_up_only_by_its_holder() {
    // Arrange
    let not_held = "follows_up names #9, a review you do not hold: claim it, then file the tasks \
                    its findings call for while you hold it";
    let cases = [
        (TaskState::InProgress, true, Ok(())),
        (TaskState::Stale, true, Ok(())),
        (TaskState::Done, false, Ok(())),
        (TaskState::Canceled, false, Ok(())),
        (TaskState::InProgress, false, Err(not_held.to_owned())),
        (TaskState::Stale, false, Err(not_held.to_owned())),
        (TaskState::Unclaimed, true, Err(not_held.to_owned())),
    ];

    for (state, held, expected) in cases {
        // Act
        let checked = check_by(9, Some(state), TaskKind::Review, held);

        // Assert
        assert_eq!(checked, expected, "{state:?} {held}");
    }
}
