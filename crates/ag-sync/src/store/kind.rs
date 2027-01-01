//! How the database stores name the kind of a task: the one place that
//! translates it, since the name in a database outlives a rename in the model.

use ag_sync_types::model::TaskKind;

/// The stored name of [`TaskKind::Research`]. The database keeps it, with the
/// `spike` columns beside it, so that every row reads alike whenever it was
/// written and a server from before the kind was called research still runs on
/// the same database.
const RESEARCH: &str = "spike";

/// Returns the name `kind` is stored under, which [`parse`] reads.
pub(super) fn name(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Research => RESEARCH,
        TaskKind::Task | TaskKind::Bug | TaskKind::Checkpoint | TaskKind::Review => kind.as_str(),
    }
}

/// Returns the kind stored under `name`, as [`name`](self::name) spells it, or
/// `None` for a name no kind has.
pub(super) fn parse(name: &str) -> Option<TaskKind> {
    [
        TaskKind::Task,
        TaskKind::Bug,
        TaskKind::Checkpoint,
        TaskKind::Research,
        TaskKind::Review,
    ]
    .into_iter()
    .find(|kind| self::name(*kind) == name)
}

#[cfg(test)]
#[path = "kind_test.rs"]
mod tests;
