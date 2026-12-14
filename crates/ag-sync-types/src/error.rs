//! The `error` codes a refused request answers, and the body that carries one.
//! A server maps each refusal to one of these codes; callers match on them.

use serde::{Deserialize, Serialize};

/// `error` code of a missing, malformed, or wrong credential (`401`).
pub const ERROR_UNAUTHORIZED: &str = "unauthorized";

/// `error` code of an unknown project, task, milestone, worker, or route
/// (`404`).
pub const ERROR_NOT_FOUND: &str = "not_found";

/// `error` code of a method the route does not serve (`405`).
pub const ERROR_METHOD_NOT_ALLOWED: &str = "method_not_allowed";

/// `error` code of a project key that is taken (`409`).
pub const ERROR_PROJECT_EXISTS: &str = "project_exists";

/// `error` code of a task that is already done or canceled (`409`).
pub const ERROR_TASK_CLOSED: &str = "task_closed";

/// `error` code of a task without a live claim (`409`).
pub const ERROR_TASK_UNCLAIMED: &str = "task_unclaimed";

/// `error` code of work another session holds (`409`); a server may add the
/// held task to the body.
pub const ERROR_TASK_IN_PROGRESS: &str = "task_in_progress";

/// `error` code of a task that a `required` forecast gates, because no
/// person has recorded the input it needs (`409`); a server may add the
/// gated task to the body.
pub const ERROR_HUMAN_INPUT_REQUIRED: &str = "human_input_required";

/// `error` code of a `claim_id` that is not the task's live claim (`409`).
pub const ERROR_CLAIM_LOST: &str = "claim_lost";

/// `error` code of a change only an open milestone takes, asked of a
/// closed one (`409`).
pub const ERROR_MILESTONE_CLOSED: &str = "milestone_closed";

/// `error` code of reopening a milestone that is open (`409`).
pub const ERROR_MILESTONE_OPEN: &str = "milestone_open";

/// `error` code of a start of work that would create a task when no open
/// milestone of the project is close enough to file it under (`409`); the
/// message suggests creating a milestone for the new initiative.
pub const ERROR_MILESTONE_REQUIRED: &str = "milestone_required";

/// `error` code of a dependency that would close a cycle (`409`), whose
/// message holds task numbers only.
pub const ERROR_DEPENDENCY_CYCLE: &str = "dependency_cycle";

/// `error` code of a person's input recorded for a task that is unset or
/// forecast as `none` (`409`).
pub const ERROR_NO_HUMAN_INPUT: &str = "no_human_input";

/// `error` code of a body over
/// [`MAX_BODY_BYTES`](crate::limit::MAX_BODY_BYTES) (`413`).
pub const ERROR_PAYLOAD_TOO_LARGE: &str = "payload_too_large";

/// `error` code of a body that is not the route's JSON (`400`) or holds a
/// value outside its limits (`422`).
pub const ERROR_INVALID_REQUEST: &str = "invalid_request";

/// `error` code of a change of a project's members or invitations that
/// only its owner makes, asked by another member (`403`).
pub const ERROR_NOT_OWNER: &str = "not_owner";

/// `error` code of inviting an account that is a member of the project
/// already (`409`).
pub const ERROR_ALREADY_MEMBER: &str = "already_member";

/// `error` code of an invitation or an acceptance past a project's limit
/// of members or pending invitations, or of an invitation past the
/// invitee's limit of pending invitations (`409`); the message says which.
pub const ERROR_LIMIT_REACHED: &str = "limit_reached";

/// `error` code of the owner's leaving its project or being removed from
/// it, which the project needs to keep an owner (`409`).
pub const ERROR_OWNER_CANNOT_LEAVE: &str = "owner_cannot_leave";

/// `error` code of a standing decision set or revoked for a topic a person
/// always answers (`422`); the message names those topics.
pub const ERROR_ALWAYS_ASKS: &str = "always_asks";

/// `error` code of the 21st idea a project takes in one UTC day (`429`);
/// the message says when the day ends.
pub const ERROR_IDEA_LIMIT: &str = "idea_limit";

/// `error` code of an accept or a reject of an idea whose state is not
/// `proposed` (`409`).
pub const ERROR_IDEA_NOT_PROPOSED: &str = "idea_not_proposed";

/// `error` code of an idea call for a project that does not plan: no
/// planner runs, or the host leaves the project out (`409`).
pub const ERROR_PLANNING_OFF: &str = "planning_off";

/// `error` code of removing a worker that still reports (`409`).
pub const ERROR_WORKER_ONLINE: &str = "worker_online";

/// `error` code of every other failure (`500`), which carries no detail.
pub const ERROR_INTERNAL: &str = "internal";

/// The body of every failed request.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ErrorBody {
    /// One of the `ERROR_*` codes.
    pub error: String,
    /// Text safe to show; for `422`, it names the field.
    pub message: String,
}

#[cfg(test)]
#[path = "error_test.rs"]
mod tests;
