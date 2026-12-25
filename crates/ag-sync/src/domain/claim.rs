//! Claims: who may take a task, take one over, and act on it with a
//! `claim_id`, and when Sync releases a claim whose work was abandoned.

use ag_sync_types::calendar;
use ag_sync_types::human_input::{self, When};
use ag_sync_types::limit::{
    CLAIM_RELEASE_BLOCK_MS, CLAIM_RELEASE_MS, CLAIM_WARNING_MS, CLAIM_WARNING_NOTICE_MS,
    HELD_UNTIL_MAX_DAYS, HELD_UNTIL_MAX_MS, NOTE_MAX_CHARS, SESSION_MAX_CHARS, UNSETTLED_CLAIM_MS,
    UNSETTLED_CLAIMS_LISTED,
};
use ag_sync_types::model::{Blocked, EventKind, TaskState, TaskSummary};

use crate::body::{UnsettledClaim, UnsettledClaims};
use crate::clock::rfc3339;
use crate::domain::account::Account;
use crate::domain::automatic_release::{self, AutomaticRelease, LostClaim};
use crate::domain::event::Event;
use crate::domain::notice::{Notice, NoticeStatus, StaleKey};
use crate::domain::project::{ProjectId, ProjectKey};
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::{self, Hold, Staleness, Task, TaskEntry};
use crate::domain::{closing_check, decision_change, quiet_notice, text};

/// A note a claim's holder adds to its task, and what it does to the time the
/// claim is marked held until.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Note {
    /// What the note does to the mark.
    pub held: HeldChange,
    /// The note's text, cleaned and in its limits, which says what the note
    /// does to the mark when it changes it.
    pub text: String,
}

impl Note {
    /// Returns a note of `text` that keeps the claim's mark as it is.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            held: HeldChange::Keep,
            text: text.into(),
        }
    }

    /// Returns the note a holder adds at `now_ms`: `note`, its text, and what
    /// `held_until` does to the claim's mark. Left out, it keeps the mark;
    /// empty, it clears it; and a date or an RFC 3339 time, as
    /// [`calendar::instant`] reads it, marks the claim held until then. A
    /// change of the mark is written after the text, so the note's event
    /// records it.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `note` for a text outside its
    /// limits, the line that records the mark included, and naming
    /// `held_until` for a time that is none, has passed, or lies more than
    /// [`HELD_UNTIL_MAX_DAYS`] days ahead.
    pub fn with_held_until(
        note: &str,
        held_until: Option<&str>,
        now_ms: u64,
    ) -> Result<Self, Refusal> {
        let text = text::text("note", note, 1, NOTE_MAX_CHARS)?;
        let (held, line) = match held_until.map(str::trim) {
            None => return Ok(Self::new(text)),
            Some("") => (HeldChange::Clear, "No longer held on purpose".to_owned()),
            Some(until) => {
                let until_ms = held_until_ms(until, now_ms)?;

                (
                    HeldChange::Until(until_ms),
                    format!("Held until {}", rfc3339(until_ms)),
                )
            }
        };
        let recorded = format!("{text}\n\n{line}");
        let over = recorded.chars().count().saturating_sub(NOTE_MAX_CHARS);
        if over > 0 {
            return Err(Refusal::invalid(format!(
                "note must be {over} characters shorter: with held_until, Sync records the \
                 claim's mark after it, within the same {NOTE_MAX_CHARS} characters"
            )));
        }

        Ok(Self {
            held,
            text: recorded,
        })
    }
}

/// Returns the time `held_until` names, in Unix epoch milliseconds, when a
/// claim may be marked held until it at `now_ms`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `held_until` otherwise.
fn held_until_ms(held_until: &str, now_ms: u64) -> Result<u64, Refusal> {
    let until_ms = calendar::instant(held_until).ok_or_else(|| {
        Refusal::invalid(
            "held_until must be a date, as YYYY-MM-DD, or an RFC 3339 time, such as \
             2026-12-24T09:00:00Z, or empty to clear the mark",
        )
    })?;
    if until_ms <= now_ms {
        return Err(Refusal::invalid(
            "held_until must be in the future: a date is the start of that day in UTC, so name a \
             later one, or an RFC 3339 time",
        ));
    }
    if until_ms - now_ms > HELD_UNTIL_MAX_MS {
        return Err(Refusal::invalid(format!(
            "held_until must be at most {HELD_UNTIL_MAX_DAYS} days ahead"
        )));
    }

    Ok(until_ms)
}

/// What a write does to the time a live claim is marked held on purpose
/// until, its [`Hold::held_until_ms`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeldChange {
    /// Leaves the mark as it is, set or not.
    Keep,
    /// Takes the mark away.
    Clear,
    /// Marks the claim held until this time, in Unix epoch milliseconds.
    Until(u64),
}

/// A session's request to hold a task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimRequest {
    /// The account that asks for the claim.
    pub account: Account,
    /// The hash of the new claim's `claim_id`.
    pub id_hash: SecretHash,
    /// The label of the asking session.
    pub session: Option<String>,
    /// The time of the request and the stale threshold.
    pub staleness: Staleness,
    /// Whether the caller asks to end another live claim.
    pub takeover: bool,
    /// Whether the project keeps a `takeover` standing decision, which
    /// allows taking over another account's stale claim. A store reads it in
    /// the same step that grants the claim.
    pub takeover_decision: bool,
    /// The name of the account's worker the claim is for, if any, which
    /// [`check_worker`] must accept before the claim is granted.
    pub worker: Option<String>,
}

impl ClaimRequest {
    /// Returns the request of `account`'s session labeled `session` for a
    /// claim whose `claim_id` hashes to `id_hash`, for no worker.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `session` when the label is too
    /// long.
    pub fn new(
        account: Account,
        id_hash: SecretHash,
        session: Option<&str>,
        staleness: Staleness,
        takeover: bool,
    ) -> Result<Self, Refusal> {
        Ok(Self {
            account,
            id_hash,
            session: session_label(session)?,
            staleness,
            takeover,
            takeover_decision: false,
            worker: None,
        })
    }

    /// Returns the request for the account's worker `worker`, or for none
    /// when it is left out or blank.
    #[must_use]
    pub fn for_worker(self, worker: Option<&str>) -> Self {
        Self {
            worker: worker
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            ..self
        }
    }

    /// Returns the hold the claim records, taken now.
    pub fn hold(&self) -> Hold {
        Hold {
            account: self.account.clone(),
            claimed_at_ms: self.staleness.now_ms,
            last_activity_at_ms: self.staleness.now_ms,
            session: self.session.clone(),
            worker: self.worker.clone(),
            held_until_ms: None,
        }
    }
}

/// Returns `request` with the worker it names spelled as `workers`, the
/// names of the account's workers, spell it, or unchanged when it names
/// none. A store loads the names in the same step that grants the claim.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `worker` when no worker of the
/// account bears that name in any letter case.
pub fn check_worker(request: ClaimRequest, workers: &[String]) -> Result<ClaimRequest, Refusal> {
    let Some(asked) = &request.worker else {
        return Ok(request);
    };
    let Some(name) = workers.iter().find(|name| name.eq_ignore_ascii_case(asked)) else {
        return Err(Refusal::invalid(
            "worker must be the name of one of your account's workers, as report_worker reported \
             it; report the machine first, or leave worker out",
        ));
    };

    Ok(ClaimRequest {
        worker: Some(name.clone()),
        ..request
    })
}

/// Checks that a creation names a worker, `worker`, only when it `claims`
/// the new task, since a worker is recorded on a claim.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `worker` for a worker that is not
/// blank on a creation without a claim.
pub fn check_worker_claims(claims: bool, worker: Option<&str>) -> Result<(), Refusal> {
    if !claims && worker.is_some_and(|name| !name.trim().is_empty()) {
        return Err(Refusal::invalid(
            "worker names the worker that holds the new task, so it needs claim=true",
        ));
    }

    Ok(())
}

/// Returns whether `hold` names a worker other than the one `request` names.
/// A request or a hold without a worker names no other worker.
fn other_worker(hold: &Hold, request: &ClaimRequest) -> bool {
    match (&hold.worker, &request.worker) {
        (Some(holding), Some(asking)) => !holding.eq_ignore_ascii_case(asking),
        _ => false,
    }
}

/// Returns the cleaned session label a caller gave, or nothing when it gave
/// none or a blank one. A claim and a task created without one limit it
/// alike.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `session` when the label is too long
/// or is [`closing_check::SESSION`], [`decision_change::SESSION`], or
/// [`RELEASE_SESSION`], which tell what Sync does by itself from what a session
/// does.
pub fn session_label(session: Option<&str>) -> Result<Option<String>, Refusal> {
    let label = text::optional_line("session", session, SESSION_MAX_CHARS)?;
    let reserved = match label.as_deref() {
        Some(closing_check::SESSION) => "the checks Sync files itself",
        Some(decision_change::SESSION) => "the follow-ups Sync files itself",
        Some(RELEASE_SESSION) => "the claims Sync releases itself",
        _ => return Ok(label),
    };

    Err(Refusal::invalid(format!(
        "session must not be `{}`, the label of {reserved}; choose another",
        label.unwrap_or_default()
    )))
}

/// How a granted claim takes the task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaimDecision {
    /// No session held it.
    Fresh,
    /// The live claim ends and the caller's replaces it.
    TakeOver,
}

impl ClaimDecision {
    /// Returns the kind of the event that records the claim.
    pub fn event_kind(self) -> EventKind {
        match self {
            Self::Fresh => EventKind::TaskClaimed,
            Self::TakeOver => EventKind::ClaimTakenOver,
        }
    }
}

/// Decides whether `request` may hold `entry`, a task of the project `key`.
/// A takeover is allowed when the caller is the account that holds the
/// task, or when the task is stale and the account holds it or the project
/// keeps a `takeover` standing decision. A live claim that names one of the
/// account's workers is not taken over by a request that names another: one
/// worker never ends another's live claim, while the same worker and a
/// session that names no worker may. A claim or a takeover that the rules
/// allow is refused while a
/// `required` forecast due before start has no recorded input, which leaves
/// a claim already held as it is.
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] for a closed task,
/// [`Refusal::TaskHeld`] while another claim holds it and no takeover is
/// asked for or allowed, which says when only the project's `takeover`
/// decision is missing, and then [`Refusal::HumanInputRequired`] for the
/// gated claim or takeover.
pub fn decide(
    entry: &TaskEntry,
    request: &ClaimRequest,
    key: &ProjectKey,
) -> Result<ClaimDecision, Refusal> {
    task::check_open(&entry.task)?;
    let Some(hold) = &entry.hold else {
        entry.task.check_gate(key, When::BeforeStart)?;

        return Ok(ClaimDecision::Fresh);
    };
    let stale = request.staleness.is_stale(hold);
    let same_account = hold.account.github_id == request.account.github_id;
    let own = same_account && !other_worker(hold, request);
    let needs_decision = stale && !same_account && !request.takeover_decision;
    if request.takeover && (own || (stale && !needs_decision)) {
        entry.task.check_gate(key, When::BeforeStart)?;

        return Ok(ClaimDecision::TakeOver);
    }

    Err(Refusal::TaskHeld {
        holder: hold.to_api(request.staleness),
        number: entry.task.number,
        state: if stale {
            TaskState::Stale
        } else {
            TaskState::InProgress
        },
        takeover_refused: request.takeover,
        needs_decision,
    })
}

/// Returns the claims among `entries`, the held tasks of one project, that the
/// account `github_id` settles before it starts other work there at
/// `staleness` for its worker `worker`, or for none; `None` when there are
/// none. They are the account's claims for the same worker, or for none, that
/// have been stale for [`UNSETTLED_CLAIM_MS`] and whose task is not blocked.
pub fn unsettled(
    entries: &[TaskEntry],
    github_id: u64,
    worker: Option<&str>,
    staleness: Staleness,
) -> Option<UnsettledClaims> {
    let same_worker = |hold: &Hold| match (hold.worker.as_deref(), worker) {
        (Some(holding), Some(asking)) => holding.eq_ignore_ascii_case(asking),
        (holding, asking) => holding == asking,
    };
    let mut found: Vec<(u64, &TaskEntry)> = entries
        .iter()
        .filter(|entry| entry.task.blocked.is_none())
        .filter_map(|entry| {
            let hold = entry.hold.as_ref()?;
            let due_ms = staleness
                .stale_at_ms(hold)
                .saturating_add(UNSETTLED_CLAIM_MS);
            let counts = hold.account.github_id == github_id
                && same_worker(hold)
                && staleness.now_ms >= due_ms;

            counts.then_some((due_ms, entry))
        })
        .collect();
    if found.is_empty() {
        return None;
    }
    found.sort_by_key(|(due_ms, entry)| (*due_ms, entry.task.number));

    Some(UnsettledClaims {
        claims: found
            .iter()
            .take(UNSETTLED_CLAIMS_LISTED)
            .map(|(_, entry)| UnsettledClaim {
                awaits_input: human_input::gates(
                    entry.task.human_input.as_ref(),
                    entry.task.human_input_recorded.as_ref(),
                    When::BeforeStart,
                ),
                task: entry.to_summary(staleness),
            })
            .collect(),
        more: found.len().saturating_sub(UNSETTLED_CLAIMS_LISTED),
    })
}

/// Checks that the account of `request` has no claims to settle, by
/// [`unsettled`] over `held`, the held tasks of the project, before it takes
/// `claiming`, or a new task when there is none. Taking over a claim of the
/// same account passes: it is how a claim is settled. So does claiming back a
/// task whose claim of that account Sync released, as `released` says, since
/// that resumes work instead of starting it.
///
/// # Errors
///
/// Returns [`Refusal::UnsettledClaims`] naming the claims to settle.
pub fn check_settled(
    held: &[TaskEntry],
    request: &ClaimRequest,
    claiming: Option<&TaskEntry>,
    released: Option<&AutomaticRelease>,
) -> Result<(), Refusal> {
    let account = request.account.github_id;
    let own = claiming
        .and_then(|entry| entry.hold.as_ref())
        .is_some_and(|hold| hold.account.github_id == account);
    if own || released.is_some_and(|release| release.was_held_by(&request.account)) {
        return Ok(());
    }

    match unsettled(held, account, request.worker.as_deref(), request.staleness) {
        Some(claims) => Err(Refusal::UnsettledClaims {
            claims: Box::new(claims),
            creating: claiming.is_none(),
        }),
        None => Ok(()),
    }
}

/// The kinds of the events that record what a session did with its claim of a
/// task, whose session label is that of the claim.
pub const HANDLING_EVENTS: [EventKind; 4] = [
    EventKind::TaskClaimed,
    EventKind::ClaimTakenOver,
    EventKind::TaskFinished,
    EventKind::ClaimReleased,
];

/// The claims an account holds in a project beside the task it just handled.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OtherClaims {
    /// The held tasks, each with its holder and without its latest link.
    pub claims: Vec<TaskSummary>,
    /// How many more there are.
    pub more: usize,
}

impl OtherClaims {
    /// Returns the claims of the account `github_id` among `entries`, the
    /// held tasks of one project, without task `handled`, which a session
    /// labeled `session` just claimed, finished, or released: at most `limit`,
    /// those of the same label first, then the stale ones at `staleness`, then
    /// the rest, each group the longest quiet first. A claim without a label
    /// has no label in common with any other.
    pub fn of(
        entries: &[TaskEntry],
        github_id: u64,
        (handled, session): (u64, Option<&str>),
        staleness: Staleness,
        limit: usize,
    ) -> Self {
        let mut found: Vec<(&Hold, &TaskEntry)> = entries
            .iter()
            .filter(|entry| entry.task.number != handled)
            .filter_map(|entry| Some((entry.hold.as_ref()?, entry)))
            .filter(|(hold, _)| hold.account.github_id == github_id)
            .collect();
        found.sort_by_key(|(hold, entry)| {
            let same_session = session.is_some() && hold.session.as_deref() == session;

            (
                !same_session,
                !staleness.is_stale(hold),
                hold.quiet_since_ms(),
                entry.task.number,
            )
        });

        Self {
            claims: found
                .iter()
                .take(limit)
                .map(|(_, entry)| TaskSummary {
                    link: None,
                    ..entry.to_summary(staleness)
                })
                .collect(),
            more: found.len().saturating_sub(limit),
        }
    }
}

/// Checks that `proof`, the hash of the `claim_id` a caller presents, is
/// `live`, the hash of `task`'s live claim, as adding a note, finishing, and
/// releasing require. `events`, the latest events of the task's claims, tell
/// what [`LostClaim::of`] says of a proof that does not hold.
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] for a closed task and
/// [`Refusal::NotYourClaim`] when the task has no live claim or another one.
pub fn check_proof(
    task: &Task,
    live: Option<&SecretHash>,
    proof: &SecretHash,
    events: &[Event],
) -> Result<(), Refusal> {
    task::check_open(task)?;
    if live == Some(proof) {
        return Ok(());
    }

    Err(Refusal::NotYourClaim {
        lost: LostClaim::of(events),
        number: task.number,
    })
}

/// Checks that `entry` has a live claim for an administrator to end.
///
/// # Errors
///
/// Returns [`Refusal::TaskUnclaimed`] when it has none.
pub fn check_held(entry: &TaskEntry) -> Result<(), Refusal> {
    match entry.hold {
        Some(_) => Ok(()),
        None => Err(Refusal::TaskUnclaimed(entry.task.number)),
    }
}

/// The label of the session that warns of a claim's release and releases it,
/// which both events carry. [`session_label`] refuses it to a caller.
pub const RELEASE_SESSION: &str = "stale claim";

/// Whether Sync releases a claim whose work was abandoned, after a warning on
/// its task. It is off by default, so that a program that embeds Sync ends no
/// claim before it chose to; one that turns it on gives the same value to the
/// service, the wait worker, and the question notice worker.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ClaimRelease {
    /// A stale claim stays until someone ends it: no warning, no release, and
    /// no reader names a date.
    #[default]
    Off,
    /// A claim that stays stale is warned of and then released.
    On,
}

/// What Sync does next to a claim that stays quiet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReleaseStep {
    /// It leaves a note that warns of the release.
    Warn,
    /// It releases the claim.
    Release,
}

/// A live claim of any project, with when Sync next warns of its release or
/// releases it if nothing touches it first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NextRelease {
    /// When Sync acts on it, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// The project the task belongs to.
    pub project: ProjectId,
    /// The number of the task the claim holds.
    pub task: u64,
}

/// The event that records a step Sync takes on a quiet claim.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseEvent {
    /// The login the event is recorded under: the claim's holder.
    pub actor: String,
    /// What the event says.
    pub body: String,
    /// The event's kind.
    pub kind: EventKind,
    /// The step it records.
    pub step: ReleaseStep,
}

/// What Sync said of a task's claims so far. Each may be of an earlier claim or
/// quiet, which [`QuietClaim`] tells apart.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Told {
    /// The notice to the holder of the latest quiet that has one, whatever its
    /// status. A reminder is none.
    pub notice: Option<Notice<StaleKey>>,
    /// When Sync last warned on the task, in Unix epoch milliseconds, if it
    /// ever did.
    pub warned_at_ms: Option<u64>,
}

/// A live claim as the rule of its release reads it. The warning counts from
/// the moment the claim turned stale and the release from the start of its
/// quiet, or both from a later moment while its task is blocked: the block's
/// `check_at`, or [`CLAIM_RELEASE_BLOCK_MS`] after the block's start when it
/// has none.
#[derive(Clone, Copy, Debug)]
pub struct QuietClaim<'claim> {
    /// The task's block, if it has one.
    pub blocked: Option<&'claim Blocked>,
    /// The claim.
    pub hold: &'claim Hold,
    /// How long a claim may be silent before it is stale.
    pub stale_after_ms: u64,
    /// What Sync said of the task's claims so far.
    pub told: Told,
}

impl<'claim> QuietClaim<'claim> {
    /// Returns the live claim of `entry`, if it has one, of whose task Sync
    /// said `told`.
    pub fn of(entry: &'claim TaskEntry, told: Told, stale_after_ms: u64) -> Option<Self> {
        Some(Self {
            blocked: entry.task.blocked.as_ref(),
            hold: entry.hold.as_ref()?,
            stale_after_ms,
            told,
        })
    }

    /// Returns when Sync next acts on the claim, in Unix epoch milliseconds,
    /// and what it does then: it warns [`CLAIM_WARNING_MS`] after the claim
    /// turned stale, once per quiet, and releases it [`CLAIM_RELEASE_MS`] into
    /// the quiet, though never sooner than [`CLAIM_WARNING_NOTICE_MS`] after
    /// the warning and after the notice to its holder.
    pub fn next(&self) -> (u64, ReleaseStep) {
        match self.warning_ms() {
            None => {
                let from_ms = self.stale_at_ms().max(self.blocked_until_ms());

                (from_ms.saturating_add(CLAIM_WARNING_MS), ReleaseStep::Warn)
            }
            Some(warned_at_ms) => (self.released_at_ms(warned_at_ms), ReleaseStep::Release),
        }
    }

    /// Returns the moment before which Sync does not release the claim, in
    /// Unix epoch milliseconds, as it stands at `now_ms`: for a claim that was
    /// not warned of, the warning can come at `now_ms` at the earliest.
    pub fn not_before_ms(&self, now_ms: u64) -> u64 {
        self.released_at_ms(self.warning_ms().unwrap_or(now_ms))
    }

    /// Returns the date that a notice sent to the holder at `now_ms` names: the
    /// moment before which Sync does not release the claim once that notice
    /// went out.
    pub fn noticed_not_before_ms(&self, now_ms: u64) -> u64 {
        self.not_before_ms(now_ms)
            .max(now_ms.saturating_add(CLAIM_WARNING_NOTICE_MS))
    }

    /// Returns the event of the step that is due at `now_ms`, if one is.
    pub fn due(&self, now_ms: u64) -> Option<ReleaseEvent> {
        let (at_ms, step) = self.next();
        if at_ms > now_ms {
            return None;
        }
        let actor = self.hold.account.github_login.clone();
        let quiet_since = rfc3339(self.hold.quiet_since_ms());

        Some(match step {
            ReleaseStep::Warn => ReleaseEvent {
                actor,
                body: format!(
                    "Automatically noted: this claim has been quiet since {quiet_since}. Sync \
                     releases it, not before {}, unless its holder adds a note, with held_until \
                     when the work waits on purpose.",
                    calendar::date(self.not_before_ms(now_ms))
                ),
                kind: EventKind::NoteAdded,
                step,
            },
            ReleaseStep::Release => ReleaseEvent {
                actor,
                body: format!(
                    "{}{quiet_since}. The task's notes, links, and branch are kept.",
                    automatic_release::BODY_START
                ),
                kind: EventKind::ClaimReleased,
                step,
            },
        })
    }

    /// Returns when the claim turned stale, or turns stale if nothing touches
    /// it first.
    fn stale_at_ms(&self) -> u64 {
        ag_sync_types::claim::stale_at_ms(
            self.hold.last_activity_at_ms,
            self.hold.held_until_ms,
            self.stale_after_ms,
        )
    }

    /// Returns the moment until which the task's block puts the hours off, or
    /// 0 without a block.
    fn blocked_until_ms(&self) -> u64 {
        self.blocked.map_or(0, |blocked| {
            blocked
                .check_at_ms
                .unwrap_or_else(|| blocked.since_ms.saturating_add(CLAIM_RELEASE_BLOCK_MS))
        })
    }

    /// Returns when the claim is released after a warning at `warned_at_ms`.
    fn released_at_ms(&self, warned_at_ms: u64) -> u64 {
        let told_at_ms = warned_at_ms.max(self.noticed_at_ms());

        self.hold
            .quiet_since_ms()
            .max(self.blocked_until_ms())
            .saturating_add(CLAIM_RELEASE_MS)
            .max(told_at_ms.saturating_add(CLAIM_WARNING_NOTICE_MS))
    }

    /// Returns when the holder is told of the quiet that goes on: when its
    /// notice is due, which is later for one that was put off, and no sooner
    /// than it went out once it did. A notice that is overdue, because nothing
    /// ran while it was due or no attempt succeeds, counts from its due time:
    /// a host without a notifier records none, so waiting for one could keep a
    /// claim forever. The warning on the task came in time all the same.
    fn noticed_at_ms(&self) -> u64 {
        let due_at_ms = quiet_notice::due_at_ms(self.hold, self.stale_after_ms);
        let notice = self
            .told
            .notice
            .filter(|notice| notice.key.quiet_since_ms == self.hold.quiet_since_ms());

        notice.map_or(due_at_ms, |notice| {
            let sent_at_ms = if notice.status == NoticeStatus::Sent {
                notice.updated_at_ms
            } else {
                0
            };

            due_at_ms.max(notice.due_at_ms).max(sent_at_ms)
        })
    }

    /// Returns when Sync warned within the quiet that goes on, if it did. A
    /// holder's own note never reads as a warning, whatever its session is
    /// called: it is activity, and the quiet begins with it.
    fn warning_ms(&self) -> Option<u64> {
        self.told
            .warned_at_ms
            .filter(|warned_at_ms| *warned_at_ms > self.hold.quiet_since_ms())
    }
}

/// Returns the `limit` earliest of `releases`, by time, then by project key
/// and task number, in that order.
pub fn earliest_releases(mut releases: Vec<NextRelease>, limit: usize) -> Vec<NextRelease> {
    releases.sort_by(|left, right| {
        (left.at_ms, &left.project.key, left.task).cmp(&(
            right.at_ms,
            &right.project.key,
            right.task,
        ))
    });
    releases.truncate(limit);

    releases
}

#[cfg(test)]
#[path = "claim_release_test.rs"]
mod release_tests;
#[cfg(test)]
#[path = "claim_test.rs"]
mod tests;

#[cfg(test)]
#[path = "claim_settle_test.rs"]
mod settle_tests;

#[cfg(test)]
#[path = "other_claims_test.rs"]
mod other_claims_tests;
