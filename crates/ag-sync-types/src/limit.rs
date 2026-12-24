//! Limits every Sync value keeps, counted in Unicode characters after Sync
//! strips control characters, and the sizes of the lists a read answers. Sync
//! refuses a value outside its limit with `422
//! invalid_request`.

/// Most characters of a project's `key`.
pub const PROJECT_KEY_MAX_CHARS: usize = 63;

/// Most characters of a project's `name`.
pub const PROJECT_NAME_MAX_CHARS: usize = 100;

/// Most characters of the `repository` a start of work names.
pub const REPOSITORY_MAX_CHARS: usize = 200;

/// Most repositories a project lists.
pub const PROJECT_REPOSITORIES_MAX: usize = 20;

/// Most characters of the owner of a repository a project lists, as GitHub
/// limits an account's login.
pub const REPOSITORY_OWNER_MAX_CHARS: usize = 39;

/// Most characters of the name of a repository a project lists, as GitHub
/// limits it.
pub const REPOSITORY_NAME_MAX_CHARS: usize = 100;

/// Most open tasks that name a repository the refusal to remove it names.
pub const REPOSITORY_IN_USE_NAMED: usize = 5;

/// Fewest characters of the `repository` a start of work names: a host, a
/// `/`, and a path, with no empty segment.
pub const WORK_REPOSITORY_MIN_CHARS: usize = 3;

/// The characters other than ASCII letters and digits that the `repository`
/// a start of work names may hold. `@` is not among them and a scheme's `//`
/// is an empty segment, so the form carries no credential and no scheme.
pub const WORK_REPOSITORY_PUNCTUATION: &str = "._-~:/";

/// Most projects an account may own for an agent to create another for it.
/// Projects cannot be deleted, so an agent never fills an account with them.
pub const AGENT_PROJECTS_OWNED_MAX: usize = 10;

/// Most projects an account may have created in a UTC day, by an agent or
/// in any other way, for an agent to create another for it that day.
pub const AGENT_PROJECTS_PER_DAY: usize = 3;

/// Most open milestones the project list answers of each project.
pub const PROJECT_LIST_OPEN_MILESTONES: usize = 10;

/// Most characters of a task's `title`.
pub const TITLE_MAX_CHARS: usize = 200;

/// Most characters of a task's `brief`.
pub const BRIEF_MAX_CHARS: usize = 4_000;

/// Most acceptance criteria a task or a milestone lists.
pub const ACCEPTANCE_CRITERIA_MAX: usize = 10;

/// Most characters of one acceptance criterion, on one line.
pub const ACCEPTANCE_CRITERION_MAX_CHARS: usize = 200;

/// Most characters of a spike's `hypothesis`, on one line.
pub const SPIKE_HYPOTHESIS_MAX_CHARS: usize = 200;

/// Most characters of a spike's `signal`, on one line.
pub const SPIKE_SIGNAL_MAX_CHARS: usize = 200;

/// Fewest whole hours of a time box.
pub const TIME_BOX_MIN_HOURS: u64 = 1;

/// Most whole hours of a time box.
pub const TIME_BOX_MAX_HOURS: u64 = 40;

/// Most lines a spike's `out_of_scope` lists.
pub const SPIKE_OUT_OF_SCOPE_MAX: usize = 5;

/// Most characters of one line of a spike's `out_of_scope`.
pub const SPIKE_OUT_OF_SCOPE_LINE_MAX_CHARS: usize = 200;

/// Fewest days between the reviews of a lens.
pub const REVIEW_EVERY_DAYS_MIN: u64 = 1;

/// Most days between the reviews of a lens.
pub const REVIEW_EVERY_DAYS_MAX: u64 = 180;

/// Most characters of a review schedule's `scope` template.
pub const REVIEW_SCOPE_MAX_CHARS: usize = 1_000;

/// Most characters of the reason a member gives for asking for a review
/// before it is due.
pub const REVIEW_REASON_MAX_CHARS: usize = 300;

/// The packages a change adds to a lockfile past which Sync's texts tell an
/// agent to ask for the review of the security lens.
pub const SECURITY_REVIEW_LOCKFILE_PACKAGES: u64 = 20;

/// Most findings a review's record lists.
pub const REVIEW_FINDINGS_MAX: usize = 50;

/// Most earlier findings a review's record lists as still open.
pub const REVIEW_STILL_OPEN_MAX: usize = 100;

/// Most roadmap changes one review proposes.
pub const REVIEW_PROPOSALS_MAX: usize = 5;

/// Most characters of the text of a review's proposal.
pub const REVIEW_PROPOSAL_TEXT_MAX_CHARS: usize = 1_000;

/// Most commits a review's record names, one for each repository it read.
pub const REVIEW_COMMITS_MAX: usize = 20;

/// Most characters of the commit a review's record names.
pub const REVIEW_COMMIT_MAX_CHARS: usize = 64;

/// Most tasks a task depends on, and most numbers each of a dependency
/// change's `add` and `remove` names.
pub const DEPENDENCIES_MAX: usize = 20;

/// Most links a task keeps, and most a change of them adds or removes.
pub const LINKS_MAX: usize = 5;

/// Most characters of a link's `target`: an address, a branch, or a plan
/// entry, on one line.
pub const LINK_TARGET_MAX_CHARS: usize = 500;

/// Most characters of a link's optional `label`, on one line.
pub const LINK_LABEL_MAX_CHARS: usize = 40;

/// Most characters of the reason a task is blocked, on one line.
pub const BLOCKED_REASON_MAX_CHARS: usize = 300;

/// Most characters of a milestone's `title`.
pub const MILESTONE_TITLE_MAX_CHARS: usize = 200;

/// Most characters of a milestone's `goal`.
pub const MILESTONE_GOAL_MAX_CHARS: usize = 4_000;

/// Most characters of a finished task's `summary` and of a canceled task's
/// reason.
pub const SUMMARY_MAX_CHARS: usize = 2_000;

/// Most characters of a finished task's `result_url`.
pub const RESULT_URL_MAX_CHARS: usize = 2_048;

/// Most characters of a note, and of every event's `body`.
pub const NOTE_MAX_CHARS: usize = 2_000;

/// Most characters of a claim's optional `session` label.
pub const SESSION_MAX_CHARS: usize = 100;

/// Most characters of an access token's `name`.
pub const TOKEN_NAME_MAX_CHARS: usize = 100;

/// Most members a project has, its owner included.
pub const PROJECT_MEMBERS_MAX: usize = 20;

/// Most pending invitations a project has.
pub const PROJECT_INVITATIONS_MAX: usize = 20;

/// Most pending invitations an account holds, from every project together.
pub const ACCOUNT_INVITATIONS_MAX: usize = 20;

/// How long an invitation stays pending before it expires: 14 days, in
/// milliseconds.
pub const INVITATION_TTL_MS: u64 = 14 * 24 * 60 * 60 * 1_000;

/// Most characters of an actor's or token owner's `github_login`.
pub const LOGIN_MAX_CHARS: usize = 100;

/// Most follow-ups a task's read answers, the open ones first.
pub const TASK_FOLLOW_UPS: usize = 20;

/// Most tasks that depend on a task a task's read answers, by number.
pub const TASK_DEPENDENTS: usize = 20;

/// Most started milestones that the answer which starts one more names.
pub const STARTED_MILESTONES_SHOWN: usize = 3;

/// Most tasks a finish names as ready to take now; the rest are counted.
pub const READY_NOW_TASKS: usize = 10;

/// Most repairs, open bugs that follow up work that landed, that come before
/// all other ready work at once, those a session works on counted.
pub const REPAIRS_FIRST_MAX: usize = 3;

/// Most task numbers a creation's `not_duplicates` names.
pub const NOT_DUPLICATES_MAX: usize = 50;

/// The planning horizon: the deepest a task that is no checkpoint may be,
/// counted as the longest chain of open tasks it waits on.
pub const PLANNING_HORIZON: u64 = 10;

/// Most tasks one `create_tasks` call files.
pub const CREATE_TASKS_MAX: usize = 25;

/// Most bytes of a request body, on every route.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// Closed tasks a project's board holds, most recently closed first.
pub const BOARD_CLOSED_TASKS: usize = 50;

/// Events a project's board holds: the latest ones, oldest first.
pub const BOARD_EVENTS: usize = 50;

/// Tasks of the owner queue a project's board holds, and a project's
/// context lists.
pub const OWNER_QUEUE_TASKS: usize = 50;

/// Tasks a milestone's detail answers: its open ones first, then its most
/// recently closed ones.
pub const MILESTONE_TASKS: usize = 200;

/// Events a milestone's detail answers: the latest ones, oldest first.
pub const MILESTONE_EVENTS: usize = 200;

/// Blocked tasks a project's status answers, the longest blocked first.
pub const STATUS_BLOCKED_TASKS: usize = 25;

/// Stale tasks a project's status answers, the longest quiet first.
pub const STATUS_STALE_TASKS: usize = 25;

/// Tasks in progress a project's status answers, latest activity first. Its
/// own limit, apart from the stale tasks', because a stale claim stays for
/// days, or until someone ends it: a project's stale tasks cannot crowd out
/// the work that moves.
pub const STATUS_ACTIVE_TASKS: usize = 25;

/// Done tasks a project's status answers, most recently closed first.
pub const STATUS_FINISHED_TASKS: usize = 10;

/// UTC days a project's status answers the history of, ending with the day
/// it was read.
pub const STATUS_ACTIVITY_DAYS: u64 = 84;

/// Surprises a project's status answers: the latest closed tasks that were
/// blocked though no human input was forecast for them.
pub const STATUS_SURPRISES: usize = 10;

/// Milestones a project's status answers: the open ones first.
pub const STATUS_MILESTONES: usize = 100;

/// Most characters of the first line of a milestone's goal that a project's
/// status answers.
pub const STATUS_GOAL_LINE_MAX_CHARS: usize = 200;

/// Other tasks in progress a start of work answers, latest activity first.
pub const WORK_IN_PROGRESS_TASKS: usize = 20;

/// Tasks a roadmap answers, the outside tasks its scope's tasks bring
/// counted.
pub const ROADMAP_TASKS: usize = 300;

/// Most open tasks a project may have for a roadmap to read its
/// dependencies; above it, a roadmap counts tasks by state only.
pub const ROADMAP_OPEN_TASKS: usize = 2_000;

/// Steps of the longest chain a roadmap answers: the first ones and the
/// last.
pub const ROADMAP_CHAIN: usize = 50;

/// Dependencies of the longest chain, from its first step, that a roadmap
/// tries removing to find those that set the chain's length; each try
/// derives the waves again.
pub const ROADMAP_CHAIN_TRIES: usize = 49;

/// Open tasks a roadmap names as the ones the most open work waits on.
pub const ROADMAP_MOST_WAITED_ON: usize = 3;

/// Milestone lanes a roadmap answers, the open milestones first.
pub const ROADMAP_LANES: usize = 100;

/// Most tasks a roadmap's scope may hold, canceled ones not counted, for it
/// to answer the scope's done tasks without being asked.
pub const ROADMAP_UNFOLDED_TASKS: usize = 24;

/// Most characters of the `what` of a task's human-input forecast, on one
/// line.
pub const HUMAN_INPUT_WHAT_MAX_CHARS: usize = 200;

/// Most characters of the text of a person's recorded input.
pub const HUMAN_INPUT_TEXT_MAX_CHARS: usize = 2_000;

/// Most characters of a standing decision's `text`.
pub const STANDING_DECISION_TEXT_MAX_CHARS: usize = 2_000;

/// Most characters of the question a recorded decision answers, on one line.
pub const DECISION_QUESTION_MAX_CHARS: usize = 200;

/// Fewest options an agent's decision chooses from, its choice included.
pub const DECISION_OPTIONS_MIN: usize = 2;

/// Most options an agent's decision chooses from, its choice included.
pub const DECISION_OPTIONS_MAX: usize = 5;

/// Most characters of an agent's choice, and of each option it had.
pub const AGENT_CHOICE_MAX_CHARS: usize = 500;

/// Most characters of a rule's text.
pub const RULE_TEXT_MAX_CHARS: usize = 300;

/// Most live rules of one project.
pub const RULES_MAX: usize = 20;

/// Most characters of the reason of a decision.
pub const DECISION_REASON_MAX_CHARS: usize = 1_000;

/// Most characters of what undoes a decision.
pub const DECISION_UNDO_MAX_CHARS: usize = 1_000;

/// Most ideas a project takes per UTC day, counted at submission: the
/// 21st is refused until the next day.
pub const IDEAS_PER_DAY: usize = 20;

/// Most ideas a list of a project's ideas holds, the latest submitted
/// first.
pub const IDEAS_LISTED_MAX: usize = 50;

/// Most characters of an idea's `text`.
pub const IDEA_TEXT_MAX_CHARS: usize = 4_000;

/// Most characters of the reason an idea failed, on one line.
pub const IDEA_FAILURE_MAX_CHARS: usize = 300;

/// Most characters of the reason an owner gives for rejecting a proposal,
/// on one line.
pub const IDEA_REJECTION_MAX_CHARS: usize = 300;

/// Most tokens, input and output together, that one planning run spends
/// before it ends as a failed idea: the per-run spend cap.
pub const PLANNER_RUN_MAX_TOKENS: u64 = 200_000;

/// Most questions for the owner a proposal holds.
pub const PROPOSAL_QUESTIONS_MAX: usize = 10;

/// Most characters of one question for the owner, on one line.
pub const PROPOSAL_QUESTION_MAX_CHARS: usize = 500;

/// Most tokens one figure of a usage report states: a trillion.
pub const USAGE_TOKENS_MAX: u64 = 1_000_000_000_000;

/// Most seconds, or gigabyte-seconds, one figure of a usage report states: a
/// billion.
pub const USAGE_AMOUNT_MAX: u64 = 1_000_000_000;

/// Most characters of a usage report's `source`, `label`, and `measured_by`.
pub const USAGE_NAME_MAX_CHARS: usize = 64;

/// Most characters of a usage report's `model`.
pub const USAGE_MODEL_MAX_CHARS: usize = 100;

/// The characters other than ASCII letters and digits that a usage report's
/// `source`, `label`, and `measured_by` may hold after the first one.
pub const USAGE_NAME_PUNCTUATION: &str = "._-";

/// The characters other than ASCII letters and digits that a usage report's
/// `model` may hold after the first one, which the names of models use.
pub const USAGE_MODEL_PUNCTUATION: &str = "._-/:@[]";

/// Most sources of usage an account keeps on one task.
pub const USAGE_SOURCES_MAX: usize = 50;

/// Most minutes a usage report's `as_of_ms` may be ahead of the server's
/// clock: past it, a wrong clock would refuse every later report of the
/// source.
pub const USAGE_CLOCK_SKEW_MINUTES: u64 = 5;

/// [`USAGE_CLOCK_SKEW_MINUTES`], in milliseconds.
pub const USAGE_CLOCK_SKEW_MS: u64 = USAGE_CLOCK_SKEW_MINUTES * 60 * 1_000;

/// Most characters of a worker's `name`, and of the `pool` it reports to:
/// ASCII letters, digits, `.`, `_`, and `-`, as
/// [`is_name`](crate::worker::is_name) allows.
pub const WORKER_NAME_MAX_CHARS: usize = 64;

/// Most workers an account keeps, whatever their pools.
pub const WORKERS_MAX: usize = 50;

/// Most tasks a worker takes at once: its `max_slots` is 1 to this.
pub const WORKER_SLOTS_MAX: u32 = 32;

/// Most logical CPU cores a worker reports.
pub const WORKER_CORES_MAX: u32 = 4_096;

/// Highest load average a worker reports.
pub const WORKER_LOAD_MAX: u32 = 100_000;

/// Most gigabytes of disk a worker reports, free or in all: a petabyte.
pub const WORKER_DISK_GB_MAX: u64 = 1_000_000;

/// Fewest gigabytes of free disk a worker needs to take another task, unless
/// its report sets its own floor: below it, a worker has no free slot. One
/// task's build output alone can take 10 to 20.
pub const DISK_FLOOR_GB: u64 = 50;

/// Longest a worker waits between two reports while its work does not
/// change, in milliseconds: an hour. It reports sooner when a task starts or
/// ends.
pub const WORKER_REPORT_INTERVAL_MS: u64 = 60 * 60 * 1_000;

/// How long a worker may stay silent before it reads offline, in
/// milliseconds: 90 minutes, an idle report's hour plus room for a slow wake
/// and a retry.
pub const WORKER_OFFLINE_AFTER_MS: u64 = 90 * 60 * 1_000;

/// Most projects one worker's report reads for a task it can take: the
/// account's first projects by key that list a repository the worker has.
pub const WORKER_PROJECTS_READ_MAX: usize = 10;

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Stale claims at which a project's board health reads `watch`.
pub const HEALTH_STALE_CLAIMS_WATCH: u64 = 1;

/// Stale claims at which a project's board health reads `act`.
pub const HEALTH_STALE_CLAIMS_ACT: u64 = 3;

/// Started tasks that nobody holds and that could start now at which a
/// project's board health reads `watch`.
pub const HEALTH_UNHELD_TASKS_WATCH: u64 = 1;

/// Started tasks that nobody holds and that could start now at which a
/// project's board health reads `act`.
pub const HEALTH_UNHELD_TASKS_ACT: u64 = 3;

/// Undelivered notices at which a project's board health reads `act`: one,
/// since a person was not told of something. The signal never reads `watch`.
pub const HEALTH_UNDELIVERED_NOTICES_ACT: u64 = 1;

/// Days a task may stay blocked before a project's board health reads
/// `watch`.
pub const HEALTH_BLOCK_WATCH_DAYS: u64 = 2;

/// Days a task may stay blocked before a project's board health reads
/// `act`.
pub const HEALTH_BLOCK_ACT_DAYS: u64 = 7;

/// [`HEALTH_BLOCK_WATCH_DAYS`], in milliseconds.
pub const HEALTH_BLOCK_WATCH_MS: u64 = HEALTH_BLOCK_WATCH_DAYS * DAY_MS;

/// [`HEALTH_BLOCK_ACT_DAYS`], in milliseconds.
pub const HEALTH_BLOCK_ACT_MS: u64 = HEALTH_BLOCK_ACT_DAYS * DAY_MS;

/// Days a person's question may stay unanswered before a project's board
/// health reads `watch`.
pub const HEALTH_QUESTION_WATCH_DAYS: u64 = 3;

/// Days a person's question may stay unanswered before a project's board
/// health reads `act`.
pub const HEALTH_QUESTION_ACT_DAYS: u64 = 7;

/// [`HEALTH_QUESTION_WATCH_DAYS`], in milliseconds.
pub const HEALTH_QUESTION_WATCH_MS: u64 = HEALTH_QUESTION_WATCH_DAYS * DAY_MS;

/// [`HEALTH_QUESTION_ACT_DAYS`], in milliseconds.
pub const HEALTH_QUESTION_ACT_MS: u64 = HEALTH_QUESTION_ACT_DAYS * DAY_MS;

/// Days an open milestone may go without an event that names it before it
/// counts as drifting.
pub const HEALTH_MILESTONE_QUIET_DAYS: u64 = 14;

/// [`HEALTH_MILESTONE_QUIET_DAYS`], in milliseconds.
pub const HEALTH_MILESTONE_QUIET_MS: u64 = HEALTH_MILESTONE_QUIET_DAYS * DAY_MS;

/// Drifting milestones at which a project's board health reads `watch`.
pub const HEALTH_DRIFT_WATCH: u64 = 1;

/// Drifting milestones at which a project's board health reads `act`.
pub const HEALTH_DRIFT_ACT: u64 = 3;

/// The longest chain of open tasks at which a project's board health reads
/// `watch`: one past the planning horizon.
pub const HEALTH_CHAIN_WATCH: u64 = PLANNING_HORIZON + 1;

/// The longest chain of open tasks at which a project's board health reads
/// `act`: twice the planning horizon.
pub const HEALTH_CHAIN_ACT: u64 = 2 * PLANNING_HORIZON;

/// Most days ahead a block's `check_at` may be: past it, a block would hide
/// a decision for a season.
pub const BLOCK_CHECK_AT_MAX_DAYS: u64 = 90;

/// [`BLOCK_CHECK_AT_MAX_DAYS`], in milliseconds.
pub const BLOCK_CHECK_AT_MAX_MS: u64 = BLOCK_CHECK_AT_MAX_DAYS * DAY_MS;

/// Most days ahead a claim may be marked held on purpose: past it, a claim
/// that is held reads as abandoned again.
pub const HELD_UNTIL_MAX_DAYS: u64 = 30;

/// [`HELD_UNTIL_MAX_DAYS`], in milliseconds.
pub const HELD_UNTIL_MAX_MS: u64 = HELD_UNTIL_MAX_DAYS * DAY_MS;

/// Fewest hours between two notices that one task's wait sends its member,
/// when `check_at` moves.
pub const WAIT_NOTICE_MIN_GAP_HOURS: u64 = 24;

/// [`WAIT_NOTICE_MIN_GAP_HOURS`], in milliseconds.
pub const WAIT_NOTICE_MIN_GAP_MS: u64 = WAIT_NOTICE_MIN_GAP_HOURS * 60 * 60 * 1_000;

/// Hours after Sync finds a claim stale that its holder gets one
/// reminder, when the claim is still held and still stale.
pub const STALE_CLAIM_REMINDER_HOURS: u64 = 24;

/// [`STALE_CLAIM_REMINDER_HOURS`], in milliseconds.
pub const STALE_CLAIM_REMINDER_MS: u64 = STALE_CLAIM_REMINDER_HOURS * 60 * 60 * 1_000;

/// Hours an open milestone with criteria and no open task stays quiet before
/// Sync files the closing check it misses.
pub const CLOSING_CHECK_QUIET_HOURS: u64 = 24;

/// [`CLOSING_CHECK_QUIET_HOURS`], in milliseconds.
pub const CLOSING_CHECK_QUIET_MS: u64 = CLOSING_CHECK_QUIET_HOURS * 60 * 60 * 1_000;

/// Hours a claim stays stale before Sync warns, with a note on its task, that
/// it will release the claim.
pub const CLAIM_WARNING_HOURS: u64 = 24;

/// [`CLAIM_WARNING_HOURS`], in milliseconds.
pub const CLAIM_WARNING_MS: u64 = CLAIM_WARNING_HOURS * 60 * 60 * 1_000;

/// Hours a claim stays stale before Sync releases it.
pub const CLAIM_RELEASE_HOURS: u64 = 72;

/// [`CLAIM_RELEASE_HOURS`], in milliseconds.
pub const CLAIM_RELEASE_MS: u64 = CLAIM_RELEASE_HOURS * 60 * 60 * 1_000;

/// Fewest hours between the warning and the release, for a warning that came
/// late.
pub const CLAIM_WARNING_NOTICE_HOURS: u64 = 48;

/// [`CLAIM_WARNING_NOTICE_HOURS`], in milliseconds.
pub const CLAIM_WARNING_NOTICE_MS: u64 = CLAIM_WARNING_NOTICE_HOURS * 60 * 60 * 1_000;

/// Days after its start for which a block without a `check_at` puts off the
/// release of its task's claim.
pub const CLAIM_RELEASE_BLOCK_DAYS: u64 = 7;

/// [`CLAIM_RELEASE_BLOCK_DAYS`], in milliseconds.
pub const CLAIM_RELEASE_BLOCK_MS: u64 = CLAIM_RELEASE_BLOCK_DAYS * DAY_MS;

/// Hours a claim may stay stale before its account settles it: past them, the
/// account starts no other work in the project for the same worker.
pub const UNSETTLED_CLAIM_HOURS: u64 = 24;

/// [`UNSETTLED_CLAIM_HOURS`], in milliseconds.
pub const UNSETTLED_CLAIM_MS: u64 = UNSETTLED_CLAIM_HOURS * 60 * 60 * 1_000;

/// Most claims to settle a refused claim names; the rest are counted.
pub const UNSETTLED_CLAIMS_LISTED: usize = 5;

/// Most other claims of the account that the answer of a claim, a finish, or
/// a release names; the rest are counted.
pub const OTHER_CLAIMS_LISTED: usize = 5;

/// Most of agents' decisions that one digest to a project's owner lists, the
/// oldest first; the rest are counted.
pub const DECISION_DIGEST_LISTED: usize = 20;

/// Hours from the first of agents' decisions that no digest covers to the
/// digest of it, and at least from one digest that was sent to the next.
pub const DECISION_DIGEST_INTERVAL_HOURS: u64 = 24;

/// [`DECISION_DIGEST_INTERVAL_HOURS`], in milliseconds.
pub const DECISION_DIGEST_INTERVAL_MS: u64 = DECISION_DIGEST_INTERVAL_HOURS * 60 * 60 * 1_000;

/// Most wait notices one member receives in a day, from every project.
pub const WAIT_NOTICES_PER_RECIPIENT_DAY: u64 = 10;

/// Most open tasks one member may block on the same other member at once, so
/// that no member is made the subject of a pile of waits.
pub const PERSON_WAITS_PER_BLOCKER_RECIPIENT: u64 = 5;
