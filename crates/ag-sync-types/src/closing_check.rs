//! How a closing check, the last task of a milestone with acceptance
//! criteria, is named, so that a front end that reads only a task's title and
//! milestone can tell one from other tasks.

/// Returns the title Sync files the closing check of milestone `milestone`
/// under.
#[must_use]
pub fn title(milestone: u64) -> String {
    format!("Check the criteria of M{milestone} before it closes")
}

/// Returns whether a task titled `task_title` in milestone `milestone` is that
/// milestone's closing check. One that was renamed, or moved to another
/// milestone, reads as an ordinary task.
#[must_use]
pub fn is_titled(task_title: &str, milestone: u64) -> bool {
    task_title == title(milestone)
}

#[cfg(test)]
#[path = "closing_check_test.rs"]
mod tests;
