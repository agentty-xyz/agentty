//! The bodies the service's use cases take and answer: the person who acts,
//! what a change names, and the lists and tokens a use case returns. The
//! values they carry, such as a task or a milestone, are those of
//! [`ag_sync_types::model`].

use ag_sync_types::decision_record::DecisionRecord;
use ag_sync_types::human_input::{Forecast, Topic};
use ag_sync_types::idea::Idea;
use ag_sync_types::model::{
    Actor, HumanInputRecorded, MemberRole, Milestone, MilestoneStatus, Project, StandingDecision,
    TaskCounts, TaskDetail, TaskKind, TaskLink, TaskState, TaskSummary, TokenSummary,
};
use ag_sync_types::proposal::Proposal;
use ag_sync_types::review::{ReviewSchedule, ScheduleEdit};
use ag_sync_types::spike::Draft;
use ag_sync_types::worker::{NoSlots, Worker};
use serde::{Deserialize, Serialize};

/// Cancels an open task for a reason.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CancelTask {
    /// The person who cancels it.
    pub actor: Actor,
    /// Why the work is abandoned on purpose, 1 to
    /// [`ag_sync_types::limit::SUMMARY_MAX_CHARS`] characters once cleaned.
    pub reason: String,
}

/// Changes what an open
/// milestone depends on. `[2]` in
/// `add` means M2 must be done before its work can land.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeMilestoneDependencies {
    /// The person who changes them.
    pub actor: Actor,
    /// Numbers of milestones it begins to depend on, at most
    /// [`DEPENDENCIES_MAX`](ag_sync_types::limit::DEPENDENCIES_MAX).
    #[serde(default)]
    pub add: Vec<u64>,
    /// Numbers of milestones it stops depending on, at most
    /// [`DEPENDENCIES_MAX`](ag_sync_types::limit::DEPENDENCIES_MAX).
    #[serde(default)]
    pub remove: Vec<u64>,
    /// The label of the caller's session, which the change's events carry.
    #[serde(default)]
    pub session: Option<String>,
}

/// Changes the repositories a project lists, for its owner. It answers the
/// [`Project`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeProjectRepositories {
    /// The owner, who changes them.
    pub actor: Actor,
    /// Repositories to list, as `owner/name`, at most
    /// [`PROJECT_REPOSITORIES_MAX`](ag_sync_types::limit::PROJECT_REPOSITORIES_MAX).
    #[serde(default)]
    pub add: Vec<String>,
    /// Repositories to stop listing, at most
    /// [`PROJECT_REPOSITORIES_MAX`](ag_sync_types::limit::PROJECT_REPOSITORIES_MAX).
    #[serde(default)]
    pub remove: Vec<String>,
    /// The label of the caller's session, which the change's events carry.
    #[serde(default)]
    pub session: Option<String>,
}

/// Changes what an open task depends
/// on. `[3]` in `add` means #3 must be
/// done before the task can land.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeTaskDependencies {
    /// The person who changes them.
    pub actor: Actor,
    /// Numbers of tasks the task begins to depend on, at most
    /// [`DEPENDENCIES_MAX`](ag_sync_types::limit::DEPENDENCIES_MAX).
    #[serde(default)]
    pub add: Vec<u64>,
    /// Numbers of tasks the task stops depending on, at most
    /// [`DEPENDENCIES_MAX`](ag_sync_types::limit::DEPENDENCIES_MAX).
    #[serde(default)]
    pub remove: Vec<u64>,
    /// The label of the caller's session, which the change's events carry.
    #[serde(default)]
    pub session: Option<String>,
}

/// Corrects an open task's kind.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeTaskKind {
    /// The person who corrects it.
    pub actor: Actor,
    /// Where the bug was found, for a bug.
    #[serde(default)]
    pub found_in: Option<TaskLink>,
    /// The task's kind.
    pub kind: TaskKind,
    /// The label of the caller's session, which the change's event carries.
    #[serde(default)]
    pub session: Option<String>,
}

/// Changes an open task's links.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeTaskLinks {
    /// The person who changes them.
    pub actor: Actor,
    /// Links to add, or whose label to change, at most
    /// [`LINKS_MAX`](ag_sync_types::limit::LINKS_MAX).
    #[serde(default)]
    pub add: Vec<TaskLink>,
    /// Targets of links to remove, at most
    /// [`LINKS_MAX`](ag_sync_types::limit::LINKS_MAX).
    #[serde(default)]
    pub remove: Vec<String>,
    /// The label of the caller's session, which the change's events carry.
    #[serde(default)]
    pub session: Option<String>,
}

/// Closes an open milestone as done or canceled.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CloseMilestone {
    /// The person who closes it.
    pub actor: Actor,
    /// [`MilestoneStatus::Done`] or [`MilestoneStatus::Canceled`].
    pub status: MilestoneStatus,
    /// The numbers, from 1, of the acceptance criteria the closing session
    /// holds met, as [`confirm`](ag_sync_types::acceptance::confirm) decides. Left
    /// out, or `None`, it confirms nothing and refuses nothing; it is
    /// refused for a milestone closed as canceled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria_met: Option<Vec<u64>>,
}

/// Asks for a short-lived project-scoped MCP token for an account.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateMcpToken {
    /// The account's GitHub login.
    pub github_login: String,
}

/// The answer to [`CreateMcpToken`]: a short-lived project-scoped MCP token.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreatedMcpToken {
    /// When the token stops working, in Unix epoch milliseconds.
    pub expires_at_ms: u64,
    /// The token, which starts with `ags_`.
    pub token: String,
}

/// Creates a milestone in a project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateMilestone {
    /// See [`Milestone::acceptance_criteria`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance_criteria: Vec<String>,
    /// The person who creates it.
    pub actor: Actor,
    /// Places the new milestone immediately after this open milestone of
    /// the project; at most one of `before` and `after` may be set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    /// Places the new milestone immediately before this open milestone of
    /// the project; at most one of `before` and `after` may be set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    /// The numbers of the milestones it depends on, at most
    /// [`DEPENDENCIES_MAX`](ag_sync_types::limit::DEPENDENCIES_MAX).
    #[serde(default)]
    pub depends_on: Vec<u64>,
    /// See [`Milestone::goal`].
    #[serde(default)]
    pub goal: String,
    /// See [`Milestone::title`].
    pub title: String,
}

/// Creates a project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateProject {
    /// The administrator who creates it.
    pub actor: Actor,
    /// See [`Project::key`].
    pub key: String,
    /// See [`Project::name`].
    pub name: String,
    /// See [`Project::repositories`]: the project's first repositories, by
    /// the rules of [`ag_sync_types::repository::collapsed`].
    #[serde(default)]
    pub repositories: Vec<String>,
}

/// Files a task under an open milestone.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateTask {
    /// See [`ag_sync_types::model::Task::acceptance_criteria`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance_criteria: Vec<String>,
    /// The administrator who creates it.
    pub actor: Actor,
    /// See [`ag_sync_types::model::Task::brief`].
    pub brief: String,
    /// The numbers of the tasks it depends on, at most
    /// [`DEPENDENCIES_MAX`](ag_sync_types::limit::DEPENDENCIES_MAX): `[3]` means #3 must be done before the
    /// task can land.
    #[serde(default)]
    pub depends_on: Vec<u64>,
    /// See [`ag_sync_types::model::Task::follows_up`]: the number of a done or
    /// canceled task of the project, if the new task follows one up.
    #[serde(default)]
    pub follows_up: Option<u64>,
    /// See [`ag_sync_types::model::Task::found_in`]: only for a bug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_in: Option<TaskLink>,
    /// See [`ag_sync_types::model::Task::human_input`]: the forecast to file
    /// the task with, by the rules of [`Forecast::checked`];
    /// none leaves the task unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_input: Option<Forecast>,
    /// See [`ag_sync_types::model::Task::kind`].
    #[serde(default, skip_serializing_if = "TaskKind::is_task")]
    pub kind: TaskKind,
    /// See [`ag_sync_types::model::Task::links`]: the new task's links, in
    /// order, at most [`LINKS_MAX`](ag_sync_types::limit::LINKS_MAX).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<TaskLink>,
    /// The number of the open milestone to file it under.
    pub milestone: u64,
    /// See [`ag_sync_types::model::Task::repository`]: one the project lists,
    /// required when it lists any, by the rules of
    /// [`ag_sync_types::repository::file`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The label of the acting session, which the task's `task_created`
    /// event carries. See [`ag_sync_types::model::Holder::session`].
    #[serde(default)]
    pub session: Option<String>,
    /// See [`ag_sync_types::model::Task::spike`]: the experiment of a spike,
    /// which only a spike names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spike: Option<Draft>,
    /// See [`ag_sync_types::model::Task::title`].
    pub title: String,
}

/// Creates a long-lived access token for an account.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateToken {
    /// The account's GitHub login, which events name.
    pub github_login: String,
    /// See [`TokenSummary::name`].
    pub name: String,
}

/// The answer to [`CreateToken`]: the only time the token is shown.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreatedToken {
    /// The token as its listing shows it.
    pub summary: TokenSummary,
    /// The token, which starts with `ags_`.
    pub token: String,
}

/// Replaces what it names of an open
/// milestone, at least one of them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EditMilestone {
    /// The whole new list of criteria, if it changes; an empty list clears
    /// them. See [`Milestone::acceptance_criteria`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_criteria: Option<Vec<String>>,
    /// The person who changes it.
    pub actor: Actor,
    /// The new goal, if it changes.
    #[serde(default)]
    pub goal: Option<String>,
    /// The new title, if it changes.
    #[serde(default)]
    pub title: Option<String>,
}

/// Finishes the task for the holder of its claim.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FinishTask {
    /// The person whose session finishes it.
    pub actor: Actor,
    /// See [`StartedWork::claim_id`].
    pub claim_id: String,
    /// The numbers, from 1, of the acceptance criteria the finishing session
    /// holds met, as [`confirm`](ag_sync_types::acceptance::confirm) decides. Left
    /// out, or `None`, it confirms nothing and refuses nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria_met: Option<Vec<u64>>,
    /// What a spike found out, which finishing one needs and no other kind
    /// takes; see [`ag_sync_types::model::Task::spike_outcome`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ag_sync_types::model::SpikeOutcome>,
    /// What a review found, which finishing one needs and no other kind takes;
    /// see [`ag_sync_types::review::Report`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ag_sync_types::review::Report>,
    /// See [`ag_sync_types::model::Task::result_url`].
    #[serde(default)]
    pub result_url: Option<String>,
    /// See [`ag_sync_types::model::Task::summary`].
    pub summary: String,
    /// Whether the work follows what a person changed of an agent's decisions
    /// on the task, which finishing it needs once one did.
    #[serde(default)]
    pub work_follows_change: bool,
}

/// Oldest first.
/// An account's pending invitations, oldest first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InvitationList {
    /// The account's pending invitations.
    pub invitations: Vec<Invitation>,
}

/// Invites an account to a project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InviteMember {
    /// The GitHub identifier of the account to invite.
    pub github_id: u64,
}

/// A pending invitation as its invitee sees it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Invitation {
    /// When it expires unless accepted, declined, or revoked first.
    pub expires_at_ms: u64,
    /// Names the invitation: `inv_` and 24 lowercase hexadecimal digits.
    pub id: String,
    /// When it was made or last renewed.
    pub invited_at_ms: u64,
    /// The GitHub identifier of the owner that invited.
    pub invited_by: u64,
    /// The GitHub identifier of the project's owner.
    pub owner: u64,
    /// The project it invites to.
    pub project: Project,
}

/// By
/// number, without counts: the board answers those.
/// A project's milestones, by number, without counts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneList {
    /// Every milestone of the project.
    pub milestones: Vec<Milestone>,
}

/// A milestone as a list of a project's open milestones names it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneTitle {
    /// See [`Milestone::number`].
    pub number: u64,
    /// See [`Milestone::title`].
    pub title: String,
}

/// Places an open milestone before or
/// after another open milestone of the project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MoveMilestone {
    /// The person who moves it.
    pub actor: Actor,
    /// Places the milestone immediately after this open milestone;
    /// mutually exclusive with `before`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    /// Places the milestone immediately before this open milestone;
    /// mutually exclusive with `after`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    /// The label of the caller's session, which `milestone_moved` carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// A pending invitation to a project, as its owner sees it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectInvitation {
    /// When it expires unless accepted, declined, or revoked first.
    pub expires_at_ms: u64,
    /// The invitee's GitHub identifier.
    pub github_id: u64,
    /// Names the invitation: `inv_` and 24 lowercase hexadecimal digits.
    pub id: String,
    /// When it was made or last renewed.
    pub invited_at_ms: u64,
    /// The GitHub identifier of the owner that invited.
    pub invited_by: u64,
}

/// Ordered by key.
/// An account's projects, ordered by key.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectList {
    /// Every project of the account.
    pub projects: Vec<ProjectSummary>,
}

/// A member of a project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectMember {
    /// When it became a member.
    pub added_at_ms: u64,
    /// The GitHub identifier of the account that added it: the owner, who
    /// invited it, or the owner itself.
    pub added_by: u64,
    /// The member's GitHub identifier.
    pub github_id: u64,
    /// What the member may do.
    pub role: MemberRole,
}

/// A project's members and pending invitations.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectMembers {
    /// The project's pending invitations, oldest first, for its owner
    /// only: empty for any other member.
    pub invitations: Vec<ProjectInvitation>,
    /// The project's members, its owner first and then by when each was
    /// added.
    pub members: Vec<ProjectMember>,
}

/// A project as the project list shows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectSummary {
    /// Its tasks by state.
    pub counts: TaskCounts,
    /// How many of its open tasks are bugs. A Sync older than the field
    /// leaves it out, which a caller reads as `None`.
    #[serde(default)]
    pub open_bugs: Option<u64>,
    /// Its open milestones, at most
    /// [`PROJECT_LIST_OPEN_MILESTONES`](ag_sync_types::limit::PROJECT_LIST_OPEN_MILESTONES),
    /// in rank order and then by number. A Sync older than the field
    /// leaves it out, which a caller reads as `None`.
    #[serde(default)]
    pub open_milestones: Option<Vec<MilestoneTitle>>,
    /// How many tasks are in its owner queue. A Sync older than the field
    /// leaves it out, which a caller reads as `None`.
    #[serde(default)]
    pub owner_queue_count: Option<u64>,
    /// The project.
    pub project: Project,
}

/// Changes what an agent decided on a task, open or closed, for the project's
/// owner or the task's creator. It answers a [`DecisionChanged`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeDecision {
    /// The person who changes it, whose words `text` is.
    pub actor: Actor,
    /// The `seq` of the decision, an agent's or an earlier change of one, that
    /// still stands.
    pub decision: u64,
    /// The new answer, Markdown of 1 to
    /// [`HUMAN_INPUT_TEXT_MAX_CHARS`](ag_sync_types::limit::HUMAN_INPUT_TEXT_MAX_CHARS)
    /// characters.
    pub text: String,
}

/// What a [`ChangeDecision`] did.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DecisionChanged {
    /// The new answer as the decision it is recorded as.
    pub answer: DecisionRecord,
    /// The task Sync filed when the changed task was done.
    #[serde(default)]
    pub follow_up: Option<FiledFollowUp>,
    /// The changed task with every event.
    pub task: TaskDetail,
}

/// The task Sync filed to make the work of a done task follow a changed
/// decision.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FiledFollowUp {
    /// The number of its milestone, the done task's.
    pub milestone: u64,
    /// Its number.
    pub number: u64,
    /// Whether filing it reopened the milestone, which was closed.
    pub reopened: bool,
}

/// Records a person's input for a task's forecast.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecordHumanInput {
    /// The person who gives the input, whom the event names.
    pub actor: Actor,
    /// The input, Markdown of 1 to
    /// [`HUMAN_INPUT_TEXT_MAX_CHARS`](ag_sync_types::limit::HUMAN_INPUT_TEXT_MAX_CHARS)
    /// characters.
    pub text: String,
}

/// Ends the holder's claim and leaves the task
/// unclaimed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReleaseClaim {
    /// The person whose session releases it.
    pub actor: Actor,
    /// See [`StartedWork::claim_id`].
    pub claim_id: String,
}

/// Records activity on the claim, changing
/// nothing else, and answers `204`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReportActivity {
    /// See [`StartedWork::claim_id`].
    pub claim_id: String,
}

/// Blocks an open task, or unblocks it,
/// .
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetTaskBlocked {
    /// The person who blocks or unblocks it.
    pub actor: Actor,
    /// A note on what cleared, at most
    /// [`NOTE_MAX_CHARS`](ag_sync_types::limit::NOTE_MAX_CHARS) characters, when it
    /// unblocks.
    #[serde(default)]
    pub note: Option<String>,
    /// What the task waits for, which blocks it; `None` unblocks it.
    #[serde(default)]
    pub reason: Option<String>,
    /// The label of the caller's session, which the change's event carries.
    #[serde(default)]
    pub session: Option<String>,
}

/// Files a task under an open
/// milestone.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetTaskMilestone {
    /// The person who files it.
    pub actor: Actor,
    /// The number of the open milestone.
    pub milestone: u64,
}

/// Names the repository a task's
/// work is done in.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetTaskRepository {
    /// The person who names it.
    pub actor: Actor,
    /// One of the project's repositories, as `owner/name`.
    pub repository: String,
    /// The label of the caller's session, which the change's event carries.
    #[serde(default)]
    pub session: Option<String>,
}

/// Starts a session's work in the project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StartWork {
    /// The person whose session starts.
    pub actor: Actor,
    /// See [`ag_sync_types::model::Task::brief`]; it becomes the brief of a
    /// task the start creates.
    #[serde(default)]
    pub brief: String,
    /// Numbers of open tasks the caller has judged to be other work, which
    /// the comparison with the title leaves out.
    #[serde(default)]
    pub not_duplicates: Vec<u64>,
    /// The repository the session works in: a host, a `/`, and a path, in
    /// the form the `WORK_REPOSITORY_*` limits describe. Sync checks its
    /// form; it does not choose the project.
    pub repository: String,
    /// See [`ag_sync_types::model::Holder::session`].
    #[serde(default)]
    pub session: Option<String>,
    /// The number of a task to claim as a takeover, whatever its title.
    #[serde(default)]
    pub takeover: Option<u64>,
    /// The number of an open task, of a kind [`ag_sync_types::start::takes`]
    /// allows, to claim explicitly, without duplicate matching or task
    /// creation. Mutually exclusive with `takeover` and `not_duplicates`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_number: Option<u64>,
    /// See [`ag_sync_types::model::Task::title`]; it is compared with the
    /// project's open tasks.
    #[serde(default)]
    pub title: String,
}

/// The answer to [`StartWork`]: `201` when it created the task, `200` when
/// the session claimed or took over an existing one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StartedWork {
    /// The new claim's proof, which the holder's routes need. It is the only
    /// answer that carries one.
    pub claim_id: String,
    /// Whether the start created the task.
    pub created: bool,
    /// The project's other held tasks with their holders, at most
    /// [`WORK_IN_PROGRESS_TASKS`](ag_sync_types::limit::WORK_IN_PROGRESS_TASKS),
    /// latest activity first.
    pub in_progress: Vec<TaskSummary>,
    /// The milestone the task is filed under.
    pub milestone: Milestone,
    /// The project the work started in.
    pub project: Project,
    /// The task the session now holds, with its holder.
    pub task: TaskSummary,
    /// Full context of the claimed task, omitted by an older Sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_context: Option<TaskContext>,
}

/// An action that needs nothing but the person who acts, such as releasing a
/// task or leaving a project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskAction {
    /// The person who acts.
    pub actor: Actor,
}

/// Bounded task details included alongside a claim in [`StartedWork`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskContext {
    /// The task's acceptance criteria, in order.
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    /// The task's brief.
    #[serde(default)]
    pub brief: String,
    /// Tasks this task depends on, ascending by number.
    #[serde(default)]
    pub depends_on: Vec<TaskContextDependency>,
    /// Recorded person's input when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_input_recorded: Option<HumanInputRecorded>,
    /// The task's links, oldest first.
    #[serde(default)]
    pub links: Vec<TaskLink>,
}

/// A task dependency named in [`TaskContext`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskContextDependency {
    /// The dependency's number.
    pub number: u64,
    /// Derived state of the dependency (`done`, `canceled`, `in_progress`,
    /// `stale`, or `unclaimed`).
    pub state: TaskState,
    /// The dependency's title.
    pub title: String,
}

/// Newest first.
/// An account's live tokens, newest first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TokenList {
    /// The account's live tokens.
    pub tokens: Vec<TokenSummary>,
}

/// What a report of a worker answers: the worker as Sync now keeps it, the
/// workers of its pool, itself included, and what it takes next.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WorkerReported {
    /// The one task the worker takes next, or why there is none.
    pub next: WorkerNext,
    /// The pool's workers by name without regard to letter case, whether or
    /// not they are online.
    pub pool: Vec<Worker>,
    /// The reporting worker.
    pub worker: Worker,
}

/// What a worker takes next: at most one task per report.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerNext {
    /// The task to claim, the first one ready that the worker takes.
    Take(WorkerTask),
    /// No slot is free, for this reason, so Sync read no project.
    NoSlots(NoSlots),
    /// A slot is free, and no project the worker serves has a ready task
    /// it takes.
    NothingReady,
    /// A slot is free, and no project the worker serves has a ready task it
    /// takes, but in these projects its claim would be refused until it
    /// settles its old claims.
    Settle(Vec<WorkerUnsettled>),
}

/// The claims a worker settles in one project before it starts more work
/// there.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerUnsettled {
    /// The key of the project.
    pub project: String,
    /// The claims.
    pub unsettled: UnsettledClaims,
}

/// The claims an account settles before it starts other work in their
/// project, as [`unsettled`](crate::domain::claim::unsettled) picks them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UnsettledClaims {
    /// The claims, the longest quiet first, at most
    /// [`UNSETTLED_CLAIMS_LISTED`](ag_sync_types::limit::UNSETTLED_CLAIMS_LISTED).
    pub claims: Vec<UnsettledClaim>,
    /// How many more there are.
    pub more: usize,
}

/// One claim to settle.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UnsettledClaim {
    /// Whether a `required` input due before start has no answer, which
    /// refuses a takeover of the claim.
    pub awaits_input: bool,
    /// The task it holds, with its holder and its latest link.
    pub task: TaskSummary,
}

/// A task a worker's report answers it to take.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerTask {
    /// The task's number in its project.
    pub number: u64,
    /// The key of its project.
    pub project: String,
    /// The repository its work is done in, as the task names it.
    pub repository: String,
    /// Its title.
    pub title: String,
}

/// The owner applies the proposal for the idea.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AcceptIdea {
    /// The owner who accepts, whom the events name.
    pub actor: Actor,
    /// The proposal to apply instead of the stored one, which the owner
    /// edited; the stored one when left out. Either is checked as a
    /// planner's proposal is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
}

/// The answer to [`AcceptIdea`]: the idea, now `accepted`
/// with the proposal that was applied, the milestone the tasks were filed
/// under, the tasks it created, in order, and the open tasks each may
/// conflict with.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdeaAccepted {
    /// The accepted idea.
    pub idea: Idea,
    /// The number of the milestone, new or existing, the tasks were filed
    /// under.
    pub milestone: u64,
    /// For each task it created, in the order of `tasks`, the open tasks
    /// that may conflict with it; empty in the answer of an earlier Sync.
    #[serde(default)]
    pub related: Vec<PossiblyRelated>,
    /// The numbers of the tasks it created, in the proposal's order.
    pub tasks: Vec<u64>,
}

/// The open tasks that no task dependency orders with a created task and
/// whose idea may conflict with its, by the rule of
/// [`possibly_related`](crate::domain::related::possibly_related).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PossiblyRelated {
    /// The tasks listed, the strongest match first, at most
    /// [`LIMIT`](crate::domain::related::LIMIT).
    pub related: Vec<RelatedTask>,
    /// The number of the created task.
    pub task: u64,
    /// How many open tasks that can run beside it were compared with it by
    /// title alone, because the meaning of one of the two could not be
    /// compared.
    pub unchecked: usize,
}

/// An open task listed as possibly conflicting with a created one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RelatedTask {
    /// The task's number.
    pub number: u64,
    /// Why it is listed.
    pub reason: RelatedReason,
    /// The task's title.
    pub title: String,
}

/// Why an open task is listed as possibly conflicting with a created one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelatedReason {
    /// Its meaning is close to the created task's.
    CloseInMeaning,
    /// Its title shares these uncommon words of the created task's title.
    SharesWords(Vec<String>),
}

/// The answer to [`SubmitIdea`]: the identifier of the idea Sync took, which
/// is in its `submitted` state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdeaTaken {
    /// The idea's identifier.
    pub id: String,
}

/// A project's ideas, the latest submitted first and then
/// by identifier descending, at most
/// [`IDEAS_LISTED_MAX`](ag_sync_types::limit::IDEAS_LISTED_MAX).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Ideas {
    /// The ideas, each whole.
    pub ideas: Vec<Idea>,
}

/// The owner turns the proposal for the idea down. It answers the [`Idea`],
/// now `rejected`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RejectIdea {
    /// The owner who rejects, whom the event names.
    pub actor: Actor,
    /// Why, one line of at most
    /// [`IDEA_REJECTION_MAX_CHARS`](ag_sync_types::limit::IDEA_REJECTION_MAX_CHARS)
    /// characters; none when the owner gave none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// Sets the standing decision of a topic, for the project's owner.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetStandingDecision {
    /// The person who sets it, whom the event and `set_by` name.
    pub actor: Actor,
    /// The answer, Markdown of 1 to
    /// [`STANDING_DECISION_TEXT_MAX_CHARS`](ag_sync_types::limit::STANDING_DECISION_TEXT_MAX_CHARS)
    /// characters.
    pub text: String,
}

/// Sets whether agents decide in a project, for its owner.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetAgentsDecide {
    /// The person who sets it, whom the event names.
    pub actor: Actor,
    /// Whether an agent may settle a question of its task that does not need
    /// a person.
    pub agents_decide: bool,
}

/// The latest decisions of people and agents that still stand in a project, the
/// latest first, at most
/// [`RECORDED_DECISIONS`](crate::service::RECORDED_DECISIONS).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecordedDecisions {
    /// The decisions, none of them a rule.
    pub decisions: Vec<DecisionRecord>,
}

/// Approves a rule, or replaces one, for the project's owner. It answers a
/// [`RuleApproved`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetRule {
    /// The person who approves it, whom the event and `by_login` name.
    pub actor: Actor,
    /// The question it guides, one line of 1 to
    /// [`DECISION_QUESTION_MAX_CHARS`](ag_sync_types::limit::DECISION_QUESTION_MAX_CHARS)
    /// characters.
    pub question: String,
    /// The `seq` of the live rule it replaces, which ends; none for a new one.
    #[serde(default)]
    pub replaces: Option<u64>,
    /// The `seq` of the decision it is made from, if any.
    #[serde(default)]
    pub source: Option<u64>,
    /// The guidance as the owner approves it, Markdown of 1 to
    /// [`RULE_TEXT_MAX_CHARS`](ag_sync_types::limit::RULE_TEXT_MAX_CHARS)
    /// characters.
    pub text: String,
}

/// The rule a [`SetRule`] approved.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuleApproved {
    /// The rule as the project keeps it, named by its `seq`.
    pub rule: DecisionRecord,
    /// The topic of its source when a standing decision can answer that topic,
    /// which may be what the owner wants instead.
    #[serde(default)]
    pub standing_topic: Option<Topic>,
}

/// The live rules of a project, the latest approved first, at most
/// [`RULES_MAX`](ag_sync_types::limit::RULES_MAX).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Rules {
    /// The rules.
    pub rules: Vec<DecisionRecord>,
}

/// The standing decisions a project keeps, ordered by
/// topic as [`ag_sync_types::human_input::Topic::ALL`] lists them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct StandingDecisions {
    /// The decisions, at most one per topic.
    pub decisions: Vec<StandingDecision>,
}

/// Sets or edits the review schedule of a lens, for the project's owner.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetReviewSchedule {
    /// The person who sets it, whom the event and `updated_by` name.
    pub actor: Actor,
    /// What to change; a field left out keeps the schedule's value, or the
    /// lens's preset for a lens with no schedule yet.
    #[serde(default)]
    pub edit: ScheduleEdit,
}

/// Applies the preset of review schedules, for the project's owner.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ApplyReviewPreset {
    /// The person who applies it, whom the events and `updated_by` name.
    pub actor: Actor,
    /// The number of the open milestone that holds the review tasks of every
    /// lens the preset adds.
    pub milestone: u64,
}

/// The review schedules a project keeps, ordered by lens as
/// [`ag_sync_types::review::Lens::ALL`] lists them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReviewSchedules {
    /// The schedules, at most one per lens.
    pub schedules: Vec<ReviewSchedule>,
}

/// Takes an idea for the project. It answers [`IdeaTaken`] at once and calls
/// no model.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SubmitIdea {
    /// The person who submits it, whom the idea's `submitter` and its event
    /// name.
    pub actor: Actor,
    /// The idea, free-form text of 1 to
    /// [`IDEA_TEXT_MAX_CHARS`](ag_sync_types::limit::IDEA_TEXT_MAX_CHARS)
    /// characters once cleaned.
    pub text: String,
}
